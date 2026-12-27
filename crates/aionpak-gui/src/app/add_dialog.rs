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
				let mut button = |label: &str, primary: bool, enabled: bool, choice| {
					let size = egui::vec2(98.0, 34.0);
					let response = if primary {
						theme::add_primary(ui, enabled, theme::primary(pal, label).min_size(size))
					} else {
						ui.add_enabled(enabled, theme::centered_button(label).min_size(size))
					};
					if response.clicked() {
						action = Some(choice);
					}
				};
				match &dialog.state {
					State::Choose(..) => {
						button("Open", true, true, Action::Open);
						button("Add to archive...", false, true, Action::Review);
					}
					State::Ready(plan) if plan.conflicts().is_empty() => {
						button("Add", true, !self.busy(), Action::Write(false))
					}
					State::Ready(plan) => {
						button("Replace", true, !self.busy(), Action::Write(true));
						button("Skip", false, !self.busy() && plan.new_count() != 0, Action::Write(false));
					}
					_ => {}
				}
				button("Cancel", false, true, Action::Cancel);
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
				self.release_archive();
				self.start_job(jobs::add_files(plan, replace, open));
			}
			_ => {}
		}
	}

	pub(super) fn add_finished(&mut self, ctx: &egui::Context, failed: bool) {
		if failed {
			self.log_open = true;
		}
		let Some((path, key)) = self.adding.take() else { return };
		self.contents.clear();
		if let Some(folder) = &mut self.folder {
			folder.archive_changed(&path);
		}
		if self.loading.is_none() && self.archive.as_ref().is_none_or(|a| a.path == path) {
			self.open_archive(ctx, path, None);
			self.loading.as_mut().unwrap().folder = Some(key);
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn conflicts_highlight_replace_and_skip_needs_a_new_entry() {
		let ctx = egui::Context::default();
		let mut shell = Shell::new(
			&ctx,
			Settings {
				reopen: false,
				..Settings::default()
			},
			None,
		);
		let path = super::super::responsive_tests::fixture("drop-skip", &[("one.txt", b"old")]);
		let dir = path.with_extension("drop");
		std::fs::create_dir_all(&dir).unwrap();
		let source = dir.join("one.txt");
		std::fs::write(&source, b"new").unwrap();
		shell.archive = Some(browse::load(&path).unwrap());
		let plan = Addition::plan(&path, "", std::slice::from_ref(&source), &Progress::default()).unwrap();
		shell.add_dialog = Some(Dialog {
			archive: path.clone(),
			folder: String::new(),
			progress: Arc::default(),
			state: State::Ready(plan),
		});
		let pal = theme::pal(&ctx);
		let mut click = None;
		for frame in 0..5 {
			// Let the modal finish fading in before comparing the button fill.
			let mut input = egui::RawInput {
				time: Some(frame as f64 * 0.3),
				..Default::default()
			};
			if let Some(pos) = click.take() {
				input.events.push(egui::Event::PointerMoved(pos));
				for pressed in [true, false] {
					input.events.push(egui::Event::PointerButton {
						pos,
						button: egui::PointerButton::Primary,
						pressed,
						modifiers: Modifiers::NONE,
					});
				}
			}
			let mut output = ctx.run_ui(input, |_| shell.show_add_dialog(&ctx, &pal));
			output.textures_delta.clear();
			if frame == 3 {
				let center = |label: &str| {
					output
						.shapes
						.iter()
						.find_map(|s| match &s.shape {
							egui::Shape::Text(t) if t.galley.text() == label => Some(t.pos + t.galley.size() * 0.5),
							_ => None,
						})
						.unwrap()
				};
				let replace = center("Replace");
				assert!(output.shapes.iter().any(|s| matches!(&s.shape,
					egui::Shape::Rect(r) if r.rect.contains(replace) && r.fill == pal.accent)));
				click = Some(center("Skip"));
			}
		}
		assert!(shell.add_dialog.is_some());
		assert!(!shell.busy());
		drop(shell);
		std::fs::remove_file(source).unwrap();
		std::fs::remove_dir(dir).unwrap();
		std::fs::remove_file(path).unwrap();
	}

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
