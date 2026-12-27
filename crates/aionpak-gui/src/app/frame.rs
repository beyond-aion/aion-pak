//! The window's own frame: title bar, section rail, resize grips and border.

use super::{Section, Shell};
use crate::icons;
use crate::theme::{self, Palette};
use egui::{
	Align, Align2, Color32, CornerRadius, FontFamily, FontId, Frame, Label, Layout, Margin, Rect, Sense, Stroke,
	StrokeKind, Vec2,
};
use std::time::Duration;

const TITLE_HEIGHT: f32 = 44.0;

/// Seconds the section rail and the log take to slide open or shut.
pub(super) const RAIL_SLIDE: f32 = 0.16;

const RAIL_OPEN: f32 = 200.0;
const RAIL_FOLDED: f32 = 60.0;

#[derive(Clone, Copy)]
enum WindowButton {
	Minimize,
	Maximize,
	Close,
}

impl Shell {
	/// The mark in the title bar breathes while a job has run for more than a second: slow, one breath in 2.4 s,
	/// fading in and out with the job. Quick jobs end before it starts, so it never flickers.
	fn working_glow(&self, ctx: &egui::Context) -> f32 {
		let running = self.job.as_ref().filter(|job| !job.finished && !job.waiting());
		let long = running.is_some_and(|job| job.started.elapsed() > Duration::from_secs(1));
		let presence = ctx.animate_bool_with_time(egui::Id::unique("working-glow"), long, 0.5);
		if presence == 0.0 {
			return 0.0;
		}
		// The phase counts from the job's start, so each run begins dark and brightens; once the job is over the
		// phase stops where it was and the glow fades with `presence`.
		let t = self.job.as_ref().map_or(0.0, |job| job.duration() as f32 - 1.0);
		let breath = 0.5 - 0.5 * (t * std::f32::consts::TAU / 2.4).cos();
		ctx.request_repaint_after(Duration::from_millis(33));
		presence * (0.25 + 0.75 * breath)
	}

	/// Our own title bar: the window has no decorations, so dragging, double-click and the three buttons are ours.
	pub(super) fn title_bar(&mut self, ui: &mut egui::Ui) {
		let pal = theme::pal(ui.ctx());
		let (rect, drag) = ui.allocate_exact_size(Vec2::new(ui.available_width(), TITLE_HEIGHT), Sense::click_and_drag());
		let ctx = ui.ctx().clone();
		let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));

		if drag.drag_started() {
			ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
			self.handed_drag = true;
		}
		if drag.double_clicked() {
			ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
		}

		// No line under the bar: the content sheet's own border (with its rounded corner) separates the two, and a
		// second line along it would show as a double border at the corner.
		ui.painter().rect_filled(rect, 0.0, pal.bg);

		let buttons_width = 46.0 * 3.0;
		let left = Rect::from_min_max(
			rect.min + Vec2::new(14.0, 0.0),
			egui::pos2(rect.right() - buttons_width - 8.0, rect.bottom()),
		);
		ui.scope_builder(
			egui::UiBuilder::new().max_rect(left).layout(Layout::left_to_right(Align::Center)),
			|ui| {
				// The bar is a drag handle, so its text must not start a selection instead.
				ui.style_mut().interaction.selectable_labels = false;
				let hint = if self.rail_open { "Fold the sidebar" } else { "Unfold the sidebar" };
				if menu_button(ui, &pal).on_hover_text(hint).clicked() {
					self.rail_open.toggle();
				}
				ui.add_space(8.0);
				let glow = self.working_glow(ui.ctx());
				theme::mark_lit(ui, 22.0, glow);
				ui.add_space(6.0);
				ui.label(theme::display(&pal, "aionpak"));
				ui.add_space(16.0);
				// What is open belongs to Browse; the other screens show what they work on in their own fields, and
				// a path up here would name something those screens are not about.
				let text = if self.section != Section::Browse {
					String::new()
				} else if let Some(archive) = &self.archive {
					archive.path.display().to_string()
				} else if let Some(loading) = &self.loading {
					format!("opening {}…", loading.path.display())
				} else if let Some(folder) = &self.folder {
					folder.root.display().to_string()
				} else {
					String::new()
				};
				if !text.is_empty() {
					ui.add(Label::new(theme::mono(text).color(pal.muted())).truncate());
				}
			},
		);

		let right = Rect::from_min_max(egui::pos2(rect.right() - buttons_width, rect.top()), rect.max);
		ui.scope_builder(
			egui::UiBuilder::new().max_rect(right).layout(Layout::right_to_left(Align::Center)),
			|ui| {
				if window_button(ui, &pal, WindowButton::Close, maximized).clicked() {
					ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
				}
				if window_button(ui, &pal, WindowButton::Maximize, maximized).clicked() {
					ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
				}
				if window_button(ui, &pal, WindowButton::Minimize, maximized).clicked() {
					ui.ctx().send_viewport_cmd(egui::ViewportCommand::Minimized(true));
				}
			},
		);
	}

	pub(super) fn rail(&mut self, ui: &mut egui::Ui) {
		let pal = theme::pal(ui.ctx());
		let open = ui
			.ctx()
			.animate_bool_with_time(egui::Id::unique("rail"), self.rail_open, RAIL_SLIDE);
		let width = RAIL_FOLDED + (RAIL_OPEN - RAIL_FOLDED) * open;
		let frame = Frame::new()
			.fill(pal.bg)
			.inner_margin(Margin::symmetric(10, 12))
			.stroke(Stroke::NONE);
		egui::Panel::left("rail")
			.exact_size(width)
			.resizable(false)
			.show_separator_line(false)
			.frame(frame)
			.show(ui, |ui| {
				ui.set_clip_rect(ui.max_rect());
				ui.spacing_mut().item_spacing.y = 2.0;
				let mut chosen = None;
				for section in Section::MAIN {
					if rail_item(ui, section, self.section == section, open).clicked() {
						chosen = Some(section);
					}
				}
				ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
					for section in Section::FOOTER.iter().rev() {
						if rail_item(ui, *section, self.section == *section, open).clicked() {
							chosen = Some(*section);
						}
					}
				});
				if let Some(section) = chosen {
					self.section = section;
				}
			});
	}
}

/// While files are dragged over the window, say what dropping them does.
pub(super) fn drop_overlay(ui: &mut egui::Ui, section: Section, archive: bool) {
	let hovering = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());
	if !hovering {
		return;
	}
	let pal = theme::pal(ui.ctx());
	let rect = ui.max_rect().shrink(12.0);
	let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("drop")));
	painter.rect_filled(ui.max_rect(), 0.0, pal.bg.gamma_multiply(0.82));
	painter.rect_stroke(rect, CornerRadius::same(16), Stroke::new(2.0, pal.accent), StrokeKind::Inside);
	painter.text(
		rect.center(),
		Align2::CENTER_CENTER,
		match section {
			Section::Search => "Drop a .pak or a folder to search in it",
			Section::Verify => "Drop a .pak or a folder to check it",
			Section::Compare => "Drop one or two archives or folders to compare",
			Section::Convert => "Drop an XML or HTML file, or a folder, to convert it",
			Section::Pak => "Drop a folder to pack it",
			Section::Optimize => "Drop the client folder",
			Section::Browse if archive => "Drop to add files or open a .pak or folder",
			Section::Browse | Section::Help | Section::Settings | Section::About => "Drop a .pak or a folder to open it",
		},
		FontId::new(20.0, FontFamily::Proportional),
		pal.text,
	);
}

/// Edge and corner grips. The window has no decorations, so nothing else would let the user resize it.
/// Returns whether a resize was handed to the system.
pub(super) fn resize_handles(ui: &mut egui::Ui) -> bool {
	use egui::CursorIcon as C;
	use egui::viewport::ResizeDirection as D;
	let ctx = ui.ctx().clone();
	if ctx.input(|i| i.viewport().maximized.unwrap_or(false)) {
		return false;
	}
	let mut handed = false;
	let r = ui.max_rect();
	let t = 6.0;
	let (l, rt, tp, b) = (r.min.x, r.max.x, r.min.y, r.max.y);
	let grips: [(Rect, D, C); 8] = [
		(Rect::from_min_max(r.min, egui::pos2(rt, tp + t)), D::North, C::ResizeVertical),
		(Rect::from_min_max(egui::pos2(l, b - t), r.max), D::South, C::ResizeVertical),
		(Rect::from_min_max(r.min, egui::pos2(l + t, b)), D::West, C::ResizeHorizontal),
		(Rect::from_min_max(egui::pos2(rt - t, tp), r.max), D::East, C::ResizeHorizontal),
		(Rect::from_min_max(r.min, egui::pos2(l + t, tp + t)), D::NorthWest, C::ResizeNwSe),
		(Rect::from_min_max(egui::pos2(rt - t, b - t), r.max), D::SouthEast, C::ResizeNwSe),
		(Rect::from_min_max(egui::pos2(rt - t, tp), egui::pos2(rt, tp + t)), D::NorthEast, C::ResizeNeSw),
		(Rect::from_min_max(egui::pos2(l, b - t), egui::pos2(l + t, b)), D::SouthWest, C::ResizeNeSw),
	];
	for (index, (rect, direction, cursor)) in grips.into_iter().enumerate() {
		let response = ui
			.interact(rect, ui.scope_id().with(("grip", index)), Sense::drag())
			.on_hover_cursor(cursor);
		if response.drag_started() {
			ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(direction));
			handed = true;
		}
	}
	handed
}

/// The window's edge: one physical pixel wide, on the outermost pixels. Sized in pixels, not points: one point
/// half a point in from the edge falls between pixels at 125 % or 150 % and smears into a second line inside.
///
/// Not on Windows 11: it draws its own one-pixel border round a window without a title bar, and ours inside it would
/// show as a double line at the top.
pub(super) fn window_border(ui: &egui::Ui) {
	if system_draws_border() {
		return;
	}
	let pal = theme::pal(ui.ctx());
	let px = 1.0 / ui.ctx().pixels_per_point();
	ui.painter()
		.rect_stroke(ui.max_rect(), 0.0, Stroke::new(px, pal.border), StrokeKind::Inside);
}

/// Windows 11 (build 22000 and later) borders every top-level window itself.
#[cfg(windows)]
fn system_draws_border() -> bool {
	use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;
	static ANSWER: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
	// RtlGetVersion, not GetVersionExW: without a compatibility manifest the latter reports Windows 8.
	#[link(name = "ntdll", kind = "raw-dylib")]
	unsafe extern "system" {
		fn RtlGetVersion(info: *mut OSVERSIONINFOW) -> i32;
	}
	*ANSWER.get_or_init(|| {
		let mut info = OSVERSIONINFOW {
			dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
			..Default::default()
		};
		// SAFETY: the struct is sized as the call requires and lives for the call.
		let status = unsafe { RtlGetVersion(&mut info) };
		status == 0 && info.dwMajorVersion >= 10 && info.dwBuildNumber >= 22000
	})
}

#[cfg(not(windows))]
fn system_draws_border() -> bool {
	false
}

/// The drawer handle: three lines that fold and unfold the section rail.
fn menu_button(ui: &mut egui::Ui, pal: &Palette) -> egui::Response {
	let (rect, response) = ui.allocate_exact_size(Vec2::new(34.0, 30.0), Sense::click());
	if response.hovered() {
		ui.painter().rect_filled(rect, CornerRadius::same(7), pal.surface_hi);
	}
	let stroke = Stroke::new(1.5, if response.hovered() { pal.text } else { pal.text_dim });
	let center = rect.center();
	for line in -1..=1 {
		let y = center.y + line as f32 * 4.5;
		ui.painter()
			.line_segment([egui::pos2(center.x - 7.0, y), egui::pos2(center.x + 7.0, y)], stroke);
	}
	response
}

/// A small × that closes a pane or dismisses a message.
pub(super) fn close_button(ui: &mut egui::Ui, pal: &Palette) -> egui::Response {
	let (rect, response) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::click());
	if response.hovered() {
		// A step past the hover shade of rows and buttons, so it still shows on a row that is itself hovered.
		ui.painter()
			.rect_filled(rect, CornerRadius::same(6), pal.surface_hi.lerp_to_gamma(pal.border, 0.7));
	}
	let stroke = Stroke::new(1.5, if response.hovered() { pal.text } else { pal.muted() });
	let c = rect.center();
	ui.painter().line_segment([c + Vec2::new(-4.0, -4.0), c + Vec2::new(4.0, 4.0)], stroke);
	ui.painter().line_segment([c + Vec2::new(-4.0, 4.0), c + Vec2::new(4.0, -4.0)], stroke);
	response
}

fn window_button(ui: &mut egui::Ui, pal: &Palette, kind: WindowButton, maximized: bool) -> egui::Response {
	let (rect, response) = ui.allocate_exact_size(Vec2::new(46.0, TITLE_HEIGHT), Sense::click());
	let hovered = response.hovered();
	let background = match (kind, hovered) {
		(WindowButton::Close, true) => Color32::from_rgb(0xD9, 0x2D, 0x3A),
		(_, true) => pal.surface_hi,
		_ => Color32::TRANSPARENT,
	};
	ui.painter().rect_filled(rect, 0.0, background);

	let color = match (kind, hovered) {
		(WindowButton::Close, true) => Color32::WHITE,
		(_, true) => pal.text,
		_ => pal.text_dim,
	};
	let stroke = Stroke::new(1.0, color);
	let center = rect.center();
	match kind {
		WindowButton::Minimize => {
			ui.painter().hline(center.x - 5.0..=center.x + 5.0, center.y, stroke);
		}
		WindowButton::Maximize => {
			let square = Rect::from_center_size(center, Vec2::new(10.0, 10.0));
			if maximized {
				ui.painter().rect_stroke(
					square.translate(Vec2::new(2.0, -2.0)),
					1.0,
					Stroke::new(1.0, color.gamma_multiply(0.6)),
					StrokeKind::Inside,
				);
				ui.painter().rect_filled(square, 1.0, pal.bg);
			}
			ui.painter().rect_stroke(square, 1.0, stroke, StrokeKind::Inside);
		}
		WindowButton::Close => {
			ui.painter()
				.line_segment([center + Vec2::new(-5.0, -5.0), center + Vec2::new(5.0, 5.0)], stroke);
			ui.painter()
				.line_segment([center + Vec2::new(-5.0, 5.0), center + Vec2::new(5.0, -5.0)], stroke);
		}
	}
	response
}

fn rail_item(ui: &mut egui::Ui, section: Section, active: bool, open: f32) -> egui::Response {
	let pal = theme::pal(ui.ctx());
	let height = 36.0;
	let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::click());
	let hover = ui.ctx().animate_bool_with_time(response.id, response.hovered(), 0.12);
	let fill = if active {
		pal.selection
	} else {
		pal.bg.lerp_to_gamma(pal.surface_hi, hover)
	};
	ui.painter().rect_filled(rect, CornerRadius::same(9), fill);
	let color = if active {
		pal.accent
	} else if response.hovered() {
		pal.text
	} else {
		pal.text_dim
	};
	let icon = Rect::from_center_size(egui::pos2(rect.left() + 20.0, rect.center().y), Vec2::splat(20.0));
	icons::glyph(ui.painter(), icon, section.glyph(), color);
	if open > 0.6 {
		let alpha = ((open - 0.6) / 0.4).clamp(0.0, 1.0);
		let text = if active { pal.text } else { color };
		ui.painter().text(
			egui::pos2(rect.left() + 42.0, rect.center().y),
			Align2::LEFT_CENTER,
			section.title(),
			FontId::new(14.0, FontFamily::Name("medium".into())),
			text.gamma_multiply(alpha),
		);
	}
	if open < 0.5 {
		response.on_hover_text(section.title())
	} else {
		response
	}
}
