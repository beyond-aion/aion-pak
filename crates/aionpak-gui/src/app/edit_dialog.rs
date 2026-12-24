//! Asks whether a file saved in an editor should go back into its archive.
use super::Shell;
use crate::theme::{self, Palette};
use crate::{edit, jobs};
use egui::{Align, Frame, Label, Layout, Margin, Vec2};
use std::sync::Arc;

enum Answer {
	Update,
	Leave,
	Discard,
	Close,
}

impl Shell {
	pub(super) fn edit_dialog_open(&self) -> bool {
		self.edits.problem.is_some() || self.edits.asking().is_some()
	}

	pub(super) fn show_edit_dialog(&mut self, ctx: &egui::Context, pal: &Palette) {
		// One question at a time.
		if self.extract_dialog.is_some() || !self.edit_dialog_open() {
			return;
		}
		let busy = self.busy();
		let mut answer = None;
		let size = Vec2::new(96.0, 34.0);
		let frame = Frame::window(&ctx.style_of(ctx.theme()))
			.inner_margin(Margin::same(20))
			.corner_radius(14);
		let response = egui::Modal::new(egui::Id::unique("edit-dialog")).frame(frame).show(ctx, |ui| {
			ui.set_width(440.0);
			ui.spacing_mut().item_spacing.y = 14.0;
			if let Some(problem) = &self.edits.problem {
				ui.label(theme::title(pal, "The archive was not updated"));
				ui.add(Label::new(problem).wrap());
				ui.label(theme::note(pal, "Your edit is still in the editor's file. Correct it and save again."));
				ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
					if ui.add(theme::centered_button("Close").min_size(size)).clicked() {
						answer = Some(Answer::Close);
					}
				});
			} else if let Some(origin) = self.edits.asking() {
				ui.label(theme::title(pal, format!("Update {}?", origin.file_name())));
				let text = format!("The file was saved in the editor. Write it back into {}?", origin.archive_name());
				ui.add(Label::new(text).wrap());
				ui.label(theme::note(pal, "The archive as it was before its first edit is kept beside it as .bak."));
				ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
					if theme::add_primary(ui, !busy, theme::primary(pal, "Update").min_size(size))
						.on_disabled_hover_text("Another job is running")
						.clicked()
					{
						answer = Some(Answer::Update);
					}
					if ui.add(theme::centered_button("Not now").min_size(size)).clicked() {
						answer = Some(Answer::Leave);
					}
					ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
						if ui
							.add(theme::centered_button("Discard").min_size(size))
							.on_hover_text("Throw the edit away: opened again, the file is the one in the archive")
							.clicked()
						{
							answer = Some(Answer::Discard);
						}
					});
				});
			}
		});
		if answer.is_none() && response.should_close() {
			answer = Some(if self.edits.problem.is_some() { Answer::Close } else { Answer::Leave });
		}
		match answer {
			Some(Answer::Update) => {
				if let Some(update) = self.edits.accept() {
					self.update_archive(update);
				}
			}
			Some(Answer::Leave) => self.edits.decline(),
			Some(Answer::Discard) => self.edits.discard(),
			Some(Answer::Close) => self.edits.problem = None,
			None => {}
		}
	}

	fn update_archive(&mut self, update: edit::Update) {
		let mut open = None;
		// Windows does not replace a file that is mapped, so Browse lets go of it; `edit_saved` opens it again.
		if cfg!(windows)
			&& let Some(archive) = self.archive.as_ref().filter(|a| a.path == update.origin.archive)
		{
			open = Some(Arc::downgrade(&archive.reader));
			self.reopen_edited = true;
		}
		if open.is_some() {
			self.close_archive();
		}
		self.start_job(jobs::update_entry(update, open));
	}

	/// The update is done: Browse shows the archive as it is now, at the edited file.
	pub(super) fn edit_saved(&mut self, ctx: &egui::Context, error: Option<String>) {
		let changed = error.is_none();
		let closed = std::mem::take(&mut self.reopen_edited);
		let Some(origin) = self.edits.finish(error) else {
			return;
		};
		if changed {
			// The folder table and the list beside it still have the old sizes.
			self.contents.clear();
			if let Some(folder) = &mut self.folder {
				folder.archive_changed(&origin.archive);
			}
		}
		let shown = self.archive.as_ref().is_some_and(|a| a.path == origin.archive);
		// Something else opened meanwhile stays.
		let empty = self.archive.is_none() && self.loading.is_none();
		if (changed && shown) || (closed && empty) {
			let back = (self.section, self.filter.clone());
			self.open_archive(ctx, origin.archive.clone(), Some(origin.name.clone()));
			self.reload = Some(back);
		}
	}
}
