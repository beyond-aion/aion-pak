//! The pane beside the archive table: one entry, several, or the folder shown.

use super::{DetailTab, GOTO_LINE, RowKey};
use super::frame::close_button;
use super::selection::Totals;
use crate::browse::Archive;
use crate::icons;
use crate::open;
use crate::preview;
use crate::theme::{self, Palette};
use crate::units::human_bytes;
use egui::{Align, Color32, Label, Layout, RichText};
use std::collections::BTreeSet;
use std::path::PathBuf;

/// The menu item that opens a file, the same wherever files are listed.
pub(crate) const OPEN_EDIT: &str = "Open / Edit";

pub(crate) const OPEN_EDIT_HINT: &str = "Opens in its program; once saved there, it can go back into the archive";

/// How a file is opened.
pub(super) enum EntryChoice {
	/// To look at or edit: XML and HTML as text, and a save can go back into the archive.
	Open,
	/// The bytes as the archive stores them, only to look at.
	Stored,
}

pub(super) fn entry_menu(ui: &mut egui::Ui, name: &str, needs_decode: bool) -> Option<EntryChoice> {
	ui.set_min_width(200.0);
	if open::is_executable(name) {
		ui.label(
			RichText::new("Programs are not started from an archive")
				.size(12.0)
				.color(theme::pal(ui.ctx()).warning),
		);
	} else {
		if ui.button(OPEN_EDIT).on_hover_text(OPEN_EDIT_HINT).clicked() {
			ui.close();
			return Some(EntryChoice::Open);
		}
		if needs_decode
			&& ui
				.button("Open as stored")
				.on_hover_text("The bytes as the archive has them, not decoded; edits to it do not go back")
				.clicked()
		{
			ui.close();
			return Some(EntryChoice::Stored);
		}
	}
	ui.separator();
	if ui.button("Copy path").clicked() {
		ui.ctx().copy_text(name.to_owned());
		ui.close();
	}
	None
}

/// "1 file", "12 files".
pub(super) fn files(count: u64) -> String {
	if count == 1 { "1 file".to_owned() } else { format!("{count} files") }
}

pub(super) fn kind_color(kind: icons::Kind, pal: &Palette) -> Color32 {
	use icons::Kind;
	match kind {
		Kind::Folder | Kind::Text => pal.text_dim,
		Kind::Xml => pal.accent,
		Kind::Image => pal.success,
		Kind::Mesh => pal.warning,
		Kind::Sound => pal.accent_alt,
		Kind::Archive | Kind::Other => pal.muted(),
	}
}

pub(super) fn details(
	ui: &mut egui::Ui,
	archive: &Archive,
	index: usize,
	columns: usize,
	pane: &mut preview::Pane,
	close: &mut bool,
	tab: &mut DetailTab,
) {
	let pal = theme::pal(ui.ctx());
	let Some(entry) = archive.rows.get(index) else {
		return;
	};
	let short = entry.name.rsplit('/').next().unwrap_or(&entry.name);

	ui.horizontal(|ui| {
		ui.add(Label::new(theme::strong(short).color(pal.text)).truncate());
		ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
			*close = close_button(ui, &pal).on_hover_text("Close the pane; the strip it leaves brings it back").clicked();
		});
	});
	if short != entry.name {
		ui.add(Label::new(theme::mono(&entry.name).color(pal.muted())).truncate());
	}
	ui.add_space(6.0);
	theme::segmented(
		ui,
		tab,
		&[(DetailTab::Preview, "Preview"), (DetailTab::Metadata, "Details"), (DetailTab::Hex, "Hex")],
	);
	ui.add_space(8.0);

	let preview = pane.update(ui.ctx(), archive, index, *tab);
	match tab {
		DetailTab::Preview => match preview {
			Some(preview) => {
				// A line picked in Search: scroll to it once the text of that very entry shows.
				let goto_id = egui::Id::unique(GOTO_LINE);
				let goto = ui
					.data(|d| d.get_temp::<(PathBuf, String, usize)>(goto_id))
					.filter(|(path, name, _)| *path == archive.path && *name == entry.name);
				let text = matches!(preview.kind, preview::Kind::Text { .. });
				preview::show(ui, preview, goto.as_ref().filter(|_| text).map(|(_, _, line)| *line));
				if goto.is_some() {
					ui.data_mut(|d| d.remove::<(PathBuf, String, usize)>(goto_id));
				}
			}
			None => {
				ui.label(theme::note(&pal, "Loading preview…"));
			}
		},
		DetailTab::Metadata => {
			let form = archive.form(index);
			let ratio = if entry.size == 0 {
				"—".to_owned()
			} else {
				format!("{:.1}%", entry.packed as f32 / entry.size as f32 * 100.0)
			};
			// What the content is first, then where and how the archive keeps it. All of it is in memory already:
			// the directory entry, and the bytes the preview read.
			let mut fields: Vec<(&str, String, Option<&str>)> = preview
				.map(|preview| preview.facts.iter().map(|(name, value)| (*name, value.clone(), None)).collect())
				.unwrap_or_default();
			fields.push(("SIZE", human_bytes(entry.size as u64), None));
			fields.push(("PACKED", human_bytes(entry.packed as u64), None));
			fields.push(("RATIO", ratio, None));
			if let Some(stored) = archive.reader.entries().get(index) {
				let method = match stored.method {
					0 => "stored".to_owned(),
					8 => "deflate".to_owned(),
					other => format!("method {other}"),
				};
				fields.push(("COMPRESSION", method, None));
				let header = if stored.scrambled { "Aion (scrambled)" } else { "standard zip" };
				fields.push(("HEADER", header.to_owned(), Some("How the entry's zip header is written")));
				fields.push((
					"OFFSET",
					format!("0x{:08x}", stored.header_offset),
					Some("Where the entry's local header starts in the archive"),
				));
			}
			if !form.name().is_empty() {
				fields.push(("FORM", form.name().to_owned(), Some(form.hint())));
			}
			fields.push(("MODIFIED", entry.date.clone(), None));
			fields.push(("CRC32", format!("{:08x}", entry.crc), None));
			fields.push((
				"POSITION",
				format!("{} of {}", index + 1, archive.rows.len()),
				Some("The entry's place in the archive's directory, the order the client reads it in"),
			));
			egui::Grid::new("details").num_columns(columns).spacing([24.0, 10.0]).show(ui, |ui| {
				for (i, (name, value, hint)) in fields.iter().enumerate() {
					field(ui, name, value, *hint);
					if (i + 1) % columns == 0 {
						ui.end_row();
					}
				}
			});
		}
		DetailTab::Hex => match preview {
			Some(preview) => preview::show_hex(ui, preview),
			None => {
				ui.label(theme::note(&pal, "Reading bytes…"));
			}
		},
	}
}

/// The pane with nothing picked: what the folder shown holds, and how to pick.
pub(super) fn overview(ui: &mut egui::Ui, archive: &Archive, folder_key: &str, totals: Totals, pal: &Palette, close: &mut bool) {
	let Totals { count, size, packed } = totals;
	let name = match folder_key.trim_end_matches('/').rsplit('/').next() {
		Some(name) if !name.is_empty() => format!("{name}/"),
		_ => Archive::file_name(archive),
	};
	ui.horizontal(|ui| {
		ui.label(theme::strong(format!("{name} · {}", files(count))).color(pal.text));
		ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
			*close = close_button(ui, pal).on_hover_text("Close the pane; the strip it leaves brings it back").clicked();
		});
	});
	ui.add_space(4.0);
	ui.label(theme::mono(format!("{} → {}", human_bytes(size), human_bytes(packed))).color(pal.text_dim));
	ui.add_space(8.0);
	ui.label(theme::note(
		pal,
		"Pick a file to preview it here. The arrow keys move between rows, Enter opens, Backspace goes up. \
		 Ctrl+click adds or removes a row, Shift+click takes a range, Ctrl+A takes everything shown.",
	));
}

pub(super) fn multi_details(ui: &mut egui::Ui, totals: Totals, selection: &BTreeSet<RowKey>, pal: &Palette, close: &mut bool) {
	let Totals { count, size, packed } = totals;
	let title = match selection.iter().next() {
		Some(RowKey::Folder(key)) if selection.len() == 1 => {
			let name = key.trim_end_matches('/').rsplit('/').next().unwrap_or(key);
			format!("{name}/ · {}", files(count))
		}
		_ => format!("{} selected · {}", selection.len(), files(count)),
	};
	ui.horizontal(|ui| {
		ui.label(theme::strong(title).color(pal.text));
		ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
			*close = close_button(ui, pal)
				.on_hover_text("Close the pane; the strip it leaves brings it back")
				.clicked();
		});
	});
	ui.add_space(4.0);
	ui.label(theme::mono(format!("{} → {}", human_bytes(size), human_bytes(packed))).color(pal.text_dim));
	ui.add_space(8.0);
	ui.label(theme::note(
		pal,
		"Click a folder to open it. Ctrl+click adds or removes a row, Shift+click takes a range, Ctrl+A takes \
		 everything shown, Esc clears. Extract takes folders with everything in them.",
	));
}

fn field(ui: &mut egui::Ui, name: &str, value: &str, hint: Option<&str>) {
	let pal = theme::pal(ui.ctx());
	ui.vertical(|ui| {
		ui.add(Label::new(theme::caption(&pal, name)).extend());
		let response = ui.add(Label::new(theme::mono(value).color(pal.text)).extend());
		if let Some(hint) = hint {
			response.on_hover_text(hint);
		}
	});
}
