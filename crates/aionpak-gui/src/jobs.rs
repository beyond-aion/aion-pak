//! Background work: one job at a time, the same `Progress` the command line uses, and a way to stop it.

mod extract;
pub use extract::{Decision, ExtractRequest, Overwrite, extract_archive, extract_folder};

use aionpak_commons::ops::{self, FlavorMode, PakOptions, XmlMode};
use aionpak_commons::pak::{Codec, PakReader};
use aionpak_commons::progress::Progress;
use aionpak_commons::xml;
use crate::browse::{self, Stored};
use crate::edit;
use aionpak_commons::{Error, compare, optimize, tree, verify};
use rayon::prelude::*;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
	Verify,
	Forms,
	Extract,
	Convert,
	Pak,
	Compare,
	Optimize,
	Undo,
	Search,
	Edit,
	Add,
}

pub enum JobEvent {
	Done(Result<String, Error>),
}

pub struct Job {
	pub kind: JobKind,
	pub title: String,
	pub progress: Arc<Progress>,
	pub started: Instant,
	waiting_since: Option<Instant>,
	pub finished: bool,
	pub finished_at: Option<Instant>,
	pub summary: String,
	pub failed: bool,
	pub cancelled: bool,
	pub events: Receiver<JobEvent>,
	pub questions: Option<Receiver<Overwrite>>,
	/// The folder the job works in, if any. Its problems name files under it, and the log shows those paths
	/// relative to it, so the part that differs is not cut off.
	pub base: Option<PathBuf>,
}

impl Job {
	/// Seconds the job has run, frozen when it finished, so the status bar stops counting.
	pub fn duration(&self) -> f64 {
		match self.finished_at.or(self.waiting_since) {
			Some(end) => end.duration_since(self.started).as_secs_f64(),
			None => self.started.elapsed().as_secs_f64(),
		}
	}

	pub fn pause(&mut self) {
		self.waiting_since = Some(Instant::now());
	}

	pub fn waiting(&self) -> bool {
		self.waiting_since.is_some()
	}

	pub fn resume(&mut self) {
		if let Some(since) = self.waiting_since.take() {
			// Time spent deciding is not extraction time and must not depress the rate or inflate ETA.
			self.started += since.elapsed();
		}
	}

	pub fn rate(&self) -> f64 {
		let seconds = self.duration();
		if seconds <= 0.0 {
			return 0.0;
		}
		self.progress.bytes_done.load(Relaxed) as f64 / seconds
	}

	/// Folder searches open archives in batches, so only the archive count is known up front.
	pub fn search_archives(&self) -> Option<(u64, u64)> {
		let total = self.progress.archives_total.load(Relaxed);
		(self.kind == JobKind::Search && total > 1).then(|| (self.progress.archives_done.load(Relaxed), total))
	}

	pub fn eta(&self) -> Option<f64> {
		if self.finished || self.search_archives().is_some() {
			return None;
		}
		let done = self.progress.bytes_done.load(Relaxed);
		let total = self.progress.bytes_total.load(Relaxed);
		if done == 0 || total <= done {
			return None;
		}
		let rate = self.rate();
		(rate > 1.0).then(|| (total - done) as f64 / rate)
	}

	pub fn fraction(&self) -> f32 {
		let (done, total) = self.search_archives().unwrap_or_else(|| {
			(self.progress.bytes_done.load(Relaxed), self.progress.bytes_total.load(Relaxed))
		});
		if total == 0 {
			return 0.0;
		}
		(done as f32 / total as f32).clamp(0.0, 1.0)
	}

	pub fn files(&self) -> (u64, u64) {
		(
			self.progress.files_done.load(Relaxed),
			self.progress.files_total.load(Relaxed),
		)
	}

	pub fn finish(&mut self, result: Result<String, Error>) {
		self.resume();
		self.finished = true;
		self.finished_at = Some(Instant::now());
		match result {
			Ok(summary) => self.summary = summary,
			Err(error) => {
				self.cancelled = matches!(error, Error::Cancelled);
				self.failed = !self.cancelled;
				self.summary = error.to_string();
			}
		}
	}
}

fn spawn<F>(kind: JobKind, title: impl Into<String>, base: Option<PathBuf>, work: F) -> Job
where
	F: FnOnce(Arc<Progress>) -> Result<String, Error> + Send + 'static,
{
	let title = title.into();
	let progress = Arc::new(Progress::default());
	let (sender, events) = mpsc::channel();
	let worker_progress = Arc::clone(&progress);
	thread::spawn(move || {
		let result = work(worker_progress);
		let _ = sender.send(JobEvent::Done(result));
	});
	Job {
		kind,
		title,
		progress,
		started: Instant::now(),
		waiting_since: None,
		finished: false,
		finished_at: None,
		summary: String::new(),
		failed: false,
		cancelled: false,
		events,
		questions: None,
		base,
	}
}

/// Files and their unpacked bytes, the totals the progress bar of a check runs against.
fn file_totals(reader: &PakReader) -> (u64, u64) {
	reader
		.entries()
		.iter()
		.filter(|entry| !entry.is_dir())
		.fold((0, 0), |(files, bytes), entry| (files + 1, bytes + entry.size as u64))
}

/// Checks a single archive, or every archive under a folder, the way `aionpak verify <path>` does.
pub fn verify_path(path: PathBuf, deep: bool) -> Job {
	if path.is_dir() {
		return verify_folder(path, deep);
	}
	let label = path.display().to_string();
	spawn(JobKind::Verify, format!("checking {label}"), None, move |progress| {
		let reader = PakReader::open(&path).map_err(|e| Error::Format(format!("{}: {e}", path.display())))?;
		let (files, bytes) = file_totals(&reader);
		progress.add_total(files, bytes);
		progress.archives_total.store(1, Relaxed);
		verify::archive(&reader, &label, deep, &progress);
		progress.archives_done.store(1, Relaxed);
		let errors = progress.error_count();
		progress.check()?;
		Ok(if errors == 0 {
			"checked, no problems".to_owned()
		} else {
			format!("{errors} problems")
		})
	})
}

/// Checks every archive under a folder, the way `aionpak verify <folder>` does.
pub fn verify_folder(root: PathBuf, deep: bool) -> Job {
	let title = format!("checking {}", root.display());
	spawn(JobKind::Verify, title, Some(root.clone()), move |progress| {
		let paks = tree::find_paks_with_progress(&root, &progress)?;
		verify::archives(&root, &paks, deep, &progress);
		// A file the client never loads because a later archive has another copy is a warning, as in the CLI.
		for over in optimize::overrides(&root, &progress)? {
			progress.check()?;
			progress.warn(optimize::override_text(&root, &over));
		}
		let errors = progress.error_count();
		progress.check()?;
		Ok(if errors == 0 {
			format!("{} archives checked, no problems", paks.len())
		} else {
			format!("{} archives, {errors} problems", paks.len())
		})
	})
}

/// Reads every entry of an archive, or only its headers, and lets the problems land in the progress.
pub fn verify_archive(reader: Arc<PakReader>, label: String, deep: bool) -> Job {
	spawn(JobKind::Verify, format!("checking {label}"), None, move |progress| {
		let (files, bytes) = file_totals(&reader);
		progress.add_total(files, bytes);
		verify::archive(&reader, &label, deep, &progress);
		let errors = progress.error_count();
		progress.check()?;
		Ok(if errors == 0 {
			format!("{files} entries checked, no problems")
		} else {
			format!("{files} entries, {errors} problems")
		})
	})
}

/// Large entries can be identified before the full CRC check. Plain text needs all bytes to distinguish UTF-8.
fn early_form(reader: &PakReader, entry: &aionpak_commons::pak::Entry) -> Option<Stored> {
	if entry.size < browse::STREAM_LIMIT {
		return None;
	}
	let bytes = crate::browse::prefix(reader, entry, 256).ok()?;
	match xml::detect(&bytes) {
		xml::Form::Text => None,
		form => Some(Stored::from_form(form, &bytes)),
	}
}

fn scan_large(reader: &PakReader, entry: &aionpak_commons::pak::Entry, progress: &Progress) -> Result<Stored, String> {
	let mut form = xml::Form::Text;
	let mut encoding = browse::TextEncoding::default();
	browse::read_checked(reader, entry, browse::CHUNK, || progress.cancelled(), |bytes, first, _| {
		if first {
			form = xml::detect(bytes);
		}
		if form == xml::Form::Text {
			encoding.push(bytes);
		}
	})?;
	Ok(if form == xml::Form::Text && encoding.is_utf8() {
		Stored::Utf8
	} else {
		Stored::from_form(form, &[])
	})
}

pub fn scan_forms(
	ctx: egui::Context,
	reader: Arc<PakReader>,
	entries: Vec<(usize, String)>,
	forms: Arc<Vec<AtomicU8>>,
) -> Job {
	spawn(JobKind::Forms, "reading forms", None, move |progress| {
		let all = reader.entries();
		let (files, bytes) = entries
			.iter()
			.fold((0u64, 0u64), |(f, b), (index, _)| (f + 1, b + all[*index].size as u64));
		progress.add_total(files, bytes);

		let published = entries
			.par_iter()
			.fold(
				|| false,
				|published, (index, _)| {
					if progress.cancelled() {
						return published;
					}
					if let Some(form) = early_form(&reader, &all[*index]) {
						forms[*index].store(form as u8, Relaxed);
						true
					} else {
						published
					}
				},
			)
			.reduce(|| false, |a, b| a || b);
		progress.check()?;
		if published {
			ctx.request_repaint();
		}
		entries.par_iter().for_each_init(
			|| (Codec::new(0), Vec::new()),
			|(codec, buffer), (index, name)| {
				if progress.cancelled() {
					return;
				}
				progress.set_current(name);
				let entry = &all[*index];
				let result = if entry.size >= browse::STREAM_LIMIT {
					scan_large(&reader, entry, &progress)
				} else {
					reader.read_into(entry, codec, buffer)
						.map(|()| Stored::from_form(xml::detect(buffer), buffer))
						.map_err(|e| e.to_string())
				};
				if progress.cancelled() {
					return;
				}
				match result {
					Ok(stored) => {
						forms[*index].store(stored as u8, Relaxed);
					}
					Err(err) => {
						forms[*index].store(Stored::Unknown as u8, Relaxed);
						progress.error(format!("{name}: {err}"));
					}
				}
				progress.advance(1, all[*index].size as u64);
			},
		);
		Ok(format!("{files} XML and HTML files read"))
	})
}

/// Writes an edited file back into its archive. `open` is the reader Browse has just let go of, where the archive
/// cannot be replaced while it is still in use.
pub fn update_entry(update: edit::Update, open: Option<std::sync::Weak<PakReader>>) -> Job {
	let title = format!("updating {} in {}", update.origin.file_name(), update.origin.archive_name());
	spawn(JobKind::Edit, title, None, move |progress| {
		let origin = &update.origin;
		let edited = std::fs::read(&origin.file).map_err(|e| Error::Format(format!("{}: {e}", origin.file.display())))?;
		progress.check()?;
		let edited_crc = edit::crc(&edited);
		let data = origin.encode(edited).map_err(Error::Format)?;
		progress.check()?;
		wait_for_reader(open, &progress)?;
		let stored = ops::replace_entry(&origin.archive, origin.index, &origin.name, update.stored, data, &progress)
			.map_err(|e| match e {
				Error::Cancelled => e,
				_ => Error::Format(format!("{}: {e}", origin.archive.display())),
			})?;
		*update.written.lock().unwrap() = Some(edit::Written {
			stored,
			edited: edited_crc,
		});
		Ok(format!("{} updated in {}", origin.file_name(), origin.archive_name()))
	})
}

pub struct ConvertSpec {
	pub input: PathBuf,
	/// `None` converts the files in place.
	pub out: Option<PathBuf>,
	pub mode: ops::Convert,
}

pub fn convert(spec: ConvertSpec) -> Job {
	let title = format!("converting {}", spec.input.display());
	spawn(JobKind::Convert, title, None, move |progress| {
		ops::convert(&spec.input, spec.out.as_deref(), spec.mode, &progress)?;
		progress.check()?;
		let files = progress.files_done.load(Relaxed);
		Ok(format!("{files} files converted"))
	})
}

pub struct PakSpec {
	pub dir: PathBuf,
	pub out: PathBuf,
	pub level: u8,
	pub xml: XmlMode,
	/// HTML files' own mode, and whether the encrypted ones become text.
	pub html: (XmlMode, bool),
	pub flavor: FlavorMode,
	pub force: bool,
	pub recompress: bool,
	pub decrypt: bool,
	pub repack: bool,
}

pub fn pak(spec: PakSpec) -> Job {
	let title = format!("packing {}", spec.dir.display());
	spawn(JobKind::Pak, title, Some(spec.dir.clone()), move |progress| {
		let options = PakOptions {
			level: spec.level,
			xml: spec.xml,
			flavor: spec.flavor,
			force: spec.force,
			recompress: spec.recompress,
			decrypt: spec.decrypt,
			html: Some(spec.html),
		};
		if spec.repack {
			tree::repack_tree(&spec.dir, &spec.out, &options, &progress)?;
		} else {
			progress.archives_total.store(1, Relaxed);
			ops::pak(&spec.dir, &spec.out, &options, &progress)?;
			progress.archives_done.store(1, Relaxed);
		}
		progress.check()?;
		let files = progress.files_done.load(Relaxed);
		Ok(format!("{files} files into {}", spec.out.display()))
	})
}

/// Leaves the report in `slot` for the Compare screen. Differences are not problems: the log gets the summary only,
/// and the status bar does not count them as errors.
pub fn compare(first: PathBuf, second: PathBuf, slot: crate::compare_view::Slot) -> Job {
	let title = format!("comparing {} with {}", first.display(), second.display());
	spawn(JobKind::Compare, title, None, move |progress| {
		progress.set_current("comparing the file lists");
		let report = compare::trees_with_progress(&first, &second, &progress)?;
		for pak in &report.paks {
			progress.check()?;
			if let compare::PakStatus::Unreadable(why) = &pak.status {
				progress.error(format!("{}: {why}", pak.path));
			}
		}
		progress.check()?;
		let differ = report
			.paks
			.iter()
			.filter(|p| p.status != compare::PakStatus::Same)
			.count();
		let summary = if differ == 0 {
			"no differences".to_owned()
		} else {
			let files: usize = report.paks.iter().map(|p| p.entries.len()).sum();
			format!("{differ} of {} archives differ, {files} files", report.paks.len())
		};
		let stats = crate::compare_view::Stats::new(&report);
		*slot.lock().unwrap() = Some((report, stats));
		Ok(summary)
	})
}

/// Searches an archive, or every archive under a folder, and hands the hits to the view archive by archive.
pub fn search(
	source: PathBuf,
	query: aionpak_commons::search::Query,
	names: Vec<String>,
	slot: crate::search_view::Slot,
) -> Job {
	use aionpak_commons::search;
	let title = format!("searching {}", source.display());
	let base = source.is_dir().then(|| source.clone());
	spawn(JobKind::Search, title, base, move |progress| {
		// Ask for one extra line to distinguish an exact fit from truncated results.
		let query = query.with_limit(crate::search_view::MAX_LINES + 1);
		let filter = |name: &str| {
			let name = name.to_lowercase().replace('\\', "/");
			names.iter().any(|query| crate::browse::matches(query, &name))
		};
		let filter = (!names.is_empty()).then_some(&filter as &ops::NameFilter);
		let found = |archive: PathBuf, label: &str, mut hits: Vec<search::Hit>| {
			let mut slot = slot.lock().unwrap();
			let room = crate::search_view::MAX_LINES.saturating_sub(slot.lines);
			if hits.len() > room {
				hits.truncate(room);
				slot.capped = true;
			}
			if hits.is_empty() {
				return;
			}
			slot.lines += hits.len();
			slot.files += hits.chunk_by(|a, b| a.entry == b.entry).count();
			slot.groups.push(crate::search_view::Group { archive, label: label.to_owned(), hits });
		};
		if source.is_dir() {
			let paks = tree::find_paks_with_progress(&source, &progress)?;
			search::archives(&source, &paks, &query, filter, &progress, &mut |label, hits| {
				found(source.join(label), label, hits)
			});
		} else {
			let reader = PakReader::open(&source).map_err(|e| Error::Format(format!("{}: {e}", source.display())))?;
			let (files, bytes) = ops::totals(&reader, filter);
			progress.add_total(files, bytes);
			progress.archives_total.store(1, Relaxed);
			let label = source.file_name().map_or_else(|| source.display().to_string(), |n| n.to_string_lossy().into_owned());
			let hits = search::archive(&reader, &label, &query, filter, &progress);
			if !hits.is_empty() {
				found(source.clone(), &label, hits);
			}
			progress.archives_done.store(1, Relaxed);
		}
		progress.check()?;
		let slot = slot.lock().unwrap();
		Ok(if slot.capped {
			format!("stopped at {} lines in {} files", slot.lines, slot.files)
		} else if slot.lines == 0 {
			"nothing found".to_owned()
		} else {
			format!("{} lines in {} files", slot.lines, slot.files)
		})
	})
}

pub enum OptimizeMode {
	Copy { out: PathBuf },
	Apply { backup: Option<PathBuf> },
	Undo { backup: PathBuf },
}

pub struct OptimizeSpec {
	pub client: PathBuf,
	pub mode: OptimizeMode,
	pub level: Option<u8>,
	/// Bring every XML and HTML into this form; `None` leaves them as they are.
	pub xml: Option<xml::Form>,
	pub decrypt: bool,
	pub html: Option<(Option<xml::Form>, bool)>,
	pub volume_size: u64,
	pub recompress_rest: bool,
}

pub fn optimize(spec: OptimizeSpec) -> Job {
	let title = match &spec.mode {
		OptimizeMode::Copy { .. } => format!("building volumes from {}", spec.client.display()),
		OptimizeMode::Apply { .. } => format!("applying volumes to {}", spec.client.display()),
		OptimizeMode::Undo { .. } => format!("undoing in {}", spec.client.display()),
	};
	// Undo must finish restoring the originals once it starts deleting volumes.
	let kind = if matches!(spec.mode, OptimizeMode::Undo { .. }) { JobKind::Undo } else { JobKind::Optimize };
	spawn(kind, title, Some(spec.client.clone()), move |progress| {
		let OptimizeSpec {
			client,
			mode,
			level,
			xml,
			decrypt,
			html,
			volume_size,
			recompress_rest,
		} = spec;
		if let OptimizeMode::Undo { backup } = &mode {
			let (deleted, restored) = optimize::undo(&client, backup, &progress)?;
			return Ok(format!("{deleted} volumes deleted, {restored} archives moved back"));
		}
		let options = optimize::OptimizeOptions {
			level,
			xml,
			decrypt,
			html,
			volume_size,
			recompress_rest,
		};
		let (target, backup) = match mode {
			OptimizeMode::Copy { out } => (out, None),
			OptimizeMode::Apply { backup } => {
				let stamp = std::time::SystemTime::now()
					.duration_since(std::time::UNIX_EPOCH)
					.map_or(0, |elapsed| elapsed.as_secs());
				let backup = backup.unwrap_or_else(|| client.join(format!("aionpak-backup-{stamp}")));
				(client.clone(), Some(backup))
			}
			OptimizeMode::Undo { .. } => unreachable!("handled above"),
		};
		let outcome = optimize::optimize(&client, &target, backup.as_deref(), &options, &progress)?;
		progress.check()?;
		let rest = if outcome.recompressed.is_empty() {
			String::new()
		} else {
			let (before, after) = outcome.recompressed_bytes;
			format!(
				"; {} more archives recompressed, {:.1} MiB -> {:.1} MiB",
				outcome.recompressed.len(),
				before as f64 / 1048576.0,
				after as f64 / 1048576.0
			)
		};
		Ok(match &backup {
			Some(backup) => format!(
				"{} volumes into the client, {} archives moved to {}{rest}",
				outcome.volumes.len(),
				outcome.replaced.len(),
				backup.display()
			),
			None => format!(
				"{} volumes in {} replace {} archives; the client was not touched{rest}",
				outcome.volumes.len(),
				target.display(),
				outcome.replaced.len()
			),
		})
	})
}

fn wait_for_reader(open: Option<std::sync::Weak<PakReader>>, progress: &Progress) -> aionpak_commons::Result<()> {
	let deadline = Instant::now() + std::time::Duration::from_secs(5);
	while open.as_ref().is_some_and(|reader| reader.strong_count() != 0) && Instant::now() < deadline {
		progress.check()?;
		thread::sleep(std::time::Duration::from_millis(20));
	}
	progress.check()
}

pub fn add_files(plan: ops::Addition, replace: bool, open: std::sync::Weak<PakReader>) -> Job {
	spawn(JobKind::Add, "adding files to archive", None, move |progress| {
		wait_for_reader(Some(open), &progress)?;
		let count = plan.apply(replace, &progress)?;
		Ok(format!("{count} entries written to archive"))
	})
}
