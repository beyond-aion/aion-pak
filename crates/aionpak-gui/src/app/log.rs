//! The log and the wrapped, virtualised list it shares with the reports.

use super::Shell;
use super::frame::{RAIL_SLIDE, close_button};
use crate::clock;
use crate::theme;
use egui::{Align, Color32, CornerRadius, FontFamily, FontId, Frame, Layout, Margin, Rect, Sense, Stroke, Vec2};
use std::collections::{BTreeSet, VecDeque};
use std::path::Path;

pub(super) const LOG_LIMIT: usize = 20_000;
const LINE_PREFIX_GAP: f32 = 12.0;
pub(super) const LINE_GAP: f32 = 4.0;

/// Room above a line that starts an operation, so the rule stands apart from the run before it.
const RULE_SPACE: f32 = 10.0;

/// One line of the log: the local time it happened at, and what happened.
#[derive(Clone)]
pub(super) struct LogLine {
	pub(super) at: clock::Stamp,
	pub(super) error: bool,
	pub(super) text: String,
	/// Starts a new operation: drawn as a rule with the text on it, so one run's lines are not read as another's.
	pub(super) rule: bool,
}

impl LogLine {
	/// The line as it goes to the clipboard.
	fn plain(&self) -> String {
		if self.rule {
			format!("── {} {} ──", self.at, self.text)
		} else {
			format!("{} {}{}", self.at, if self.error { "! " } else { "  " }, self.text)
		}
	}
}

/// What the user did to one line of a `wrapped_list`.
pub(super) enum LineEvent {
	Click(usize, egui::Modifiers),
	/// "Copy" from the line's context menu.
	Copy(usize),
}

/// Heights of wrapped lines, kept between frames. Laying out every line of a long log takes a quarter of a second, and
/// a new width needs all of them again, so a line has a height guessed from its length until it comes into view.
#[derive(Default)]
pub(super) struct WrapCache {
	pub(super) width: f32,
	pub(super) lines: VecDeque<WrappedLine>,
	/// Absolute offsets let a rolling log evict the oldest line without measuring the others again.
	pub(super) tops: VecDeque<f64>,
}

pub(super) struct WrappedLine {
	pub(super) chars: usize,
	/// Room above the line, and the text's own height.
	pub(super) space: f32,
	pub(super) height: f32,
	pub(super) measured: bool,
}

impl WrapCache {
	fn drop_first(&mut self) {
		self.lines.pop_front();
		self.tops.pop_front();
	}

	/// Sets the offsets of the lines after `from` by the heights.
	fn stack(&mut self, from: usize) {
		self.tops.truncate(from + 1);
		let mut top = self.tops[from];
		for line in self.lines.range(from..) {
			top += f64::from(line.space + line.height.max(14.0) + LINE_GAP);
			self.tops.push_back(top);
		}
	}

	/// Lays out the lines of `range` that only have a guess, until they fill `room`. True when a height changed.
	fn measure(&mut self, range: impl Iterator<Item = usize>, room: f32, layout: impl Fn(usize) -> f32) -> bool {
		let mut filled = 0.0;
		let mut changed = None;
		for i in range {
			if filled > room {
				break;
			}
			let line = &mut self.lines[i];
			if !line.measured {
				let height = layout(i);
				if height != line.height {
					line.height = height;
					changed = Some(changed.map_or(i, |first: usize| first.min(i)));
				}
				line.measured = true;
			}
			filled += line.space + line.height.max(14.0) + LINE_GAP;
		}
		if let Some(first) = changed {
			self.stack(first);
		}
		changed.is_some()
	}
}

impl Shell {
	pub(super) fn log_line(&mut self, error: bool, text: impl Into<String>) -> LogLine {
		let line = LogLine {
			at: clock::Stamp::now(),
			error,
			text: text.into(),
			rule: false,
		};
		self.log_push(line.clone());
		line
	}

	pub(super) fn log_push(&mut self, line: LogLine) {
		self.log_errors += usize::from(line.error);
		self.log.push_back(line);
		if self.log.len() > LOG_LIMIT {
			let old = self.log.pop_front().unwrap();
			self.log_errors -= usize::from(old.error);
			self.log_wrap.drop_first();
			// The picked lines move up with the rest; those dropped are gone.
			if !self.log_selected.is_empty() {
				self.log_selected = self.log_selected.iter().filter_map(|i| i.checked_sub(1)).collect();
			}
			self.log_anchor = self.log_anchor.and_then(|i| i.checked_sub(1));
		}
	}

	fn copy_log(&self, ctx: &egui::Context, lines: impl Iterator<Item = usize>) {
		let text: Vec<String> = lines.filter_map(|i| self.log.get(i)).map(LogLine::plain).collect();
		ctx.copy_text(text.join("\n"));
	}

	/// A click on a log line: picks it, adds it with Ctrl, or picks the range to it with Shift; a plain click on the
	/// only picked line drops it.
	fn pick_log_line(&mut self, index: usize, modifiers: egui::Modifiers) {
		if modifiers.shift
			&& let Some(anchor) = self.log_anchor
		{
			let (low, high) = if anchor <= index { (anchor, index) } else { (index, anchor) };
			self.log_selected = (low..=high).collect();
			return;
		}
		if modifiers.command {
			if !self.log_selected.remove(&index) {
				self.log_selected.insert(index);
			}
		} else if self.log_selected.len() == 1 && self.log_selected.contains(&index) {
			self.log_selected.clear();
		} else {
			self.log_selected = BTreeSet::from([index]);
		}
		self.log_anchor = Some(index);
	}

	/// The journal: every event with the time it happened at, virtualised and stuck to the newest line.
	pub(super) fn log_panel(&mut self, ui: &mut egui::Ui) {
		let pal = theme::pal(ui.ctx());
		// Lines only on the left and at the bottom: the sheet above ends in its own border, and a frame stroke plus
		// the panel's separator on top of it would stack into a three-pixel line.
		let frame = Frame::new()
			.fill(pal.surface)
			.stroke(Stroke::NONE)
			.inner_margin(Margin::symmetric(14, 8));
		// Never eat more than half of the content area: on a short window the log would leave the tree nothing.
		let cap = (ui.available_height() * 0.5).max(90.0);
		let mut close = false;
		let mut clear = false;
		// Slides in and out at the pace of the section rail; egui takes the time from the global style, so it is set
		// for this panel only.
		let mut open = self.log_open;
		// What the panel may cover. While it slides in or out, or is dragged shut, its rect hangs below this, over the
		// status bar; the outline is drawn only for the part that shows.
		let area = ui.available_rect_before_wrap();
		let pace = ui.ctx().global_style().animation_time;
		ui.ctx().all_styles_mut(|style| style.animation_time = RAIL_SLIDE);
		let panel = egui::Panel::bottom("log")
			.resizable(true)
			.drag_to_open(false)
			.show_separator_line(false)
			.default_size(220.0f32.min(cap))
			.min_size(90.0)
			.max_size(cap)
			.frame(frame)
			.show_collapsible(ui, &mut open, |ui| {
				ui.horizontal(|ui| {
					ui.label(theme::strong("Log").color(pal.text));
					ui.label(theme::mono(format!("{} lines", self.log.len())).color(pal.muted()));
					ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
						close = close_button(ui, &pal).on_hover_text("Hide the log; it keeps recording").clicked();
						if ui.small_button("Clear").clicked() {
							clear = true;
						}
						let picked = self.log_selected.len();
						let (label, hint) = if picked == 0 {
							("Copy".to_owned(), "Copy every line to the clipboard; click lines to copy only those".to_owned())
						} else {
							(format!("Copy {picked}"), format!("Copy the {picked} picked lines (Ctrl+C)"))
						};
						if ui.small_button(label).on_hover_text(hint).clicked() {
							if picked == 0 {
								self.copy_log(ui.ctx(), 0..self.log.len());
							} else {
								self.copy_log(ui.ctx(), self.log_selected.iter().copied());
							}
						}
					});
				});
				ui.add_space(2.0);
				if self.log.is_empty() {
					return;
				}
				let log = &self.log;
				let line = |i: usize| {
					let line = &log[i];
					let color = if line.rule {
						pal.accent
					} else if line.error {
						pal.error
					} else {
						pal.text_dim
					};
					(line.at.to_string(), pal.muted(), line.text.clone(), color)
				};
				let selected = &self.log_selected;
				let event = wrapped_list(
					ui,
					&mut self.log_wrap,
					"log",
					log.len(),
					&|i| log[i].rule,
					196.0,
					true,
					&line,
					&|_| true,
					Some(&|i| selected.contains(&i)),
				);
				match event {
					Some(LineEvent::Click(i, modifiers)) => self.pick_log_line(i, modifiers),
					Some(LineEvent::Copy(i)) => {
						if self.log_selected.contains(&i) {
							self.copy_log(ui.ctx(), self.log_selected.iter().copied());
						} else {
							self.copy_log(ui.ctx(), std::iter::once(i));
						}
					}
					None => {}
				}
				// Ctrl+C copies the picked lines, unless a text field has the keyboard.
				let copy = !self.log_selected.is_empty()
					&& !ui.ctx().egui_wants_keyboard_input()
					&& ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy)));
				if copy {
					self.copy_log(ui.ctx(), self.log_selected.iter().copied());
				}
			});
		ui.ctx().all_styles_mut(|style| style.animation_time = pace);
		// Dragged below its least height, the panel closes itself.
		self.log_open = open;
		if let Some(panel) = panel {
			let rect = panel.response.rect.intersect(area);
			if rect.is_positive() {
				let stroke = Stroke::new(1.0, pal.border);
				let painter = ui.painter().with_clip_rect(area);
				painter.vline(rect.left() + 0.5, rect.y_range(), stroke);
				painter.hline(rect.x_range(), rect.bottom() - 0.5, stroke);
			}
		}
		if clear {
			self.log = VecDeque::new();
			self.log_errors = 0;
			self.log_wrap = WrapCache::default();
			self.log_selected.clear();
			self.log_anchor = None;
			self.job_lines_cleared = self.job.is_some();
		}
		if close {
			self.log_open = false;
		}
	}
}

/// A problem's text with the job's folder taken off the paths in it, so the part that tells files apart is what
/// shows: `Data\Dialogs\ldf5b\ldf5b.pak: …` rather than the whole client path in front of it.
pub(super) fn relative(text: &str, base: Option<&Path>) -> String {
	let Some(base) = base else {
		return text.to_owned();
	};
	let mut prefix = base.display().to_string();
	if !prefix.ends_with(['/', '\\']) {
		prefix.push(std::path::MAIN_SEPARATOR);
	}
	text.replace(&prefix, "")
}

/// Lines that wrap to the width instead of ending in "…", virtualised: only those in view are laid out and
/// painted. `line` gives a line's prefix (a time or a tag) with its colour and its
/// text with its colour. Returns the line clicked, among those `clickable` allows.
#[allow(clippy::too_many_arguments)]
pub(super) fn wrapped_list(
	ui: &mut egui::Ui,
	cache: &mut WrapCache,
	id: impl std::hash::Hash + std::fmt::Debug,
	count: usize,
	rule_at: &dyn Fn(usize) -> bool,
	prefix_width: f32,
	stick_to_bottom: bool,
	line: &dyn Fn(usize) -> (String, Color32, String, Color32),
	clickable: &dyn Fn(usize) -> bool,
	// `Some`: lines are picked for copying (shaded when picked, Copy in their context menu) rather than followed.
	picked: Option<&dyn Fn(usize) -> bool>,
) -> Option<LineEvent> {
	let font = FontId::new(12.0, FontFamily::Monospace);
	let width = (ui.available_width() - prefix_width - LINE_PREFIX_GAP - 14.0).max(80.0);
	let (row_height, advance) = ui.fonts_mut(|fonts| (fonts.row_height(&font), fonts.glyph_width(&font, '0')));
	let columns = ((width / advance) as usize).max(1);
	let guess = |chars: usize| chars.div_ceil(columns).max(1) as f32 * row_height;
	let scroll_id = ui.make_persistent_id(&id);
	let view = ui.available_height();
	let offset = egui::scroll_area::State::load(ui.ctx(), scroll_id).map(|state| state.clamped_offset().y);
	if cache.lines.len() > count || cache.tops.len() != cache.lines.len() + 1 {
		cache.lines.clear();
		cache.tops = VecDeque::from([0.0]);
	}
	let height_before = (cache.tops[cache.lines.len()] - cache.tops[0]) as f32;
	if (cache.width - width).abs() > 0.5 {
		cache.width = width;
		for line in &mut cache.lines {
			line.height = guess(line.chars);
			line.measured = false;
		}
		cache.stack(0);
	}
	let known = cache.lines.len();
	for i in known..count {
		let chars = line(i).2.chars().count();
		let space = if rule_at(i) { RULE_SPACE } else { 0.0 };
		cache.lines.push_back(WrappedLine { chars, space, height: guess(chars), measured: false });
	}
	if known < count {
		cache.stack(known);
	}
	// What is about to show gets its real height before the list is placed, so nothing moves under the eye.
	let context = ui.ctx().clone();
	let layout = |i: usize| {
		let (_, _, text, color) = line(i);
		context.fonts_mut(|fonts| fonts.layout(text, font.clone(), color, width).size().y)
	};
	let first_at = |cache: &WrapCache, y: f32| {
		cache.tops.partition_point(|top| *top <= cache.tops[0] + f64::from(y)).saturating_sub(1).min(count)
	};
	if stick_to_bottom && offset.is_none_or(|offset| offset + view >= height_before - 1.0) {
		cache.measure((0..count).rev(), view, layout);
	} else {
		let first = first_at(cache, offset.unwrap_or(0.0));
		cache.measure(first..count, view, layout);
	}
	let base = cache.tops[0];
	let total = (cache.tops[count] - base) as f32;
	let pal = theme::pal(ui.ctx());
	let mut event = None;
	egui::ScrollArea::vertical()
		.id_salt(&id)
		.auto_shrink([false, false])
		.stick_to_bottom(stick_to_bottom)
		.show_viewport(ui, |ui, viewport| {
			ui.set_height(total);
			let origin = ui.max_rect().min;
			let full_width = ui.max_rect().width();
			let first = first_at(cache, viewport.min.y);
			if cache.measure(first..count, viewport.height(), layout) {
				ui.ctx().request_repaint();
			}
			for i in first..count {
				let top = (cache.tops[i] - base) as f32;
				if top > viewport.max.y {
					break;
				}
				let rule = rule_at(i);
				let space = if rule { RULE_SPACE } else { 0.0 };
				let row = Rect::from_min_size(
					origin + Vec2::new(0.0, top + space),
					Vec2::new(full_width, (cache.tops[i + 1] - cache.tops[i]) as f32 - space - LINE_GAP / 2.0),
				);
				let is_picked = picked.is_some_and(|picked| picked(i));
				if is_picked {
					ui.painter().rect_filled(row.expand(2.0), CornerRadius::same(4), pal.selection);
				}
				if clickable(i) {
					let response = ui.interact(row, ui.scope_id().with(("line", i)), Sense::click());
					if response.hovered() && !is_picked {
						ui.painter().rect_filled(row.expand(2.0), CornerRadius::same(4), pal.surface_hi);
					}
					// Only lines that jump somewhere show the hand.
					if response.hovered() && picked.is_none() {
						ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
					}
					if response.clicked() {
						event = Some(LineEvent::Click(i, ui.input(|input| input.modifiers)));
					}
					if picked.is_some() {
						response.context_menu(|ui| {
							if ui.button("Copy").clicked() {
								event = Some(LineEvent::Copy(i));
								ui.close();
							}
						});
					}
				}
				let (prefix, prefix_color, text, color) = line(i);
				let prefix = ui.fonts_mut(|fonts| fonts.layout_no_wrap(prefix, font.clone(), prefix_color));
				ui.painter().galley(row.min, prefix, prefix_color);
				let text = ui.fonts_mut(|fonts| fonts.layout(text, font.clone(), color, width));
				let text_pos = row.min + Vec2::new(prefix_width + LINE_PREFIX_GAP, 0.0);
				// A run starts below a rule across the whole width, in the middle of the gap left for it. The first line
				// has nothing above it to set apart.
				if rule && i > 0 {
					let y = (origin.y + top - LINE_GAP + row.min.y) / 2.0;
					ui.painter().hline(origin.x..=origin.x + full_width, y.round() + 0.5, Stroke::new(1.0, pal.border));
				}
				ui.painter().galley(text_pos, text, color);
			}
		});
	event
}
