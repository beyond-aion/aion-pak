//! Resolve collisions before the first write, including manifests and all selected archives.

use super::{Job, JobKind, spawn};
use aionpak_commons::{manifest, names, ops, pak::PakReader, progress::Progress, tree, xml::Encoding};
use rayon::prelude::*;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, mpsc};

pub struct ExtractRequest {
	pub out: PathBuf,
	pub decode: Option<Encoding>,
	pub filter: Option<HashSet<String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
	Cancel,
	Skip,
	Replace,
}

pub struct Overwrite {
	pub out: PathBuf,
	pub files: Vec<PathBuf>,
	pub answer: mpsc::Sender<(Decision, Vec<PathBuf>)>,
}

impl Overwrite {
	pub fn respond(self, decision: Decision) {
		let _ = self.answer.send((decision, self.files));
	}
}

enum Source {
	Archive(Arc<PakReader>, String),
	Folder {
		root: PathBuf,
		under: PathBuf,
		selected: Option<Vec<PathBuf>>,
	},
}

pub fn extract_archive(reader: Arc<PakReader>, label: String, request: ExtractRequest) -> Job {
	let title = format!("extracting {label}");
	start(title, None, Source::Archive(reader, label), request)
}

pub fn extract_folder(root: PathBuf, under: PathBuf, selected: Option<Vec<PathBuf>>, request: ExtractRequest) -> Job {
	let title = format!("extracting {}", root.join(&under).display());
	start(
		title,
		Some(root.clone()),
		Source::Folder { root, under, selected },
		request,
	)
}

fn start(title: String, base: Option<PathBuf>, source: Source, request: ExtractRequest) -> Job {
	let (ask, questions) = mpsc::channel();
	let mut job = spawn(JobKind::Extract, title, base, move |progress| {
		let filter = request
			.filter
			.as_ref()
			.map(|names| move |name: &str| names.contains(name));
		let options = ops::ExtractOptions {
			decode: request.decode,
			filter: filter.as_ref().map(|f| f as &ops::NameFilter),
			force: false,
		};
		let out = &request.out;
		let mut check = Check::default();
		progress.set_current("Checking destination…");
		let (summary, policy) = match source {
			Source::Archive(reader, label) => {
				check.archive(&reader, out, options.filter, &progress)?;
				let Some(merge) = check.confirm(out, ask, &progress) else {
					return Ok("cancelled".into());
				};
				if !matches!(merge, ops::Merge::Skip(_)) {
					let (files, bytes) = ops::totals(&reader, options.filter);
					progress.add_total(files, bytes);
				}
				progress.archives_total.store(1, Relaxed);
				progress.set_current(&label);
				ops::extract_with(&reader, &label, out, &options, &progress, Some(&merge))
					.map_err(|e| e.to_string())?;
				progress.archives_done.store(1, Relaxed);
				(
					format!("{} files into {}", progress.files_total.load(Relaxed), out.display()),
					merge,
				)
			}
			Source::Folder { root, under, selected } => {
				let paks = match selected {
					Some(paks) => paks,
					None => tree::find_paks(&root.join(&under))
						.map_err(|e| e.to_string())?
						.into_iter()
						.map(|pak| under.join(pak))
						.collect(),
				};
				if check.directory(out)? {
					let results: Vec<Result<Check, String>> = paks
						.par_iter()
						.map(|rel| {
							if progress.cancelled() {
								return Ok(Check::default());
							}
							let mut check = Check {
								directories: std::collections::HashMap::from([(out.clone(), true)]),
								..Default::default()
							};
							let target = out.join(rel);
							if check.directory(&target)? {
								// Invalid archives are reported by the normal batch reader. Unseen files remain protected.
								if let Ok(reader) = PakReader::open(&root.join(rel)) {
									check.archive(&reader, &target, options.filter, &progress)?;
								}
							}
							Ok(check)
						})
						.collect();
					let mut merged = Check::default();
					for result in results {
						let found = result?;
						merged.files.extend(found.files);
						merged.directories.extend(found.directories);
					}
					if progress.cancelled() {
						return Ok("cancelled".into());
					}
					check = merged;
				}
				let Some(merge) = check.confirm(out, ask, &progress) else {
					return Ok("cancelled".into());
				};
				match tree::extract_paks_with(&root, out, &paks, &options, &progress, Some(&merge)) {
					Ok(()) => {}
					Err(aionpak_commons::Error::Cancelled) => return Ok("cancelled".into()),
					Err(e) => return Err(e.to_string()),
				}
				(format!("{} archives into {}", paks.len(), out.display()), merge)
			}
		};
		Ok(if progress.cancelled() {
			"cancelled".into()
		} else if let ops::Merge::Skip(skipped) = policy {
			format!("{} skipped · {summary}", skipped.len())
		} else {
			summary
		})
	});
	job.questions = Some(questions);
	job
}

#[derive(Default)]
struct Check {
	files: Vec<PathBuf>,
	directories: std::collections::HashMap<PathBuf, bool>,
}

fn exists_as(path: &Path, directory: bool) -> Result<bool, String> {
	match path.symlink_metadata() {
		Ok(m) if (directory && m.is_dir()) || (!directory && m.is_file()) => Ok(true),
		Ok(_) => Err(format!(
			"{} is a link or has the wrong file type. Choose another destination.",
			path.display()
		)),
		Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
		Err(e) => Err(format!("{}: {e}", path.display())),
	}
}

impl Check {
	// Missing subtrees are common. One directory lookup avoids a lookup per file.
	fn directory(&mut self, path: &Path) -> Result<bool, String> {
		if let Some(&known) = self.directories.get(path) {
			return Ok(known);
		}
		// Walk from the nearest cached ancestor without recursion on archive-controlled paths.
		let mut missing = vec![path];
		let mut found = true;
		if !self.directories.is_empty() {
			for parent in path.ancestors().skip(1) {
				if let Some(&known) = self.directories.get(parent) {
					found = known;
					break;
				}
				missing.push(parent);
			}
		}
		for dir in missing.into_iter().rev() {
			found = found && exists_as(dir, true)?;
			self.directories.insert(dir.to_owned(), found);
			if !found {
				// No children need probing, or caching individually.
				break;
			}
		}
		Ok(found)
	}

	fn file(&mut self, path: PathBuf) -> Result<(), String> {
		if exists_as(&path, false)? {
			self.files.push(path);
		}
		Ok(())
	}

	fn archive(
		&mut self,
		reader: &PakReader,
		out: &Path,
		filter: Option<&ops::NameFilter>,
		progress: &Progress,
	) -> Result<(), String> {
		if !self.directory(out)? {
			return Ok(());
		}
		if filter.is_none() {
			self.file(out.join(manifest::FILE_NAME))?;
		}
		for entry in reader.entries() {
			if progress.cancelled() {
				break;
			}
			if filter.is_some_and(|accept| !accept(&names::to_text(&entry.name))) {
				continue;
			}
			let path = names::entry_path(out, &entry.name).map_err(|e| e.to_string())?;
			if entry.is_dir() {
				self.directory(&path)?;
			} else if self.directory(path.parent().unwrap())? {
				self.file(path)?;
			}
		}
		Ok(())
	}

	fn confirm(self, out: &Path, ask: mpsc::Sender<Overwrite>, progress: &Progress) -> Option<ops::Merge> {
		if progress.cancelled() {
			return None;
		}
		drop(self.directories);
		if self.files.is_empty() {
			return Some(ops::Merge::Replace(HashSet::new()));
		}
		let (answer, replies) = mpsc::channel();
		// Transfer the paths to the dialog and back so large selections need no second copy.
		let mut files = self.files;
		files.sort_unstable_by(|a, b| a.as_os_str().cmp(b.as_os_str()));
		files.dedup();
		let question = Overwrite {
			out: out.to_owned(),
			files,
			answer,
		};
		progress.set_current("Waiting for confirmation…");
		ask.send(question).ok()?;
		while !progress.cancelled() {
			match replies.recv_timeout(std::time::Duration::from_millis(100)) {
				Ok((Decision::Cancel, _)) => break,
				Ok((decision, files)) if !progress.cancelled() => {
					let files = files.into_iter().collect();
					let policy = if decision == Decision::Skip {
						ops::Merge::Skip(files)
					} else {
						ops::Merge::Replace(files)
					};
					return (!progress.cancelled()).then_some(policy);
				}
				Err(mpsc::RecvTimeoutError::Timeout) => {}
				_ => break,
			}
		}
		progress.cancel();
		None
	}
}
