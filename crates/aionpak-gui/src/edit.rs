//! Editing an entry in place: it opens in the system's program for it, and once that saves the file, the entry can
//! go back into its archive in the form the archive stored it in.

use crate::open;
use aionpak_commons::pak::{Codec, PakReader};
use aionpak_commons::xml::{self, Encoding, Form, Utf8Origin};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// How often the files being edited are looked at.
pub const POLL: Duration = Duration::from_millis(700);

/// Where an edited file came from and how to turn it back.
pub struct Origin {
	pub file: PathBuf,
	pub archive: PathBuf,
	pub index: usize,
	pub name: String,
	/// The form it was decoded from; `None` for a file that was written out as stored.
	form: Option<Form>,
	utf8: Option<Utf8Origin>,
	/// The text was well-formed XML when it was opened, so it has to be when it goes back.
	well_formed: bool,
}

impl Origin {
	/// The bytes the archive stores for the edited `data`.
	pub fn encode(&self, data: Vec<u8>) -> Result<Vec<u8>, String> {
		let Some(form) = self.form else {
			return Ok(data);
		};
		if self.well_formed {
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
	/// The state of the file last dealt with.
	seen: State,
	/// A newer state, taken up once it holds still from one look to the next: the editor may still be writing.
	fresh: Option<State>,
	/// The contents that are in the archive already. `None` asks again after the next save whatever it holds.
	content: Option<u32>,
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
	last_look: Instant,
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
			last_look: Instant::now(),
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

	pub fn active(&self) -> bool {
		!self.sessions.is_empty()
	}

	/// The file a question is open about.
	pub fn asking(&self) -> Option<&Origin> {
		self.asking.map(|index| &*self.sessions[index].origin)
	}

	/// Looks for files saved since the last time.
	pub fn poll(&mut self) {
		while let Ok(session) = self.opened.try_recv() {
			let same = |s: &Session| s.origin.file == session.origin.file;
			match self.sessions.iter().position(same) {
				Some(index) => self.sessions[index] = session,
				None => self.sessions.push(session),
			}
		}
		if self.asking.is_some() || self.saving.is_some() || self.last_look.elapsed() < POLL {
			return;
		}
		self.last_look = Instant::now();
		self.asking = self.sessions.iter_mut().position(Session::saved);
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

impl Session {
	/// Whether the file holds something new since it was last dealt with.
	fn saved(&mut self) -> bool {
		// Gone for a moment while an editor puts the new file in its place.
		let Some(state) = state(&self.origin.file) else {
			return false;
		};
		if state == self.seen {
			self.fresh = None;
			return false;
		}
		if self.fresh != Some(state) {
			self.fresh = Some(state);
			return false;
		}
		let Ok(data) = std::fs::read(&self.origin.file) else {
			return false;
		};
		self.seen = state;
		self.fresh = None;
		self.content != Some(crc(&data))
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
	let well_formed = form.is_some() && !xml::is_html_name(&name) && check_xml(&data).is_ok();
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
			well_formed,
		}),
		stored: entry.crc,
		seen,
		fresh: None,
		content: Some(crc(&data)),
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
		assert!(!edits.sessions[0].saved());
		assert!(edits.sessions[0].saved());

		// Opened again, it is the archive's own, and takes the place of the discarded one.
		edits.send.send(begin(&reader, 0).unwrap()).unwrap();
		edits.poll();
		assert_eq!(std::fs::read(&file).unwrap(), b"one");
		assert_eq!((edits.sessions.len(), edits.sessions[0].discarded), (1, false));
		assert!(!edits.sessions[0].saved());

		std::fs::remove_file(&file).unwrap();
		drop(reader);
		std::fs::remove_file(path).unwrap();
	}

	#[test]
	fn a_save_is_noticed_once_it_settles() {
		let path = archive("poll", "notes.txt", b"one");
		let reader = PakReader::open(&path).unwrap();
		let mut session = begin(&reader, 0).unwrap();
		assert!(!session.saved());
		std::fs::write(&session.origin.file, b"two!").unwrap();
		assert!(!session.saved());
		assert!(session.saved());
		assert!(!session.saved());

		std::fs::remove_file(&session.origin.file).unwrap();
		assert!(!session.saved());
		drop(reader);
		std::fs::remove_file(path).unwrap();
	}
}
