//! Browse: the toolbar, the open archive or folder, and the start page.

use super::{DetailTab, Extraction, Item, RowKey, Section, Shell, contents, destination_id, filter_id};
use super::details::{EntryChoice, details, multi_details, overview};
use super::frame::close_button;
use super::screens::screen_scroll;
use super::selection::{Totals, expand};
use super::table::{Col, Pick, TableAction, TableView, table};
use crate::browse::Archive;
use crate::folder::{FolderAction, FolderView};
use crate::icons;
use crate::jobs;
use crate::theme::{self, Palette};
use crate::units::human_bytes;
use egui::{
	Align, Align2, Color32, CornerRadius, FontFamily, FontId, Key, Label, Layout, Margin, Rect, RichText, Sense,
	Stroke, StrokeKind, Vec2,
};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The narrowest the preview pane beside the table goes: its Preview / Details / Hex tabs and the card around them.
const PANE_MIN_WIDTH: f32 = 330.0;

/// How wide (beside the table) or tall (under it) the closed preview pane's strip is.
const FOLDED_PANE: f32 = 32.0;

/// Least width of a recent entry in the Open menu, its × beside it.
const MENU_ENTRY_WIDTH: f32 = 340.0;

/// What the workspace asks for, applied after the views have been drawn.
#[derive(Clone)]
enum WorkspaceAction {
	Nothing,
	Open(PathBuf),
	OpenInFolder(PathBuf, Option<String>),
	CheckCrcs,
	ExtractAll,
	ExtractShown,
	ExtractSelected,
	ExtractTree,
	ExtractPaks,
}

/// What happened to a row of the recent list.
enum RecentClick {
	None,
	Open,
	Forget,
}

impl Shell {
	pub(super) fn workspace_ui(&mut self, ui: &mut egui::Ui) {
		let pal = theme::pal(ui.ctx());
		let mut action = WorkspaceAction::Nothing;
		let has_content = self.archive.is_some() || self.folder.is_some();

		if has_content {
			self.workspace_toolbar(ui, &pal, &mut action);
			ui.add_space(8.0);
		}

		if let Some(error) = self.open_error.clone() {
			let mut dismiss = false;
			theme::card(&pal)
				.fill(pal.surface.lerp_to_gamma(pal.error, 0.08))
				.stroke(Stroke::new(1.0, pal.error.gamma_multiply(0.5)))
				.show(ui, |ui| {
					ui.horizontal(|ui| {
						ui.label(RichText::new("Could not open").size(13.0).strong().color(pal.error));
						ui.add(Label::new(RichText::new(&error).size(13.0).color(pal.text)).wrap());
						ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
							dismiss = close_button(ui, &pal).clicked();
						});
					});
				});
			if dismiss {
				self.open_error = None;
			}
			ui.add_space(8.0);
		}

		if self.archive.is_some() {
			self.archive_view(ui, &pal);
		} else if self.folder.is_some() {
			self.folder_view(ui, &pal, &mut action);
		} else {
			self.empty_state(ui, &pal, &mut action);
		}

		self.apply_workspace(ui.ctx(), action);
	}

	fn workspace_toolbar(&mut self, ui: &mut egui::Ui, pal: &Palette, action: &mut WorkspaceAction) {
		// One row that wraps: on a narrow window the actions drop to a second line instead of overlapping the
		// filter, and on a wide one they sit next to it, so the table starts as high as possible.
		ui.horizontal_wrapped(|ui| {
			self.open_menu(ui, pal, action);
			let filter = match (&self.archive, &mut self.folder) {
				(None, Some(folder)) => &mut folder.filter,
				_ => &mut self.filter,
			};
			let edit = egui::TextEdit::singleline(filter)
				.id(filter_id())
				.hint_text("Filter   *.xml, mission_*, npc")
				.desired_width(260.0)
				.margin(Margin::symmetric(10, 5));
			if ui
				.add(edit)
				.on_hover_text(
					"Show only the names that match. Plain text finds names that contain it; * and ? match any \
					 characters or one character of the file name. Ctrl+F jumps here.",
				)
				.changed() && self.archive.is_some()
			{
				self.refilter();
			}

			let busy = self.busy();
			if self.archive.is_some() {
				if ui
					.add_enabled(!busy, egui::Button::new("Check"))
					.on_hover_text(
						"Decompress every file and compare its checksum with the one the archive records. The result \
						 opens in Verify.",
					)
					.clicked()
				{
					*action = WorkspaceAction::CheckCrcs;
				}
				let searching = self.searching();
				let shown = self.items.len();
				let label = if !self.selection.is_empty() {
					format!("Extract {} selected", self.selection.len())
				} else if searching {
					format!("Extract {shown} shown")
				} else {
					"Extract all".to_owned()
				};
				let nothing = searching && shown == 0 && self.selection.is_empty();
				if theme::add_primary(ui, !busy && !nothing, theme::primary(pal, &label))
					.on_hover_text("Selected folders are extracted with everything in them")
					.on_disabled_hover_text(if busy { "Another job is running" } else { "The filter shows nothing" })
					.clicked()
				{
					*action = if !self.selection.is_empty() {
						WorkspaceAction::ExtractSelected
					} else if searching {
						WorkspaceAction::ExtractShown
					} else {
						WorkspaceAction::ExtractAll
					};
				}
			} else if let Some(folder) = &self.folder {
				let selected = folder.selection.len();
				let label = match selected {
					0 => "Extract every archive".to_owned(),
					1 => "Extract 1 archive".to_owned(),
					_ => format!("Extract {selected} archives"),
				};
				let available = folder.paks_below();
				let nothing = selected == 0 && available != Some(true);
				if theme::add_primary(ui, !busy && !nothing, theme::primary(pal, &label))
					.on_hover_text(
						"Every archive in this folder and below is unpacked into a <name>.pak/ folder at its place in \
						 the tree",
					)
					.on_disabled_hover_text(if busy {
						"Another job is running"
					} else if available.is_none() {
						"Checking subfolders for archives..."
					} else {
						"No archives in this folder or below"
					})
					.clicked()
				{
					*action = if selected == 0 {
						WorkspaceAction::ExtractTree
					} else {
						WorkspaceAction::ExtractPaks
					};
				}
			}
		});
		ui.add_space(2.0);
		self.extract_bar.ui(ui, pal);
	}

	/// The Open button: its menu has the recent archives and folders, then the two pickers.
	fn open_menu(&mut self, ui: &mut egui::Ui, pal: &Palette, action: &mut WorkspaceAction) {
		let button = ui
			.add(egui::Button::new(RichText::new("Open      ")).min_size(Vec2::new(0.0, 0.0)))
			.on_hover_text("Recent places, or pick an archive (Ctrl+O) or a folder (Ctrl+Shift+O)");
		// A chevron painted at the button's right end, so it does not depend on a font having the glyph.
		let c = egui::pos2(button.rect.right() - 16.0, button.rect.center().y);
		ui.painter().add(egui::Shape::line(
			vec![c + Vec2::new(-4.0, -2.0), c + Vec2::new(0.0, 2.0), c + Vec2::new(4.0, -2.0)],
			Stroke::new(1.5, pal.text_dim),
		));
		let recent: Vec<PathBuf> = self.settings.recent.iter().take(5).cloned().collect();
		let mut pick = None;
		let mut forget = None;
		// Closed by its entries themselves, so a × can remove several in a row without closing it.
		egui::Popup::menu(&button)
			.close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
			.show(|ui| {
				ui.set_min_width(320.0);
				if !recent.is_empty() {
					ui.label(theme::caption(pal, "RECENT"));
					let texts: Vec<String> = recent
						.iter()
						.zip(distinct_parents(&recent))
						.map(|(path, distinct)| {
							let name = path
								.file_name()
								.map(|name| name.to_string_lossy().into_owned())
								.unwrap_or_else(|| path.display().to_string());
							let kind = if self.recent.kind(ui.ctx(), path) == Some(true) { "folder" } else { "archive" };
							match distinct {
								Some(tail) => format!("{name}  ·  {tail}  ·  {kind}"),
								None => format!("{name}  ·  {kind}"),
							}
						})
						.collect();
					// One width for all entries, so the × line up in a column.
					let font = egui::TextStyle::Button.resolve(ui.style());
					// Padding on both sides, and the gap egui leaves between the text and the space after it.
					let padding = ui.spacing().button_padding.x * 2.0 + ui.spacing().icon_spacing + 8.0;
					let entry_width = texts
						.iter()
						.map(|text| ui.fonts_mut(|f| f.layout_no_wrap(text.clone(), font.clone(), pal.text).size().x) + padding)
						.fold(MENU_ENTRY_WIDTH, f32::max);
					for (path, text) in recent.iter().zip(texts) {
						ui.horizontal(|ui| {
							ui.spacing_mut().item_spacing.x = 4.0;
							// A fixed width (a menu's room is unbounded) and space growing after the text keep the
							// entries left-aligned and the × in one column.
							let response = ui
								.add_enabled(
									self.recent.kind(ui.ctx(), path).is_some(),
									egui::Button::new((egui::WidgetText::from(text), egui::Atom::grow()))
										.frame_when_inactive(false)
										.min_size(Vec2::new(entry_width, 0.0)),
								)
								.on_hover_text(path.display().to_string())
								.on_disabled_hover_text("No longer there");
							if response.clicked() {
								*action = WorkspaceAction::Open(path.clone());
								ui.close();
							}
							// The menu stays open, so several entries can go in a row.
							if close_button(ui, pal).on_hover_text("Remove from the list").clicked() {
								forget = Some(path.clone());
							}
						});
					}
					ui.separator();
				}
				if ui.button("Open archive…").clicked() {
					pick = Some(false);
					ui.close();
				}
				if ui.button("Open folder…").clicked() {
					pick = Some(true);
					ui.close();
				}
			});
		if let Some(path) = forget {
			self.forget_recent(&path);
		}
		match pick {
			Some(false) => self.pick_archive(ui.ctx()),
			Some(true) => self.pick_folder(ui.ctx()),
			None => {}
		}
	}

	fn close_pane(&mut self) {
		self.details_open = false;
		self.settings.pane_open = false;
		self.save_settings();
	}

	fn pane_layout(&mut self, ui: &mut egui::Ui, pal: &Palette, full: Rect) -> (Rect, Option<Rect>, bool) {
		// Open unless closed, whatever is picked: a pane that comes and goes with the selection pulls the table
		// about under the pointer.
		let has_details = self.details_open;

		let inspector = theme::INSPECTOR_WIDTH;
		let side = ui.ctx().animate_bool_with_time(
			egui::Id::unique("details-side"),
			has_details && full.width() >= inspector + 460.0,
			0.18,
		);
		// Too narrow for the pane beside the table, it goes under it, however short the window: a pane that never
		// shows is a feature nobody finds. A short window gives the table a little more than half.
		let below = side <= 0.01 && has_details;
		// The gap between table and pane is a handle: dragged, it sets the pane's width beside the table or its
		// height under it, remembered between runs.
		let (table_rect, details_rect, gap) = if side > 0.01 {
			let wanted = self.settings.pane_width.unwrap_or(inspector);
			let width = wanted.clamp(PANE_MIN_WIDTH, (full.width() - 360.0).max(PANE_MIN_WIDTH)) * side;
			let gap = Rect::from_min_max(
				egui::pos2(full.max.x - width - 12.0 * side, full.min.y),
				egui::pos2(full.max.x - width, full.max.y),
			);
			(
				Rect::from_min_max(full.min, egui::pos2(gap.min.x, full.max.y)),
				Some(Rect::from_min_max(egui::pos2(gap.max.x, full.min.y), full.max)),
				Some((gap, true)),
			)
		} else if below {
			let wanted = self.settings.pane_height.unwrap_or_else(|| (full.height() * 0.45).min(200.0));
			let pane = wanted.clamp(90.0, (full.height() - 130.0).max(90.0));
			let height = full.height() - pane - 10.0;
			let gap = Rect::from_min_max(
				egui::pos2(full.min.x, full.min.y + height),
				egui::pos2(full.max.x, full.min.y + height + 10.0),
			);
			(
				Rect::from_min_max(full.min, egui::pos2(full.max.x, gap.min.y)),
				Some(Rect::from_min_max(egui::pos2(full.min.x, gap.max.y), full.max)),
				Some((gap, false)),
			)
		} else {
			(full, None, None)
		};
		// Closed, the pane leaves a strip where it was: the way back is where it went. A toolbar button for it was
		// not found by testers.
		let (table_rect, folded) = if !has_details && side < 0.01 {
			if full.width() >= inspector + 460.0 {
				let strip = Rect::from_min_max(egui::pos2(full.max.x - FOLDED_PANE, full.min.y), full.max);
				(Rect::from_min_max(full.min, egui::pos2(strip.min.x - 10.0, full.max.y)), Some((strip, true)))
			} else {
				let strip = Rect::from_min_max(egui::pos2(full.min.x, full.max.y - FOLDED_PANE), full.max);
				(Rect::from_min_max(full.min, egui::pos2(full.max.x, strip.min.y - 10.0)), Some((strip, false)))
			}
		} else {
			(table_rect, None)
		};
		if let Some((strip, beside)) = folded
			&& folded_pane(ui, pal, strip, beside).clicked()
		{
			self.details_open = true;
			self.settings.pane_open = true;
			self.save_settings();
		}
		if let Some((gap, beside)) = gap {
			let response = ui
				.interact(gap, egui::Id::unique("details-gap"), Sense::drag())
				.on_hover_cursor(if beside { egui::CursorIcon::ResizeHorizontal } else { egui::CursorIcon::ResizeVertical })
				.on_hover_text("Drag to resize the pane");
			if response.hovered() || response.dragged() {
				let line = if beside {
					[egui::pos2(gap.center().x, gap.top() + 8.0), egui::pos2(gap.center().x, gap.bottom() - 8.0)]
				} else {
					[egui::pos2(gap.left() + 8.0, gap.center().y), egui::pos2(gap.right() - 8.0, gap.center().y)]
				};
				ui.painter().line_segment(line, Stroke::new(2.0, pal.accent.gamma_multiply(0.6)));
			}
			if response.dragged() {
				let delta = response.drag_delta();
				let pane = details_rect.map_or(0.0, |r| if beside { r.width() } else { r.height() });
				if beside {
					self.settings.pane_width = Some(pane - delta.x);
				} else {
					self.settings.pane_height = Some(pane - delta.y);
				}
			}
			if response.drag_stopped() {
				self.save_settings();
			}
		}

		(table_rect, details_rect, side > 0.01)
	}

	fn archive_view(&mut self, ui: &mut egui::Ui, pal: &Palette) {
		let typing = ui.ctx().memory(|m| m.focused().is_some());
		let (select_all, up, enter, step) = ui.ctx().input(|i| {
			let step = if typing {
				0
			} else {
				i.num_presses(Key::ArrowDown) as i32 - i.num_presses(Key::ArrowUp) as i32
			};
			(
				!typing && i.modifiers.command && i.key_pressed(Key::A),
				!typing && i.key_pressed(Key::Backspace),
				!typing && i.key_pressed(Key::Enter),
				step,
			)
		});
		if select_all {
			self.selection = self.items.iter().filter_map(Item::key).collect();
			self.selected_totals = self.shown_totals;
		}
		if step != 0 {
			self.step_focus(step);
		}
		if up && !self.searching() {
			self.go_up();
		}
		if enter {
			match self.focus.clone() {
				Some(RowKey::Folder(key)) => self.set_folder(key),
				Some(RowKey::Entry(index)) => self.open_entry(ui.ctx(), index, EntryChoice::Open),
				None => {}
			}
		}
		let Some(archive) = self.archive.as_ref() else {
			return;
		};
		let searching = self.searching();
		let shown = searching.then_some(self.items.len());
		archive_strip(ui, archive, shown, self.form_scan.is_some());
		ui.add_space(2.0);
		// Opened from a client folder, the path starts there: the folder's crumbs lead back to it.
		let outside: Vec<(String, PathBuf)> = self.folder.as_ref().map_or_else(Vec::new, |folder| {
			let mut crumbs = vec![(
				folder.root.file_name().map_or_else(|| folder.root.display().to_string(), |n| n.to_string_lossy().into_owned()),
				PathBuf::new(),
			)];
			let inside = archive.path.parent().and_then(|p| p.strip_prefix(&folder.root).ok());
			let mut prefix = PathBuf::new();
			for part in inside.into_iter().flat_map(|p| p.iter()) {
				prefix.push(part);
				crumbs.push((part.to_string_lossy().into_owned(), prefix.clone()));
			}
			crumbs
		});
		let mut back_to = None;
		let jump = breadcrumb(ui, pal, archive, &self.folder_names, searching, &outside, &mut back_to);
		if let Some(dir) = back_to {
			self.resolving.clear();
			self.close_archive();
			if let Some(folder) = &mut self.folder {
				folder.enter(ui.ctx(), dir);
			}
			return;
		}
		ui.add_space(4.0);

		let focused_entry = match &self.focus {
			Some(RowKey::Entry(index)) => Some(*index),
			_ => None,
		};
		if focused_entry.is_none() || !self.details_open || self.selection.len() > 1 {
			self.preview.clear();
		}
		let full = ui.available_rect_before_wrap();
		let (table_rect, details_rect, beside) = self.pane_layout(ui, pal, full);
		let archive = self.archive.as_ref().expect("checked above");

		let mut pick = None;
		let mut table_action = None;
		let mut close_details = false;
		let mut detail_tab = self.detail_tab;
		let scroll_to = self.scroll_to.take();
		// Table and pane are laid out in children that do not count towards the sheet's size: whatever they hold
		// that will not fit is cut off at their edge. Counted, it grew the sheet past the window, where it hid the
		// sheet's border and sat over the window's resize edges.
		{
			let ui = &mut ui.new_child(egui::UiBuilder::new().max_rect(table_rect));
			ui.set_clip_rect(table_rect.intersect(ui.clip_rect()));
			theme::card(pal)
				.stroke(Stroke::NONE)
				.inner_margin(Margin::same(6))
				.show(ui, |ui| {
					let view = TableView {
						archive,
						items: &self.items,
						selection: &self.selection,
						searching,
						sort: self.sort,
						scroll_to,
						draggable: self.dnd.is_some(),
					};
					table(ui, &view, &mut pick, &mut table_action);
					// The card fills its place even when the rows end early; otherwise its fill stops under the last
					// row and the outline drawn below encloses an empty band that reads as a blank row. Down to the bottom
					// of its place and no further: set_min_height counts the height from below the last row, and the card,
					// overshooting the window, pushed the sheet under the status bar and over the bottom resize edge.
					ui.expand_to_include_y(ui.max_rect().bottom());
				});
		}
		// The table paints over its card's border; draw the outline again on top.
		ui.painter().rect_stroke(
			table_rect,
			CornerRadius::same(theme::CARD_RADIUS),
			Stroke::new(1.0, pal.border),
			StrokeKind::Inside,
		);
		if let Some(rect) = details_rect {
			{
				let ui = &mut ui.new_child(egui::UiBuilder::new().max_rect(rect));
				ui.set_clip_rect(rect.intersect(ui.clip_rect()));
				theme::card(pal).show(ui, |ui| {
					egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
						match (focused_entry, self.selection.len()) {
							(Some(index), 0 | 1) => {
								let columns = if beside { 2 } else { 4 };
								details(ui, archive, index, columns, &mut self.preview, &mut close_details, &mut detail_tab);
							}
							(_, 0) => overview(ui, archive, &self.folder_key, self.shown_totals, pal, &mut close_details),
							_ => multi_details(ui, self.selected_totals, &self.selection, pal, &mut close_details),
						}
					});
				});
			}
		}
		ui.advance_cursor_after_rect(full);

		self.detail_tab = detail_tab;
		if close_details {
			self.close_pane();
		}
		if let Some(key) = jump {
			self.filter.clear();
			self.set_folder(key);
			return;
		}
		match table_action {
			Some(TableAction::Open(index, choice)) => self.open_entry(ui.ctx(), index, choice),
			Some(TableAction::Drag(position)) => self.drag_out(position),
			Some(TableAction::Enter(key)) => {
				self.set_folder(key);
				return;
			}
			Some(TableAction::Up) => {
				self.go_up();
				return;
			}
			Some(TableAction::Sort(col)) => {
				// Name and dates start upwards, sizes downwards: the largest file is what one looks for. The second
				// click turns the order round, the third goes back to the archive's own order.
				let first_descending = !matches!(col, Col::Name | Col::Form | Col::Date | Col::Crc);
				self.sort = match self.sort {
					Some((sorted, descending)) if sorted == col && descending == first_descending => {
						Some((col, !descending))
					}
					Some((sorted, _)) if sorted == col => None,
					_ => Some((col, first_descending)),
				};
				self.refilter();
			}
			Some(TableAction::Extract(key)) if !self.busy() => {
				let names = self.names_of(&[RowKey::Folder(key)]);
				self.extract_archive(ui.ctx(), Some(names));
			}
			Some(TableAction::Extract(_)) | None => {}
		}
		if let Some(pick) = pick {
			self.pick_row(pick);
		}
	}

	fn folder_view(&mut self, ui: &mut egui::Ui, pal: &Palette, action: &mut WorkspaceAction) {
		let Some(folder) = &mut self.folder else {
			return;
		};
		if ui.ctx().memory(|m| m.focused().is_none())
			&& ui.ctx().input(|i| i.modifiers.command && i.key_pressed(Key::A))
		{
			folder.select_all_shown();
		}
		let mut navigated = false;
		if let Some(dir) = folder.breadcrumb(ui, pal) {
			self.resolving.clear();
			self.loading = None;
			folder.enter(ui.ctx(), dir);
			navigated = true;
		}
		ui.add_space(4.0);
		let full = ui.available_rect_before_wrap();
		let (table, pane, _) = if folder.rows.iter().any(|row| !row.is_dir) {
			self.pane_layout(ui, pal, full)
		} else {
			(full, None, false)
		};
		let Some(folder) = &mut self.folder else {
			return;
		};
		if ui.input(|i| i.key_pressed(Key::ArrowUp) || i.key_pressed(Key::ArrowDown)) {
			ui.memory_mut(|m| m.surrender_focus(egui::Id::unique("pak-filter")));
		}
		let mut list = ui.new_child(egui::UiBuilder::new().max_rect(table));
		list.set_clip_rect(table.intersect(ui.clip_rect()));
		theme::card(pal).inner_margin(Margin::same(6)).show(&mut list, |ui| {
			match folder.ui(ui, pal) {
				FolderAction::None => {}
				FolderAction::Enter(dir) => {
					self.resolving.clear();
					self.loading = None;
					folder.enter(ui.ctx(), dir);
					navigated = true;
				}
				FolderAction::Open(path) => *action = WorkspaceAction::OpenInFolder(path, None),
				FolderAction::Pick { path, ctrl, shift } => folder.select(path, ctrl, shift),
			}
		});
		if let Some(rect) = pane {
			let mut panel = ui.new_child(egui::UiBuilder::new().id_salt("pak-contents").max_rect(rect));
			panel.set_clip_rect(rect.intersect(ui.clip_rect()));
			let mut close = false;
			let entry = theme::card(pal)
				.show(&mut panel, |ui| {
					ui.set_min_size(ui.available_size().max(Vec2::ZERO));
					self.contents.show(ui, pal, folder, &mut close)
				})
				.inner;
			match entry {
				Some(contents::Action::Show(path, name)) => {
					self.detail_tab = DetailTab::Preview;
					*action = WorkspaceAction::OpenInFolder(path, Some(name));
				}
				Some(contents::Action::Open(index, choice)) => {
					let opened = self.contents.launch(ui.ctx(), &self.launcher, &self.edits, index, choice);
					if let Err(error) = opened {
						self.log_line(true, error);
						self.log_open = true;
					}
				}
				None => {}
			}
			if close {
				self.close_pane();
			}
		} else {
			self.contents.clear();
		}
		if navigated {
			self.forget_archive();
		}
		ui.advance_cursor_after_rect(full);
	}

	pub(super) fn pick_row(&mut self, pick: Pick) {
		let Pick { index, ctrl, shift } = pick;
		let Some(key) = self.items.get(index).and_then(Item::key) else {
			return;
		};
		if shift && let Some(focus) = &self.focus && let Some(from) = self.items.iter().position(|item| item.matches(focus)) {
			let (low, high) = if from <= index { (from, index) } else { (index, from) };
			self.selection = self.items[low..=high].iter().filter_map(Item::key).collect();
		} else if ctrl {
			if !self.selection.remove(&key) {
				self.selection.insert(key.clone());
			}
		} else {
			self.selection.clear();
			self.selection.insert(key.clone());
		}
		if let Some(archive) = &self.archive {
			self.selected_totals = if self.selection.len() == 1 && self.selection.contains(&key) {
				Totals::shown(archive, &self.items[index..=index])
			} else {
				Totals::selected(archive, &self.selection)
			};
		}
		self.focus = Some(key);
	}

	/// Arrow keys: the next or previous row with something to pick, the way up skipped, kept in view.
	fn step_focus(&mut self, step: i32) {
		let first = usize::from(matches!(self.items.first(), Some(Item::Up)));
		if first >= self.items.len() {
			return;
		}
		let last = self.items.len() - 1;
		let current = self.focus.as_ref().and_then(|focus| self.items.iter().position(|item| item.matches(focus)));
		let index = match current {
			Some(at) => at.saturating_add_signed(step as isize).clamp(first, last),
			None if step > 0 => first,
			None => last,
		};
		self.pick_row(Pick {
			index,
			ctrl: false,
			shift: false,
		});
		self.scroll_to = Some((index, None));
	}

	fn apply_workspace(&mut self, ctx: &egui::Context, action: WorkspaceAction) {
		match action {
			WorkspaceAction::Nothing => {}
			WorkspaceAction::Open(path) => self.open(ctx, path),
			WorkspaceAction::OpenInFolder(path, reveal) => {
				if let Some(folder) = &self.folder {
					let full = folder.root.join(path);
					self.resolving.clear();
					self.open_archive(ctx, full, reveal);
				}
			}
			WorkspaceAction::CheckCrcs => {
				// The button belongs to the open archive, whatever Verify was pointed at last.
				if let Some(archive) = &self.archive {
					self.verify_form.point_at(archive.path.clone());
				}
				self.verify_form.deep = true;
				self.section = Section::Verify;
				self.start_verify();
			}
			WorkspaceAction::ExtractAll => self.extract_archive(ctx, None),
			WorkspaceAction::ExtractShown => {
				let keys: Vec<RowKey> = self.items.iter().filter_map(Item::key).collect();
				let names = self.names_of(&keys);
				self.extract_archive(ctx, Some(names));
			}
			WorkspaceAction::ExtractSelected => {
				let keys: Vec<RowKey> = self.selection.iter().cloned().collect();
				let names = self.names_of(&keys);
				self.extract_archive(ctx, Some(names));
			}
			WorkspaceAction::ExtractTree => self.extract_folder(ctx, None),
			WorkspaceAction::ExtractPaks => {
				let paks = self.folder.as_ref().map(FolderView::selected_paks).unwrap_or_default();
				self.extract_folder(ctx, Some(paks));
			}
		}
	}

	/// The entry names behind selected rows: a folder stands for everything in it.
	fn names_of(&self, keys: &[RowKey]) -> HashSet<String> {
		let Some(archive) = &self.archive else {
			return HashSet::new();
		};
		expand(archive, keys.iter()).map(|(index, _)| archive.rows[index].name.clone()).collect()
	}

	/// Runs the extraction that waited for its destination, unless the dialog was cancelled, a job started since, or
	/// Browse has moved on.
	pub(super) fn destination_picked(&mut self, ctx: &egui::Context, out: Option<PathBuf>) {
		let waiting = self.wants_out.take();
		let Some(out) = out else { return };
		self.extract_bar.out = Some(out);
		if self.busy() {
			return;
		}
		match (waiting, self.open_in_browse()) {
			(Some(Extraction::Archive(path, names)), Some(open)) if open == path => self.extract_archive(ctx, names),
			(Some(Extraction::Folder(path, paks)), Some(open)) if open == path => self.extract_folder(ctx, paks),
			_ => {}
		}
	}

	/// The options of an extraction.
	fn extract_request(&mut self, filter: Option<HashSet<String>>) -> Option<jobs::ExtractRequest> {
		let out = self.extract_bar.out.clone()?;
		if self.settings.out.as_ref() != Some(&out) {
			self.settings.out = Some(out.clone());
			self.save_settings();
		}
		Some(jobs::ExtractRequest {
			out,
			decode: self.extract_bar.encoding(),
			filter,
		})
	}

	pub(super) fn extract_archive(&mut self, ctx: &egui::Context, names: Option<HashSet<String>>) {
		if self.extract_bar.out.is_none() {
			self.wants_out = self.open_in_browse().map(|path| Extraction::Archive(path, names));
			self.extract_bar.ask_out(ctx, destination_id());
			return;
		}
		let Some(request) = self.extract_request(names) else {
			return;
		};
		let Some(archive) = &self.archive else {
			return;
		};
		let job = jobs::extract_archive(Arc::clone(&archive.reader), archive.file_name(), request);
		self.start_job(job);
	}

	pub(super) fn extract_folder(&mut self, ctx: &egui::Context, paks: Option<Vec<PathBuf>>) {
		if self.extract_bar.out.is_none() {
			self.wants_out = self.open_in_browse().map(|path| Extraction::Folder(path, paks));
			self.extract_bar.ask_out(ctx, destination_id());
			return;
		}
		let Some(request) = self.extract_request(None) else {
			return;
		};
		let Some(folder) = &self.folder else {
			return;
		};
		let job = jobs::extract_folder(folder.root.clone(), folder.dir.clone(), paks, request);
		self.start_job(job);
	}

	fn empty_state(&mut self, ui: &mut egui::Ui, pal: &Palette, action: &mut WorkspaceAction) {
		let height = ui.available_height();
		let width = ui.available_width().min(520.0);
		// Scrolls: a full recent list under the buttons is taller than a short window.
		screen_scroll(ui, |ui| ui.vertical_centered(|ui| {
			ui.add_space((height * 0.12).min(90.0));
			ui.set_max_width(width);
			theme::mark(ui, 64.0);
			ui.add_space(12.0);
			ui.label(theme::title(pal, "Open an archive or a client folder"));
			ui.add_space(4.0);
			ui.label(theme::note(pal, "Drop a .pak file or a folder anywhere in this window, or pick one."));
			ui.add_space(16.0);
			ui.horizontal(|ui| {
				// Centre the two buttons by hand: a horizontal layout inside a centred column starts at the left.
				let buttons = 300.0;
				ui.add_space(((ui.available_width() - buttons) / 2.0).max(0.0));
				if theme::add_primary(ui, true, theme::primary(pal, "Open archive…").min_size(Vec2::new(140.0, 34.0)))
					.on_hover_text("Ctrl+O")
					.clicked()
				{
					self.pick_archive(ui.ctx());
				}
				if ui
					.add(theme::centered_button("Open folder…").min_size(Vec2::new(140.0, 34.0)))
					.on_hover_text("Ctrl+Shift+O")
					.clicked()
				{
					self.pick_folder(ui.ctx());
				}
			});

			if !self.settings.recent.is_empty() {
				ui.add_space(28.0);
				theme::card(pal).inner_margin(Margin::same(6)).show(ui, |ui| {
					ui.set_width(width - 14.0);
					ui.horizontal(|ui| {
						ui.add_space(8.0);
						ui.label(theme::caption(pal, "RECENT"));
						ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
							if ui
								.add(egui::Button::new(RichText::new("Clear").size(12.0).color(pal.muted())).frame_when_inactive(false))
								.clicked()
							{
								self.settings.recent.clear();
								self.save_settings();
							}
						});
					});
					let recent = self.settings.recent.clone();
					for (path, distinct) in recent.iter().zip(distinct_parents(&recent)) {
						let kind = self.recent.kind(ui.ctx(), path);
						match recent_row(ui, pal, path, kind, distinct.as_deref()) {
							RecentClick::Open => *action = WorkspaceAction::Open(path.clone()),
							RecentClick::Forget => self.forget_recent(path),
							RecentClick::None => {}
						}
					}
				});
				ui.add_space(16.0);
			}
		}));
	}
}

/// The closed preview pane: a strip with an arrow and the pane's name, beside the table read upwards, under it
/// across. A click opens the pane again.
fn folded_pane(ui: &mut egui::Ui, pal: &Palette, rect: Rect, beside: bool) -> egui::Response {
	let response = ui
		.interact(rect, egui::Id::unique("folded-pane"), Sense::click())
		.on_hover_cursor(egui::CursorIcon::PointingHand)
		.on_hover_text("Show the preview pane");
	let hovered = response.hovered();
	let painter = ui.painter();
	painter.rect(
		rect,
		CornerRadius::same(theme::CARD_RADIUS),
		if hovered { pal.surface_hi } else { pal.surface },
		Stroke::new(1.0, if hovered { pal.accent.gamma_multiply(0.6) } else { pal.border }),
		StrokeKind::Inside,
	);
	let color = if hovered { pal.text } else { pal.text_dim };
	let stroke = Stroke::new(1.5, color);
	let galley = painter.layout_no_wrap("Preview".to_owned(), FontId::new(12.5, FontFamily::Name("medium".into())), color);
	let size = galley.size();
	if beside {
		// An arrow pointing where the pane opens, then the name read from the bottom up.
		let c = egui::pos2(rect.center().x, rect.top() + 20.0);
		painter.line_segment([c + Vec2::new(2.5, -5.0), c + Vec2::new(-2.5, 0.0)], stroke);
		painter.line_segment([c + Vec2::new(-2.5, 0.0), c + Vec2::new(2.5, 5.0)], stroke);
		let pos = egui::pos2(rect.center().x - size.y / 2.0, c.y + 16.0 + size.x);
		painter.add(egui::epaint::TextShape::new(pos, galley, color).with_angle(-std::f32::consts::FRAC_PI_2));
	} else {
		let total = 10.0 + 8.0 + size.x;
		let left = rect.center().x - total / 2.0;
		let c = egui::pos2(left + 5.0, rect.center().y);
		painter.line_segment([c + Vec2::new(-5.0, 2.5), c + Vec2::new(0.0, -2.5)], stroke);
		painter.line_segment([c + Vec2::new(0.0, -2.5), c + Vec2::new(5.0, 2.5)], stroke);
		painter.galley(egui::pos2(left + 18.0, rect.center().y - size.y / 2.0), galley, color);
	}
	response
}

/// For each path, the end of its parent folder that tells it apart from the others with the same name (`None` when
/// the name is unique): two `Data.pak` of two clients become `Destiny/Data` and `Gamez/Data`.
fn distinct_parents(paths: &[PathBuf]) -> Vec<Option<String>> {
	let name = |path: &Path| path.file_name().map(|n| n.to_string_lossy().to_lowercase());
	let parts = |path: &Path| -> Vec<String> {
		path.parent()
			.map(|parent| {
				parent
					.components()
					.map(|c| c.as_os_str().to_string_lossy().into_owned())
					.collect()
			})
			.unwrap_or_default()
	};
	let tail = |parts: &[String], k: usize| parts[parts.len().saturating_sub(k)..].join("/");
	paths
		.iter()
		.map(|path| {
			let twins: Vec<&PathBuf> = paths.iter().filter(|other| *other != path && name(other) == name(path)).collect();
			if twins.is_empty() {
				return None;
			}
			let mine = parts(path);
			let theirs: Vec<Vec<String>> = twins.iter().map(|other| parts(other)).collect();
			// The fewest trailing folders that no twin shares; all of them when even that does not do.
			let k = (1..=mine.len())
				.find(|&k| theirs.iter().all(|other| tail(other, k).to_lowercase() != tail(&mine, k).to_lowercase()))
				.unwrap_or(mine.len());
			Some(tail(&mine, k))
		})
		.collect()
}

/// One entry of the start page's recent list: icon, name, and below it the parent folder, or the part of it that
/// tells the entry apart from another with the same name (`distinct`).
fn recent_row(ui: &mut egui::Ui, pal: &Palette, path: &Path, directory: Option<bool>, distinct: Option<&str>) -> RecentClick {
	let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 40.0), Sense::click());
	// The × to forget the entry shows while the row is under the pointer; it sits on top of the row, so it takes
	// the click there.
	let hot = response.contains_pointer();
	if hot {
		ui.painter().rect_filled(rect, CornerRadius::same(7), pal.surface_hi);
	}
	let forget_rect = Rect::from_center_size(egui::pos2(rect.right() - 20.0, rect.center().y), Vec2::splat(22.0));
	// A child that takes no room in the list: placed in the list's own layout, the × moved the rows below it.
	let forget = hot.then(|| {
		close_button(&mut ui.new_child(egui::UiBuilder::new().max_rect(forget_rect)), pal)
			.on_hover_text("Remove from the list")
	});
	let on_forget = forget.as_ref().is_some_and(|forget| forget.hovered());
	if hot && !on_forget {
		ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
	}
	let exists = directory.is_some();
	let kind = if directory == Some(true) { icons::Kind::Folder } else { icons::Kind::Archive };
	let icon = Rect::from_center_size(egui::pos2(rect.left() + 18.0, rect.center().y), Vec2::splat(14.0));
	icons::file_icon(
		&mut ui.new_child(egui::UiBuilder::new().max_rect(icon)),
		kind,
		if exists { pal.accent } else { pal.muted() },
	);
	let name = path
		.file_name()
		.map(|name| name.to_string_lossy().into_owned())
		.unwrap_or_else(|| path.display().to_string());
	let parent = match distinct {
		Some(tail) => format!("…/{tail}"),
		None => path.parent().map(|parent| parent.display().to_string()).unwrap_or_default(),
	};
	let text_left = rect.left() + 38.0;
	// Clear of the ×.
	let width = rect.right() - text_left - 40.0;
	let painter = ui.painter().with_clip_rect(rect);
	painter.text(
		egui::pos2(text_left, rect.center().y - 8.0),
		Align2::LEFT_CENTER,
		name,
		FontId::new(13.5, FontFamily::Proportional),
		if exists { pal.text } else { pal.muted() },
	);
	let parent = elide(ui, &parent, width, FontId::new(11.5, FontFamily::Monospace));
	painter.text(
		egui::pos2(text_left, rect.center().y + 9.0),
		Align2::LEFT_CENTER,
		parent,
		FontId::new(11.5, FontFamily::Monospace),
		pal.muted(),
	);
	if forget.is_some_and(|forget| forget.clicked()) {
		return RecentClick::Forget;
	}
	let response = if on_forget {
		response
	} else if exists {
		response.on_hover_text(path.display().to_string())
	} else {
		response.on_hover_text("No longer there")
	};
	if response.clicked() { RecentClick::Open } else { RecentClick::None }
}

/// Shortens a path from the left so its end, the part that tells paths apart, stays visible.
fn elide(ui: &egui::Ui, text: &str, width: f32, font: FontId) -> String {
	let fits = |candidate: &str| {
		ui.fonts_mut(|fonts| fonts.layout_no_wrap(candidate.to_owned(), font.clone(), Color32::WHITE).size().x) <= width
	};
	if fits(text) {
		return text.to_owned();
	}
	let chars: Vec<char> = text.chars().collect();
	for start in 1..chars.len() {
		let candidate: String = std::iter::once('…').chain(chars[start..].iter().copied()).collect();
		if fits(&candidate) {
			return candidate;
		}
	}
	String::new()
}

fn archive_strip(ui: &mut egui::Ui, archive: &Archive, shown: Option<usize>, scanning: bool) {
	let pal = theme::pal(ui.ctx());
	ui.horizontal_wrapped(|ui| {
		ui.spacing_mut().item_spacing.x = 6.0;
		ui.label(theme::mono(format!("{} files", archive.rows.len() as u64 - archive.dirs)).color(pal.text));
		let dot = |ui: &mut egui::Ui| {
			ui.label(theme::mono("·").color(pal.muted()));
		};
		dot(ui);
		ui.label(
			theme::mono(format!(
				"{} → {} ({:.0}%)",
				human_bytes(archive.total_size),
				human_bytes(archive.total_packed),
				archive.ratio() * 100.0
			))
			.color(pal.text_dim),
		)
		.on_hover_text("Unpacked size → size in the archive");
		dot(ui);
		ui.label(theme::mono(archive.flavor).color(pal.text_dim))
			.on_hover_text("How the archive stores its headers: standard zip, or the client's scrambled variant");
		if scanning {
			dot(ui);
			ui.label(theme::mono("reading XML forms…").color(pal.muted()));
		}
		if let Some(shown) = shown {
			ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
				ui.label(theme::mono(format!("{shown} matches in the whole archive")).color(pal.accent));
			});
		}
	});
}

/// Where in the archive the table is: the archive's name, then each folder. Returns the folder clicked.
fn breadcrumb(
	ui: &mut egui::Ui,
	pal: &Palette,
	archive: &Archive,
	names: &[String],
	searching: bool,
	outside: &[(String, PathBuf)],
	back_to: &mut Option<PathBuf>,
) -> Option<String> {
	let mut jump = None;
	ui.horizontal_wrapped(|ui| {
		ui.spacing_mut().item_spacing.x = 2.0;
		let crumb = |ui: &mut egui::Ui, text: &str, last: bool| {
			let color = if last { pal.text } else { pal.text_dim };
			ui.add(egui::Button::new(theme::mono(text).color(color)).frame_when_inactive(false))
				.on_hover_cursor(egui::CursorIcon::PointingHand)
		};
		for (label, dir) in outside {
			if crumb(ui, label, false).clicked() {
				*back_to = Some(dir.clone());
			}
			ui.label(theme::mono("/").color(pal.muted()));
		}
		let name = Archive::file_name(archive);
		if crumb(ui, &name, names.is_empty() && !searching).clicked() {
			jump = Some(String::new());
		}
		let mut key = String::new();
		for (depth, part) in names.iter().enumerate() {
			key.push_str(&part.to_lowercase());
			key.push('/');
			ui.label(theme::mono("/").color(pal.muted()));
			if crumb(ui, part, depth + 1 == names.len() && !searching).clicked() {
				jump = Some(key.clone());
			}
		}
		if searching {
			ui.label(theme::mono("  ·  filter applies to every folder").color(pal.muted()));
		}
	});
	jump
}

#[cfg(test)]
mod recent_tests {
	use super::*;

	#[test]
	fn distinct_parents_tells_twins_apart() {
		let paths: Vec<PathBuf> = [
			"/games/Destiny/Data/Data.pak",
			"/games/Gamez/Data/Data.pak",
			"/games/Destiny/Data/Items.pak",
			"/a/x/Client",
			"/b/x/Client",
		]
		.iter()
		.map(PathBuf::from)
		.collect();
		let got = distinct_parents(&paths);
		assert_eq!(got[0].as_deref(), Some("Destiny/Data"));
		assert_eq!(got[1].as_deref(), Some("Gamez/Data"));
		assert_eq!(got[2], None);
		assert_eq!(got[3].as_deref(), Some("a/x"));
		assert_eq!(got[4].as_deref(), Some("b/x"));
	}
}
