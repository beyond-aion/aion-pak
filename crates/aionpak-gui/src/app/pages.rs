//! Help, Settings and About.

use super::{Section, Shell};
use super::screens::screen_scroll;
use crate::theme::{self, Accent, Palette, Theme};
use egui::{Align, CornerRadius, Frame, Label, Layout, Margin, RichText, Sense, Stroke, Vec2};

/// One row of a settings card: name and explanation on the left, the control beside them.
fn setting_row(ui: &mut egui::Ui, pal: &Palette, name: &str, hint: &str, control: impl FnOnce(&mut egui::Ui)) {
	ui.horizontal(|ui| {
		ui.allocate_ui_with_layout(Vec2::new(300.0, 0.0), Layout::top_down(Align::Min), |ui| {
			ui.set_width(300.0);
			ui.label(theme::strong(name).color(pal.text));
			ui.add(Label::new(RichText::new(hint).size(12.5).color(pal.text_dim)).wrap());
		});
		ui.add_space(24.0);
		control(ui);
	});
	ui.add_space(4.0);
}

/// One command of the command line, shown collapsed in Help.
struct CliHelp {
	name: &'static str,
	summary: &'static str,
	options: &'static [(&'static str, &'static str)],
	example: &'static str,
}

impl Shell {
	pub(super) fn help_ui(&self, ui: &mut egui::Ui) {
		let pal = theme::pal(ui.ctx());
		screen_scroll(ui, |ui| {
			self.screen_header(ui, Section::Help);
			ui.set_max_width(ui.available_width().min(860.0));
			theme::card(&pal).show(ui, |ui| {
				ui.set_width(ui.available_width());
				for (index, (name, what)) in WINDOW_HELP.iter().enumerate() {
					if index > 0 {
						ui.add_space(4.0);
						ui.separator();
						ui.add_space(4.0);
					}
					ui.label(theme::strong(*name).color(pal.text));
					ui.add(Label::new(theme::note(&pal, *what)).wrap());
				}
			});

			ui.add_space(20.0);
			ui.label(theme::strong("Keyboard").color(pal.text));
			ui.add_space(6.0);
			theme::card(&pal).show(ui, |ui| {
				ui.set_width(ui.available_width());
				egui::Grid::new("keys").num_columns(2).spacing([24.0, 6.0]).show(ui, |ui| {
					for (keys, what) in KEYS {
						ui.label(theme::mono(*keys).color(pal.text));
						ui.label(theme::note(&pal, *what));
						ui.end_row();
					}
				});
			});

			ui.add_space(20.0);
			ui.label(theme::strong("Command line").color(pal.text));
			ui.add_space(2.0);
			ui.label(theme::note(
				&pal,
				"The same program runs these commands in a terminal: put a command in front of the arguments. \
				 Every command also takes -v (list every warning), -q (only errors and the summary), --log <file> \
				 and -j <threads>; --help prints every option.",
			));
			ui.add_space(8.0);
			for entry in &CLI_HELP {
				egui::CollapsingHeader::new(theme::mono(entry.name).size(12.5).color(pal.text))
					.id_salt(entry.name)
					.show(ui, |ui| {
						ui.label(theme::note(&pal, entry.summary));
						if !entry.options.is_empty() {
							ui.add_space(4.0);
							egui::Grid::new(entry.name).num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
								for (option, what) in entry.options {
									ui.add(Label::new(theme::mono(*option).color(pal.accent)).extend());
									ui.add(Label::new(RichText::new(*what).size(12.5).color(pal.text_dim)).extend());
									ui.end_row();
								}
							});
						}
						ui.add_space(4.0);
						ui.horizontal(|ui| {
							Frame::new()
								.fill(pal.surface_hi)
								.corner_radius(CornerRadius::same(6))
								.inner_margin(Margin::symmetric(8, 4))
								.show(ui, |ui| {
									ui.add(Label::new(theme::mono(entry.example).color(pal.text)).extend());
								});
							if ui.small_button("Copy").clicked() {
								ui.ctx().copy_text(entry.example.to_owned());
							}
						});
					});
			}
		});
	}

	pub(super) fn settings_ui(&mut self, ui: &mut egui::Ui) {
		let pal = theme::pal(ui.ctx());
		let mut look = self.settings.look;
		let mut reopen = self.settings.reopen;
		screen_scroll(ui, |ui| {
			self.screen_header(ui, Section::Settings);
			ui.set_max_width(ui.available_width().min(760.0));
			theme::card(&pal).show(ui, |ui| {
				ui.set_width(ui.available_width());
				setting_row(ui, &pal, "Appearance", "System follows the light or dark mode of the OS.", |ui| {
					theme::segmented(
						ui,
						&mut look.theme,
						&[(Theme::System, "System"), (Theme::Light, "Light"), (Theme::Dark, "Dark")],
					);
				});
				ui.separator();
				setting_row(
					ui,
					&pal,
					"Accent",
					"The colour of the main buttons, the selection and the progress.",
					|ui| {
						ui.horizontal(|ui| {
							for option in Accent::ALL {
								if accent_swatch(ui, &pal, option, look.accent == option)
									.on_hover_text(option.label())
									.clicked()
								{
									look.accent = option;
								}
							}
						});
					},
				);
				ui.separator();
				setting_row(
					ui,
					&pal,
					"On start",
					"Open the archive or folder you had open last, or show the start page with the recent ones.",
					|ui| {
						theme::segmented(ui, &mut reopen, &[(true, "Last place"), (false, "Recent list")]);
					},
				);
			});

		});
		if look != self.settings.look {
			self.settings.look = look;
			theme::apply(ui.ctx(), &look);
			self.save_settings();
		}
		if reopen != self.settings.reopen {
			self.settings.reopen = reopen;
			self.save_settings();
		}
	}

	pub(super) fn about_ui(&self, ui: &mut egui::Ui) {
		let pal = theme::pal(ui.ctx());
		screen_scroll(ui, |ui| {
			let height = ui.available_height();
			ui.vertical_centered(|ui| {
				ui.add_space((height * 0.08).min(60.0));
				theme::mark_lit(ui, 64.0, about_glow(ui.ctx()));
				ui.add_space(10.0);
				ui.label(theme::display(&pal, "aionpak").size(24.0));
				ui.label(theme::mono(format!("version {}", env!("CARGO_PKG_VERSION"))).color(pal.muted()));
				ui.add_space(6.0);
				ui.label(theme::note(&pal, "Browse, extract, pack and check the .pak archives of the Aion client."));
				ui.add_space(18.0);
				ui.set_max_width(ui.available_width().min(460.0));
				theme::card(&pal).show(ui, |ui| {
					ui.set_width(436.0);
					egui::Grid::new("about").num_columns(2).spacing([24.0, 8.0]).show(ui, |ui| {
						about_link(ui, "AUTHOR", "Birthright", "https://github.com/Birthright50");
						about_row(ui, "LICENSE", "GPL-3.0-or-later");
						about_row(ui, "FONTS", "IBM Plex Sans, IBM Plex Mono, Cinzel (SIL OFL 1.1)");
						about_link(ui, "SOURCE", "github.com/beyond-aion/aion-pak", "https://github.com/beyond-aion/aion-pak");
					});
				});
			});
		});
	}
}

/// How lit the mark on About is: it strikes like a gas tube each time the screen is opened, two short flickers and
/// a steady glow, then fades back to the plain mark. About 1.4 s in all.
fn about_glow(ctx: &egui::Context) -> f32 {
	let id = egui::Id::unique("about-glow");
	let now = ctx.input(|i| i.time);
	let frame = ctx.cumulative_frame_nr();
	// (when it started, the frame About was last drawn in): a frame without it means the screen was left and opened
	// again. Frames, not time: an idle window draws nothing for seconds while About stays open.
	let (start, seen) = ctx.data(|d| d.get_temp::<(f64, u64)>(id)).unwrap_or((now, u64::MAX));
	let start = if seen.wrapping_add(1) != frame && seen != frame {
		now
	} else {
		start
	};
	ctx.data_mut(|d| d.insert_temp(id, (start, frame)));
	let t = (now - start) as f32;
	const FLICKER: [(f32, f32); 4] = [(0.06, 0.55), (0.11, 0.0), (0.16, 0.35), (0.24, 0.0)];
	let glow = match t {
		t if t < 0.24 => FLICKER
			.iter()
			.find(|(end, _)| t < *end)
			.map_or(0.0, |(_, level)| *level),
		t if t < 0.5 => (t - 0.24) / 0.26,
		t if t < 0.8 => 1.0,
		t if t < 1.4 => {
			let x = (t - 0.8) / 0.6;
			1.0 - x * x * (3.0 - 2.0 * x)
		}
		_ => 0.0,
	};
	if t < 1.4 {
		ctx.request_repaint();
	}
	glow
}

fn accent_swatch(ui: &mut egui::Ui, pal: &Palette, accent: Accent, selected: bool) -> egui::Response {
	let (rect, response) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::click());
	let center = rect.center();
	if selected {
		ui.painter().circle_stroke(center, 14.0, Stroke::new(2.0, accent.swatch(pal.dark)));
	} else if response.hovered() {
		ui.painter().circle_stroke(center, 14.0, Stroke::new(1.0, pal.border));
	}
	ui.painter().circle_filled(center, 10.0, accent.swatch(pal.dark));
	response
}

/// What the window does, for the Help section.
const WINDOW_HELP: [(&str, &str); 10] = [
	(
		"Browse",
		"Open a .pak or a client folder. Click an archive to preview its files, or double-click to open it. \
		 The preview filter stays as you move between archives. Click a result to go to that file. \
		 Extract takes everything, what the filter shows, or the selection (Ctrl+click, Shift+click, \
		 Ctrl+A). Double-click a file to open it in the program your system uses for it; once you save it there, \
		 it can go back into the archive. Right-click for more. Drag files or folders out of \
		 the table to extract them where you drop them. \
		 The preview pane, beside the table or under it in a narrow window, shows the selected file (picture, \
		 text, sound, model or font) with its details and first bytes; closed, it leaves a strip that opens it \
		 again.",
	),
	(
		"Search",
		"Finds text inside the files of an archive, or of every archive under a folder, without extracting them. \
		 Compiled, encrypted and UTF-16 XML and HTML are searched as readable text. Text finds the words as \
		 typed; Regex takes a regular expression. In files narrows the search by name, as the Browse filter \
		 does, which makes it much faster. Click a file or a line to show the file in Browse, or right-click it \
		 and choose Open to open it in your editor straight away, XML and HTML as readable text.",
	),
	(
		"Pack",
		"Builds an archive from a folder, or puts every <name>.pak/ folder of an extracted client back into its \
		 archive. Files you did not change keep the compressed data of the source archive, so packing after a \
		 small edit is quick. XML is compiled and HTML stored as text unless you choose otherwise.",
	),
	(
		"Convert",
		"Turns loose XML and HTML files into readable text, or back into a form the client reads: one file or a \
		 whole folder. To do the same while extracting, tick Decode XML and HTML in Browse.",
	),
	(
		"Verify",
		"Checks that every file of an archive, or of every archive under a folder, reads back intact. Problems \
		 are listed under the button; when the archive checked is the one open in Browse, click one to jump to \
		 the file there.",
	),
	(
		"Compare",
		"Checks that two archives, or two client folders, hold the same files. Each archive is listed with what \
		 differs; pick one to see its files added, removed or changed, with their sizes. Names are matched as the \
		 client looks them up, without regard to case.",
	),
	(
		"Optimize",
		"Merges the archives the client scans at start into a few large volumes, so the game starts faster. Build \
		 them into a separate folder first; Apply puts them into the client and keeps a backup that Undo restores. \
		 Close the game before Apply or Undo.",
	),
	(
		"What is open in Browse",
		"Stays open whichever screen you switch to. Verify starts with it as what to check, Compare as its \
		 first side and Optimize, for a client folder, as the client, as long as the field is empty or still \
		 holds what was filled in; a path you choose yourself is never replaced.",
	),
	(
		"The .aionpak manifest",
		"Extracting writes a small .aionpak file next to the files. It records how the archive was built (order, \
		 dates, stored forms and where it came from) so Pack can rebuild it the same way and reuse the data of \
		 unchanged files. The client ignores it; keep it with the folder.",
	),
	(
		"Log",
		"Everything that happened, with the time it happened at. Open it from the status bar.",
	),
];

const KEYS: &[(&str, &str)] = &[
	("Ctrl+O", "open an archive"),
	("Ctrl+Shift+O", "open a client folder"),
	("Ctrl+F", "filter the open archive"),
	("Ctrl+A", "select everything shown"),
	("Ctrl+click, Shift+click", "add one row, or a range, to the selection; on a folder, select it"),
	("↑ ↓", "move between rows"),
	("Esc", "clear the selection"),
	("Enter", "open the selected folder or file"),
	("Backspace", "one folder up"),
	("Click a folder", "go into it"),
	("Drag a row", "extract it, or the selection it is part of, where it is dropped"),
	("Double-click a file", "open or edit it in its program, or look inside an archive"),
];

const CLI_HELP: [CliHelp; 10] = [
	CliHelp {
		name: "list <pak>",
		summary: "Lists the entries of an archive: size, stored size, method and name.",
		options: &[],
		example: "aionpak list Data/World/World.pak",
	},
	CliHelp {
		name: "extract <pak|folder> -o <out>",
		summary: "Unpacks one archive, or every archive under a folder, into a tree the packer can rebuild.",
		options: &[
			("-d", "turn XML and HTML into readable text"),
			("--utf8", "that text in UTF-8 instead of UTF-16"),
			("--include <glob>", "only matching names, e.g. \"*.{xml,html}\""),
			("--force", "extract into a folder that is not empty"),
		],
		example: "aionpak extract Data/skills/skills.pak -o skills -d",
	},
	CliHelp {
		name: "pack <folder> -o <pak>",
		summary: "Builds an archive from a folder, reusing the stored data of every file you did not change.",
		options: &[
			("-l 0..12", "compression level, 0 stores, default 9"),
			("--xml <form>", "compiled (default), utf16, original, keep or encrypted"),
			("--html <form>", "text (default), original or keep"),
			("--flavor <kind>", "plain, aion or original"),
			("--recompress", "recompress every file, not only the changed ones"),
			("--decrypt", "store XML that would end up encrypted as text"),
			("--force", "replace an archive even from a folder without a manifest"),
		],
		example: "aionpak pack skills -o Data/skills/skills.pak",
	},
	CliHelp {
		name: "repack <tree> -o <client>",
		summary: "Packs every <name>.pak/ folder under a tree back into its archive in the client.",
		options: &[
			("-l 0..12", "compression level for changed files"),
			("--xml <form>", "compiled (default), utf16, original, keep or encrypted"),
			("--html <form>", "text (default), original or keep"),
			("--flavor <kind>", "plain, aion or original"),
			("--recompress", "recompress every file, not only the changed ones"),
			("--decrypt", "store XML that would end up encrypted as text"),
			("--force", "also folders without a manifest"),
		],
		example: "aionpak repack tree -o <client>",
	},
	CliHelp {
		name: "decode <file|folder>",
		summary: "Turns loose XML and HTML files into readable text, no archive involved.",
		options: &[
			("-o <out>", "write here instead of next to the input"),
			("--utf8", "UTF-8 instead of UTF-16"),
		],
		example: "aionpak decode Data/skills -o skills_text --utf8",
	},
	CliHelp {
		name: "encode <file|folder>",
		summary: "The reverse of decode: brings loose files into a form the client reads.",
		options: &[
			("--xml <form>", "compiled, encrypted, utf16 or text (default compiled)"),
			("--html <form>", "keep, encrypted, utf16 or text (default keep: left as they are)"),
			("-o <out>", "write here instead of over the input"),
		],
		example: "aionpak encode skills_text -o Data/skills --xml compiled",
	},
	CliHelp {
		name: "search <pak|folder> <pattern>",
		summary: "Prints every line that matches, as archive:file:line: text; XML and HTML are searched decoded.",
		options: &[
			("-F", "plain text instead of a regular expression"),
			("-i", "ignore case"),
			("--include <glob>", "only files whose name matches, e.g. \"*.xml\""),
		],
		example: "aionpak search Data -F -i Kaisinel --include \"*.xml\"",
	},
	CliHelp {
		name: "verify <pak|folder>",
		summary: "Reads every entry and checks its CRC the way the client does.",
		options: &[],
		example: "aionpak verify Data/World/World.pak",
	},
	CliHelp {
		name: "compare <a> <b>",
		summary: "Checks that two archives, or two trees, hold the same files: names, order, sizes and CRCs.",
		options: &[],
		example: "aionpak compare client-before client",
	},
	CliHelp {
		name: "optimize <client>",
		summary: "Merges the archives the client scans at start into a few volumes, keeping the copy it would load.",
		options: &[
			("-o <out>", "write the volumes here and leave the client alone"),
			("--apply", "write into the client and move the replaced archives to a backup"),
			("--undo <backup>", "revert an apply"),
			("--backup <folder>", "where --apply moves the archives (default <client>/aionpak-backup-<time>)"),
			("-l 0..12", "recompress at this level, default 9"),
			("--copy", "copy the stored data instead of recompressing it"),
			("--keep-rest", "leave the archives that are not merged as they are"),
			("--xml <form>", "compiled (default), utf16, text, encrypted or stored"),
			("--html <form>", "text (default) or stored"),
			("--decrypt", "store XML that stays encrypted as text"),
			("--volume-size <size>", "largest volume, 50M to 4G, e.g. 512M or 1G (default 512M)"),
		],
		example: "aionpak optimize <client> -o merged",
	},
];

fn about_row(ui: &mut egui::Ui, name: &str, value: &str) {
	let pal = theme::pal(ui.ctx());
	ui.add(Label::new(theme::caption(&pal, name)).extend());
	ui.add(Label::new(RichText::new(value).size(13.0).color(pal.text)).wrap());
	ui.end_row();
}

fn about_link(ui: &mut egui::Ui, name: &str, text: &str, url: &str) {
	let pal = theme::pal(ui.ctx());
	ui.add(Label::new(theme::caption(&pal, name)).extend());
	// Coloured by hand: the palette's override text colour would otherwise paint links like plain text.
	ui.hyperlink_to(RichText::new(text).size(13.0).color(pal.accent), url).on_hover_text(url);
	ui.end_row();
}
