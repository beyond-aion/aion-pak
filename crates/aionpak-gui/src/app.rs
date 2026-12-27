//! The shell: its state, input, jobs and the layout of the window. The parts of the window are in `app/`.

mod add_dialog;
mod contents;
mod details;
mod edit_dialog;
mod extract_dialog;
mod frame;
mod log;
mod pages;
mod screens;
mod selection;
mod status;
mod table;
mod workspace;
#[cfg(test)]
mod responsive_tests;

pub(crate) use details::{OPEN_EDIT, OPEN_EDIT_HINT};
use details::EntryChoice;
use frame::{drop_overlay, resize_handles, window_border};
use log::{LogLine, WrapCache, relative};
use selection::{Totals, expand};
use table::{Col, Pick, sort_items};

use crate::browse::{self, Archive};
use crate::clock;
use crate::compare_view;
use crate::dialog;
use crate::dnd;
use crate::edit;
use crate::folder::{self, FolderView};
use crate::forms;
use crate::icons::Glyph;
use crate::jobs::{self, Job, JobEvent, JobKind};
use crate::open;
use crate::preview;
use crate::search_view;
use crate::settings::Settings;
use crate::theme::{self, Palette, Theme};
use egui::{Align, Color32, CornerRadius, Frame, Key, Margin, Modifiers, Stroke};
use std::collections::{BTreeSet, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
	Browse,
	Search,
	Pak,
	Convert,
	Verify,
	Compare,
	Optimize,
	Help,
	Settings,
	About,
}

impl Section {
	/// The work screens, at the top of the rail.
	const MAIN: [Section; 7] = [
		Section::Browse,
		Section::Search,
		Section::Pak,
		Section::Convert,
		Section::Verify,
		Section::Compare,
		Section::Optimize,
	];
	/// Everything about the app itself, at the bottom of the rail.
	const FOOTER: [Section; 3] = [Section::Help, Section::Settings, Section::About];

	fn title(self) -> &'static str {
		match self {
			Section::Browse => "Browse",
			Section::Search => "Search",
			Section::Pak => "Pack",
			Section::Convert => "Convert",
			Section::Verify => "Verify",
			Section::Compare => "Compare",
			Section::Optimize => "Optimize",
			Section::Help => "Help",
			Section::Settings => "Settings",
			Section::About => "About",
		}
	}

	fn glyph(self) -> Glyph {
		match self {
			Section::Browse => Glyph::Browse,
			Section::Search => Glyph::Search,
			Section::Pak => Glyph::Pack,
			Section::Convert => Glyph::Convert,
			Section::Verify => Glyph::Verify,
			Section::Compare => Glyph::Compare,
			Section::Optimize => Glyph::Optimize,
			Section::Help => Glyph::Help,
			Section::Settings => Glyph::Settings,
			Section::About => Glyph::About,
		}
	}

	fn blurb(self) -> &'static str {
		match self {
			Section::Search => "Find text inside the files of an archive, or of every archive of a client, without extracting them.",
			Section::Pak => "Build an archive from a folder. Files you did not change keep their compressed data, so it is quick.",
			Section::Convert => "Turn loose XML and HTML files into readable text, or back into a form the client reads.",
			Section::Verify => "Make sure every file in an archive reads back intact, the way the client reads it.",
			Section::Compare => "Check that two archives, or two client folders, hold the same files.",
			Section::Optimize => {
				"Merge the archives the client scans at start into a few large volumes, so the game starts faster."
			}
			Section::Help => "What each screen does, and the same commands for the terminal.",
			Section::Browse | Section::Settings | Section::About => "",
		}
	}
}

/// What the details pane shows for the selected entry.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DetailTab {
	Preview,
	Metadata,
	Hex,
}

/// One row of the archive table: the way up, a folder, or an entry.
#[derive(Clone)]
enum Item {
	Up,
	Folder(browse::Folder),
	Entry(usize),
}

impl Item {
	fn matches(&self, key: &RowKey) -> bool {
		match (self, key) {
			(Item::Folder(folder), RowKey::Folder(path)) => &folder.key == path,
			(Item::Entry(i), RowKey::Entry(j)) => i == j,
			_ => false,
		}
	}

	fn key(&self) -> Option<RowKey> {
		match self {
			Item::Up => None,
			Item::Folder(folder) => Some(RowKey::Folder(folder.key.clone())),
			Item::Entry(index) => Some(RowKey::Entry(*index)),
		}
	}
}

/// What can be selected in the archive table: a folder, by its key, or an entry, by its index.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum RowKey {
	Folder(String),
	Entry(usize),
}

enum ExtractDialog {
	Replace(jobs::Overwrite),
	Error(String),
}

struct Opening {
	destination: folder::Destination,
	reveal: Option<String>,
}

struct Loading {
	folder: Option<String>,
	path: PathBuf,
	reveal: Option<String>,
	receiver: Receiver<Result<Archive, String>>,
}

/// Temp data key of the line Search asks the text preview to scroll to.
const GOTO_LINE: &str = "search-goto-line";

pub struct Shell {
	/// A move or resize of the window was handed to the system: the button is released while the system holds the
	/// pointer, so the app never hears of it (KDE) and would treat the pointer as still down, with no hover anywhere.
	handed_drag: bool,
	/// The same for a drag of files out of the window.
	dragged_out: bool,
	/// Drags files out of the window; `None` where the system offers no way.
	dnd: Option<dnd::Bridge>,
	/// Files are held over the window, as far as `dnd` has told.
	dnd_hover: bool,
	edits: edit::Edits,
	/// Browse closed the archive for an update and has to open it again.
	reopen_edited: bool,
	add_dialog: Option<add_dialog::Dialog>,
	adding: Option<(PathBuf, String)>,
	/// What to go back to once an updated archive has loaded again: the screen and the filter.
	reload: Option<(Section, String)>,
	settings: Settings,
	writes: crate::worker::Latest,
	launcher: open::Launcher,
	section: Section,
	/// Resolved light/dark of the system, to notice when "System" should re-apply.
	system_dark: bool,
	rail_open: bool,
	details_open: bool,
	archive: Option<Archive>,
	folder: Option<FolderView>,
	contents: contents::Contents,
	open_error: Option<String>,
	loading: Option<Loading>,
	resolving: Vec<Receiver<Option<Opening>>>,
	recent: folder::Recent,
	filter: String,
	/// The folder of the open archive being shown: its key, empty for the top, and its names for the breadcrumb.
	folder_key: String,
	folder_names: Vec<String>,
	/// The rows of the archive table: the current folder, or the matches of the filter across the archive.
	items: Vec<Item>,
	shown_totals: Totals,
	selected_totals: Totals,
	/// The column the archive table is sorted by, and whether downwards; `None` keeps the archive's order.
	sort: Option<(Col, bool)>,
	/// A row to scroll into view on the next frame: one the arrow keys moved to, just enough to show it, or one
	/// revealed from Search or the log, to the middle.
	scroll_to: Option<(usize, Option<Align>)>,
	/// The row the details pane is about, and everything selected.
	focus: Option<RowKey>,
	selection: BTreeSet<RowKey>,
	preview: preview::Pane,
	detail_tab: DetailTab,
	/// The job the user started: one at a time, shown in the status bar.
	job: Option<Job>,
	extract_dialog: Option<ExtractDialog>,
	/// Background reading of the XML forms of the open archive. Separate from `job`, so starting real work
	/// does not stop it and leave the FORM column half empty.
	form_scan: Option<Job>,
	log: VecDeque<LogLine>,
	log_errors: usize,
	/// Lines of the log picked for copying, by index, and where a Shift range starts.
	log_selected: BTreeSet<usize>,
	log_anchor: Option<usize>,
	log_open: bool,
	/// Wrapped heights of the log's lines and of the report's, measured once.
	log_wrap: WrapCache,
	report_wrap: WrapCache,
	/// The problems of the job that is running or just finished.
	job_problems: Vec<LogLine>,
	/// The log was cleared since that job started: its warnings and errors are no longer there to show.
	job_lines_cleared: bool,
	verify_report: Vec<LogLine>,
	compare_view: compare_view::CompareView,
	search_form: forms::SearchForm,
	search_view: search_view::SearchView,
	extract_bar: forms::ExtractBar,
	/// An extraction that waits for its destination to be picked.
	wants_out: Option<Extraction>,
	pak_form: forms::PakForm,
	convert_form: forms::ConvertForm,
	compare_form: forms::CompareForm,
	optimize_form: forms::OptimizeForm,
	verify_form: forms::VerifyForm,
	/// What the last check ran on, so a problem line jumps into Browse only when that is the open archive.
	verified: Option<PathBuf>,
	last_window_save: Instant,
}

/// What to extract, with the place it was asked for: another archive or folder opened meanwhile drops it.
enum Extraction {
	Archive(PathBuf, Option<HashSet<String>>),
	Folder(PathBuf, Option<Vec<PathBuf>>),
}

fn open_id() -> egui::Id {
	egui::Id::unique("open-dialog")
}

fn destination_id() -> egui::Id {
	egui::Id::unique("destination-dialog")
}

impl Shell {
	pub fn new(ctx: &egui::Context, settings: Settings, path: Option<PathBuf>) -> Self {
		let pane_open = settings.pane_open;
		theme::install(ctx, &settings.look);
		crate::audio::set_volume(settings.volume);
		let mut shell = Shell {
			handed_drag: false,
			dragged_out: false,
			dnd: None,
			dnd_hover: false,
			edits: edit::Edits::default(),
			reopen_edited: false,
			add_dialog: None,
			adding: None,
			reload: None,
			wants_out: None,
			extract_bar: forms::ExtractBar::new(settings.out.clone()),
			settings,
			writes: crate::worker::Latest::flushing(),
			launcher: open::Launcher::new(ctx.clone()),
			section: Section::Browse,
			system_dark: ctx.theme() == egui::Theme::Dark,
			rail_open: true,
			details_open: pane_open,
			archive: None,
			folder: None,
			contents: contents::Contents::default(),
			open_error: None,
			loading: None,
			resolving: Vec::new(),
			recent: Default::default(),
			filter: String::new(),
			folder_key: String::new(),
			folder_names: Vec::new(),
			items: Vec::new(),
			shown_totals: Totals::default(),
			selected_totals: Totals::default(),
			sort: None,
			scroll_to: None,
			focus: None,
			selection: BTreeSet::new(),
			preview: Default::default(),
			detail_tab: DetailTab::Preview,
			job: None,
			extract_dialog: None,
			form_scan: None,
			log: VecDeque::new(),
			log_errors: 0,
			log_selected: BTreeSet::new(),
			log_anchor: None,
			log_open: false,
			log_wrap: WrapCache::default(),
			report_wrap: WrapCache::default(),
			job_problems: Vec::new(),
			job_lines_cleared: false,
			verify_report: Vec::new(),
			compare_view: compare_view::CompareView::default(),
			search_form: forms::SearchForm::default(),
			search_view: search_view::SearchView::default(),
			pak_form: forms::PakForm::default(),
			convert_form: forms::ConvertForm::default(),
			compare_form: forms::CompareForm::default(),
			optimize_form: forms::OptimizeForm::default(),
			verify_form: forms::VerifyForm::default(),
			verified: None,
			// Dated in the past so the first frame records where the window is.
			last_window_save: Instant::now() - Duration::from_secs(5),
		};
		match path {
			Some(path) => shell.open(ctx, path),
			None if shell.settings.reopen => shell.reopen_last(ctx),
			None => {}
		}
		#[cfg(debug_assertions)]
		shell.debug_setup(ctx);
		shell
	}

	pub fn with_dnd(mut self, dnd: Option<dnd::Bridge>) -> Self {
		self.dnd = dnd;
		self
	}

	/// Debug builds only: start on a given screen, so screenshots of every screen can be taken without input.
	/// `AIONPAK_DEBUG=section[,filter[,row]]`, e.g. `browse,*gray*,3` or `settings`.
	#[cfg(debug_assertions)]
	fn debug_setup(&mut self, ctx: &egui::Context) {
		let Ok(spec) = std::env::var("AIONPAK_DEBUG") else {
			return;
		};
		let mut parts = spec.split(',');
		let wanted = parts.next().unwrap_or_default();
		if let Some(section) = Section::MAIN
			.into_iter()
			.chain(Section::FOOTER)
			.find(|section| section.title().eq_ignore_ascii_case(wanted))
		{
			self.section = section;
		}
		if wanted == "log" {
			self.log_open = true;
		}
		if wanted == "folded" {
			self.rail_open = false;
		}
		// `verify=<folder>`: check a folder and show the log, to see long problem lines.
		if let Some(folder) = wanted.strip_prefix("verify=") {
			self.verify_form.source = Some(PathBuf::from(folder));
			self.section = Section::Verify;
			self.log_open = true;
			self.start_verify();
		}
		let filter = parts.next().unwrap_or_default().to_owned();
		let row = parts.next().and_then(|row| row.parse::<usize>().ok());
		// The archive loads on a thread; wait for it here, it is a debug aid.
		while self.loading.is_some() || !self.resolving.is_empty() {
			self.poll(ctx);
			std::thread::sleep(Duration::from_millis(20));
		}
		self.filter = filter;
		self.refilter();
		if let Some(index) = row.filter(|row| *row < self.items.len()) {
			self.pick_row(Pick { index, ctrl: false, shift: false });
		}
		ctx.request_repaint();
	}

	/// Opens what was open when the app last closed: the last archive or folder, and the archive inside that
	/// folder if one was open. Nothing when it is gone, so the start screen shows instead.
	fn reopen_last(&mut self, ctx: &egui::Context) {
		if let Some(path) = self.settings.recent.first() {
			self.resolve(
				ctx,
				folder::Request::Restore(path.clone(), self.settings.last_archive.clone()),
				None,
			);
		}
	}

	fn open(&mut self, ctx: &egui::Context, path: PathBuf) {
		self.resolve(ctx, folder::Request::Open(path), None);
	}

	fn resolve(&mut self, ctx: &egui::Context, request: folder::Request, reveal: Option<String>) {
		// A drop may contain nothing we can open. It supersedes earlier requests only once validated.
		if !matches!(request, folder::Request::Drop(_)) {
			self.resolving.clear();
			self.loading = None;
		}
		let (send, receive) = std::sync::mpsc::channel();
		self.resolving.push(receive);
		let ctx = ctx.clone();
		std::thread::spawn(move || {
			let target = request.resolve().map(|destination| Opening { destination, reveal });
			if send.send(target).is_ok() {
				ctx.request_repaint();
			}
		});
	}

	fn resolved(&mut self) -> Option<Opening> {
		for i in (0..self.resolving.len()).rev() {
			match self.resolving[i].try_recv() {
				Ok(Some(target)) => {
					self.resolving.drain(..=i);
					return Some(target);
				}
				Err(TryRecvError::Empty) => {}
				_ => {
					self.resolving.remove(i);
				}
			}
		}
		None
	}

	fn navigate(&mut self, ctx: &egui::Context, target: Opening) {
		self.section = Section::Browse;
		self.close_archive();
		self.open_error = None;
		match target.destination {
			folder::Destination::Archive(path, root) => {
				self.folder = Some(FolderView::open(ctx, root, Some(&path)));
				self.remember(&path);
				self.open_archive(ctx, path, target.reveal);
			}
			folder::Destination::Folder(path, archive) => {
				self.log_line(false, format!("opened folder {}", path.display()));
				self.remember(&path);
				self.contents = contents::Contents::default();
				self.folder = Some(FolderView::open(ctx, path, archive.as_deref()));
				if let Some(path) = archive {
					self.open_archive(ctx, path, None);
				}
			}
		}
	}

	fn open_archive(&mut self, ctx: &egui::Context, path: PathBuf, reveal: Option<String>) {
		crate::last_browse(&path, None);
		self.stop_form_scan();
		self.reload = None;
		let (sender, receiver) = std::sync::mpsc::channel();
		let worker_ctx = ctx.clone();
		let worker_path = path.clone();
		std::thread::spawn(move || {
			let _ = sender.send(browse::load(&worker_path));
			worker_ctx.request_repaint();
		});
		self.loading = Some(Loading { path, reveal, receiver, folder: None });
		self.open_error = None;
	}

	fn release_archive(&mut self) {
		self.stop_form_scan();
		self.archive = None;
		self.contents.clear();
		self.loading = None;
		self.clear_selection();
		self.filter.clear();
		self.folder_key.clear();
		self.folder_names.clear();
		self.items = Vec::new();
	}

	fn close_archive(&mut self) {
		self.release_archive();
		self.forget_archive();
	}

	fn forget_archive(&mut self) {
		self.adding = None;
		if self.settings.last_archive.take().is_some() {
			self.save_settings();
		}
	}

	fn save_settings(&self) {
		let settings = self.settings.clone();
		self.writes.submit(move || settings.save());
	}

	fn remember(&mut self, path: &Path) {
		self.settings.remember(path);
		self.recent.retain(&self.settings.recent);
		self.save_settings();
	}

	/// The preview's slider sets the volume; it is stored once the button is let go, not on every step of a drag.
	fn save_volume(&mut self, ctx: &egui::Context) {
		let volume = crate::audio::volume();
		if volume != self.settings.volume && !ctx.input(|i| i.pointer.any_down()) {
			self.settings.volume = volume;
			self.save_settings();
		}
	}

	fn forget_recent(&mut self, path: &Path) {
		self.settings.recent.retain(|known| known != path);
		self.save_settings();
	}

	fn stop_form_scan(&mut self) {
		if let Some(scan) = self.form_scan.take() {
			scan.progress.cancel();
		}
	}

	fn searching(&self) -> bool {
		!self.filter.trim().is_empty()
	}

	/// Rebuilds the table: the current folder, or with a filter, the matching files anywhere in the archive.
	fn refilter(&mut self) {
		let searching = self.searching();
		let Some(archive) = &self.archive else {
			self.items = Vec::new();
			return;
		};
		self.items = if searching {
			browse::filter(&archive.rows, &self.filter)
				.into_iter()
				.filter(|index| !archive.rows[*index].is_dir)
				.map(Item::Entry)
				.collect()
		} else {
			let mut items = Vec::new();
			if !self.folder_key.is_empty() || self.folder.is_some() {
				items.push(Item::Up);
			}
			let (folders, files) = browse::listing(&archive.rows, &self.folder_key);
			items.extend(folders.into_iter().map(Item::Folder));
			items.extend(files.into_iter().map(Item::Entry));
			items
		};
		self.shown_totals = Totals::shown(archive, &self.items);
		if let Some((col, descending)) = self.sort {
			sort_items(&mut self.items, archive, col, descending);
		}
	}

	/// Shows another folder of the open archive.
	fn set_folder(&mut self, key: String) {
		if let Some(archive) = &self.archive {
			self.folder_names = browse::folder_names(&archive.rows, &key);
		}
		self.folder_key = key;
		self.clear_selection();
		self.refilter();
	}

	/// One folder up inside the archive, or back to the client folder from its top.
	fn go_up(&mut self) {
		self.resolving.clear();
		if self.folder_key.is_empty() {
			if self.folder.is_some() {
				self.close_archive();
			}
			return;
		}
		let parent = self
			.folder_key
			.trim_end_matches('/')
			.rsplit_once('/')
			.map(|(parent, _)| format!("{parent}/"))
			.unwrap_or_default();
		self.set_folder(parent);
	}

	fn clear_selection(&mut self) {
		self.focus = None;
		self.selection.clear();
		self.preview.clear();
	}

	fn open_entry(&mut self, ctx: &egui::Context, index: usize, choice: EntryChoice) {
		if let Some(archive) = &self.archive && index < archive.rows.len() {
			let reader = Arc::clone(&archive.reader);
			match choice {
				EntryChoice::Open => self.edits.open(ctx, &self.launcher, &archive.path, move || Ok((reader, index))),
				EntryChoice::Stored => self.launcher.submit(move || {
					let entry = &reader.entries()[index];
					open::launch(&reader, entry, &entry.name_lossy())
				}),
			}
		}
	}

	/// Drags the row at `position` out of the window, or the whole selection when the row is part of it.
	fn drag_out(&mut self, position: usize) {
		let (Some(bridge), Some(archive)) = (&self.dnd, &self.archive) else {
			return;
		};
		let Some(key) = self.items.get(position).and_then(Item::key) else {
			return;
		};
		let entries = archive.reader.entries();
		let (mut items, mut taken) = (Vec::new(), HashSet::new());
		let mut add = |(index, depth): (usize, Option<usize>)| {
			let skip = depth.unwrap_or_else(|| archive.rows[index].path.matches('/').count());
			dnd::add(&mut items, &mut taken, index, &entries[index].name, skip);
		};
		if self.selection.contains(&key) {
			expand(archive, self.selection.iter()).for_each(&mut add);
		} else {
			expand(archive, std::iter::once(&key)).for_each(add);
		}
		if items.is_empty() {
			return;
		}
		let result = bridge.start(dnd::Selection {
			reader: Arc::clone(&archive.reader),
			items,
			decode: self.extract_bar.encoding(),
		});
		self.handed_drag = true;
		self.dragged_out = true;
		if let Err(error) = result {
			self.log_line(true, format!("drag: {error}"));
		}
	}

	fn poll_dnd(&mut self, ctx: &egui::Context) {
		let events = self.dnd.as_mut().map(dnd::Bridge::poll).unwrap_or_default();
		for event in events {
			match event {
				dnd::Event::Hover(over) => {
					self.dnd_hover = over;
					ctx.request_repaint();
				}
				dnd::Event::Dropped(paths) => {
					if self.extract_dialog.is_none() && !self.edit_dialog_open() && self.add_dialog.is_none() {
						self.take_dropped(ctx, paths);
					}
				}
				dnd::Event::Failed(error) => {
					self.log_line(true, format!("drag: {error}"));
				}
			}
		}
	}

	fn start_verify(&mut self) {
		let deep = self.verify_form.deep;
		let Some(path) = self.verify_form.source.clone() else {
			return;
		};
		// The open archive is checked from the reader Browse already has, with its short name in the problems,
		// which is what lets a problem line jump to its entry.
		let job = match &self.archive {
			Some(archive) if archive.path == path => {
				jobs::verify_archive(Arc::clone(&archive.reader), archive.file_name(), deep)
			}
			_ => jobs::verify_path(path.clone(), deep),
		};
		self.verified = Some(path);
		self.start_job(job);
	}

	/// What Browse shows, for the screens that work on it: the open archive, else the folder it is in (the
	/// folder being browsed, not only its root.
	fn open_in_browse(&self) -> Option<PathBuf> {
		if let Some(archive) = &self.archive {
			return Some(archive.path.clone());
		}
		// Joined with an empty `dir`, the root would gain a trailing separator.
		let folder = self.folder.as_ref()?;
		let path = if folder.dir.as_os_str().is_empty() { folder.root.clone() } else { folder.root.join(&folder.dir) };
		Some(path)
	}

	fn busy(&self) -> bool {
		self.job.as_ref().is_some_and(|job| !job.finished)
	}

	fn start_job(&mut self, job: Job) {
		self.extract_dialog = None;
		if let Some(previous) = &self.job {
			previous.progress.cancel();
		}
		self.job_problems = Vec::new();
		self.report_wrap = WrapCache::default();
		self.job_lines_cleared = false;
		self.log_push(LogLine {
			at: clock::Stamp::now(),
			error: false,
			text: format!("started: {}", job.title),
			rule: true,
		});
		self.job = Some(job);
	}

	/// Remembers where the window was, at most once a second, and never while it is maximised.
	fn remember_window(&mut self, ctx: &egui::Context) {
		if self.last_window_save.elapsed() < Duration::from_secs(1) {
			return;
		}
		let (maximized, inner, outer) = ctx.input(|i| {
			let viewport = i.viewport();
			(viewport.maximized.unwrap_or(false), viewport.inner_rect, viewport.outer_rect)
		});
		if maximized {
			return;
		}
		let Some(rect) = inner.or(outer) else {
			return;
		};
		let current = (rect.width(), rect.height(), rect.min.x, rect.min.y);
		if Some(current) == self.settings.window {
			return;
		}
		self.settings.window = Some(current);
		self.last_window_save = Instant::now();
		self.save_settings();
	}

	fn poll(&mut self, ctx: &egui::Context) {
		if let Some(path) = dialog::answer(ctx, open_id()).and_then(|paths| paths.into_iter().next()) {
			self.open(ctx, path);
		}
		if let Some(chosen) = dialog::answer(ctx, destination_id()) {
			self.destination_picked(ctx, chosen.into_iter().next());
		}
		while let Ok(error) = self.launcher.errors.try_recv() {
			self.log_line(true, error);
			self.log_open = true;
		}
		if let Some(target) = self.resolved() {
			self.navigate(ctx, target);
		}
		if let Some(folder) = &mut self.folder {
			folder.poll(ctx);
		}
		self.poll_dnd(ctx);
		self.edits.poll(ctx);
		let mut loaded = None;
		if let Some(loading) = &self.loading {
			match loading.receiver.try_recv() {
				Ok(result) => loaded = Some(result),
				Err(TryRecvError::Empty) => {}
				Err(TryRecvError::Disconnected) => {
					loaded = Some(Err("the loader stopped before reading the archive".to_owned()));
				}
			}
		}
		if let Some(result) = loaded
			&& let Some(Loading { path, reveal, folder, .. }) = self.loading.take()
		{
			let back = self.reload.take();
			match result {
				Ok(mut archive) => {
					if folder.is_some() {
						self.release_archive();
					} else {
						self.close_archive();
					}
					self.form_scan = Some(jobs::scan_forms(
						ctx.clone(),
						Arc::clone(&archive.reader),
						std::mem::take(&mut archive.xml_entries),
						Arc::clone(&archive.forms),
					));
					let opened = archive.path.clone();
					self.archive = Some(archive);
					self.set_folder(folder.unwrap_or_default());
					if let Some(entry) = reveal
						&& let Some(index) = self.archive.as_ref().and_then(|a| a.rows.iter().position(|row| row.name == entry))
					{
						self.reveal_entry(index);
						if let Some((section, filter)) = back {
							self.section = section;
							self.filter = filter;
							self.refilter();
						}
					}
					self.log_line(false, format!("opened {}", opened.display()));
					// An archive opened from a folder belongs to that folder; one opened on its own goes to the list.
					if self.folder.is_none() {
						self.remember(&opened);
					} else {
						self.settings.last_archive = Some(opened);
						self.save_settings();
					}
				}
				Err(error) => {
					// A recent entry that no longer opens is not worth offering again.
					self.settings.recent.retain(|known| *known != path);
					self.save_settings();
					self.open_error = Some(error);
				}
			}
		}

		// The form scan only reports errors worth reading; its count means nothing to the user.
		if let Some(scan) = &self.form_scan
			&& let Ok(JobEvent::Done(_)) = scan.events.try_recv()
		{
			let errors: Vec<String> = scan
				.progress
				.problems_from(0)
				.into_iter()
				.filter(|problem| problem.error)
				.map(|problem| problem.what)
				.collect();
			self.form_scan = None;
			for error in errors {
				self.log_line(true, error);
			}
		}

		let mut events = Vec::new();
		let mut problems = Vec::new();
		if let Some(job) = &mut self.job && !job.finished {
			if let Some(questions) = &job.questions
				&& let Ok(question) = questions.try_recv()
			{
				job.pause();
				self.extract_dialog = Some(ExtractDialog::Replace(question));
			}
			while let Ok(event) = job.events.try_recv() {
				events.push(event);
			}
			// Problems live in the job's progress; take the new ones once, into the log and the job's own list.
			problems = job.progress.problems_from(self.job_problems.len());
		}
		let base = self.job.as_ref().and_then(|job| job.base.clone());
		for problem in problems {
			let line = self.log_line(problem.error, relative(&problem.what, base.as_deref()));
			self.job_problems.push(line);
		}
		for JobEvent::Done(result) in events {
			let Some(job) = self.job.as_mut() else {
				continue;
			};
			job.finish(result);
			if job.kind == JobKind::Extract {
				self.extract_dialog = if job.cancelled {
					None
				} else if job.failed {
					Some(ExtractDialog::Error(job.summary.clone()))
				} else if job.progress.error_count() != 0 {
					let first = self.job_problems.iter().find(|p| p.error).map_or("", |p| p.text.as_str());
					Some(ExtractDialog::Error(format!("{} errors. See the log for details.\n\n{}", job.progress.error_count(), first)))
				} else {
					None
				};
			}
			let (summary, failed, cancelled, kind) = (job.summary.clone(), job.failed, job.cancelled, job.kind);
			self.log_line(failed, if failed { format!("failed: {summary}") } else { summary });
			match kind {
				JobKind::Verify => self.verify_report = std::mem::take(&mut self.job_problems),
				JobKind::Compare => self.compare_view.take_result(),
				JobKind::Add => self.add_finished(ctx, failed),
				JobKind::Edit => {
					let error = failed.then(|| self.job.as_ref().map(|job| job.summary.clone()).unwrap_or_default());
					self.edit_saved(ctx, error, !failed && !cancelled);
				}
				_ => {}
			}
		}
	}

	fn accept_drops(&mut self, ctx: &egui::Context) {
		let dropped: Vec<PathBuf> = ctx.input(|i| {
			i.raw
				.dropped_files
				.iter()
				.map(|file| file.path().to_path_buf())
				.collect()
		});
		if !dropped.is_empty() {
			self.take_dropped(ctx, dropped);
		}
	}

	/// A screen with a path to fill in takes what is dropped on it; on the others a folder or a .pak opens in
	/// Browse. Anything that does not fit is ignored rather than reported as a broken archive.
	fn take_dropped(&mut self, ctx: &egui::Context, mut dropped: Vec<PathBuf>) {
		match self.section {
			Section::Search | Section::Verify | Section::Compare => {
				dropped.retain(|path| folder::is_pak(path) || path.is_dir());
			}
			Section::Convert => dropped.retain(|path| {
				path.is_dir() || path.file_name().is_some_and(|n| aionpak_commons::xml::is_xml_name(&n.to_string_lossy()))
			}),
			Section::Pak | Section::Optimize => dropped.retain(|path| path.is_dir()),
			Section::Browse if self.archive.is_some() && self.loading.is_none() => {
				self.offer_add(ctx, dropped);
				return;
			}
			Section::Browse | Section::Help | Section::Settings | Section::About => {
				self.resolve(ctx, folder::Request::Drop(dropped), None);
				return;
			}
		}
		if self.section == Section::Compare {
			self.compare_form.dropped(dropped);
			return;
		}
		let Some(path) = dropped.into_iter().next() else {
			return;
		};
		match self.section {
			Section::Search => self.search_form.dropped(path),
			Section::Verify => self.verify_form.dropped(path),
			Section::Convert => self.convert_form.input = Some(path),
			Section::Pak => self.pak_form.dir = Some(path),
			Section::Optimize => self.optimize_form.dropped(path),
			_ => {}
		}
	}

	fn shortcuts(&mut self, ctx: &egui::Context) {
		let typing = ctx.memory(|m| m.focused().is_some());
		let (open_archive, open_folder, find, escape) = ctx.input_mut(|i| {
			(
				i.consume_key(Modifiers::COMMAND, Key::O),
				i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::O),
				i.consume_key(Modifiers::COMMAND, Key::F),
				!typing && i.key_pressed(Key::Escape),
			)
		});
		if open_archive {
			self.pick_archive(ctx);
		}
		if open_folder {
			self.pick_folder(ctx);
		}
		if find {
			self.section = Section::Browse;
			ctx.memory_mut(|m| m.request_focus(filter_id()));
		}
		if escape {
			self.clear_selection();
		}
	}

	fn pick_archive(&mut self, ctx: &egui::Context) {
		dialog::ask(ctx, open_id(), || {
			let dialog = rfd::FileDialog::new().add_filter("Aion archive", &["pak"]).set_title("Open an archive");
			dialog.pick_file().into_iter().collect()
		});
	}

	fn pick_folder(&mut self, ctx: &egui::Context) {
		dialog::ask(ctx, open_id(), || {
			let dialog = rfd::FileDialog::new().set_title("Open a client folder");
			dialog.pick_folder().into_iter().collect()
		});
	}

	/// Shows entry `index` of the open archive in its folder in Browse, whatever filter or folder Browse was on.
	fn reveal_entry(&mut self, index: usize) {
		let Some(parent) = self.archive.as_ref().map(|archive| browse::parent_key(&archive.rows[index])) else {
			return;
		};
		self.filter.clear();
		self.set_folder(parent);
		if let Some(position) = self.items.iter().position(|item| matches!(item, Item::Entry(i) if *i == index)) {
			self.pick_row(Pick {
				index: position,
				ctrl: false,
				shift: false,
			});
			self.scroll_to = Some((position, Some(Align::Center)));
		}
		self.section = Section::Browse;
	}

	/// Shows the entry named `entry` of `archive` in Browse, opening the archive first when another one is open.
	fn reveal(&mut self, ctx: &egui::Context, archive: PathBuf, entry: String) {
		let open = self.archive.as_ref().is_some_and(|open| open.path == archive);
		if open {
			self.resolving.clear();
			self.loading = None;
			if let Some(index) = self.archive.as_ref().and_then(|open| open.rows.iter().position(|row| row.name == entry)) {
				self.reveal_entry(index);
			}
		} else {
			self.resolve(ctx, folder::Request::Open(archive), Some(entry));
		}
	}

	/// Opens an entry of any archive in the system's program, as Browse does, so an edit can go back from here too.
	/// The archive open in Browse is read from its reader; another is opened for this.
	fn launch_from(&mut self, ctx: &egui::Context, path: &Path, name: &str) {
		let reader = self.archive.as_ref().filter(|a| a.path == path).map(|a| Arc::clone(&a.reader));
		let archive = path;
		let path = path.to_owned();
		let name = name.to_owned();
		self.edits.open(ctx, &self.launcher, archive, move || {
			let reader = match reader {
				Some(reader) => reader,
				None => Arc::new(aionpak_commons::pak::PakReader::open(&path).map_err(|e| format!("{}: {e}", path.display()))?),
			};
			let index = reader.entries().iter()
				.position(|entry| aionpak_commons::names::to_text(&entry.name) == name)
				.ok_or_else(|| format!("{name}: no longer in {}", path.display()))?;
			Ok((reader, index))
		});
	}
}

impl eframe::App for Shell {
	/// Opaque, though the window is created transparent on Windows (see main.rs): what shows before a frame is drawn,
	/// while the window grows, is the background, not the desktop behind it.
	fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
		visuals.panel_fill.to_normalized_gamma_f32()
	}

	/// Ends the press a move or resize began, which the system kept to itself (see `handed_drag`).
	fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
		if self.dnd_hover {
			raw_input.hovered_files.push(egui::HoveredFile::default());
		}
		if !std::mem::take(&mut self.handed_drag) {
			return;
		}
		let pos = ctx.input(|i| i.pointer.latest_pos()).unwrap_or_default();
		raw_input.events.push(egui::Event::PointerButton {
			pos,
			button: egui::PointerButton::Primary,
			pressed: false,
			modifiers: ctx.input(|i| i.modifiers),
		});
		// The pointer left with the drag; its last place would keep a row lit.
		if std::mem::take(&mut self.dragged_out) {
			raw_input.events.push(egui::Event::PointerGone);
		}
	}

	fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
		if self.settings.look.theme == Theme::System {
			let dark = ui.ctx().theme() == egui::Theme::Dark;
			if dark != self.system_dark {
				self.system_dark = dark;
				theme::apply(ui.ctx(), &self.settings.look);
			}
		}

		let pal = theme::pal(ui.ctx());
		ui.painter().rect_filled(ui.max_rect(), 0.0, pal.bg);

		self.poll(ui.ctx());
		self.save_volume(ui.ctx());
		if self.extract_dialog.is_none() && !self.edit_dialog_open() && self.add_dialog.is_none() {
			self.accept_drops(ui.ctx());
			self.shortcuts(ui.ctx());
		}

		let spacing = ui.spacing().item_spacing.y;
		ui.spacing_mut().item_spacing.y = 0.0;
		self.title_bar(ui);
		ui.spacing_mut().item_spacing.y = spacing;

		self.status(ui);
		self.rail(ui);
		self.log_panel(ui);

		// The content sits on a raised sheet with a rounded corner towards the rail, the way current desktop
		// apps separate navigation from work.
		let sheet = sheet_color(&pal);
		egui::CentralPanel::default()
			.frame(
				Frame::new()
					.fill(sheet)
					.stroke(Stroke::new(1.0, pal.border))
					.corner_radius(CornerRadius { nw: 12, ..Default::default() })
					.inner_margin(Margin::symmetric(22, 18))
					// The right edge under the window's own border, so the two do not show as a double line.
					.outer_margin(Margin { right: -1, ..Default::default() }),
			)
			.show(ui, |ui| match self.section {
				Section::Browse => self.workspace_ui(ui),
				Section::Search => self.search_ui(ui),
				Section::Pak => self.pak_ui(ui),
				Section::Convert => self.convert_ui(ui),
				Section::Verify => self.verify_ui(ui),
				Section::Compare => self.compare_ui(ui),
				Section::Optimize => self.optimize_ui(ui),
				Section::Help => self.help_ui(ui),
				Section::Settings => self.settings_ui(ui),
				Section::About => self.about_ui(ui),
			});

		self.show_extract_dialog(ui.ctx(), &pal);
		if self.add_dialog.is_some() {
			self.show_add_dialog(ui.ctx(), &pal);
		} else {
			self.show_edit_dialog(ui.ctx(), &pal);
		}
		drop_overlay(ui, self.section, self.archive.is_some());
		self.handed_drag |= resize_handles(ui);
		window_border(ui);

		let polling_job = self.job.as_ref().is_some_and(|job| !job.finished && !job.waiting());
		if !self.resolving.is_empty() || self.loading.is_some() || polling_job || self.form_scan.is_some() {
			ui.ctx().request_repaint_after(Duration::from_millis(60));
		}
		pointing_hand(ui.ctx());
		self.remember_window(ui.ctx());
	}
}

/// The sheet the screens sit on, a shade lighter than the window in the dark themes.
fn sheet_color(pal: &Palette) -> Color32 {
	if pal.dark { pal.bg.lerp_to_gamma(pal.surface, 0.45) } else { pal.bg }
}

/// The hand over whatever reacts to a click (buttons, checkboxes, switches, combo boxes, the headers in Help), unless
/// a widget asked for another cursor. Widgets that are also dragged keep theirs: text, the title bar, the edges.
fn pointing_hand(ctx: &egui::Context) {
	if ctx.output(|o| o.cursor_icon) != egui::CursorIcon::Default {
		return;
	}
	// Copied out first: reading a response takes the context's lock, which the snapshot holds.
	let hovered: Vec<egui::Id> = ctx.interaction_snapshot(|snapshot| snapshot.hovered.iter().copied().collect());
	let clickable = hovered.iter().any(|id| {
		ctx.read_response(*id)
			.is_some_and(|r| r.enabled() && r.sense.senses_click() && !r.sense.senses_drag())
	});
	if clickable {
		ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
	}
}

fn filter_id() -> egui::Id {
	egui::Id::unique("workspace-filter")
}
