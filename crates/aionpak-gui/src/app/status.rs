//! The status bar: the running or finished job, and the Log toggle.

use super::Shell;
use crate::jobs::{Job, JobKind};
use crate::theme::{self, Palette};
use crate::units::{human_bytes, human_time};
use egui::{
	Align, Color32, CornerRadius, FontFamily, FontId, Frame, Label, Layout, Margin, Rect, RichText, Sense, Stroke,
	StrokeKind, Vec2,
};

const STATUS_HEIGHT: f32 = 36.0;

impl Shell {
	pub(super) fn status(&mut self, ui: &mut egui::Ui) {
		let pal = theme::pal(ui.ctx());
		let frame = Frame::new()
			.fill(pal.bg)
			.stroke(Stroke::NONE)
			.inner_margin(Margin::symmetric(14, 0));
		let mut open_log = false;
		egui::Panel::bottom("status")
			.exact_size(STATUS_HEIGHT)
			.show_separator_line(false)
			.frame(frame)
			.show(ui, |ui| {
				// No line over the bar, as under the title bar: the sheet's border is the edge.
				ui.horizontal_centered(|ui| {
					let log_width = 130.0;
					let width = (ui.available_width() - log_width).max(220.0);
					ui.allocate_ui_with_layout(
						Vec2::new(width, STATUS_HEIGHT),
						Layout::left_to_right(Align::Center),
						|ui| {
							ui.set_clip_rect(ui.max_rect());
							match &mut self.job {
								Some(job) if !job.finished => running_job(ui, job),
								Some(job) => finished_job(ui, job, self.job_lines_cleared, &mut open_log),
								None => idle(ui, &pal, self.form_scan.is_some()),
							}
						},
					);
					ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
						let errors = self.log_errors;
						let hint = if self.log_open { "Hide the log" } else { "Everything that happened, with the time it happened at" };
						if log_button(ui, &pal, self.log_open, errors).on_hover_text(hint).clicked() {
							self.log_open.toggle();
						}
					});
				});
			});
		if open_log {
			self.log_open = true;
		}
	}
}

/// The status bar's Log toggle: a framed pill with a list glyph, and a red count when errors were logged.
fn log_button(ui: &mut egui::Ui, pal: &Palette, open: bool, errors: usize) -> egui::Response {
	let font = FontId::new(12.5, FontFamily::Name("medium".into()));
	let label = ui.painter().layout_no_wrap("Log".to_owned(), font, Color32::PLACEHOLDER);
	let badge = (errors > 0).then(|| {
		let text = if errors > 99 { "99+".to_owned() } else { errors.to_string() };
		ui.painter().layout_no_wrap(text, FontId::new(11.0, FontFamily::Name("semibold".into())), Color32::WHITE)
	});
	let badge_width = badge.as_ref().map_or(0.0, |galley| galley.size().x.max(8.0) + 10.0 + 6.0);
	let size = Vec2::new(10.0 + 12.0 + 6.0 + label.size().x + badge_width + 10.0, 24.0);
	let (rect, response) = ui.allocate_exact_size(size, Sense::click());
	let hovered = response.hovered();
	let (fill, stroke) = if open {
		(pal.selection, pal.accent)
	} else if hovered {
		(pal.surface_hi.lerp_to_gamma(pal.text_dim, 0.08), pal.border.lerp_to_gamma(pal.text_dim, 0.4))
	} else {
		(pal.surface_hi, pal.border)
	};
	let painter = ui.painter();
	painter.rect_filled(rect, CornerRadius::same(7), fill);
	painter.rect_stroke(rect, CornerRadius::same(7), Stroke::new(1.0, stroke), StrokeKind::Inside);
	let color = if open || hovered { pal.text } else { pal.text_dim };
	// Three lines of a list.
	let icon_left = rect.left() + 10.0;
	for line in 0..3 {
		let y = rect.center().y - 4.0 + line as f32 * 4.0;
		painter.line_segment(
			[egui::pos2(icon_left, y), egui::pos2(icon_left + if line == 2 { 8.0 } else { 12.0 }, y)],
			Stroke::new(1.5, color),
		);
	}
	let text_left = icon_left + 12.0 + 6.0;
	painter.galley(egui::pos2(text_left, rect.center().y - label.size().y / 2.0), label.clone(), color);
	if let Some(galley) = badge {
		let width = galley.size().x.max(8.0) + 10.0;
		let pill = Rect::from_center_size(
			egui::pos2(text_left + label.size().x + 6.0 + width / 2.0, rect.center().y),
			Vec2::new(width, 16.0),
		);
		painter.rect_filled(pill, CornerRadius::same(8), pal.error);
		painter.galley(pill.center() - galley.size() / 2.0, galley, Color32::WHITE);
	}
	if hovered {
		ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
	}
	response
}

fn idle(ui: &mut egui::Ui, pal: &Palette, scanning: bool) {
	status_dot(ui, if scanning { pal.accent } else { pal.success });
	ui.label(RichText::new("Ready").size(12.5).color(pal.text_dim));
}

fn status_dot(ui: &mut egui::Ui, color: Color32) {
	let (rect, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
	ui.painter().circle_filled(rect.center(), 3.5, color);
}

fn running_job(ui: &mut egui::Ui, job: &mut Job) {
	let pal = theme::pal(ui.ctx());
	ui.spacing_mut().item_spacing.x = 10.0;
	if job.waiting() {
		status_dot(ui, pal.warning);
		ui.label(RichText::new("Waiting for confirmation").size(12.5).color(pal.text));
		ui.add(Label::new(theme::mono(&job.title).color(pal.text_dim)).truncate());
		return;
	}
	if job.progress.cancelled() {
		ui.label("Cancelling…");
	} else if job.kind != JobKind::Undo && ui.small_button("Cancel").clicked() {
		job.progress.cancel();
	}
	let total = job.progress.bytes_total.load(std::sync::atomic::Ordering::Relaxed);
	let current = job.progress.current();
	if total == 0 && job.search_archives().is_none() {
		// Still preparing (reading directories, planning): no amount to measure yet, so say what it is doing
		// instead of a frozen 0%.
		busy_bar(ui, 180.0);
		ui.add(Label::new(RichText::new(&job.title).size(12.5).color(pal.text)).truncate());
		let phase = if current.is_empty() { "preparing…".to_owned() } else { format!("{}…", current.trim_end_matches('…')) };
		ui.label(theme::mono(phase).color(pal.text_dim));
		return;
	}
	let fraction = job.fraction();
	progress_bar(ui, fraction, 180.0);
	ui.label(theme::mono(format!("{:>3.0}%", fraction * 100.0)).color(pal.text));
	ui.add(Label::new(RichText::new(&job.title).size(12.5).color(pal.text)).truncate());
	let mut facts = Vec::new();
	let (files_done, files_total) = job.files();
	if let Some((done, total)) = job.search_archives() {
		facts.push(format!("{done}/{total} archives"));
	} else if files_total > 0 {
		facts.push(format!("{files_done}/{files_total} files"));
	}
	facts.push(format!("{}/s", human_bytes(job.rate() as u64)));
	if let Some(eta) = job.eta() {
		facts.push(format!("{} left", human_time(eta)));
	}
	ui.label(theme::mono(facts.join(" · ")).color(pal.text_dim));
	let problems = job.progress.problem_count();
	if problems > 0 {
		ui.label(theme::mono(format!("{problems} problems")).color(pal.warning));
	}
	if !current.is_empty() {
		ui.add(Label::new(theme::mono(current).color(pal.muted())).truncate());
	}
}

/// A bar with a moving segment, for work whose size is not known yet.
fn busy_bar(ui: &mut egui::Ui, width: f32) {
	let pal = theme::pal(ui.ctx());
	let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 6.0), Sense::hover());
	ui.painter().rect_filled(rect, CornerRadius::same(3), pal.surface_hi);
	// Background job polling is too infrequent for the moving segment.
	ui.ctx().request_repaint();
	let phase = ui.input(|i| (i.time * 0.8).fract()) as f32;
	let segment = width * 0.3;
	let x = rect.left() + phase * (width + segment) - segment;
	let bar = Rect::from_min_max(egui::pos2(x.max(rect.left()), rect.top()), egui::pos2((x + segment).min(rect.right()), rect.bottom()));
	if bar.width() > 0.5 {
		ui.painter().rect_filled(bar, CornerRadius::same(3), pal.accent);
	}
}

/// The outcome stays after the log is cleared: it is still what the job did. Only the link to the lines goes, since
/// it would open an empty log.
fn finished_job(ui: &mut egui::Ui, job: &Job, lines_cleared: bool, open_log: &mut bool) {
	let pal = theme::pal(ui.ctx());
	let errors = job.progress.error_count();
	let warnings = job.progress.problem_count() - errors;
	let cancelled = job.cancelled;
	let color = if job.failed || errors > 0 {
		pal.error
	} else if cancelled || warnings > 0 {
		pal.warning
	} else {
		pal.success
	};
	status_dot(ui, color);
	let (status, detail) = if cancelled {
		("Cancelled", &job.title)
	} else if job.failed {
		("Failed", &job.summary)
	} else {
		("Done", &job.summary)
	};
	ui.label(RichText::new(status).size(12.5).strong().color(color));
	ui.add(Label::new(RichText::new(detail).size(12.5).color(pal.text)).truncate())
		.on_hover_text(detail);
	ui.label(theme::mono(human_time(job.duration())).color(pal.muted()));
	if errors > 0 || warnings > 0 {
		let plural = |count: usize, one: &str| if count == 1 { format!("1 {one}") } else { format!("{count} {one}s") };
		let text = match (errors, warnings) {
			(0, w) => plural(w, "warning"),
			(e, 0) => plural(e, "error"),
			(e, w) => format!("{}, {}", plural(e, "error"), plural(w, "warning")),
		};
		if lines_cleared {
			ui.label(theme::mono(text).color(pal.muted())).on_hover_text("Cleared from the log");
		} else if ui.small_button(text).on_hover_text("Show them in the log").clicked() {
			*open_log = true;
		}
	}
}

fn progress_bar(ui: &mut egui::Ui, fraction: f32, width: f32) {
	let pal = theme::pal(ui.ctx());
	let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 6.0), Sense::hover());
	ui.painter().rect_filled(rect, CornerRadius::same(3), pal.surface_hi);
	let filled = rect.width() * fraction.clamp(0.0, 1.0);
	if filled > 0.5 {
		let bar = Rect::from_min_size(rect.min, Vec2::new(filled, rect.height()));
		ui.painter().rect_filled(bar, CornerRadius::same(3), pal.accent);
	}
}
