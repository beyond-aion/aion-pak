//! Single-click preview of a pak in the folder table. Only read the directory, never the entry data.

use super::{close_button, files, kind_color};
use crate::browse;
use crate::folder::FolderView;
use crate::icons;
use crate::theme::{self, Palette};
use crate::units::human_bytes;
use aionpak_commons::pak::PakReader;
use egui::{Align, Label, Layout, RichText, Sense, Ui, Vec2};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

struct File {
	name: String,
	key: String,
	size: u32,
}

struct Directory {
	files: Vec<File>,
	shown: Vec<usize>,
	total: u64,
	nested: bool,
}

impl Directory {
	fn read(path: &Path) -> Result<Self, String> {
		let reader = PakReader::open(path).map_err(|e| e.to_string())?;
		let mut files = Vec::new();
		let mut total = 0;
		let mut nested = false;
		for entry in reader.entries().iter().filter(|e| !e.is_dir()) {
			let name = entry.name_lossy().into_owned();
			let key = name.replace('\\', "/").to_lowercase();
			nested |= key.contains('/');
			total += u64::from(entry.size);
			files.push(File {
				name,
				key,
				size: entry.size,
			});
		}
		files.sort_by(|a, b| a.key.cmp(&b.key));
		Ok(Self {
			files,
			shown: Vec::new(),
			total,
			nested,
		})
	}

	fn count(&self, query: &str) -> String {
		if query.trim().is_empty() {
			files(self.files.len() as u64)
		} else {
			format!("{} / {}", self.shown.len(), self.files.len())
		}
	}

	fn filter(&mut self, query: &str) {
		let query = query.trim().replace('\\', "/").to_lowercase();
		self.shown.clear();
		self.shown.extend(
			self.files
				.iter()
				.enumerate()
				.filter_map(|(i, file)| (query.is_empty() || browse::matches(&query, &file.key)).then_some(i)),
		);
	}
}

type Listing = Result<Directory, String>;

#[derive(Default)]
pub(super) struct Contents {
	filter: String,
	reading: Option<(PathBuf, Receiver<Listing>)>,
	ready: Option<(PathBuf, Listing)>,
}

impl Contents {
	pub(super) fn clear(&mut self) {
		self.ready = None;
		self.reading = None;
	}

	// One read in flight. If the arrows have moved on, skip straight to the latest selection.
	fn update(&mut self, ctx: &egui::Context, path: &Path) -> bool {
		if self.ready.as_ref().is_some_and(|(loaded, _)| loaded == path) {
			return false;
		}
		self.ready = None;
		if let Some((loading, receiver)) = &self.reading {
			let mut result = match receiver.try_recv() {
				Ok(result) => result,
				Err(TryRecvError::Empty) => return false,
				Err(TryRecvError::Disconnected) => Err("Could not read the archive directory.".into()),
			};
			let current = loading == path;
			self.reading = None;
			if current {
				if let Ok(dir) = &mut result {
					dir.filter(&self.filter);
				}
				self.ready = Some((path.to_owned(), result));
				return true;
			}
		}
		let (sender, receiver) = mpsc::channel();
		let source = path.to_owned();
		let ctx = ctx.clone();
		crate::last_browse(path, None);
		match std::thread::Builder::new().spawn(move || {
			let _ = sender.send(Directory::read(&source));
			ctx.request_repaint();
		}) {
			Ok(_) => self.reading = Some((path.to_owned(), receiver)),
			Err(error) => self.ready = Some((path.to_owned(), Err(error.to_string()))),
		}
		false
	}

	pub(super) fn show(
		&mut self,
		ui: &mut Ui,
		pal: &Palette,
		folder: &FolderView,
		close: &mut bool,
	) -> Option<(PathBuf, String)> {
		let short = ui.available_height() < 200.0 && ui.available_width() > 460.0;
		ui.spacing_mut().item_spacing.y = if short { 2.0 } else { 5.0 };
		let count = folder.selection.len();
		let selected = folder.selection.first().filter(|_| count == 1);
		let title = match selected.and_then(|path| path.file_name()) {
			Some(name) => name.to_string_lossy().into_owned(),
			None if count == 0 => "Archive contents".into(),
			None => format!("{count} archives selected"),
		};
		let fresh = match selected {
			Some(path) => self.update(ui.ctx(), &folder.root.join(path)),
			None => {
				self.clear();
				false
			}
		};
		let dir = self.ready.as_ref().and_then(|(_, result)| result.as_ref().ok());
		let mut changed = false;
		ui.horizontal(|ui| {
			ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
				*close = close_button(ui, pal).on_hover_text("Close the preview pane").clicked();
				if short && let Some(dir) = dir.filter(|dir| !dir.files.is_empty()) {
					ui.allocate_ui_with_layout(
						Vec2::new(ui.available_width() * 0.4, ui.spacing().interact_size.y),
						Layout::left_to_right(Align::Center),
						|ui| {
							changed = filter_ui(ui, pal, &mut self.filter);
						},
					);
					ui.label(theme::mono(dir.count(&self.filter)).color(pal.text_dim));
				}
				ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
					icons::file_icon(ui, icons::Kind::Archive, pal.accent);
					ui.add(Label::new(theme::strong(&title).color(pal.text)).truncate())
						.on_hover_text(title);
				});
			});
		});
		let Some(selected) = selected else {
			ui.add_space(6.0);
			if count == 0 {
				ui.label(theme::note(
					pal,
					"Click an archive to see its files. Use the arrow keys to browse and Enter to open.",
				));
			} else {
				let total: u64 = folder
					.rows
					.iter()
					.filter(|row| folder.selection.contains(&row.path))
					.map(|row| row.size)
					.sum();
				ui.label(theme::mono(human_bytes(total)).color(pal.text_dim));
				ui.label(theme::note(pal, "Select a single archive to preview its files."));
			}
			return None;
		};

		let Some((_, result)) = &mut self.ready else {
			ui.horizontal(|ui| {
				ui.spinner();
				ui.label(theme::note(pal, "Reading file list…"));
			});
			return None;
		};
		let dir = match result {
			Ok(dir) => dir,
			Err(error) => {
				ui.label(RichText::new(format!("Cannot preview this archive. {error}")).color(pal.error));
				return None;
			}
		};
		if dir.files.is_empty() {
			ui.label(theme::note(pal, "This archive is empty."));
			return None;
		}

		if !short {
			ui.horizontal(|ui| {
				ui.label(theme::mono(dir.count(&self.filter)).color(pal.text_dim));
				ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
					ui.label(theme::mono(human_bytes(dir.total)).color(pal.muted()))
						.on_hover_text("Total uncompressed size");
				});
			});
			changed = ui.horizontal(|ui| filter_ui(ui, pal, &mut self.filter)).inner;
			ui.separator();
		}
		if changed {
			dir.filter(&self.filter);
			ui.ctx().request_repaint();
		}
		if dir.shown.is_empty() {
			ui.label(theme::note(pal, "No matching files in this archive."));
			return None;
		}
		let mut scroll = egui::ScrollArea::vertical()
			.min_scrolled_height(0.0)
			.auto_shrink([false, false]);
		if fresh || changed {
			scroll = scroll.vertical_scroll_offset(0.0);
		}
		let mut picked = None;
		let paths = dir.nested && !short;
		let height = theme::density(ui.ctx()).row_height() + if paths { 15.0 } else { 0.0 };
		ui.spacing_mut().item_spacing.y = 0.0;
		scroll.show_rows(ui, height, dir.shown.len(), |ui, range| {
			for i in range {
				let file = &dir.files[dir.shown[i]];
				if file.row(ui, pal, height, paths) {
					picked = Some((selected.clone(), file.name.clone()));
				}
			}
		});
		picked
	}
}

fn filter_ui(ui: &mut Ui, pal: &Palette, filter: &mut String) -> bool {
	let clear = !filter.is_empty();
	let width = (ui.available_width() - if clear { 32.0 } else { 0.0 }).max(0.0);
	let edit = ui.add(
		egui::TextEdit::singleline(filter)
			.id(egui::Id::unique("pak-filter"))
			.desired_width(width)
			.hint_text("Filter files   *.cgf, npc"),
	);
	if clear && close_button(ui, pal).on_hover_text("Clear filter").clicked() {
		filter.clear();
		return true;
	}
	edit.changed()
}

impl File {
	fn row(&self, ui: &mut Ui, pal: &Palette, height: f32, paths: bool) -> bool {
		let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::click());
		if response.hovered() {
			ui.painter().rect_filled(rect, 4.0, pal.surface_hi);
		}
		let (parent, name) = self.name.rsplit_once(['/', '\\']).unwrap_or(("", &self.name));
		let mut line = ui.new_child(
			egui::UiBuilder::new()
				.max_rect(rect.shrink2(Vec2::new(4.0, 0.0)))
				.layout(Layout::left_to_right(Align::Center)),
		);
		let kind = icons::kind_of(name, false);
		icons::file_icon(&mut line, kind, kind_color(kind, pal));
		line.with_layout(Layout::right_to_left(Align::Center), |ui| {
			ui.add(Label::new(theme::mono(human_bytes(self.size.into())).color(pal.muted())).selectable(false));
			let text_height = if paths && !parent.is_empty() { 30.0 } else { 15.0 };
			ui.allocate_ui_with_layout(
				Vec2::new(ui.available_width(), text_height),
				Layout::top_down(Align::Min),
				|ui| {
					ui.add(
						Label::new(theme::mono(name).color(pal.text))
							.truncate()
							.selectable(false),
					);
					if paths && !parent.is_empty() {
						ui.add(
							Label::new(RichText::new(parent).size(11.0).color(pal.muted()))
								.truncate()
								.selectable(false),
						);
					}
				},
			);
		});
		response
			.on_hover_cursor(egui::CursorIcon::PointingHand)
			.on_hover_text(format!("{}\nClick to show in archive", self.name))
			.clicked()
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use aionpak_commons::pak::{Flavor, METHOD_STORE, PakWriter, WriteEntry};
	use std::fs;

	#[test]
	fn lists_only_files_and_keeps_original_names_for_navigation() {
		let path = std::env::temp_dir().join(format!("aionpak-contents-{}.pak", std::process::id()));
		let mut writer = PakWriter::new(Vec::new(), Flavor::Aion);
		for name in ["Z.txt", "Models/", "Models\\Bird.CGF", "Models/Fox.cga"] {
			writer
				.add(&WriteEntry {
					name: name.as_bytes(),
					method: METHOD_STORE,
					crc: 0,
					size: 1,
					prefix: &[],
					data: b"x",
					time: Default::default(),
				})
				.unwrap();
		}
		// The contents have deliberately invalid CRCs. Listing must not decompress or verify them.
		fs::write(&path, writer.finish().unwrap()).unwrap();
		let mut dir = Directory::read(&path).unwrap();
		assert_eq!((dir.files.len(), dir.total, dir.nested), (3, 3, true));
		dir.filter("*.cgf");
		assert_eq!(dir.shown, [0]);
		assert_eq!(dir.files[0].name, "Models\\Bird.CGF");
		dir.filter("MODELS\\F");
		assert_eq!(dir.shown, [1]);
		dir.filter("missing");
		assert!(dir.shown.is_empty());
		dir.filter("");
		assert_eq!(dir.shown, [0, 1, 2]);
		fs::write(&path, PakWriter::new(Vec::new(), Flavor::Plain).finish().unwrap()).unwrap();
		assert!(Directory::read(&path).unwrap().files.is_empty());
		fs::write(&path, b"damaged").unwrap();
		assert!(Directory::read(&path).is_err());
		fs::remove_file(path).unwrap();
	}

	#[test]
	fn skips_intermediate_selections_and_discards_stale_results() {
		let (sender, receiver) = mpsc::channel();
		let ctx = egui::Context::default();
		let mut contents = Contents {
			reading: Some(("first.pak".into(), receiver)),
			filter: "*.cgf".into(),
			..Default::default()
		};
		contents.update(&ctx, Path::new("second.pak"));
		assert_eq!(contents.reading.as_ref().unwrap().0, Path::new("first.pak"));
		sender.send(Err("stale".into())).unwrap();
		contents.update(&ctx, Path::new("third.pak"));
		assert!(contents.ready.is_none());
		assert_eq!(contents.reading.as_ref().unwrap().0, Path::new("third.pak"));
		assert_eq!(contents.filter, "*.cgf");
	}
}
