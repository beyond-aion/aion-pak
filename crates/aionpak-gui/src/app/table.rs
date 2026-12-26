//! The archive table.

use super::{Item, RowKey};
use super::details::{EntryChoice, entry_menu, files, kind_color};
use crate::browse::{self, Archive};
use crate::icons;
use crate::theme;
use crate::units::human_bytes;
use egui::{Align, Color32, Label, Layout, Sense};
use std::collections::BTreeSet;

const NUMBER_GAP: f32 = 10.0;

/// A click on a row of the archive table: its position in `items`, and the modifiers held.
#[derive(Clone, Copy)]
pub(super) struct Pick {
	pub(super) index: usize,
	pub(super) ctrl: bool,
	pub(super) shift: bool,
}

/// What a row asks for besides being selected.
pub(super) enum TableAction {
	Open(usize, EntryChoice),
	/// The row at this position is being dragged out of the table.
	Drag(usize),
	/// Sort by this column; again on the same one turns the order round.
	Sort(Col),
	Enter(String),
	Extract(String),
	Up,
}

/// What the archive table draws.
pub(super) struct TableView<'a> {
	pub(super) archive: &'a Archive,
	pub(super) items: &'a [Item],
	pub(super) selection: &'a BTreeSet<RowKey>,
	/// Showing filter matches from every folder, so names keep their folder.
	pub(super) searching: bool,
	pub(super) sort: Option<(Col, bool)>,
	pub(super) scroll_to: Option<(usize, Option<Align>)>,
	/// Rows can be dragged into other programs.
	pub(super) draggable: bool,
}

/// Sorts folders among themselves and files among themselves, folders first, the way up staying on top. Ties keep
/// the archive's order, so sorting by form groups the files without shuffling each group.
pub(super) fn sort_items(items: &mut [Item], archive: &Archive, col: Col, descending: bool) {
	use std::cmp::Ordering;
	let rank = |item: &Item| match item {
		Item::Up => 0,
		Item::Folder(_) => 1,
		Item::Entry(_) => 2,
	};
	// A scan can change a form between comparisons, breaking the total order required by sort_by.
	let forms: Vec<_> = if col == Col::Form {
		(0..archive.rows.len()).map(|i| archive.form(i).name()).collect()
	} else {
		Vec::new()
	};
	let ratio = |size: u64, packed: u64| if size == 0 { 0.0 } else { packed as f64 / size as f64 };
	let compare = |a: &Item, b: &Item| -> Ordering {
		match (a, b) {
			(Item::Folder(x), Item::Folder(y)) => match col {
				Col::Size => x.size.cmp(&y.size),
				Col::Packed => x.packed.cmp(&y.packed),
				Col::Ratio => ratio(x.size, x.packed).total_cmp(&ratio(y.size, y.packed)),
				Col::Form => x.files.cmp(&y.files),
				Col::Name | Col::Date | Col::Crc => x.key.trim_end_matches('/').cmp(y.key.trim_end_matches('/')),
			},
			(Item::Entry(i), Item::Entry(j)) => {
				let (x, y) = (&archive.rows[*i], &archive.rows[*j]);
				match col {
					Col::Name => {
						fn name(r: &browse::Row) -> &str {
							r.name_lower.rsplit('/').next().unwrap_or_default()
						}
						name(x).cmp(name(y))
					}
					Col::Size => x.size.cmp(&y.size),
					Col::Packed => x.packed.cmp(&y.packed),
					Col::Ratio => ratio(x.size as u64, x.packed as u64).total_cmp(&ratio(y.size as u64, y.packed as u64)),
					Col::Form => forms[*i].cmp(forms[*j]),
					Col::Date => x.date.cmp(&y.date),
					Col::Crc => x.crc.cmp(&y.crc),
				}
			}
			_ => Ordering::Equal,
		}
	};
	items.sort_by(|a, b| {
		rank(a).cmp(&rank(b)).then_with(|| {
			let order = compare(a, b);
			if descending { order.reverse() } else { order }
		})
	});
}

pub(super) fn table(ui: &mut egui::Ui, view: &TableView, pick: &mut Option<Pick>, action: &mut Option<TableAction>) {
	use egui_extras::TableBuilder;

	let archive = view.archive;
	let ctx = ui.ctx().clone();
	let row_height = theme::ROW_HEIGHT;
	let header_height = theme::HEADER_HEIGHT;
	// The table paints its rows to the parent's clip rect, over the card's margin and border; keep it inside.
	ui.set_clip_rect(ui.max_rect());
	if view.items.is_empty() {
		ui.add_space(24.0);
		ui.vertical_centered(|ui| {
			let text = if view.searching { "No names match the filter." } else { "This folder is empty." };
			ui.label(theme::note(&theme::pal(&ctx), text));
		});
		return;
	}
	// All the height there is, not a whole number of rows: the part of a row left over would show as an empty band
	// over the card's bottom edge, growing and shrinking as the log is dragged. The last row is cut off instead,
	// and scrolls into view.
	let body_height = (ui.available_height() - header_height).max(row_height);
	// Rows are exactly this tall; the default gap between them would push the last one out of the card.
	ui.spacing_mut().item_spacing.y = 0.0;
	let cols = visible_columns(ui.available_width() - 10.0);
	let mut builder = TableBuilder::new(ui)
		.striped(true)
		.sense(if view.draggable { Sense::click_and_drag() } else { Sense::click() })
		.min_scrolled_height(body_height)
		.max_scroll_height(body_height)
		.cell_layout(Layout::left_to_right(Align::Center));
	for &col in &cols {
		builder = builder.column(col.column());
	}
	if let Some((row, align)) = view.scroll_to {
		builder = builder.scroll_to_row(row, align);
	}
	let modifiers = |ctx: &egui::Context| ctx.input(|i| (i.modifiers.command, i.modifiers.shift));
	builder
		.header(header_height, |mut header| {
			for &col in &cols {
				let (_, response) = header.col(|ui| {
					let pal = theme::pal(ui.ctx());
					let title = match view.sort {
						Some((sorted, descending)) if sorted == col => {
							format!("{} {}", col.title(), if descending { "▼" } else { "▲" })
						}
						_ => col.title().to_owned(),
					};
					let label = Label::new(theme::caption(&pal, title)).selectable(false);
					if col.numeric() {
						ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
							ui.add_space(NUMBER_GAP);
							ui.add(label)
						});
					} else {
						let response = ui.add(label);
						if matches!(col, Col::Form) {
							response.on_hover_text("How the client stores this XML or HTML file");
						}
					}
				});
				if response.on_hover_text("Sort by this column; a second click reverses, a third restores the archive's order").clicked() {
					*action = Some(TableAction::Sort(col));
				}
			}
		})
		.body(|body| {
			body.rows(row_height, view.items.len(), |mut row| {
				let position = row.index();
				let item = &view.items[position];
				let key = item.key();
				row.set_selected(key.as_ref().is_some_and(|key| view.selection.contains(key)));
				// The name label takes the clicks that land on it; they count as clicks on the row.
				let mut name = None;
				for &col in &cols {
					let (_, cell) = row.col(|ui| {
						if let Some(response) = col.cell(ui, view, item) {
							name = Some(response);
						}
					});
					if cell.hovered() {
						ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
					}
				}
				let mut response = row.response();
				if let Some(name) = name {
					response = response.union(name);
				}
				if view.draggable && key.is_some() && response.drag_started_by(egui::PointerButton::Primary) {
					*action = Some(TableAction::Drag(position));
				}
				match item {
					// The way up is not something to select: a click takes it.
					Item::Up => {
						if response.clicked() {
							*action = Some(TableAction::Up);
						}
						response.on_hover_text("Up one folder (Backspace)");
					}
					// A click goes into the folder, as in the client folder view; Ctrl or Shift selects it instead,
					// for extracting.
					Item::Folder(folder) => {
						if response.clicked() {
							let (ctrl, shift) = modifiers(&ctx);
							if ctrl || shift {
								*pick = Some(Pick { index: position, ctrl, shift });
							} else {
								*action = Some(TableAction::Enter(folder.key.clone()));
							}
						}
						response.container_context_menu(|ui| {
							ui.set_min_width(200.0);
							if ui.button("Open folder").clicked() {
								*action = Some(TableAction::Enter(folder.key.clone()));
								ui.close();
							}
							if ui.button("Extract folder").clicked() {
								*action = Some(TableAction::Extract(folder.key.clone()));
								ui.close();
							}
							if ui.button("Copy path").clicked() {
								ui.ctx().copy_text(folder.key.clone());
								ui.close();
							}
						});
					}
					Item::Entry(index) => {
						let index = *index;
						if response.clicked() {
							let (ctrl, shift) = modifiers(&ctx);
							*pick = Some(Pick { index: position, ctrl, shift });
						}
						if response.double_clicked() {
							*action = Some(TableAction::Open(index, EntryChoice::Open));
						}
						response.container_context_menu(|ui| {
							if let Some(choice) = entry_menu(ui, &archive.rows[index].name, archive.form(index).needs_decode()) {
								*action = Some(TableAction::Open(index, choice));
							}
						});
					}
				}
			});
		});
}

/// Columns disappear from the right as the window narrows, so the table never needs a sideways scroll.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Col {
	Name,
	Size,
	Packed,
	Ratio,
	Form,
	Date,
	Crc,
}

impl Col {
	fn title(self) -> &'static str {
		match self {
			Col::Name => "NAME",
			Col::Size => "SIZE",
			Col::Packed => "PACKED",
			Col::Ratio => "RATIO",
			Col::Form => "FORM",
			Col::Date => "MODIFIED",
			Col::Crc => "CRC32",
		}
	}

	fn numeric(self) -> bool {
		matches!(self, Col::Size | Col::Packed | Col::Ratio)
	}

	fn column(self) -> egui_extras::Column {
		use egui_extras::Column;
		match self {
			Col::Name => Column::remainder().at_least(160.0).clip(true),
			Col::Size => Column::exact(86.0),
			Col::Packed => Column::exact(86.0),
			Col::Ratio => Column::exact(62.0),
			Col::Form => Column::exact(84.0),
			Col::Date => Column::exact(124.0),
			Col::Crc => Column::exact(78.0),
		}
	}

	/// Draws one cell; for the name, returns the label's response, whose clicks belong to the row.
	fn cell(self, ui: &mut egui::Ui, view: &TableView, item: &Item) -> Option<egui::Response> {
		let pal = theme::pal(ui.ctx());
		let archive = view.archive;
		let name_cell = |ui: &mut egui::Ui, kind: icons::Kind, text: &str, color: Color32| {
			// Selectable, so a name can be copied. A plain click still selects the row; a drag across the text
			// only selects the text and leaves the row alone.
			ui.horizontal(|ui| {
				icons::file_icon(ui, kind, kind_color(kind, &pal));
				ui.add_space(4.0);
				// Not selectable: a double-click would select a word instead of opening, and Copy path is in the
				// row's menu.
				ui.add(Label::new(theme::mono(text).color(color)).truncate().selectable(false))
			})
			.inner
		};
		let ratio = |size: u64, packed: u64| {
			if size == 0 {
				String::new()
			} else {
				format!("{:.0}%", packed as f64 / size as f64 * 100.0)
			}
		};
		match item {
			Item::Up => {
				if matches!(self, Col::Name) {
					return Some(name_cell(ui, icons::Kind::Folder, "..", pal.text_dim));
				}
			}
			Item::Folder(folder) => match self {
				Col::Name => return Some(name_cell(ui, icons::Kind::Folder, &folder.name, pal.text)),
				Col::Size => number(ui, human_bytes(folder.size)),
				Col::Packed => number(ui, human_bytes(folder.packed)),
				Col::Ratio => number(ui, ratio(folder.size, folder.packed)),
				Col::Form => {
					ui.label(theme::mono(files(folder.files)).color(pal.muted()));
				}
				Col::Date | Col::Crc => {}
			},
			Item::Entry(index) => {
				let index = *index;
				let entry = &archive.rows[index];
				match self {
					Col::Name => {
						let text = if view.searching {
							entry.path.as_str()
						} else {
							entry.path.rsplit('/').next().unwrap_or(&entry.path)
						};
						return Some(name_cell(ui, icons::kind_of(&entry.name, false), text, pal.text));
					}
					Col::Size => number(ui, human_bytes(entry.size as u64)),
					Col::Packed => number(ui, human_bytes(entry.packed as u64)),
					Col::Ratio => number(ui, ratio(entry.size as u64, entry.packed as u64)),
					Col::Form => {
						let form = archive.form(index);
						if !form.name().is_empty() {
							// Only UTF-8 text is a real risk (the client misreads it); the other forms are just how
							// the client stores things, and colouring every encrypted row would drown the one that
							// matters.
							let color = if form == browse::Stored::Utf8 { pal.warning } else { pal.text_dim };
							ui.add(Label::new(theme::mono(form.name()).color(color)).extend())
								.on_hover_text(form.hint());
						}
					}
					Col::Date => {
						ui.add(Label::new(theme::mono(&entry.date).color(pal.muted())).extend());
					}
					Col::Crc => {
						ui.add(Label::new(theme::mono(format!("{:08x}", entry.crc)).color(pal.muted())).extend());
					}
				}
			}
		}
		None
	}
}

fn visible_columns(width: f32) -> Vec<Col> {
	let mut cols = vec![Col::Name, Col::Size];
	for (col, needs) in [
		(Col::Packed, 340.0),
		(Col::Ratio, 420.0),
		(Col::Form, 520.0),
		(Col::Date, 660.0),
		(Col::Crc, 760.0),
	] {
		if width >= needs {
			cols.push(col);
		}
	}
	cols
}

fn number(ui: &mut egui::Ui, text: String) {
	let pal = theme::pal(ui.ctx());
	ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
		// A gap before the next column, so right-aligned numbers do not touch a left-aligned header.
		ui.add_space(NUMBER_GAP);
		ui.add(Label::new(theme::mono(text).color(pal.text_dim)).extend());
	});
}
