//! Dragging files out of an archive into another program, and on Wayland also taking dropped files, which winit
//! does not do there.

use aionpak_commons::pak::{Codec, PakReader};
use aionpak_commons::xml::{self, Encoding};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

#[cfg(target_os = "linux")]
mod wayland;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
pub use wayland::Bridge;
#[cfg(windows)]
pub use windows::Bridge;

/// Systems without a way to drag files out.
#[cfg(not(any(windows, target_os = "linux")))]
pub struct Bridge;

#[cfg(not(any(windows, target_os = "linux")))]
impl Bridge {
	pub fn new(_: &eframe::CreationContext) -> Option<Self> {
		None
	}

	pub fn start(&self, _: Selection) -> Result<(), String> {
		Ok(())
	}

	pub fn poll(&mut self) -> Vec<Event> {
		Vec::new()
	}
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub enum Event {
	/// Files are held over the window, or no longer are.
	Hover(bool),
	Dropped(Vec<PathBuf>),
	Failed(String),
}

/// One file to hand over: the entry, and its path at the place it is dropped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
	pub index: usize,
	pub path: PathBuf,
}

/// The dragged entries. Nothing is decompressed before the drag has begun.
#[derive(Clone)]
pub struct Selection {
	pub reader: Arc<PakReader>,
	pub items: Vec<Item>,
	/// XML and HTML become text in this encoding, as in an extraction.
	pub decode: Option<Encoding>,
}

impl Selection {
	pub fn read(&self, index: usize, codec: &mut Codec) -> Result<Vec<u8>, String> {
		let entry = &self.reader.entries()[index];
		let data = self.reader.read(entry, codec).map_err(|e| e.to_string())?;
		let name = entry.name_lossy();
		// A file that does not decode goes out as it is stored.
		if let Some(encoding) = self.decode
			&& xml::is_xml_name(&name)
			&& let Ok(decoded) = xml::decode(&data, &name, encoding)
		{
			return Ok(decoded.text);
		}
		Ok(data)
	}
}

/// The path of an entry without its first `skip` folders. `None` for names that would escape the target folder.
pub fn relative(name: &[u8], skip: usize) -> Option<PathBuf> {
	// The root only satisfies the check for unsafe parts; it is taken off again.
	let root = Path::new("root");
	let full = aionpak_commons::names::entry_path(root, name).ok()?;
	let path: PathBuf = full.components().skip(1 + skip).collect();
	(!path.as_os_str().is_empty()).then_some(path)
}

/// Adds the item; one whose path is taken already keeps its folders, so nothing is lost.
pub fn add(items: &mut Vec<Item>, taken: &mut std::collections::HashSet<String>, index: usize, name: &[u8], skip: usize) {
	for skip in [skip, 0] {
		if let Some(path) = relative(name, skip)
			&& taken.insert(path.to_string_lossy().to_lowercase())
		{
			items.push(Item { index, path });
			return;
		}
	}
}

/// What the drag offers at the top level: the files, and the folders the others are in.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn roots(items: &[Item]) -> Vec<PathBuf> {
	let mut roots = Vec::new();
	let mut seen = std::collections::HashSet::new();
	for item in items {
		if let Some(Component::Normal(first)) = item.path.components().next()
			&& seen.insert(first.to_owned())
		{
			roots.push(PathBuf::from(first));
		}
	}
	roots
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::collections::HashSet;

	#[test]
	fn dragged_paths_start_at_what_was_dragged() {
		let (mut items, mut taken) = (Vec::new(), HashSet::new());
		add(&mut items, &mut taken, 0, b"data/ui/icons/a.dds", 2);
		add(&mut items, &mut taken, 1, b"data\\ui\\icons\\sub\\b.dds", 2);
		add(&mut items, &mut taken, 2, b"data/one/index.xml", 2);
		add(&mut items, &mut taken, 3, b"data/two/INDEX.xml", 2);
		add(&mut items, &mut taken, 4, b"../evil", 0);
		let paths: Vec<_> = items.iter().map(|item| item.path.to_string_lossy().replace('\\', "/")).collect();
		assert_eq!(paths, ["icons/a.dds", "icons/sub/b.dds", "index.xml", "data/two/INDEX.xml"]);
		assert_eq!(roots(&items), ["icons", "index.xml", "data"].map(PathBuf::from));
	}
}
