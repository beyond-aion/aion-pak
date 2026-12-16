//! Review destination conflicts before an extraction starts.
use super::{ExtractDialog, Shell, kind_color};
use crate::icons::{self, Kind};
use crate::jobs::{Decision, Overwrite};
use crate::theme::{self, Palette};
use egui::{Align, Frame, Label, Layout, Margin, Sense, Stroke, Ui, Vec2};
use std::path::Path;

impl Shell {
	pub(super) fn show_extract_dialog(&mut self, ctx: &egui::Context, pal: &Palette) {
		let Some(dialog) = &self.extract_dialog else { return };
		let mut decision = None;
		let frame = Frame::window(&ctx.style_of(ctx.theme()))
			.inner_margin(Margin::same(20))
			.corner_radius(14);
		let response = egui::Modal::new(egui::Id::unique("extraction-dialog"))
			.frame(frame)
			.show(ctx, |ui| {
				ui.set_width(492.0);
				ui.spacing_mut().item_spacing.y = 16.0;
				match dialog {
					ExtractDialog::Replace(q) => {
						let count = q.files.len();
						let title = if count == 1 {
							"This file already exists".to_owned()
						} else {
							format!("{count} files already exist")
						};
						ui.horizontal(|ui| {
							let (icon, _) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::hover());
							ui.painter().circle_filled(
								icon.center(),
								15.0,
								pal.surface.lerp_to_gamma(pal.warning, 0.14),
							);
							ui.painter()
								.circle_stroke(icon.center(), 9.0, Stroke::new(1.6, pal.warning));
							let c = icon.center();
							ui.painter().line_segment(
								[c - egui::vec2(0.0, 5.0), c + egui::vec2(0.0, 1.0)],
								Stroke::new(2.0, pal.warning),
							);
							ui.painter().circle_filled(c + egui::vec2(0.0, 4.0), 1.2, pal.warning);
							ui.add_space(2.0);
							ui.label(theme::title(pal, title));
						});
						ui.push_id(self.job.as_ref().map(|job| job.started), |ui| conflicts(ui, pal, q));
						ui.horizontal(|ui| {
							ui.set_height(34.0);
							ui.label(theme::note(pal, "Skip keeps existing files."));
							ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
								let size = Vec2::new(88.0, 34.0);
								if theme::add_primary(ui, true, theme::primary(pal, "Replace").min_size(size))
									.on_hover_text("Replace all listed files and extract the remaining files")
									.clicked()
								{
									decision = Some(Decision::Replace);
								}
								if ui
									.add(theme::centered_button("Skip").min_size(size))
									.on_hover_text("Keep all listed files and extract only missing files")
									.clicked()
								{
									decision = Some(Decision::Skip);
								}
								if ui.add(theme::centered_button("Cancel").min_size(size)).clicked() {
									decision = Some(Decision::Cancel);
								}
							});
						});
					}
					ExtractDialog::Error(message) => {
						ui.label(theme::title(pal, "Extraction problem"));
						egui::ScrollArea::vertical()
							.max_height(240.0)
							.show(ui, |ui| ui.add(Label::new(message).wrap()));
						ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
							if ui
								.add(theme::centered_button("Close").min_size(Vec2::new(96.0, 34.0)))
								.clicked()
							{
								decision = Some(Decision::Cancel);
							}
						});
					}
				}
			});
		if response.should_close() {
			decision = Some(Decision::Cancel);
		}
		if let Some(choice) = decision
			&& let Some(ExtractDialog::Replace(q)) = self.extract_dialog.take()
		{
			if let Some(job) = &mut self.job {
				job.resume();
			}
			q.respond(choice);
			ctx.request_repaint();
		}
	}
}

fn conflicts(ui: &mut Ui, pal: &Palette, question: &Overwrite) {
	let border = Stroke::new(1.0, pal.border);
	Frame::new()
		.stroke(border)
		.corner_radius(8)
		.fill(pal.bg)
		.show(ui, |ui| {
			ui.spacing_mut().item_spacing.y = 0.0;
			let header = Frame::new()
				.fill(pal.surface_hi)
				.corner_radius(egui::CornerRadius {
					nw: 8,
					ne: 8,
					..Default::default()
				})
				.inner_margin(Margin::symmetric(12, 4))
				.show(ui, |ui| {
					ui.set_width(ui.available_width());
					ui.horizontal(|ui| {
						icons::file_icon(ui, Kind::Folder, pal.accent);
						let path = question.out.display().to_string();
						let label = compact(ui, &path, ui.available_width(), egui::FontId::monospace(12.0));
						ui.add(Label::new(theme::mono(label).color(pal.text)).truncate())
							.on_hover_text(path);
					});
				});
			let rect = header.response.rect;
			ui.painter().hline(rect.x_range(), rect.bottom(), border);
			let height = theme::density(ui.ctx()).row_height() + 8.0;
			let scroll = &mut ui.spacing_mut().scroll;
			scroll.floating_width = 4.0;
			scroll.dormant_handle_opacity = 0.45;
			egui::ScrollArea::vertical()
				.min_scrolled_height(0.0)
				.max_height(height * 6.0)
				.auto_shrink([false, true])
				.show_rows(ui, height, question.files.len(), |ui, range| {
					for path in &question.files[range] {
						file_row(ui, pal, height, path.strip_prefix(&question.out).unwrap_or(path));
					}
				});
		});
}

fn file_row(ui: &mut Ui, pal: &Palette, height: f32, path: &Path) {
	let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
	let mut row = ui.new_child(
		egui::UiBuilder::new()
			.max_rect(rect.shrink2(Vec2::new(12.0, 0.0)))
			.layout(Layout::left_to_right(Align::Center)),
	);
	let name = path.file_name().unwrap_or_default().to_string_lossy();
	let kind = icons::kind_of(&name, false);
	icons::file_icon(&mut row, kind, kind_color(kind, pal));
	let folder = path.parent().filter(|p| !p.as_os_str().is_empty());
	let width = row.available_width() * if folder.is_some() { 0.58 } else { 1.0 };
	let label = compact(&row, &name, width, egui::FontId::monospace(12.0));
	row.allocate_ui(Vec2::new(width, height), |ui| {
		ui.add(
			Label::new(theme::mono(label).color(pal.text))
				.truncate()
				.selectable(false),
		);
	});
	if let Some(folder) = folder {
		row.with_layout(Layout::right_to_left(Align::Center), |ui| {
			let label = compact(
				ui,
				&folder.to_string_lossy(),
				ui.available_width(),
				egui::FontId::proportional(13.0),
			);
			ui.add(Label::new(theme::note(pal, label)).truncate().selectable(false));
		});
	}
	response.on_hover_text(path.display().to_string());
}

/// Preserve extensions and numbered suffixes when several paths share a long prefix.
fn compact(ui: &Ui, text: &str, width: f32, font: egui::FontId) -> String {
	ui.fonts_mut(|fonts| {
		let mut left = 0;
		let mut right = text.len();
		let mut space = width - fonts.glyph_width(&font, '…') - 4.0;
		let mut chars = text.chars();
		while let Some(c) = chars.next_back() {
			space -= fonts.glyph_width(&font, c);
			if space < 0.0 {
				break;
			}
			right -= c.len_utf8();
			let Some(c) = chars.next() else { break };
			space -= fonts.glyph_width(&font, c);
			if space < 0.0 {
				break;
			}
			left += c.len_utf8();
		}
		if left >= right {
			text.to_owned()
		} else {
			format!("{}…{}", &text[..left], &text[right..])
		}
	})
}
