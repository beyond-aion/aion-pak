//! A dropped archive or folder can be opened or stored inside the current archive.
use super::*;
use aionpak_commons::{ops::Addition, progress::Progress};

pub(super) struct Dialog {
	archive: PathBuf,
	folder: String,
	progress: Arc<Progress>,
	state: State,
}

enum State {
	Idle,
	Checking(Receiver<State>),
	Choose(Vec<PathBuf>, PathBuf),
	Ready(Addition),
	Error(String),
}

impl Drop for Dialog {
	fn drop(&mut self) {
		self.progress.cancel();
	}
}

impl Dialog {
	fn check(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>, offer_open: bool) {
		let archive = self.archive.clone();
		let folder = self.folder.clone();
		let progress = self.progress.clone();
		let ctx = ctx.clone();
		let (tx, rx) = std::sync::mpsc::channel();
		self.state = State::Checking(rx);
		std::thread::spawn(move || {
			let result =
				if offer_open && let Some(path) = paths.iter().find(|p| folder::is_pak(p) || p.is_dir()).cloned() {
					State::Choose(paths, path)
				} else {
					match Addition::plan(&archive, &folder, &paths, &progress) {
						Ok(plan) => State::Ready(plan),
						Err(e) => State::Error(e.to_string()),
					}
				};
			if tx.send(result).is_ok() {
				ctx.request_repaint();
			}
		});
	}
}

enum Action {
	Open,
	Review,
	Write(bool),
	Cancel,
}

impl Shell {
	pub(super) fn offer_add(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>) {
		let mut dialog = Dialog {
			archive: self.archive.as_ref().unwrap().path.clone(),
			folder: self.folder_names.join("/"),
			progress: Arc::default(),
			state: State::Idle,
		};
		dialog.check(ctx, paths, true);
		self.add_dialog = Some(dialog);
	}

	pub(super) fn show_add_dialog(&mut self, ctx: &egui::Context, pal: &Palette) {
		if self.extract_dialog.is_some() {
			return;
		}
		let Some(mut dialog) = self.add_dialog.take() else {
			return;
		};
		if self.archive.as_ref().is_none_or(|a| a.path != dialog.archive) || self.loading.is_some() {
			return;
		}
		if let State::Checking(rx) = &dialog.state {
			match rx.try_recv() {
				Ok(state) => dialog.state = state,
				Err(TryRecvError::Disconnected) => dialog.state = State::Error("File scan stopped".into()),
				Err(TryRecvError::Empty) => {}
			}
		}
		let mut action = None;
		let response = egui::Modal::new(egui::Id::unique("add-files")).show(ctx, |ui| {
			ui.set_width(460.0);
			ui.spacing_mut().item_spacing.y = 12.0;
			let title = match dialog.state {
				State::Choose(..) => "Open or add?",
				State::Idle | State::Checking(_) => "Checking files...",
				State::Ready(_) => "Add files to archive?",
				State::Error(_) => "Cannot add files",
			};
			ui.label(theme::title(pal, title));
			ui.add(egui::Label::new(format!("Destination: {} / {}", dialog.archive.display(), dialog.folder)).wrap());
			match &dialog.state {
				State::Idle | State::Checking(_) => {
					ui.spinner();
				}
				State::Choose(paths, path) => {
					ui.add(
						egui::Label::new(format!(
							"Open {} or add all dropped items ({}) to this archive?",
							path.display(),
							paths.len()
						))
						.wrap(),
					);
				}
				State::Error(message) => {
					ui.add(egui::Label::new(message).wrap());
				}
				State::Ready(plan) => {
					let conflicts = plan.conflicts();
					ui.label(format!(
						"New entries: {}     Already in archive: {}",
						plan.new_count(),
						conflicts.len()
					));
					if !conflicts.is_empty() {
						egui::ScrollArea::vertical().max_height(150.0).show_rows(
							ui,
							ui.text_style_height(&egui::TextStyle::Body),
							conflicts.len(),
							|ui, rows| {
								for i in rows {
									ui.add(egui::Label::new(&conflicts[i]).truncate())
										.on_hover_text(&conflicts[i]);
								}
							},
						);
					}
					ui.label(theme::note(
						pal,
						"Replaced XML and HTML keep their archive format. New files are stored as supplied. The first backup is kept as .pak.bak.",
					));
					if self.busy() {
						ui.label("Wait for the current job to finish.");
					}
				}
			}
			ui.horizontal(|ui| {
				let mut button = |label: &str, enabled: bool, choice| {
					if ui
						.add_enabled(enabled, theme::centered_button(label).min_size(egui::vec2(98.0, 34.0)))
						.clicked()
					{
						action = Some(choice);
					}
				};
				match &dialog.state {
					State::Choose(..) => {
						button("Open", true, Action::Open);
						button("Add to archive...", true, Action::Review);
					}
					State::Ready(plan) if plan.conflicts().is_empty() => {
						button("Add", !self.busy(), Action::Write(false))
					}
					State::Ready(_) => {
						button("Replace", !self.busy(), Action::Write(true));
						button("Skip", !self.busy(), Action::Write(false));
					}
					_ => {}
				}
				button("Cancel", true, Action::Cancel);
			});
		});
		if response.should_close() {
			return;
		}
		let Some(action) = action else {
			self.add_dialog = Some(dialog);
			return;
		};
		match (action, std::mem::replace(&mut dialog.state, State::Idle)) {
			(Action::Open, State::Choose(_, path)) => self.open(ctx, path),
			(Action::Review, State::Choose(paths, _)) => {
				dialog.check(ctx, paths, false);
				self.add_dialog = Some(dialog);
			}
			(Action::Write(replace), State::Ready(plan)) if replace || plan.new_count() != 0 => {
				let open = Arc::downgrade(&self.archive.as_ref().unwrap().reader);
				self.adding = Some((dialog.archive.clone(), self.folder_key.clone()));
				self.close_archive();
				self.start_job(jobs::add_files(plan, replace, open));
			}
			_ => {}
		}
	}

	pub(super) fn add_finished(&mut self, ctx: &egui::Context, failed: bool) {
		let Some((path, key)) = self.adding.take() else { return };
		if failed {
			self.log_open = true;
		}
		self.contents.clear();
		if let Some(folder) = &mut self.folder {
			folder.archive_changed(&path);
		}
		if self.loading.is_none()
			&& self.archive.as_ref().is_none_or(|a| a.path == path)
			&& self.section == Section::Browse
		{
			self.open_archive(ctx, path, None);
			self.loading.as_mut().unwrap().folder = Some(key);
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn only_an_open_archive_offers_to_add_and_openable_items_get_a_choice() {
		let ctx = egui::Context::default();
		let mut shell = Shell::new(
			&ctx,
			Settings {
				reopen: false,
				..Settings::default()
			},
			None,
		);
		let path = super::super::responsive_tests::fixture("drop-target", &[("Data/one", b"1")]);
		shell.section = Section::Browse;
		shell.archive = Some(browse::load(&path).unwrap());
		shell.set_folder("data/".into());
		let source = path.with_extension("txt");
		std::fs::write(&source, b"hello").unwrap();
		for input in [path.clone(), std::env::temp_dir(), source.clone()] {
			shell.take_dropped(&ctx, vec![input.clone()]);
			assert!(shell.resolving.is_empty());
			let dialog = shell.add_dialog.take().unwrap();
			assert_eq!(dialog.folder, "Data");
			let State::Checking(rx) = &dialog.state else { panic!() };
			let state = rx.recv_timeout(Duration::from_secs(5)).unwrap();
			if input == source {
				assert!(matches!(state, State::Ready(plan) if plan.new_count() == 1));
			} else {
				assert!(matches!(state, State::Choose(_, p) if p == input));
			}
		}
		drop(shell);
		std::fs::remove_file(source).unwrap();
		std::fs::remove_file(path).unwrap();
	}
}
