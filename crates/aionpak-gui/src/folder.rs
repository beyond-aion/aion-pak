//! The folder side of the workspace: a tree of directories and `.pak` files, one level at a time.

use crate::icons;
use crate::theme::{self, Palette};
use crate::units::human_bytes;
use egui::{RichText, Sense, Vec2};
use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, Weak};

/// Path classification can touch slow drives. The receiver belongs to one open request only.
pub enum Destination {
	Folder(PathBuf, Option<PathBuf>),
	Archive(PathBuf, PathBuf),
}

pub enum Request {
	Open(PathBuf),
	Restore(PathBuf, Option<PathBuf>),
	Drop(Vec<PathBuf>),
}

impl Request {
	pub fn resolve(self) -> Option<Destination> {
		let path = match self {
			Request::Open(path) => path,
			Request::Restore(path, archive) => {
				let meta = path.metadata().ok()?;
				if meta.is_dir() {
					let last = archive.filter(|last| last.starts_with(&path) && last.is_file());
					return Some(Destination::Folder(path, last));
				}
				path
			}
			Request::Drop(paths) => paths.into_iter().find(|p| is_pak(p) || p.is_dir())?,
		};
		Some(if path.is_dir() {
			Destination::Folder(path, None)
		} else {
			let root = tree_root(&path);
			Destination::Archive(path, root)
		})
	}
}

#[derive(Default)]
pub struct Recent {
	paths: std::collections::HashMap<PathBuf, CachedPath>,
}

struct CachedPath {
	checked: std::time::Instant,
	kind: Option<bool>,
	refresh: Arc<OnceLock<Option<bool>>>,
}

impl Recent {
	/// Some(true) is a folder, Some(false) a file. Retain the previous answer during refresh.
	pub fn kind(&mut self, ctx: &egui::Context, path: &Path) -> Option<bool> {
		let check = |previous| {
			let refresh = Arc::new(OnceLock::new());
			let result = Arc::clone(&refresh);
			let path = path.to_owned();
			let ctx = ctx.clone();
			rayon::spawn(move || {
				let _ = result.set(path.metadata().ok().map(|m| m.is_dir()));
				ctx.request_repaint();
			});
			CachedPath {
				checked: std::time::Instant::now(),
				kind: previous,
				refresh,
			}
		};
		let cached = self
			.paths
			.entry(path.to_owned())
			.or_insert_with(|| check(Some(!is_pak(path))));
		if let Some(&kind) = cached.refresh.get() {
			cached.kind = kind;
			if cached.checked.elapsed() > std::time::Duration::from_secs(3) {
				*cached = check(kind);
			}
		}
		cached.kind
	}

	pub fn retain(&mut self, paths: &[PathBuf]) {
		self.paths.retain(|p, _| paths.contains(p));
	}
}

pub struct Row {
	pub name: String,
	/// Relative to the root.
	pub path: PathBuf,
	pub is_dir: bool,
	pub size: u64,
}

pub enum FolderAction {
	None,
	Enter(PathBuf),
	Open(PathBuf),
	Pick { path: PathBuf, ctrl: bool, shift: bool },
}

pub struct FolderView {
	pub root: PathBuf,
	/// Current directory, relative to the root; empty means the root itself.
	pub dir: PathBuf,
	pub filter: String,
	pub rows: Vec<Row>,
	pub selection: BTreeSet<PathBuf>,
	pub error: Option<String>,
	select_after_listing: bool,
	listing: Option<std::sync::mpsc::Receiver<std::io::Result<Vec<Row>>>>,
	/// Whether the current directory or one below it holds an archive: what "Extract every archive" works on.
	paks_below: Arc<OnceLock<bool>>,
	anchor: Option<PathBuf>,
	/// The row the arrow keys are on, and whether it still has to be scrolled into view.
	cursor: Option<PathBuf>,
	scroll_to_cursor: bool,
}

impl FolderView {
	pub fn open(ctx: &egui::Context, root: PathBuf, archive: Option<&Path>) -> Self {
		// Keep the root for navigation, but only list the directory we will actually show.
		let dir = archive
			.and_then(Path::parent)
			.and_then(|path| path.strip_prefix(&root).ok())
			.map(Path::to_owned)
			.unwrap_or_default();
		let mut view = FolderView {
			root,
			dir,
			filter: String::new(),
			rows: Vec::new(),
			selection: BTreeSet::new(),
			error: None,
			select_after_listing: false,
			listing: None,
			paks_below: Arc::default(),
			anchor: None,
			cursor: None,
			scroll_to_cursor: false,
		};
		view.rescan(ctx);
		view
	}

	pub fn enter(&mut self, ctx: &egui::Context, dir: PathBuf) {
		// Going up, the cursor lands on the folder just left, so the arrows carry on from there.
		let left = self.dir.ancestors().find(|a| a.parent() == Some(dir.as_path())).map(Path::to_path_buf);
		self.dir = dir;
		self.filter.clear();
		self.selection.clear();
		self.anchor = None;
		self.cursor = left;
		self.scroll_to_cursor = self.cursor.is_some();
		self.rescan(ctx);
	}

	pub fn paks_below(&self) -> Option<bool> {
		self.paks_below.get().copied()
	}

	/// An edit was written into this archive: its row shows the new size.
	pub fn archive_changed(&mut self, archive: &Path) {
		if let Some(row) = self.rows.iter_mut().find(|row| self.root.join(&row.path) == archive)
			&& let Ok(meta) = std::fs::metadata(archive)
		{
			row.size = meta.len();
		}
	}

	fn rescan(&mut self, ctx: &egui::Context) {
		self.rows.clear();
		self.select_after_listing = false;
		self.error = None;
		self.paks_below = Arc::default();
		let (send, receive) = std::sync::mpsc::channel();
		self.listing = Some(receive);
		let dir = self.dir.clone();
		let path = self.root.join(&dir);
		let ctx = ctx.clone();
		let current = Arc::downgrade(&self.paks_below);
		rayon::spawn(move || {
			if current.strong_count() == 0 {
				return;
			}
			let listing = std::fs::read_dir(path).map(|entries| {
				let mut rows: Vec<_> = entries
					.filter_map(Result::ok)
					.take_while(|_| current.strong_count() != 0)
					.filter_map(|entry| {
						let kind = entry.file_type().ok()?;
						let is_dir = kind.is_dir();
						let name = entry.file_name();
						if !(is_dir || kind.is_file() && is_pak(Path::new(&name))) {
							return None;
						}
						Some(Row {
							path: dir.join(&name),
							name: name.to_string_lossy().into_owned(),
							is_dir,
							size: if is_dir { 0 } else { entry.metadata().ok()?.len() },
						})
					})
					.collect();
				rows.sort_by_cached_key(|row| (!row.is_dir, row.name.to_lowercase()));
				rows
			});
			if send.send(listing).is_ok() {
				ctx.request_repaint();
			}
		});
	}

	pub fn poll(&mut self, ctx: &egui::Context) {
		let Some(listing) = &self.listing else { return };
		match listing.try_recv() {
			Ok(Ok(rows)) => self.rows = rows,
			Ok(Err(error)) => self.error = Some(error.to_string()),
			Err(std::sync::mpsc::TryRecvError::Empty) => return,
			Err(_) => self.error = Some("The directory could not be read.".into()),
		}
		self.listing = None;
		if std::mem::take(&mut self.select_after_listing) {
			self.select_all_shown();
		}
		let has_pak = self.rows.iter().any(|row| !row.is_dir);
		self.paks_below = if has_pak || self.rows.is_empty() {
			Arc::new(OnceLock::from(has_pak))
		} else {
			let dirs = self.rows.iter().map(|row| self.root.join(&row.path)).collect();
			check_subfolders(ctx.clone(), dirs)
		};
	}

	/// Rows that pass the filter, as indexes into `rows`.
	pub fn shown(&self) -> Vec<usize> {
		let filter = self.filter.trim().to_lowercase();
		self.rows
			.iter()
			.enumerate()
			.filter(|(_, row)| filter.is_empty() || crate::browse::matches(&filter, &row.name.to_lowercase()))
			.map(|(index, _)| index)
			.collect()
	}

	pub fn select(&mut self, path: PathBuf, ctrl: bool, shift: bool) {
		if shift && let Some(anchor) = self.anchor.clone() {
			let shown = self.shown();
			let from = shown.iter().position(|index| self.rows[*index].path == anchor);
			let to = shown.iter().position(|index| self.rows[*index].path == path);
			if let (Some(from), Some(to)) = (from, to) {
				let (low, high) = if from <= to { (from, to) } else { (to, from) };
				self.selection.clear();
				for index in &shown[low..=high] {
					if !self.rows[*index].is_dir {
						self.selection.insert(self.rows[*index].path.clone());
					}
				}
				return;
			}
		}
		if ctrl {
			if !self.selection.remove(&path) {
				self.selection.insert(path.clone());
			}
		} else {
			self.selection.clear();
			self.selection.insert(path.clone());
		}
		self.cursor = Some(path.clone());
		self.anchor = Some(path);
	}

	/// The keys the archive table answers too: arrows move, Enter goes in or opens, Backspace goes up.
	fn keys(&mut self, ui: &egui::Ui) -> FolderAction {
		let typing = ui.ctx().memory(|m| m.focused().is_some());
		if typing {
			return FolderAction::None;
		}
		let (step, enter, back) = ui.input(|i| {
			(
				i.num_presses(egui::Key::ArrowDown) as i32 - i.num_presses(egui::Key::ArrowUp) as i32,
				i.key_pressed(egui::Key::Enter),
				i.key_pressed(egui::Key::Backspace),
			)
		});
		if back && !self.dir.as_os_str().is_empty() {
			return FolderAction::Enter(self.dir.parent().map(PathBuf::from).unwrap_or_default());
		}
		let shown = if step == 0 { Vec::new() } else { self.shown() };
		if !shown.is_empty() {
			let at = self
				.cursor
				.as_ref()
				.and_then(|cursor| shown.iter().position(|&i| &self.rows[i].path == cursor));
			let next = match at {
				Some(at) => (at as i32 + step).clamp(0, shown.len() as i32 - 1) as usize,
				None if step > 0 => 0,
				None => shown.len() - 1,
			};
			let row = &self.rows[shown[next]];
			let path = row.path.clone();
			if row.is_dir {
				self.selection.clear();
				self.cursor = Some(path.clone());
				self.anchor = Some(path);
			} else {
				self.select(path, false, false);
			}
			self.scroll_to_cursor = true;
		}
		if enter && let Some(cursor) = &self.cursor {
			let is_dir = self.rows.iter().any(|row| &row.path == cursor && row.is_dir);
			return if is_dir {
				FolderAction::Enter(cursor.clone())
			} else {
				FolderAction::Open(cursor.clone())
			};
		}
		FolderAction::None
	}

	pub fn select_all_shown(&mut self) {
		if self.listing.is_some() {
			self.select_after_listing = true;
			return;
		}
		self.selection = self
			.shown()
			.into_iter()
			.filter(|index| !self.rows[*index].is_dir)
			.map(|index| self.rows[index].path.clone())
			.collect();
	}

	pub fn selected_paks(&self) -> Vec<PathBuf> {
		self.selection.iter().cloned().collect()
	}

	/// Breadcrumb: the root, then one button per directory level.
	pub fn breadcrumb(&mut self, ui: &mut egui::Ui, pal: &Palette) -> Option<PathBuf> {
		let mut go = None;
		ui.horizontal(|ui| {
			let root_name = self
				.root
				.file_name()
				.map(|name| name.to_string_lossy().into_owned())
				.unwrap_or_else(|| self.root.display().to_string());
			if ui
				.add(egui::Button::new(theme::mono(root_name).color(pal.text)).frame_when_inactive(false))
				.clicked()
			{
				go = Some(PathBuf::new());
			}
			let mut prefix = PathBuf::new();
			for part in self.dir.iter() {
				prefix.push(part);
				ui.label(theme::mono("/").color(pal.muted()));
				let name = part.to_string_lossy().into_owned();
				if ui
					.add(egui::Button::new(theme::mono(name).color(pal.text_dim)).frame_when_inactive(false))
					.clicked()
				{
					go = Some(prefix.clone());
				}
			}
		});
		go
	}

	pub fn ui(&mut self, ui: &mut egui::Ui, pal: &Palette) -> FolderAction {
		let mut action = FolderAction::None;
		if let Some(error) = &self.error {
			ui.label(RichText::new(error).size(12.5).color(pal.error));
			return action;
		}
		if self.listing.is_some() {
			ui.label(theme::note(pal, "Reading folder…"));
			return action;
		}
		let keyed = self.keys(ui);
		if !matches!(keyed, FolderAction::None) {
			return keyed;
		}
		let shown = self.shown();
		let mut pick = None;
		let height = theme::ROW_HEIGHT;
		let has_parent = !self.dir.as_os_str().is_empty();
		let offset = usize::from(has_parent);
		let scroll_to_cursor = std::mem::take(&mut self.scroll_to_cursor);
		let target = scroll_to_cursor
			.then(|| {
				let cursor = self.cursor.as_ref()?;
				let at = shown.iter().position(|&index| self.rows[index].path == *cursor)?;
				Some(at + offset)
			})
			.flatten();
		let scroll_id = ui.make_persistent_id("folder-scroll");
		let viewport = ui.available_height();
		let current = egui::scroll_area::State::load(ui.ctx(), scroll_id).map_or(0.0, |state| state.clamped_offset().y);
		let mut scroll = egui::ScrollArea::vertical()
			.id_salt("folder-scroll")
			.auto_shrink([false, false]);
		let mut scroll_here = None;
		if let Some(row) = target {
			let top = row as f32 * height;
			let bottom = top + height;
			if top < current {
				scroll = scroll.vertical_scroll_offset(top);
			} else if bottom > current + viewport {
				scroll = scroll.vertical_scroll_offset((bottom - viewport).max(0.0));
			} else {
				scroll_here = Some(row);
			}
		}
		let spacing = ui.spacing().item_spacing.y;
		ui.spacing_mut().item_spacing.y = 0.0;
		scroll.show_rows(ui, height, shown.len() + offset, |ui, range| {
			for visual in range {
				if has_parent && visual == 0 {
					let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::click());
					if response.hovered() {
						ui.painter().rect_filled(rect, egui::CornerRadius::same(4), pal.surface_hi);
						ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
					}
					let icon_rect = egui::Rect::from_min_size(rect.left_center() + Vec2::new(8.0, -7.0), Vec2::splat(14.0));
					icons::file_icon(&mut ui.new_child(egui::UiBuilder::new().max_rect(icon_rect)), icons::Kind::Folder, pal.text_dim);
					ui.painter().text(
						rect.left_center() + Vec2::new(30.0, 0.0),
						egui::Align2::LEFT_CENTER,
						"..",
						egui::FontId::new(13.5, egui::FontFamily::Proportional),
						pal.text_dim,
					);
					if response.on_hover_text("Up one folder (Backspace)").clicked() {
						action = FolderAction::Enter(self.dir.parent().map(PathBuf::from).unwrap_or_default());
					}
					continue;
				}
				let index = shown[visual - offset];
				let row = &self.rows[index];
				let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::click());
				let at_cursor = self.cursor.as_ref() == Some(&row.path);
				if at_cursor && scroll_here == Some(visual) {
					response.scroll_to_me(None);
				}
				let selected = self.selection.contains(&row.path) || (at_cursor && row.is_dir);
				if selected {
					ui.painter()
						.rect_filled(rect, egui::CornerRadius::same(4), pal.selection);
				} else if response.hovered() {
					ui.painter()
						.rect_filled(rect, egui::CornerRadius::same(4), pal.surface_hi);
				}
				if response.hovered() {
					ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
				}
				let kind = if row.is_dir { icons::Kind::Folder } else { icons::Kind::Archive };
				let icon_color = if row.is_dir { pal.text_dim } else { pal.accent };
				let icon_rect = egui::Rect::from_min_size(rect.left_center() + Vec2::new(8.0, -7.0), Vec2::splat(14.0));
				icons::file_icon(&mut ui.new_child(egui::UiBuilder::new().max_rect(icon_rect)), kind, icon_color);
				let mut name_rect = rect;
				if !row.is_dir {
					name_rect.max.x -= 82.0;
				}
				ui.painter_at(name_rect).text(
					rect.left_center() + Vec2::new(30.0, 0.0),
					egui::Align2::LEFT_CENTER,
					&row.name,
					egui::FontId::new(13.5, egui::FontFamily::Proportional),
					pal.text,
				);
				if !row.is_dir {
					ui.painter().text(
						rect.right_center() - Vec2::new(8.0, 0.0),
						egui::Align2::RIGHT_CENTER,
						human_bytes(row.size),
						egui::FontId::new(11.0, egui::FontFamily::Monospace),
						pal.muted(),
					);
				}
				if response.clicked() {
					let (ctrl, shift) = ui.ctx().input(|i| (i.modifiers.command, i.modifiers.shift));
					if row.is_dir {
						if !ctrl && !shift {
							action = FolderAction::Enter(row.path.clone());
						}
					} else {
						pick = Some(FolderAction::Pick {
							path: row.path.clone(),
							ctrl,
							shift,
						});
					}
				}
				if response.double_clicked() {
					// A double click also reports a click; the open wins over the selection.
					pick = None;
					action = if row.is_dir {
						FolderAction::Enter(row.path.clone())
					} else {
						FolderAction::Open(row.path.clone())
					};
				}
				if !row.is_dir {
					response.on_hover_text("Click to preview, double-click to open. Ctrl+click or Shift+click selects multiple archives.");
				}
			}
		});
		ui.spacing_mut().item_spacing.y = spacing;
		if let Some(pick) = pick {
			action = pick;
		}
		action
	}
}

pub fn is_pak(path: &Path) -> bool {
	path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("pak"))
}

/// Only the current view owns the result. Leaving the folder cancels the walk without waiting for disk I/O.
fn check_subfolders(ctx: egui::Context, dirs: VecDeque<PathBuf>) -> Arc<OnceLock<bool>> {
	let result = Arc::new(OnceLock::new());
	let target = Arc::downgrade(&result);
	rayon::spawn(move || {
		let found = any_pak(dirs, &target);
		if let Some(result) = target.upgrade() {
			let _ = result.set(found);
			ctx.request_repaint();
		}
	});
	result
}

fn any_pak(mut dirs: VecDeque<PathBuf>, target: &Weak<OnceLock<bool>>) -> bool {
	while let Some(dir) = dirs.pop_front() {
		if target.strong_count() == 0 {
			return false;
		}
		let Ok(entries) = std::fs::read_dir(dir) else { continue };
		for entry in entries.filter_map(Result::ok) {
			if target.strong_count() == 0 {
				return false;
			}
			let Ok(kind) = entry.file_type() else { continue };
			if kind.is_file() && is_pak(&entry.path()) {
				return true;
			}
			if kind.is_dir() {
				dirs.push_back(entry.path());
			}
		}
	}
	false
}

/// Subfolder names of `dir` in lower case; nothing when it cannot be read.
fn subdirs(dir: &Path) -> Vec<(String, PathBuf)> {
	let Ok(entries) = std::fs::read_dir(dir) else {
		return Vec::new();
	};
	entries
		.filter_map(Result::ok)
		.filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()))
		.map(|entry| (entry.file_name().to_string_lossy().to_lowercase(), entry.path()))
		.collect()
}

/// A client folder: `Data` next to `bin32`, `bin64` or `Objects`.
fn is_client(dir: &Path) -> bool {
	let names: Vec<String> = subdirs(dir).into_iter().map(|(name, _)| name).collect();
	let has = |name: &str| names.iter().any(|n| n == name);
	has("data") && (has("bin32") || has("bin64") || has("objects"))
}

/// Whether `dir` holds a `.pak` itself, not further down.
fn holds_paks(dir: &Path) -> bool {
	std::fs::read_dir(dir).is_ok_and(|entries| {
		entries
			.filter_map(Result::ok)
			.any(|entry| entry.file_type().is_ok_and(|t| t.is_file()) && is_pak(&entry.path()))
	})
}

/// The folder an archive opened on its own is shown in, so `..` leads from it to its neighbours: the client it
/// belongs to, or else the highest folder reached by going up while some direct subfolder of the next one up holds
/// archives. A lone archive in a folder of its own ends up one level above that folder.
pub fn tree_root(archive: &Path) -> PathBuf {
	let Some(start) = archive.parent() else {
		return archive.to_path_buf();
	};
	if let Some(client) = start.ancestors().find(|dir| is_client(dir)) {
		return client.to_path_buf();
	}
	// The containing folder is itself a match. Avoid checking all its siblings on the first step.
	let mut root = start;
	if let Some(parent) = start.parent()
		&& !parent.as_os_str().is_empty()
		&& holds_paks(start)
	{
		root = parent;
	}
	while let Some(parent) = root.parent() {
		if !subdirs(parent).iter().any(|(_, dir)| holds_paks(dir)) {
			break;
		}
		root = parent;
	}
	root.to_path_buf()
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::fs;

	fn finish(view: &mut FolderView, ctx: &egui::Context) {
		let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
		while view.listing.is_some() {
			assert!(std::time::Instant::now() < deadline);
			view.poll(ctx);
			std::thread::yield_now();
		}
	}

	fn touch(path: &Path) {
		fs::create_dir_all(path.parent().unwrap()).unwrap();
		fs::write(path, b"").unwrap();
	}

	#[test]
	fn opening_an_archive_keeps_navigation_and_selection_relative_to_the_root() {
		let ctx = egui::Context::default();
		let root = std::env::temp_dir().join(format!("aionpak-navigation-{}", std::process::id()));
		let pak = root.join("Data/Skills/skills.PAK");
		touch(&pak);
		touch(&root.join("Data/Skills/notes.txt"));
		let mut view = FolderView::open(&ctx, root.clone(), Some(&pak));
		finish(&mut view, &ctx);
		assert_eq!(view.dir, Path::new("Data/Skills"));
		assert_eq!(view.paks_below(), Some(true));
		view.select_all_shown();
		assert_eq!(view.selected_paks(), [PathBuf::from("Data/Skills/skills.PAK")]);

		view.enter(&ctx, "Data".into());
		finish(&mut view, &ctx);
		assert!(view.selection.is_empty());
		assert_eq!(view.cursor.as_deref(), Some(Path::new("Data/Skills")));
		assert!(*view.paks_below.wait());
		fs::remove_dir_all(root).unwrap();
	}

	#[test]
	fn select_all_during_listing_applies_only_to_the_requested_folder() {
		let ctx = egui::Context::default();
		let root = std::env::temp_dir().join(format!("aionpak-select-{}", std::process::id()));
		touch(&root.join("first/a.pak"));
		touch(&root.join("first/b.pak"));
		touch(&root.join("second/a.pak"));
		let mut view = FolderView::open(&ctx, root.clone(), None);
		view.enter(&ctx, "first".into());
		view.filter = "a*".into();
		view.select_all_shown();
		finish(&mut view, &ctx);
		assert_eq!(view.selected_paks(), [PathBuf::from("first/a.pak")]);
		view.enter(&ctx, "first".into());
		view.select_all_shown();
		view.enter(&ctx, "second".into());
		finish(&mut view, &ctx);
		assert!(view.selection.is_empty());
		fs::remove_dir_all(root).unwrap();
	}

	#[test]
	fn changing_folders_discards_the_previous_check() {
		let ctx = egui::Context::default();
		let root = std::env::temp_dir().join(format!("aionpak-subfolders-{}", std::process::id()));
		touch(&root.join("Data/nested/file.pak"));
		touch(&root.join("Empty/sub/notes.txt"));
		let mut view = FolderView::open(&ctx, root.clone(), None);
		finish(&mut view, &ctx);
		let previous = Arc::clone(&view.paks_below);
		view.enter(&ctx, "Empty".into());
		finish(&mut view, &ctx);
		assert!(*previous.wait());
		assert!(!*view.paks_below.wait());
		view.enter(&ctx, "Empty/sub".into());
		finish(&mut view, &ctx);
		assert_eq!(view.paks_below(), Some(false));
		fs::remove_dir_all(root).unwrap();
	}

	#[test]
	fn pending_listing_cannot_replace_the_new_folder() {
		let ctx = egui::Context::default();
		let root = std::env::temp_dir().join(format!("aionpak-rapid-{}", std::process::id()));
		touch(&root.join("first/old.pak"));
		touch(&root.join("second/new.pak"));
		let mut view = FolderView::open(&ctx, root.clone(), None);
		view.enter(&ctx, "first".into());
		view.enter(&ctx, "second".into());
		finish(&mut view, &ctx);
		assert_eq!(view.rows.len(), 1);
		assert_eq!(view.rows[0].name, "new.pak");
		assert_eq!(view.paks_below(), Some(true));
		fs::remove_dir_all(root).unwrap();
	}

	#[test]
	fn tree_root_stops_at_the_client() {
		let tmp = std::env::temp_dir().join(format!("aionpak-root-{}", std::process::id()));
		let client = tmp.join("Games/Client");
		fs::create_dir_all(client.join("bin64")).unwrap();
		touch(&client.join("Data/data.pak"));
		let pak = client.join("L10N/rus/Data/Data.pak");
		touch(&pak);
		// A sibling with archives above the client must not pull the root past it.
		touch(&tmp.join("Games/other.pak"));
		assert_eq!(tree_root(&pak), client);

		let _ = fs::remove_dir_all(&tmp);

		// No client: up while a direct subfolder of the next level holds archives.
		let tmp = std::env::temp_dir().join(format!("aionpak-root2-{}", std::process::id()));
		let mods = tmp.join("x/mods");
		let pak = mods.join("Data/Dialogs/Dialogs.pak");
		touch(&pak);
		touch(&mods.join("Data/data.pak"));
		assert_eq!(tree_root(&pak), mods);
		let _ = fs::remove_dir_all(&tmp);
	}
}
