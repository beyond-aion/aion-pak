//! The work screens: a form each, and the results below it.

use super::{DetailTab, GOTO_LINE, Section, Shell, sheet_color};
use super::log::{LineEvent, LogLine, wrapped_list};
use crate::browse::Archive;
use crate::jobs::{self, JobKind};
use crate::search_view;
use crate::theme;
use egui::{Margin, RichText};
use std::path::PathBuf;

/// Which screen's own list of problems a report shows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Report {
	Verify,
}

/// A whole screen that scrolls when the window is short. Where content goes on past an edge, it fades into the
/// sheet there: cut off hard, the fill of a card ends in a straight edge that reads as a stray line.
pub(super) fn screen_scroll<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
	let output = egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, add);
	let rect = output.inner_rect;
	let offset = output.state.clamped_offset().y;
	let hidden_below = output.content_size.y - offset - rect.height();
	let sheet = sheet_color(&theme::pal(ui.ctx()));
	let fade = |from: f32, to: f32, strength: f32| {
		let clear = sheet.gamma_multiply(0.0);
		let solid = sheet.gamma_multiply(strength);
		let mut mesh = egui::Mesh::default();
		let (top, bottom, top_color, bottom_color) =
			if from < to { (from, to, solid, clear) } else { (to, from, clear, solid) };
		mesh.colored_vertex(egui::pos2(rect.left(), top), top_color);
		mesh.colored_vertex(egui::pos2(rect.right(), top), top_color);
		mesh.colored_vertex(egui::pos2(rect.right(), bottom), bottom_color);
		mesh.colored_vertex(egui::pos2(rect.left(), bottom), bottom_color);
		mesh.add_triangle(0, 1, 2);
		mesh.add_triangle(0, 2, 3);
		ui.painter().add(egui::Shape::mesh(mesh));
	};
	const FADE: f32 = 28.0;
	if offset > 0.5 {
		fade(rect.top(), rect.top() + FADE.min(offset), 1.0);
	}
	if hidden_below > 0.5 {
		fade(rect.bottom(), rect.bottom() - FADE.min(hidden_below), 1.0);
	}
	output.inner
}

impl Shell {
	pub(super) fn screen_header(&self, ui: &mut egui::Ui, section: Section) {
		let pal = theme::pal(ui.ctx());
		ui.label(theme::title(&pal, section.title()));
		let blurb = section.blurb();
		if !blurb.is_empty() {
			ui.add_space(2.0);
			ui.label(theme::note(&pal, blurb));
		}
		ui.add_space(16.0);
	}

	/// A work screen: a header and a form of at most `width`, scrolled when the window is short.
	fn form_screen(&mut self, ui: &mut egui::Ui, section: Section, form: impl FnOnce(&mut Self, &mut egui::Ui)) {
		screen_scroll(ui, |ui| {
			self.screen_header(ui, section);
			ui.set_max_width(ui.available_width().min(820.0));
			form(self, ui);
		});
	}

	pub(super) fn pak_ui(&mut self, ui: &mut egui::Ui) {
		self.form_screen(ui, Section::Pak, |shell, ui| {
			let pal = theme::pal(ui.ctx());
			let busy = shell.busy();
			if shell.pak_form.ui(ui, &pal, busy)
				&& let Some(spec) = shell.pak_form.spec()
			{
				shell.start_job(jobs::pak(spec));
			}
		});
	}

	pub(super) fn convert_ui(&mut self, ui: &mut egui::Ui) {
		self.form_screen(ui, Section::Convert, |shell, ui| {
			let pal = theme::pal(ui.ctx());
			let busy = shell.busy();
			if shell.convert_form.ui(ui, &pal, busy)
				&& let Some(spec) = shell.convert_form.spec()
			{
				shell.start_job(jobs::convert(spec));
			}
		});
	}

	pub(super) fn optimize_ui(&mut self, ui: &mut egui::Ui) {
		let client = self.folder.as_ref().map(|folder| folder.root.clone());
		self.optimize_form.follow_open(client.as_deref());
		self.form_screen(ui, Section::Optimize, |shell, ui| {
			let pal = theme::pal(ui.ctx());
			ui.label(theme::note(
				&pal,
				"The client opens dozens of archives at start and looks every name up in each. Optimize merges the \
				 archives it scans (Data, Levels/Common, Objects, Sounds, Textures, Effects, event, Shaders and each \
				 L10N language) into a few !merged_NNNN.pak volumes, keeping for every name the copy the client would \
				 load. Archives the client opens by name, or that are signed, stay where they are.",
			));
			ui.add_space(10.0);
			let busy = shell.busy();
			if shell.optimize_form.ui(ui, &pal, busy)
				&& let Some(spec) = shell.optimize_form.spec()
			{
				shell.start_job(jobs::optimize(spec));
			}
		});
	}

	pub(super) fn compare_ui(&mut self, ui: &mut egui::Ui) {
		self.screen_header(ui, Section::Compare);
		let open = self.open_in_browse();
		self.compare_form.follow_open(open.as_deref());
		let pal = theme::pal(ui.ctx());
		let busy = self.busy();
		ui.scope(|ui| {
			ui.set_max_width(ui.available_width().min(820.0));
			if self.compare_form.ui(ui, &pal, busy)
				&& let Some((first, second)) = self.compare_form.spec()
			{
				self.compare_view.clear();
				self.start_job(jobs::compare(first, second, self.compare_view.slot.clone()));
			}
		});
		ui.add_space(14.0);
		self.compare_view.ui(ui, &pal);
	}

	pub(super) fn verify_ui(&mut self, ui: &mut egui::Ui) {
		self.screen_header(ui, Section::Verify);
		let pal = theme::pal(ui.ctx());
		let busy = self.busy();
		let open = self.open_in_browse();
		self.verify_form.follow_open(open.as_deref());
		let run = ui
			.scope(|ui| {
				ui.set_max_width(ui.available_width().min(820.0));
				self.verify_form.ui(ui, &pal, busy)
			})
			.inner;
		if run {
			self.start_verify();
		}
		ui.add_space(14.0);
		self.report_ui(ui, Report::Verify);
	}

	/// The problems of the last run of a screen, virtualised so a broken archive of 50 000 entries still scrolls
	/// smoothly. A line that names an entry of the open archive jumps to it in Browse when clicked.
	fn report_ui(&mut self, ui: &mut egui::Ui, report: Report) {
		let pal = theme::pal(ui.ctx());
		let kind = match report {
			Report::Verify => JobKind::Verify,
		};
		let job = self.job.as_ref().filter(|job| job.kind == kind);
		let running = job.is_some_and(|job| !job.finished);
		let lines: &[LogLine] = match report {
			_ if running => &self.job_problems,
			Report::Verify => &self.verify_report,
		};
		// Before the first run and while one runs without problems there is nothing to say; the status bar shows
		// the progress.
		if lines.is_empty() {
			if job.is_some_and(|job| job.finished && !job.failed && !job.cancelled) {
				ui.label(RichText::new("No problems found.").size(13.0).color(pal.success));
			}
			return;
		}
		let errors = lines.iter().filter(|line| line.error).count();
		ui.horizontal(|ui| {
			ui.label(theme::strong(format!("{} problems", lines.len())).color(pal.text));
			if errors > 0 {
				ui.label(theme::mono(format!("{errors} errors")).color(pal.error));
			}
			if lines.len() > errors {
				ui.label(theme::mono(format!("{} warnings", lines.len() - errors)).color(pal.warning));
			}
		});
		ui.add_space(4.0);
		// Problem lines name entries by their name alone; they lead into Browse only when the check ran on the
		// archive open there, or a same-named entry of another archive would be shown.
		let archive = self.archive.as_ref().filter(|archive| self.verified.as_ref() == Some(&archive.path));
		let jump = theme::card(&pal)
			.inner_margin(Margin::same(6))
			.show(ui, |ui| {
				let line = |i: usize| {
					let line = &lines[i];
					let (tag, color) = if line.error { ("error", pal.error) } else { ("warning", pal.warning) };
					(tag.to_owned(), color, line.text.clone(), pal.text)
				};
				let clickable = |i: usize| entry_from_problem(archive, &lines[i].text).is_some();
				let event = wrapped_list(
					ui,
					&mut self.report_wrap,
					(kind as u8, "report"),
					lines.len(),
					&|i| lines[i].rule,
					60.0,
					false,
					&line,
					&clickable,
					None,
				);
				match event {
					Some(LineEvent::Click(i, _)) => entry_from_problem(archive, &lines[i].text),
					_ => None,
				}
			})
			.inner;
		if let Some(index) = jump {
			self.reveal_entry(index);
		}
	}

	pub(super) fn search_ui(&mut self, ui: &mut egui::Ui) {
		self.screen_header(ui, Section::Search);
		let open = self.open_in_browse();
		self.search_form.follow_open(open.as_deref());
		let pal = theme::pal(ui.ctx());
		let busy = self.busy();
		let run = ui
			.scope(|ui| {
				ui.set_max_width(ui.available_width().min(820.0));
				self.search_form.ui(ui, &pal, busy)
			})
			.inner;
		if run
			&& let Some(source) = self.search_form.source.clone()
			&& let Ok(query) = self.search_form.query()
		{
			self.search_view.clear();
			self.search_form.pin();
			let names = self.search_form.name_filters();
			self.start_job(jobs::search(source, query, names, self.search_view.slot.clone()));
		}
		ui.add_space(14.0);
		let running = self.job.as_ref().is_some_and(|job| job.kind == JobKind::Search && !job.finished);
		let action = self.search_view.ui(ui, &pal, running);
		if let Some(search_view::Action::Launch(open)) = &action {
			self.launch_from(ui.ctx(), &open.archive, &open.entry);
		}
		if let Some(search_view::Action::Show(open)) = action {
			let goto_id = egui::Id::unique(GOTO_LINE);
			let goto = open.line.map(|line| (open.archive.clone(), open.entry.clone(), line));
			ui.data_mut(|d| match goto {
				Some(goto) => {
					d.insert_temp(goto_id, goto);
				}
				None => {
					d.remove::<(PathBuf, String, usize)>(goto_id);
				}
			});
			self.detail_tab = DetailTab::Preview;
			self.reveal(ui.ctx(), open.archive, open.entry);
		}
		let finished = self.job.as_ref().filter(|job| job.kind == JobKind::Search && job.finished);
		if let Some(job) = finished
			&& !job.failed
			&& job.summary == "nothing found"
		{
			ui.label(RichText::new("Nothing found.").size(13.0).color(pal.text_dim));
		}
	}
}

/// A problem line reads `archive: entry: what went wrong`; the entry name is in the middle.
fn entry_from_problem(archive: Option<&Archive>, text: &str) -> Option<usize> {
	let archive = archive?;
	let mut parts = text.splitn(3, ": ");
	parts.next()?;
	let name = parts.next()?;
	parts.next()?;
	archive.rows.iter().position(|row| row.name == name)
}
