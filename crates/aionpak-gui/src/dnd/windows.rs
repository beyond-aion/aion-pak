//! OLE drag and drop: Explorer asks for each file when it is dropped, and gets it straight from the archive.

use super::{Event, Selection};
use aionpak_commons::pak::Codec;
use std::io::{Cursor, Error};
use virtual_file_transfer::{FactorySource, SourceReader, VirtualFile, begin_drag};

pub struct Bridge;

impl Bridge {
	pub fn new(_: &eframe::CreationContext) -> Option<Self> {
		Some(Bridge)
	}

	/// Returns when the button is let go. The receiver may go on reading after that.
	pub fn start(&self, selection: Selection) -> Result<(), String> {
		let mut files = Vec::with_capacity(selection.items.len());
		for item in &selection.items {
			let (source, index) = (selection.clone_for_reading(), item.index);
			let open = move || {
				let data = source.read(index, &mut Codec::new(0)).map_err(Error::other)?;
				Ok(SourceReader::seekable(Cursor::new(data)))
			};
			let name = item.path.to_string_lossy().replace('\\', "/");
			let mut file = VirtualFile::new(&name, Box::new(FactorySource::new(open))).map_err(|e| e.to_string())?;
			// Decoding changes the size, and working it out would take decoding everything up front.
			if selection.decode.is_none() {
				file = file.with_size(u64::from(selection.reader.entries()[index].size));
			}
			files.push(file);
		}
		begin_drag(files).map(|_| ()).map_err(|e| e.to_string())
	}

	/// Drops arrive through winit.
	pub fn poll(&mut self) -> Vec<Event> {
		Vec::new()
	}
}

impl Selection {
	/// The same archive without the list of items, which each file would otherwise carry a copy of.
	fn clone_for_reading(&self) -> Selection {
		Selection {
			reader: std::sync::Arc::clone(&self.reader),
			items: Vec::new(),
			decode: self.decode,
		}
	}
}
