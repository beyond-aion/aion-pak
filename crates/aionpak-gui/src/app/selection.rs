//! Expand archive selections once for totals, extraction and drag and drop.

use super::{Archive, Item, RowKey, browse};
use std::collections::{BTreeSet, HashMap};

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub(super) struct Totals {
	pub(super) count: u64,
	pub(super) size: u64,
	pub(super) packed: u64,
}

impl Totals {
	fn add(&mut self, row: &browse::Row) {
		self.count += 1;
		self.size += u64::from(row.size);
		self.packed += u64::from(row.packed);
	}

	pub(super) fn shown(archive: &Archive, items: &[Item]) -> Self {
		let mut total = Self::default();
		for item in items {
			match item {
				Item::Up => {}
				Item::Entry(i) => total.add(&archive.rows[*i]),
				Item::Folder(folder) => {
					total.count += folder.files;
					total.size += folder.size;
					total.packed += folder.packed;
				}
			}
		}
		total
	}

	pub(super) fn selected(archive: &Archive, keys: &BTreeSet<RowKey>) -> Self {
		let mut total = Self::default();
		for (i, _) in expand(archive, keys.iter()) {
			total.add(&archive.rows[i]);
		}
		total
	}
}

/// A selected folder owns all descendants, even files also picked in a filtered view. Return each
/// index with the number of parent directories to strip on drag, or None for a standalone file.
pub(super) fn expand<'a>(
	archive: &Archive,
	keys: impl Iterator<Item = &'a RowKey>,
) -> impl Iterator<Item = (usize, Option<usize>)> {
	let mut folders = HashMap::new();
	let mut groups = Vec::new();
	let mut files = Vec::new();
	for key in keys {
		match key {
			RowKey::Folder(path) => {
				let depth = path.matches('/').count().saturating_sub(1);
				folders.insert(path.as_str(), (groups.len(), depth));
				groups.push(Vec::new());
			}
			RowKey::Entry(index) => files.push((*index, None)),
		}
	}
	if folders.len() == 1 && files.is_empty() {
		let (path, (_, depth)) = folders.into_iter().next().unwrap();
		groups[0].extend(browse::under(&archive.rows, path).map(|i| (i, Some(depth))));
	} else if !folders.is_empty() {
		// Bucket in a single pass, preserving the folder order used to resolve drag name collisions.
		let owner = |name: &str| name.match_indices('/').find_map(|(end, _)| folders.get(&name[..=end]).copied());
		for (index, row) in archive.rows.iter().enumerate() {
			if !row.is_dir && let Some((group, depth)) = owner(&row.name_lower) {
				groups[group].push((index, Some(depth)));
			}
		}
		files.retain(|&(index, _)| owner(&archive.rows[index].name_lower).is_none());
	}
	groups.into_iter().flatten().chain(files)
}
