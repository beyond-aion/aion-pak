//! Editing an entry in place: it opens in the system's program for it, and once that saves the file, the entry can
//! go back into its archive in the form the archive stored it in.

use crate::open;
use aionpak_commons::pak::{Codec, PakReader};
use aionpak_commons::xml::{self, Encoding, Form, Utf8Origin};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime};

/// How often the files being edited are looked at.
const POLL: Duration = Duration::from_millis(700);

/// Where an edited file came from and how to turn it back.
pub struct Origin {
	pub file: PathBuf,
	pub archive: PathBuf,
	pub index: usize,
	pub name: String,
	/// The form it was decoded from; `None` for a file that was written out as stored.
	form: Option<Form>,
	utf8: Option<Utf8Origin>,
	/// Text that was well-formed on open needs validation if restoring it does not already parse it.
	validate: bool,
}

impl Origin {
	/// The bytes the archive stores for the edited `data`.
	pub fn encode(&self, data: Vec<u8>) -> Result<Vec<u8>, String> {
		let Some(form) = self.form else {
			return Ok(data);
		};
		if self.validate {
			check_xml(&data).map_err(|e| format!("{}: {e}", self.name))?;
		}
		xml::restore(&data, form, self.utf8.as_ref(), &self.name, true)
			.map(|encoded| encoded.data)
			.map_err(|e| format!("{}: {e}", self.name))
	}

	pub fn file_name(&self) -> &str {
		self.name.rsplit(['/', '\\']).next().unwrap_or(&self.name)
	}

	pub fn archive_name(&self) -> String {
		let name = self.archive.file_name().unwrap_or(self.archive.as_os_str());
		name.to_string_lossy().into_owned()
	}
}

/// Compiling reads the whole document, so it finds what is broken in it.
fn check_xml(text: &[u8]) -> Result<(), String> {
	xml::encode(text, Form::Compiled, "check.xml").map(|_| ()).map_err(|e| e.to_string())
}

/// What a finished update wrote.
#[derive(Clone, Copy)]
pub struct Written {
	/// The checksum of the entry as the archive now stores it.
	pub stored: u32,
	/// The checksum of the edited file it was made from.
	pub edited: u32,
}

type State = (SystemTime, u64);

struct Session {
	origin: Arc<Origin>,
	/// The checksum of the entry in the archive; another one there means somebody else changed it.
	stored: u32,
	opened: State,
	/// The contents that are in the archive already. `None` asks again after the next save whatever it holds.
	content: Option<u32>,
	/// The checksum of the latest save not asked about yet.
	saved: Option<u32>,
	/// The edit was thrown away: opened again, the file is written anew from the archive. It is still looked at
	/// until then, for the editor may have it open and save it once more.
	discarded: bool,
}

/// An entry opened before, as the opening thread needs it.
struct Known {
	file: PathBuf,
	index: usize,
	name: String,
	stored: u32,
}

struct Saving {
	session: usize,
	written: Arc<Mutex<Option<Written>>>,
}

/// Everything an update of the archive needs, for the job that does it.
pub struct Update {
	pub origin: Arc<Origin>,
	pub stored: u32,
	pub written: Arc<Mutex<Option<Written>>>,
}

pub struct Edits {
	sessions: Vec<Session>,
	send: Sender<Session>,
	opened: Receiver<Session>,
	monitor: Option<Monitor>,
	asking: Option<usize>,
	saving: Option<Saving>,
	/// Why the last update failed, until it is read.
	pub problem: Option<String>,
}

impl Default for Edits {
	fn default() -> Self {
		let (send, opened) = mpsc::channel();
		Edits {
			sessions: Vec::new(),
			send,
			opened,
			monitor: None,
			asking: None,
			saving: None,
			problem: None,
		}
	}
}

impl Edits {
	/// Opens an entry of `archive` in the system's program and watches the file from then on. One that was edited
	/// already opens as it was left. `find` runs off the window's thread and says which entry it is.
	pub fn open(
		&self,
		ctx: &egui::Context,
		launcher: &open::Launcher,
		archive: &Path,
		find: impl FnOnce() -> Result<(Arc<PakReader>, usize), String> + Send + 'static,
	) {
		let known = self.known(archive);
		let (send, ctx) = (self.send.clone(), ctx.clone());
		launcher.submit(move || {
			let (reader, index) = find()?;
			let file = match left_there(&known, &reader, index) {
				Some(file) => file,
				None => {
					let session = begin(&reader, index)?;
					let file = session.origin.file.clone();
					// Known before the editor starts, so no save is missed.
					let _ = send.send(session);
					ctx.request_repaint();
					file
				}
			};
			open::shell_open(&file)?;
			Ok(file)
		});
	}

	fn known(&self, archive: &Path) -> Vec<Known> {
		self.sessions
			.iter()
			.filter(|s| !s.discarded && s.origin.archive == archive)
			.map(|s| Known {
				file: s.origin.file.clone(),
				index: s.origin.index,
				name: s.origin.name.clone(),
				stored: s.stored,
			})
			.collect()
	}

	/// The file a question is open about.
	pub fn asking(&self) -> Option<&Origin> {
		self.asking.map(|index| &*self.sessions[index].origin)
	}

	/// Looks for files saved since the last time.
	pub fn poll(&mut self, ctx: &egui::Context) {
		while let Ok(session) = self.opened.try_recv() {
			let monitor = self.monitor.get_or_insert_with(|| Monitor::new(ctx.clone()));
			let _ = monitor.watch.send(Watch::new(&session));
			let same = |s: &Session| s.origin.file == session.origin.file;
			match self.sessions.iter().position(same) {
				Some(index) => self.sessions[index] = session,
				None => self.sessions.push(session),
			}
		}
		let Some(monitor) = &self.monitor else { return };
		if self.asking.is_some() || self.saving.is_some() {
			return;
		}
		// Several saves may have come while a question was open: only the latest one of each file counts.
		while let Ok((origin, sum)) = monitor.saved.try_recv() {
			// A discard followed by Open reuses the path, but starts a different edit.
			if let Some(origin) = origin.upgrade()
				&& let Some(session) = self.sessions.iter_mut().find(|s| Arc::ptr_eq(&origin, &s.origin))
			{
				session.saved = Some(sum);
			}
		}
		let unsaved = |s: &mut Session| s.saved.take().is_some_and(|sum| s.content != Some(sum));
		self.asking = self.sessions.iter_mut().position(unsaved);
	}

	/// Leaves the archive as it is. The next save asks again.
	pub fn decline(&mut self) {
		if let Some(index) = self.asking.take() {
			self.sessions[index].content = None;
			self.sessions[index].discarded = false;
		}
	}

	/// Throws the edit away: the archive stays as it is, and the file comes from it again when opened next.
	pub fn discard(&mut self) {
		if let Some(index) = self.asking.take() {
			self.sessions[index].content = None;
			self.sessions[index].discarded = true;
		}
	}

	/// The answer was yes: what the job needs to write the file into its archive.
	pub fn accept(&mut self) -> Option<Update> {
		let index = self.asking.take()?;
		let session = &mut self.sessions[index];
		session.discarded = false;
		let written = Arc::default();
		self.saving = Some(Saving {
			session: index,
			written: Arc::clone(&written),
		});
		Some(Update {
			origin: Arc::clone(&session.origin),
			stored: session.stored,
			written,
		})
	}

	/// The job is done; returns where the entry is, to show it again.
	pub fn finish(&mut self, error: Option<String>) -> Option<Arc<Origin>> {
		let saving = self.saving.take()?;
		let session = &mut self.sessions[saving.session];
		match *saving.written.lock().unwrap() {
			Some(written) => {
				session.stored = written.stored;
				session.content = Some(written.edited);
			}
			None => session.content = None,
		}
		self.problem = error;
		Some(Arc::clone(&session.origin))
	}
}

/// Keep disk access and checksum work off the UI thread. Only a settled save wakes the window.
struct Monitor {
	watch: Sender<Watch>,
	saved: Receiver<(Weak<Origin>, u32)>,
}

impl Monitor {
	fn new(ctx: egui::Context) -> Self {
		let (watch, incoming) = mpsc::channel::<Watch>();
		let (send, saved) = mpsc::channel();
		std::thread::spawn(move || {
			let mut files = Vec::new();
			let mut next = Instant::now() + POLL;
			loop {
				match incoming.recv_timeout(next.saturating_duration_since(Instant::now())) {
					Ok(file) => files.push(file),
					Err(mpsc::RecvTimeoutError::Disconnected) => return,
					Err(mpsc::RecvTimeoutError::Timeout) => {
						files.retain_mut(|file| {
							let Some(origin) = file.origin.upgrade() else { return false };
							if let Some(sum) = file.saved(&origin.file)
								&& send.send((file.origin.clone(), sum)).is_ok()
							{
								ctx.request_repaint();
							}
							true
						});
						next = Instant::now() + POLL;
					}
				}
			}
		});
		Self { watch, saved }
	}
}

struct Watch {
	origin: Weak<Origin>,
	seen: State,
	fresh: Option<State>,
	last_change: Instant,
	next_check: Instant,
}

impl Watch {
	fn new(session: &Session) -> Self {
		Self {
			origin: Arc::downgrade(&session.origin),
			seen: session.opened,
			fresh: None,
			last_change: Instant::now(),
			next_check: Instant::now(),
		}
	}

	fn saved(&mut self, path: &Path) -> Option<u32> {
		if Instant::now() < self.next_check {
			return None;
		}
		// Editors may keep a file open indefinitely, even after Discard. Check idle files less often.
		let current = state(path);
		if current.is_none() || current == Some(self.seen) {
			self.fresh = None;
			if self.last_change.elapsed() > Duration::from_secs(120) {
				self.next_check = Instant::now() + POLL * 5;
			}
			return None;
		}
		let current = current?;
		self.last_change = Instant::now();
		if self.fresh != Some(current) {
			self.fresh = Some(current);
			return None;
		}
		let mut file = std::fs::File::open(path).ok()?;
		let mut crc = flate2::CrcReader::new(&mut file);
		std::io::copy(&mut crc, &mut std::io::sink()).ok()?;
		if state(path) != Some(current) {
			self.fresh = None;
			return None;
		}
		self.seen = current;
		self.fresh = None;
		Some(crc.crc().sum())
	}
}

fn state(path: &Path) -> Option<State> {
	let meta = std::fs::metadata(path).ok()?;
	Some((meta.modified().ok()?, meta.len()))
}

pub fn crc(data: &[u8]) -> u32 {
	let mut crc = flate2::Crc::new();
	crc.update(data);
	crc.sum()
}

/// The file an entry was edited in before, unless the archive holds something else by now.
fn left_there(known: &[Known], reader: &PakReader, index: usize) -> Option<PathBuf> {
	let entry = &reader.entries()[index];
	known
		.iter()
		.find(|k| k.index == index && k.stored == entry.crc && k.name == entry.name_lossy() && k.file.is_file())
		.map(|k| k.file.clone())
}

/// Writes the entry to a temporary file, XML and HTML as UTF-8 text.
fn begin(reader: &PakReader, index: usize) -> Result<Session, String> {
	let name = reader.entries()[index].name_lossy().into_owned();
	if open::is_executable(&name) {
		return Err(format!("{name}: refusing to launch an executable from an archive"));
	}
	let entry = &reader.entries()[index];
	let data = reader.read(entry, &mut Codec::new(0)).map_err(|e| format!("{name}: {e}"))?;
	let (data, form, utf8) = if xml::is_xml_name(&name) {
		let decoded = xml::decode(&data, &name, Encoding::Utf8).map_err(|e| format!("{name}: {e}"))?;
		(decoded.text, Some(decoded.form), decoded.utf8)
	} else {
		(data, None, None)
	};
	// Compiled XML is validated as part of restoring it. Avoid compiling the whole document twice.
	let validate = matches!(form, Some(Form::Text | Form::Utf16 | Form::Encrypted))
		&& !xml::is_html_name(&name)
		&& check_xml(&data).is_ok();
	let file = open::edit_path(reader.path(), &name);
	std::fs::write(&file, &data).map_err(|e| format!("{}: {e}", file.display()))?;
	let seen = state(&file).ok_or_else(|| format!("{}: cannot be read back", file.display()))?;
	Ok(Session {
		origin: Arc::new(Origin {
			file,
			archive: reader.path().to_path_buf(),
			index,
			name,
			form,
			utf8,
			validate,
		}),
		stored: entry.crc,
		opened: seen,
		content: Some(crc(&data)),
		saved: None,
		discarded: false,
	})
}

#[cfg(test)]
mod tests {
	use super::*;
	use aionpak_commons::pak::{Flavor, PakWriter, WriteEntry};

	fn archive(label: &str, name: &str, data: &[u8]) -> PathBuf {
		let path = std::env::temp_dir().join(format!("aionpak-edit-{label}-{}.pak", std::process::id()));
		let mut writer = PakWriter::new(Vec::new(), Flavor::Aion);
		let entry = WriteEntry {
			name: name.as_bytes(),
			method: 0,
			crc: crc(data),
			size: data.len() as u32,
			prefix: &[],
			data,
			time: Default::default(),
		};
		writer.add(&entry).unwrap();
		std::fs::write(&path, writer.finish().unwrap()).unwrap();
		path
	}

	#[test]
	fn edited_xml_goes_back_compiled_and_broken_xml_does_not() {
		let text = b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<items><item id=\"1\"/></items>\n";
		let compiled = xml::encode(text, Form::Compiled, "items.xml").unwrap().data;
		let path = archive("xml", "a/items.xml", &compiled);
		let reader = PakReader::open(&path).unwrap();
		let session = begin(&reader, 0).unwrap();
		assert!(!session.origin.validate);
		let opened = std::fs::read_to_string(&session.origin.file).unwrap();
		assert!(opened.contains("id=\"1\""), "{opened}");

		let edited = session.origin.encode(opened.replace("\"1\"", "\"2\"").into_bytes()).unwrap();
		assert_eq!(xml::detect(&edited), Form::Compiled);
		let back = xml::decode(&edited, "items.xml", Encoding::Utf8).unwrap().text;
		assert!(String::from_utf8(back).unwrap().contains("id=\"2\""));
		assert!(session.origin.encode(b"<items><item></items>".to_vec()).is_err());

		std::fs::remove_file(&session.origin.file).unwrap();
		drop(reader);
		std::fs::remove_file(path).unwrap();
	}

	#[test]
	fn a_kept_edit_opens_as_left_and_a_discarded_one_from_the_archive() {
		let path = archive("discard", "notes.txt", b"one");
		let reader = PakReader::open(&path).unwrap();
		let mut edits = Edits::default();
		edits.sessions.push(begin(&reader, 0).unwrap());
		let file = edits.sessions[0].origin.file.clone();
		assert_eq!(left_there(&edits.known(&path), &reader, 0), Some(file.clone()));

		std::fs::write(&file, b"two!").unwrap();
		edits.asking = Some(0);
		edits.decline();
		assert_eq!(left_there(&edits.known(&path), &reader, 0), Some(file.clone()));

		edits.asking = Some(0);
		edits.discard();
		assert_eq!(left_there(&edits.known(&path), &reader, 0), None);
		// The editor still has it open: another save asks again.
		std::fs::write(&file, b"three").unwrap();
		let mut watch = Watch::new(&edits.sessions[0]);
		assert_eq!(watch.saved(&file), None);
		assert_eq!(watch.saved(&file), Some(crc(b"three")));

		// Opened again, it is the archive's own, and takes the place of the discarded one.
		edits.send.send(begin(&reader, 0).unwrap()).unwrap();
		edits.poll(&egui::Context::default());
		assert_eq!(std::fs::read(&file).unwrap(), b"one");
		assert_eq!((edits.sessions.len(), edits.sessions[0].discarded), (1, false));
		assert_eq!(Watch::new(&edits.sessions[0]).saved(&file), None);

		std::fs::remove_file(&file).unwrap();
		drop(reader);
		std::fs::remove_file(path).unwrap();
	}

	#[test]
	fn background_save_prompts_only_for_the_current_session() {
		let path = archive("monitor", "notes.txt", b"one");
		let reader = PakReader::open(&path).unwrap();
		let ctx = egui::Context::default();
		let mut edits = Edits::default();
		edits.send.send(begin(&reader, 0).unwrap()).unwrap();
		edits.poll(&ctx);
		let file = edits.sessions[0].origin.file.clone();
		std::fs::write(&file, b"two!").unwrap();
		let deadline = Instant::now() + Duration::from_secs(6);
		while edits.asking().is_none() {
			assert!(Instant::now() < deadline);
			std::thread::sleep(Duration::from_millis(25));
			edits.poll(&ctx);
		}
		assert_eq!(edits.asking().unwrap().file, file);
		edits.discard();
		edits.send.send(begin(&reader, 0).unwrap()).unwrap();
		edits.poll(&ctx);
		assert!(edits.asking().is_none());
		std::fs::remove_file(file).unwrap();
		drop(reader);
		std::fs::remove_file(path).unwrap();
	}

	#[test]
	fn only_the_latest_save_behind_a_question_counts() {
		let path = archive("latest", "notes.txt", b"one");
		let reader = PakReader::open(&path).unwrap();
		let ctx = egui::Context::default();
		let mut edits = Edits::default();
		edits.send.send(begin(&reader, 0).unwrap()).unwrap();
		edits.poll(&ctx);
		let (send, saved) = mpsc::channel();
		edits.monitor.as_mut().unwrap().saved = saved;
		let origin = Arc::downgrade(&edits.sessions[0].origin);
		let save = |text: &[u8]| send.send((origin.clone(), crc(text))).unwrap();

		save(b"two");
		edits.poll(&ctx);
		assert!(edits.asking().is_some());
		save(b"three");
		save(b"four");
		let update = edits.accept().unwrap();
		*update.written.lock().unwrap() = Some(Written { stored: 1, edited: crc(b"four") });
		edits.finish(None);
		edits.poll(&ctx);
		assert!(edits.asking().is_none());

		// Saves the archive does not have ask once.
		save(b"five");
		save(b"six");
		edits.poll(&ctx);
		assert!(edits.asking().is_some());
		edits.decline();
		edits.poll(&ctx);
		assert!(edits.asking().is_none());

		std::fs::remove_file(&edits.sessions[0].origin.file).unwrap();
		drop(reader);
		std::fs::remove_file(path).unwrap();
	}

	#[test]
	fn a_save_is_noticed_once_it_settles() {
		let path = archive("poll", "notes.txt", b"one");
		let reader = PakReader::open(&path).unwrap();
		let session = begin(&reader, 0).unwrap();
		let mut watch = Watch::new(&session);
		assert_eq!(watch.saved(&session.origin.file), None);
		std::fs::write(&session.origin.file, b"two!").unwrap();
		assert_eq!(watch.saved(&session.origin.file), None);
		assert_eq!(watch.saved(&session.origin.file), Some(crc(b"two!")));
		assert_eq!(watch.saved(&session.origin.file), None);

		std::fs::remove_file(&session.origin.file).unwrap();
		assert_eq!(watch.saved(&session.origin.file), None);
		drop(reader);
		std::fs::remove_file(path).unwrap();
	}
}
