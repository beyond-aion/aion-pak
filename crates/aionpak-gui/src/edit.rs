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
	/// Opens the entry in the system's program. One that is being edited already opens as it was left there.
	pub fn open(&self, ctx: &egui::Context, launcher: &open::Launcher, reader: Arc<PakReader>, index: usize) {
		let crc = reader.entries()[index].crc;
		let name = reader.entries()[index].name_lossy().into_owned();
		let known = self.sessions.iter().find(|s| {
			s.origin.index == index && s.origin.name == name && s.origin.archive == reader.path() && s.stored == crc
		});
		if let Some(session) = known
			&& session.origin.file.is_file()
		{
			let file = session.origin.file.clone();
			launcher.submit(move || open::shell_open(&file).map(|()| file));
			return;
		}
		let (send, ctx) = (self.send.clone(), ctx.clone());
		launcher.submit(move || {
			let session = begin(&reader, index, name)?;
			let file = session.origin.file.clone();
			// Known before the editor starts, so no save is missed.
			let _ = send.send(session);
			ctx.request_repaint();
			open::shell_open(&file)?;
			Ok(file)
		});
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
		}
	}

	/// The answer was yes: what the job needs to write the file into its archive.
	pub fn accept(&mut self) -> Option<Update> {
		let index = self.asking.take()?;
		let session = &self.sessions[index];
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

/// Writes the entry to a temporary file, XML and HTML as UTF-8 text.
fn begin(reader: &PakReader, index: usize, name: String) -> Result<Session, String> {
	if open::is_executable(&name) {
		return Err(format!("{name}: refusing to launch an executable from an archive"));
	}
	let entry = &reader.entries()[index];
	let data = reader.read(entry, &mut Codec::new(0)).map_err(|e| e.to_string())?;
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
		let session = begin(&reader, 0, "a/items.xml".into()).unwrap();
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
	fn a_save_is_noticed_once_it_settles() {
		let path = archive("poll", "notes.txt", b"one");
		let reader = PakReader::open(&path).unwrap();
		let mut session = begin(&reader, 0, "notes.txt".into()).unwrap();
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
