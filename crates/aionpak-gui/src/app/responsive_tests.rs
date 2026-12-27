use super::log::{LINE_GAP, LOG_LIMIT, wrapped_list};
use super::*;
use crate::jobs::Decision;
use aionpak_commons::pak::{Codec, Flavor, PakWriter, WriteEntry};
use egui::{FontFamily, FontId, Rect, Vec2};
use std::fs;

pub(super) fn fixture(label: &str, entries: &[(&str, &[u8])]) -> PathBuf {
	let path = std::env::temp_dir().join(format!("aionpak-{label}-{}.pak", std::process::id()));
	let mut writer = PakWriter::new(Vec::new(), Flavor::Aion);
	let mut codec = Codec::new(1);
	for &(name, bytes) in entries {
		let mut crc = flate2::Crc::new();
		crc.update(bytes);
		let (method, data) = codec.compress(bytes.to_vec());
		writer
			.add(&WriteEntry {
				name: name.as_bytes(),
				method,
				crc: if name == "bad.xml" { crc.sum() ^ 1 } else { crc.sum() },
				size: bytes.len() as u32,
				prefix: &[],
				data: &data,
				time: Default::default(),
			})
			.unwrap();
	}
	fs::write(&path, writer.finish().unwrap()).unwrap();
	path
}

#[test]
fn totals_count_overlapping_selections_once() {
	let path = fixture("totals", &[("A/one", b"1"), ("a/B/two", b"22"), ("other", b"3")]);
	let ar = browse::load(&path).unwrap();
	let (dirs, files) = browse::listing(&ar.rows, "");
	let items = dirs
		.into_iter()
		.map(Item::Folder)
		.chain(files.into_iter().map(Item::Entry))
		.collect::<Vec<_>>();
	let all = Totals::shown(&ar, &items);
	assert_eq!((all.count, all.size, all.packed), (3, ar.total_size, ar.total_packed));
	let mut keys = BTreeSet::from([
		RowKey::Folder("a/".into()),
		RowKey::Folder("a/b/".into()),
		RowKey::Entry(1),
	]);
	let partial = Totals::selected(&ar, &keys);
	assert_eq!((partial.count, partial.size), (2, 3));
	assert_eq!(expand(&ar, keys.iter()).collect::<Vec<_>>(), [(0, Some(0)), (1, Some(0))]);
	keys.remove(&RowKey::Folder("a/".into()));
	keys.insert(RowKey::Entry(2));
	assert_eq!(expand(&ar, keys.iter()).collect::<Vec<_>>(), [(1, Some(1)), (2, None)]);
	keys.insert(RowKey::Folder("a/".into()));
	assert_eq!(Totals::selected(&ar, &keys), all);
	drop(ar);
	fs::remove_file(path).unwrap();
}

#[test]
fn form_scan_checks_the_tail_and_rejects_bad_crc() {
	use browse::Stored;
	let compiled = vec![0x80; 300_000];
	let mut utf8 = vec![b'a'; 300_000];
	utf8.extend_from_slice("한".as_bytes());
	let path = fixture(
		"forms",
		&[
			("bad.xml", &compiled),
			("ok.xml", &compiled),
			("text.xml", &utf8),
			("page.htm", &[0x81]),
		],
	);
	let ar = browse::load(&path).unwrap();
	let job = jobs::scan_forms(
		egui::Context::default(),
		ar.reader.clone(),
		ar.xml_entries.clone(),
		ar.forms.clone(),
	);
	let JobEvent::Done(result) = job.events.recv_timeout(Duration::from_secs(5)).unwrap();
	result.unwrap();
	assert_eq!(job.progress.error_count(), 1);
	assert!(job.progress.problems()[0].what.contains("CRC"));
	assert_eq!(ar.form(0), Stored::Unknown);
	assert_eq!(ar.form(1), Stored::Compiled);
	assert_eq!(ar.form(2), Stored::Utf8);
	assert_eq!(ar.form(3), Stored::Encrypted);
	drop(ar);
	fs::remove_file(path).unwrap();
}

#[test]
fn preview_discards_old_selections_and_upgrades_hex_to_text() {
	let path = fixture("pane", &[("old.xml", &vec![b'a'; 1_100_000]), ("other.txt", b"second")]);
	let ar = browse::load(&path).unwrap();
	let ctx = egui::Context::default();
	let mut pane = preview::Pane::default();
	assert!(pane.update(&ctx, &ar, 0, DetailTab::Preview).is_none());
	for tab in [DetailTab::Hex, DetailTab::Preview, DetailTab::Metadata] {
		let deadline = Instant::now() + Duration::from_secs(5);
		loop {
			if let Some(result) = pane.update(&ctx, &ar, 1, tab) {
				assert_eq!(result.hex, b"second");
				if tab != DetailTab::Hex {
					assert!(matches!(&result.kind, preview::Kind::Text { text, .. } if text == "second"));
				}
				break;
			}
			assert!(Instant::now() < deadline);
			std::thread::yield_now();
		}
	}
	assert!(!pane.pending());
	drop(pane);
	drop(ar);
	fs::remove_file(path).unwrap();
}

#[test]
fn comparison_replaces_cached_counts() {
	let left = fixture("left", &[("same", b"x"), ("changed", b"1"), ("removed", b"2")]);
	let right = fixture("right", &[("same", b"x"), ("changed", b"3"), ("added", b"4")]);
	let mut view = compare_view::CompareView::default();
	for other in [&right, &left] {
		let job = jobs::compare(left.clone(), other.clone(), view.slot.clone());
		let JobEvent::Done(result) = job.events.recv_timeout(Duration::from_secs(5)).unwrap();
		result.unwrap();
		view.take_result();
		let ctx = egui::Context::default();
		assert_eq!(view.file_counts(), if other == &left { (0, 0, 0) } else { (1, 1, 1) });
		let mut output = ctx.run_ui(Default::default(), |ui| view.ui(ui, &theme::pal(&ctx)));
		output.textures_delta.clear();
	}
	fs::remove_file(left).unwrap();
	fs::remove_file(right).unwrap();
}

#[test]
fn log_wraps_without_losing_selection_or_error_count() {
	let ctx = egui::Context::default();
	let mut shell = Shell::new(&ctx, Settings::default(), None);
	for i in 0..LOG_LIMIT {
		shell.log_line(i == 0, i.to_string());
	}
	shell.log_selected = BTreeSet::from([0, 4]);
	shell.log_anchor = Some(4);
	shell.log_wrap.tops.extend([0.0, 12.0, 26.0]);
	shell.log_line(false, "last");
	assert_eq!(shell.log_errors, 0);
	assert_eq!(shell.log.len(), LOG_LIMIT);
	assert_eq!(shell.log[0].text, "1");
	assert_eq!(shell.log_selected, BTreeSet::from([3]));
	assert_eq!(shell.log_anchor, Some(3));
	assert_eq!(shell.log_wrap.tops[0], 12.0);
}

#[test]
fn reveal_replaces_a_previous_load_and_survives_an_ignored_drop() {
	let ctx = egui::Context::default();
	let mut shell = Shell::new(&ctx, Settings::default(), None);
	let path = fixture("requests", &[("folder/two.txt", b"b")]);
	let (send, receiver) = std::sync::mpsc::channel();
	shell.loading = Some(Loading {
		path: "previous.pak".into(),
		folder: None,
		reveal: None,
		receiver,
	});
	shell.reveal(&ctx, path.clone(), "folder/two.txt".into());
	assert!(send.send(Err("late error".into())).is_err());
	shell.resolve(&ctx, folder::Request::Drop(vec![path.with_extension("txt")]), None);
	let deadline = Instant::now() + Duration::from_secs(5);
	let request = loop {
		if let Some(request) = shell.resolved() {
			break request;
		}
		assert!(Instant::now() < deadline);
		std::thread::yield_now();
	};
	assert!(matches!(request.destination, folder::Destination::Archive(p, _) if p == path));
	assert_eq!(request.reveal.as_deref(), Some("folder/two.txt"));
	fs::remove_file(path).unwrap();
}

#[test]
fn newer_valid_drop_suppresses_older_results_in_any_order() {
	let ctx = egui::Context::default();
	let mut shell = Shell::new(&ctx, Settings::default(), None);
	let (old, first) = std::sync::mpsc::channel();
	let (new, second) = std::sync::mpsc::channel();
	shell.resolving.extend([first, second]);
	new.send(Some(Opening {
		destination: folder::Destination::Folder("new".into(), None),
		reveal: None,
	}))
	.unwrap();
	assert!(
		matches!(shell.resolved().unwrap().destination, folder::Destination::Folder(p, _) if p == Path::new("new"))
	);
	assert!(old.send(None).is_err());
	assert!(shell.resolving.is_empty());
}

#[test]
fn hex_checks_the_crc_before_and_after_full_preview() {
	for bytes in [vec![42; 6], vec![42; 400_000]] {
		let path = fixture("crc-hex", &[("bad.xml", &bytes), ("good.xml", &bytes)]);
		let ar = browse::load(&path).unwrap();
		let ctx = egui::Context::default();
		let mut pane = preview::Pane::default();
		for (index, tab) in [
			(0, DetailTab::Hex),
			(0, DetailTab::Preview),
			(0, DetailTab::Hex),
			(1, DetailTab::Hex),
		] {
			let deadline = Instant::now() + Duration::from_secs(5);
			loop {
				pane.update(&ctx, &ar, index, tab);
				if !pane.pending() {
					let result = pane.update(&ctx, &ar, index, tab).unwrap();
					if index == 0 {
						assert!(matches!(&result.kind, preview::Kind::Message(m) if m.contains("CRC")));
						assert!(result.hex.is_empty());
					} else {
						assert_eq!(result.hex, bytes[..bytes.len().min(512)]);
					}
					break;
				}
				assert!(Instant::now() < deadline);
				std::thread::yield_now();
			}
		}
		drop(pane);
		drop(ar);
		fs::remove_file(path).unwrap();
	}
}

#[test]
fn font_preview_replaces_and_releases_the_sample() {
	let path = fixture(
		"fonts",
		&[
			("one.ttf", include_bytes!("../../assets/fonts/IBMPlexSans-Regular.ttf")),
			("two.ttf", include_bytes!("../../assets/fonts/IBMPlexMono-Regular.ttf")),
		],
	);
	let ar = browse::load(&path).unwrap();
	let ctx = egui::Context::default();
	let settings = Settings::default();
	theme::install(&ctx, &settings.look);
	let mut pane = preview::Pane::default();
	let base = theme::fonts().font_data.len();
	for i in 0..2 {
		let deadline = Instant::now() + Duration::from_secs(5);
		let mut shown = false;
		while !shown {
			let mut output = ctx.run_ui(Default::default(), |ui| {
				ui.label("Sample");
				if let Some(p) = pane.update(&ctx, &ar, i, DetailTab::Preview) {
					let preview::Kind::Font { face, .. } = &p.kind else {
						panic!("expected a font")
					};
					ui.fonts(|fonts| {
						let data = &fonts.definitions().font_data;
						assert_eq!(data.len(), base + 1);
						assert!(data.values().any(|f| Arc::ptr_eq(f, face)));
					});
					preview::show(ui, p, None);
					shown = true;
				}
			});
			output.textures_delta.clear();
			assert!(Instant::now() < deadline);
		}
	}
	pane.clear();
	let mut output = ctx.run_ui(Default::default(), |ui| {
		assert_eq!(ui.fonts(|fonts| fonts.definitions().font_data.len()), base);
	});
	output.textures_delta.clear();
	drop(ar);
	fs::remove_file(path).unwrap();
}

#[test]
fn streamed_preview_matches_complete_decoding() {
	use aionpak_commons::xml::{self, Encoding, crypt, text};
	let header = "<?xml version='1.0' encoding='UTF-16'?>\n";
	let body = format!(
		"{header}{}🙂\n{}",
		"a".repeat(32766 - header.len()),
		"한\n".repeat(60000)
	);
	let utf16 = |be| {
		std::iter::once(0xfeffu16)
			.chain(body.encode_utf16())
			.flat_map(|u| if be { u.to_be_bytes() } else { u.to_le_bytes() })
			.collect::<Vec<_>>()
	};
	let le = utf16(false);
	let mut broken = le.clone();
	broken.extend_from_slice(&0xd800u16.to_le_bytes());
	let mut odd = le.clone();
	odd.push(42);
	let compiled = text::compile(format!("<root>{}</root>", "abc".repeat(50000)).as_bytes()).unwrap();
	let mut split = vec![b'a'; browse::CHUNK - 1];
	split.extend_from_slice("🙂".as_bytes());
	split.resize(310000, b'b');
	let mut page = split.clone();
	page.push(0xfe);
	let entries = [
		("le.xml", le.clone()),
		("be.xml", utf16(true)),
		("broken.xml", broken),
		("odd.xml", odd),
		("cipher.htm", crypt::encrypt(&le, b"cipher")),
		("wrong.xml", crypt::encrypt(&le, b"other")),
		("compiled.xml", compiled),
		("damaged.xml", vec![0x80; 300000]),
		("split.xml", split),
		("page.xml", page),
		("bad.xml", le),
	];
	let path = fixture(
		"stream",
		&entries
			.iter()
			.map(|(name, data)| (*name, data.as_slice()))
			.collect::<Vec<_>>(),
	);
	let ar = browse::load(&path).unwrap();
	let ctx = egui::Context::default();
	let mut pane = preview::Pane::default();
	for (i, (name, data)) in entries.iter().enumerate() {
		assert!(data.len() >= browse::STREAM_LIMIT as usize);
		let deadline = Instant::now() + Duration::from_secs(8);
		loop {
			pane.update(&ctx, &ar, i, DetailTab::Metadata);
			if !pane.pending() {
				break;
			}
			assert!(Instant::now() < deadline);
			std::thread::yield_now();
		}
		let result = pane.update(&ctx, &ar, i, DetailTab::Metadata).unwrap();
		if *name == "bad.xml" {
			assert!(matches!(&result.kind,preview::Kind::Message(m) if m.contains("CRC")));
			continue;
		}
		let decoded = xml::decode(data, name, Encoding::Utf8)
			.map(|d| d.text)
			.unwrap_or_else(|_| data.clone());
		let preview::Kind::Text { text, truncated, note } = &result.kind else {
			panic!("{name}");
		};
		assert_eq!(result.hex, data[..512]);
		assert_eq!(*truncated, decoded.len() > 96 * 1024);
		assert_eq!(note, &format!("{} bytes", decoded.len()), "{name}");
		assert!(
			*text == String::from_utf8_lossy(&decoded[..decoded.len().min(96 * 1024)]),
			"{name}"
		);
		let lines = decoded.iter().filter(|&&b| b == b'\n').count() + usize::from(!decoded.ends_with(b"\n"));
		assert!(result.facts.contains(&("LINES", lines.to_string())));
		if *name == "split.xml" || *name == "page.xml" {
			let expected = if *name == "split.xml" {
				"UTF-8"
			} else {
				"8-bit code page"
			};
			assert!(result.facts.contains(&("ENCODING", expected.into())));
		}
	}
	drop(pane);
	drop(ar);
	fs::remove_file(path).unwrap();
}

fn extraction_done(job: &jobs::Job) -> aionpak_commons::Result<String> {
	let JobEvent::Done(result) = job.events.recv_timeout(Duration::from_secs(10)).unwrap();
	result
}

fn question(job: &jobs::Job) -> jobs::Overwrite {
	job.questions
		.as_ref()
		.unwrap()
		.recv_timeout(Duration::from_secs(5))
		.unwrap()
}

#[test]
fn replacement_is_limited_to_confirmed_paths_and_respects_selection() {
	let path = fixture("merge", &[("dir/one", b"new"), ("two", b"2")]);
	let ar = browse::load(&path).unwrap();
	let out = path.with_extension("out");
	fs::create_dir(&out).unwrap();
	fs::create_dir(out.join("dir")).unwrap();
	let one = out.join("dir/one");
	let two = out.join("two");
	let manifest = out.join(".aionpak");
	fs::write(&one, "old").unwrap();
	fs::write(&manifest, "old manifest").unwrap();
	let start = |filter| {
		jobs::extract_archive(
			ar.reader.clone(),
			"merge".into(),
			jobs::ExtractRequest {
				out: out.clone(),
				decode: None,
				filter,
			},
		)
	};
	for cancel in [false, true] {
		let job = start(None);
		let q = question(&job);
		assert_eq!(q.files, [manifest.clone(), one.clone()]);
		if cancel {
			job.progress.cancel();
		} else {
			q.respond(Decision::Cancel);
		}
		assert!(matches!(extraction_done(&job), Err(aionpak_commons::Error::Cancelled)));
		assert_eq!(fs::read(&one).unwrap(), b"old");
		assert!(!two.exists());
	}
	let job = start(None);
	let q = question(&job);
	fs::write(&two, "late").unwrap();
	q.respond(Decision::Replace);
	extraction_done(&job).unwrap();
	assert_eq!(job.progress.error_count(), 1);
	assert_eq!(fs::read(&two).unwrap(), b"late");
	assert_eq!(fs::read(&one).unwrap(), b"new");
	let before = fs::read(&manifest).unwrap();
	assert_eq!(before, b"old manifest");
	let link = out.join("linked");
	fs::hard_link(&two, &link).unwrap();
	let job = start(None);
	question(&job).respond(Decision::Replace);
	extraction_done(&job).unwrap();
	assert_eq!(job.progress.error_count(), 0);
	assert_eq!(fs::read(&link).unwrap(), b"late");
	assert_eq!(fs::read(&two).unwrap(), b"2");
	assert_ne!(fs::read(&manifest).unwrap(), before);
	let before = fs::read(&manifest).unwrap();
	fs::remove_file(&one).unwrap();
	let job = start(Some(HashSet::from(["dir/one".into()])));
	extraction_done(&job).unwrap();
	assert_eq!(job.progress.error_count(), 0);
	assert_eq!(fs::read(&one).unwrap(), b"new");
	assert_eq!(fs::read(&manifest).unwrap(), before);
	fs::remove_file(&one).unwrap();
	fs::create_dir(&one).unwrap();
	assert!(extraction_done(&start(None)).is_err());
	assert_eq!(fs::read(&two).unwrap(), b"2");
	drop(ar);
	fs::remove_file(path).unwrap();
	fs::remove_dir_all(out).unwrap();
}

#[test]
fn skip_ignores_conflicts_before_decoding_and_counts_only_new_entries() {
	use std::sync::atomic::Ordering::Relaxed;
	// Reading bad.xml would fail its CRC check.
	let path = fixture("skip", &[("bad.xml", b"bad"), ("dir/one", b"new"), ("two", b"2")]);
	let ar = browse::load(&path).unwrap();
	let out = path.with_extension("out");
	fs::create_dir(&out).unwrap();
	let old = out.join("bad.xml");
	let manifest = out.join(".aionpak");
	fs::write(&old, "keep").unwrap();
	let start = |filter| {
		jobs::extract_archive(
			ar.reader.clone(),
			"skip".into(),
			jobs::ExtractRequest {
				out: out.clone(),
				decode: Some(aionpak_commons::xml::Encoding::Utf8),
				filter,
			},
		)
	};
	let job = start(Some(HashSet::from(["bad.xml".into(), "dir/one".into()])));
	question(&job).respond(Decision::Skip);
	extraction_done(&job).unwrap();
	assert_eq!(job.progress.error_count(), 0);
	assert_eq!(job.files(), (1, 1));
	assert_eq!(job.progress.bytes_total.load(Relaxed), 3);
	assert_eq!(job.progress.bytes_done.load(Relaxed), 3);
	assert_eq!(fs::read(out.join("dir/one")).unwrap(), b"new");
	assert!(!out.join("two").exists());
	let job = start(None);
	question(&job).respond(Decision::Skip);
	assert!(extraction_done(&job).unwrap().contains("2 skipped"));
	assert_eq!(job.files(), (1, 1));
	assert_eq!(job.progress.error_count(), 0);
	assert_eq!(fs::read(out.join("two")).unwrap(), b"2");
	assert!(!manifest.exists());
	fs::write(&manifest, "original").unwrap();
	let job = start(None);
	question(&job).respond(Decision::Skip);
	assert!(extraction_done(&job).unwrap().contains("4 skipped"));
	assert_eq!(job.files(), (0, 0));
	assert_eq!(job.progress.error_count(), 0);
	assert_eq!(fs::read(&old).unwrap(), b"keep");
	assert_eq!(fs::read(&manifest).unwrap(), b"original");
	drop(ar);
	fs::remove_dir_all(out).unwrap();
	fs::remove_file(path).unwrap();
}

#[test]
fn tree_confirms_once_before_the_first_batch_and_keeps_unrelated_files() {
	let path = fixture("batch-merge", &[("one", b"new")]);
	let root = path.with_extension("src");
	let out = path.with_extension("out");
	fs::create_dir(&root).unwrap();
	for i in 0..66 {
		fs::copy(&path, root.join(format!("{i:02}.pak"))).unwrap();
	}
	fs::create_dir(&out).unwrap();
	let last = out.join("65.pak");
	fs::create_dir(&last).unwrap();
	fs::write(last.join("one"), "old").unwrap();
	fs::write(last.join("other"), "keep").unwrap();
	let start = || {
		jobs::extract_folder(
			root.clone(),
			PathBuf::new(),
			None,
			jobs::ExtractRequest {
				out: out.clone(),
				decode: None,
				filter: None,
			},
		)
	};
	for replace in [false, true] {
		let mut job = start();
		let q = question(&job);
		assert_eq!(q.files, [last.join("one")]);
		assert!(!out.join("00.pak").exists());
		q.respond(if replace { Decision::Replace } else { Decision::Cancel });
		job.finish(extraction_done(&job));
		assert_eq!(job.cancelled, !replace);
		assert!(!job.failed);
		assert_eq!(job.progress.error_count(), 0);
		assert_eq!(job.files(), if replace { (66, 66) } else { (0, 0) });
		assert_eq!(fs::read(last.join("other")).unwrap(), b"keep");
		assert_eq!(
			fs::read(last.join("one")).unwrap(),
			if replace { b"new" } else { b"old" }
		);
	}
	let job = start();
	let q = question(&job);
	let expected: Vec<_> = (0..66)
		.flat_map(|i| {
			let dir = out.join(format!("{i:02}.pak"));
			[dir.join(".aionpak"), dir.join("one")]
		})
		.collect();
	assert_eq!(q.files, expected);
	q.respond(Decision::Cancel);
	assert!(matches!(extraction_done(&job), Err(aionpak_commons::Error::Cancelled)));
	// Skip a mix of existing files and manifests across the batch boundary.
	fs::write(last.join("one"), "edited").unwrap();
	fs::write(last.join(".aionpak"), "original").unwrap();
	let first = out.join("00.pak");
	fs::remove_file(first.join("one")).unwrap();
	let second = out.join("01.pak");
	fs::remove_dir_all(&second).unwrap();
	let job = start();
	question(&job).respond(Decision::Skip);
	extraction_done(&job).unwrap();
	assert_eq!(job.files(), (2, 2));
	assert_eq!(job.progress.error_count(), 0);
	assert_eq!(fs::read(first.join("one")).unwrap(), b"new");
	assert!(second.join(".aionpak").is_file());
	assert_eq!(fs::read(second.join("one")).unwrap(), b"new");
	assert_eq!(fs::read(last.join("one")).unwrap(), b"edited");
	assert_eq!(fs::read(last.join(".aionpak")).unwrap(), b"original");
	fs::remove_dir_all(root).unwrap();
	fs::remove_dir_all(out).unwrap();
	fs::remove_file(path).unwrap();
}

#[test]
fn escape_declines_replacement_and_closes_extraction_errors() {
	let ctx = egui::Context::default();
	let mut shell = Shell::new(&ctx, Settings::default(), None);
	let (answer, replies) = std::sync::mpsc::channel();
	shell.extract_dialog = Some(ExtractDialog::Replace(jobs::Overwrite {
		out: PathBuf::from("output"),
		files: vec![PathBuf::from("output/one")],
		answer,
	}));
	for _ in 0..2 {
		for escape in [false, false, true] {
			let mut input = egui::RawInput::default();
			if escape {
				input.events.push(egui::Event::Key {
					key: egui::Key::Escape,
					physical_key: None,
					pressed: true,
					repeat: false,
					modifiers: egui::Modifiers::NONE,
				});
			}
			let mut output = ctx.run_ui(input, |ui| shell.show_extract_dialog(ui.ctx(), &theme::pal(ui.ctx())));
			output.textures_delta.clear();
			assert_eq!(shell.extract_dialog.is_none(), escape);
		}
		shell.extract_dialog = Some(ExtractDialog::Error("Destination is unavailable".into()));
	}
	assert_eq!(replies.try_recv().unwrap().0, Decision::Cancel);
}

#[test]
fn confirmation_pauses_job_time_and_stops_busy_animation() {
	let path = fixture("waiting", &[("one", b"new")]);
	let ar = browse::load(&path).unwrap();
	let out = path.with_extension("out");
	fs::create_dir(&out).unwrap();
	fs::write(out.join("one"), "keep").unwrap();
	let ctx = egui::Context::default();
	let mut shell = Shell::new(&ctx, Settings::default(), None);
	let mut job = jobs::extract_archive(
		ar.reader.clone(),
		"waiting".into(),
		jobs::ExtractRequest {
			out: out.clone(),
			decode: None,
			filter: None,
		},
	);
	let questions = job.questions.take();
	shell.start_job(job);
	let mut time = 0.0;
	let mut frame = |shell: &mut Shell| {
		time += 0.1;
		let input = egui::RawInput {
			time: Some(time),
			..Default::default()
		};
		let mut output = ctx.run_ui(input, |ui| {
			shell.poll(ui.ctx());
			shell.status(ui);
			shell.show_extract_dialog(ui.ctx(), &theme::pal(ui.ctx()));
		});
		output.textures_delta.clear();
		output.viewport_output[&egui::ViewportId::ROOT].repaint_delay
	};
	for _ in 0..5 {
		assert!(frame(&mut shell).is_zero());
	}
	shell.job.as_mut().unwrap().questions = questions;
	let deadline = Instant::now() + Duration::from_secs(5);
	while shell.extract_dialog.is_none() {
		frame(&mut shell);
		assert!(Instant::now() < deadline);
	}
	let elapsed = shell.job.as_ref().unwrap().duration();
	// Let egui finish fading in the modal before inspecting its repaint schedule.
	for _ in 0..12 {
		frame(&mut shell);
	}
	assert!(!frame(&mut shell).is_zero());
	assert_eq!(shell.job.as_ref().unwrap().duration(), elapsed);
	let mut input = egui::RawInput::default();
	input.events.push(egui::Event::Key {
		key: egui::Key::Escape,
		physical_key: None,
		pressed: true,
		repeat: false,
		modifiers: egui::Modifiers::NONE,
	});
	let mut output = ctx.run_ui(input, |ui| shell.show_extract_dialog(ui.ctx(), &theme::pal(ui.ctx())));
	output.textures_delta.clear();
	let job = shell.job.as_ref().unwrap();
	assert!(!job.waiting());
	assert!(matches!(extraction_done(job), Err(aionpak_commons::Error::Cancelled)));
	assert_eq!(fs::read(out.join("one")).unwrap(), b"keep");
	drop(shell);
	drop(ar);
	fs::remove_dir_all(out).unwrap();
	fs::remove_file(path).unwrap();
}

#[test]
fn stored_entries_stream_in_place_and_still_check_crc() {
	let mut bytes = Vec::with_capacity(300_000);
	let mut x = 0x1234_5678u32;
	for _ in 0..300_000 {
		x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
		bytes.push((x >> 24) as u8);
	}
	let path = fixture("stored", &[("random.bin", &bytes)]);
	let ar = browse::load(&path).unwrap();
	let entry = &ar.reader.entries()[0];
	assert_eq!(entry.method, aionpak_commons::pak::METHOD_STORE);
	let mut seen = Vec::new();
	browse::read_checked(&ar.reader, entry, browse::CHUNK, || false, |chunk, _, _| {
		seen.extend_from_slice(chunk)
	})
	.unwrap();
	assert_eq!(seen, bytes);
	let calls = std::cell::Cell::new(0);
	let visited = std::cell::Cell::new(0);
	let err = browse::read_checked(
		&ar.reader,
		entry,
		browse::CHUNK,
		|| {
			calls.set(calls.get() + 1);
			calls.get() > 1
		},
		|_, _, _| visited.set(visited.get() + 1),
	)
	.unwrap_err();
	assert_eq!((err.as_str(), visited.get()), ("Cancelled", 1));
	let bad = fixture("stored-bad", &[("bad.xml", &bytes)]);
	let bad_ar = browse::load(&bad).unwrap();
	let err = browse::read_checked(
		&bad_ar.reader,
		&bad_ar.reader.entries()[0],
		browse::CHUNK,
		|| false,
		|_, _, _| {},
	)
	.unwrap_err();
	assert!(err.contains("CRC"), "{err}");
	drop(ar);
	drop(bad_ar);
	fs::remove_file(path).unwrap();
	fs::remove_file(bad).unwrap();
}

#[test]
fn large_sound_details_read_only_the_header() {
	let mut wav = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
	wav.extend_from_slice(&16u32.to_le_bytes());
	wav.extend_from_slice(&1u16.to_le_bytes());
	wav.extend_from_slice(&2u16.to_le_bytes());
	wav.extend_from_slice(&48000u32.to_le_bytes());
	wav.extend_from_slice(&(48000u32 * 2 * 2).to_le_bytes());
	wav.extend_from_slice(&4u16.to_le_bytes());
	wav.extend_from_slice(&16u16.to_le_bytes());
	wav.extend_from_slice(b"data");
	wav.extend_from_slice(&576_000u32.to_le_bytes());
	wav.resize(wav.len() + 576_000, 0);
	let path = fixture("wav-meta", &[("song.wav", &wav)]);
	let ar = browse::load(&path).unwrap();
	let ctx = egui::Context::default();
	let mut pane = preview::Pane::default();
	let deadline = Instant::now() + Duration::from_secs(5);
	loop {
		pane.update(&ctx, &ar, 0, DetailTab::Metadata);
		if !pane.pending() {
			break;
		}
		assert!(Instant::now() < deadline);
		std::thread::yield_now();
	}
	let result = pane.update(&ctx, &ar, 0, DetailTab::Metadata).unwrap();
	assert!(matches!(result.kind, preview::Kind::Hex { .. }));
	assert_eq!(result.hex, wav[..512]);
	assert!(result.facts.contains(&("SOUND", "48000 Hz · stereo".into())));
	assert!(result.facts.contains(&("LENGTH", "3.0 s".into())));
	drop(pane);
	drop(ar);
	fs::remove_file(path).unwrap();
}

#[test]
fn a_long_log_lays_out_only_what_shows_and_shows_it_at_its_real_height() {
	let ctx = egui::Context::default();
	theme::install(&ctx, &Default::default());
	let texts: Vec<String> = (0..5000).map(|i| "Data/some folder/ ".repeat(i % 23) + &i.to_string()).collect();
	let mut cache = WrapCache::default();
	for (width, frames) in [(700.0, 3), (420.0, 3)] {
		for _ in 0..frames {
			let input = egui::RawInput {
				screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(width, 400.0))),
				..Default::default()
			};
			let mut output = ctx.run_ui(input, |ui| {
				let line = |i: usize| (String::new(), Color32::WHITE, texts[i].clone(), Color32::WHITE);
				wrapped_list(ui, &mut cache, "log", texts.len(), &|_| false, 0.0, true, &line, &|_| false, None);
			});
			output.textures_delta.clear();
		}
		let measured: Vec<usize> = (0..texts.len()).filter(|&i| cache.lines[i].measured).collect();
		assert_eq!(measured.last(), Some(&(texts.len() - 1)), "the end of the log shows first");
		assert!(measured.len() < 100, "{} lines were laid out", measured.len());
		for i in measured {
			let font = FontId::new(12.0, FontFamily::Monospace);
			let real = ctx.fonts_mut(|f| f.layout(texts[i].clone(), font, Color32::WHITE, cache.width).size().y);
			assert_eq!(cache.lines[i].height, real);
			let step = (cache.tops[i + 1] - cache.tops[i]) as f32;
			assert!((step - real.max(14.0) - LINE_GAP).abs() < 0.01);
		}
	}
}

#[test]
fn an_extraction_waits_for_its_destination_and_for_the_same_archive() {
	let path = fixture("destination", &[("one.txt", b"1")]);
	let out = std::env::temp_dir().join(format!("aionpak-destination-{}", std::process::id()));
	let ctx = egui::Context::default();
	let mut shell = Shell::new(&ctx, Settings { reopen: false, ..Settings::default() }, None);
	shell.archive = Some(browse::load(&path).unwrap());
	shell.wants_out = Some(Extraction::Archive("another.pak".into(), None));
	shell.destination_picked(&ctx, Some(out.clone()));
	assert!(shell.job.is_none() && shell.wants_out.is_none());
	shell.wants_out = Some(Extraction::Archive(path.clone(), None));
	shell.destination_picked(&ctx, None);
	assert!(shell.job.is_none(), "a cancelled dialog extracts nothing");
	shell.wants_out = Some(Extraction::Archive(path.clone(), None));
	shell.destination_picked(&ctx, Some(out.clone()));
	let job = shell.job.take().expect("started");
	extraction_done(&job).unwrap();
	assert_eq!(fs::read(out.join("one.txt")).unwrap(), b"1");
	drop(shell);
	fs::remove_dir_all(out).unwrap();
	fs::remove_file(path).unwrap();
}

#[test]
fn a_drop_fills_the_screen_it_lands_on() {
	let ctx = egui::Context::default();
	let mut shell = Shell::new(&ctx, Settings::default(), None);
	shell.resolving.clear();
	let dir = std::env::temp_dir();
	let (a, b) = (PathBuf::from("a.pak"), PathBuf::from("b.pak"));

	shell.section = Section::Search;
	shell.take_dropped(&ctx, vec!["notes.txt".into(), a.clone()]);
	assert_eq!(shell.search_form.source.as_ref(), Some(&a));
	shell.take_dropped(&ctx, vec!["notes.txt".into()]);
	assert_eq!(shell.search_form.source.as_ref(), Some(&a));

	shell.section = Section::Compare;
	shell.take_dropped(&ctx, vec![a.clone()]);
	shell.take_dropped(&ctx, vec![b.clone()]);
	assert_eq!(shell.compare_form.spec(), Some((a.clone(), b.clone())));
	shell.take_dropped(&ctx, vec![b.clone(), a.clone()]);
	assert_eq!(shell.compare_form.spec(), Some((b, a.clone())));

	shell.section = Section::Pak;
	shell.take_dropped(&ctx, vec![a.clone(), dir.clone()]);
	assert_eq!(shell.pak_form.dir.as_ref(), Some(&dir));

	shell.section = Section::Convert;
	shell.take_dropped(&ctx, vec![a.clone(), "npc.xml".into()]);
	assert_eq!(shell.convert_form.input.as_deref(), Some(Path::new("npc.xml")));

	assert!(shell.section == Section::Convert && shell.resolving.is_empty());
	shell.section = Section::Browse;
	shell.take_dropped(&ctx, vec![a]);
	assert_eq!(shell.resolving.len(), 1);
}

#[test]
fn search_keeps_the_first_lines_even_when_workers_finish_out_of_order() {
	use aionpak_commons::search::{self, Query};
	use aionpak_commons::progress::Progress;
	let first = b"a\r\n".repeat(30_000);
	let second = b"b\r\n".repeat(30_000);
	let path = fixture("limited", &[("a.txt", &first), ("b.txt", &second)]);
	let reader = aionpak_commons::pak::PakReader::open(&path).unwrap();
	let query = Query::new("$", false, false).unwrap();
	assert_eq!(search::archive(&reader, "", &query, None, &Progress::default()).len(), 60_002);
	drop(reader);
	let slot = search_view::Slot::default();
	let job = jobs::search(path.clone(), query, vec![], slot.clone());
	let JobEvent::Done(result) = job.events.recv_timeout(Duration::from_secs(10)).unwrap();
	assert!(result.unwrap().contains("stopped at 50000"));
	let found = slot.lock().unwrap();
	assert!(found.capped);
	assert_eq!(found.groups.len(), 1);
	let hits = &found.groups[0].hits;
	assert_eq!(hits.len(), 50_000);
	assert_eq!(hits[0].entry, "a.txt");
	assert_eq!(hits[30_000].entry, "a.txt");
	assert_eq!(hits[30_001].entry, "b.txt");
	assert_eq!(hits[49_999].line, 19_999);
	fs::remove_file(path).unwrap();
}

#[test]
fn search_keeps_one_limit_across_archive_batches() {
	use aionpak_commons::progress::Progress;
	use aionpak_commons::search::{self, Query};

	let path = fixture("search-batches", &[("entry.txt", b"match\nmatch")]);
	let root = path.with_extension("src");
	fs::create_dir(&root).unwrap();
	let paths: Vec<PathBuf> = (0..66).map(|i| format!("{i:02}.pak").into()).collect();
	for rel in &paths {
		fs::copy(&path, root.join(rel)).unwrap();
	}
	let query = Query::new("match", true, false).unwrap().with_limit(129);
	let progress = Progress::default();
	let mut groups = Vec::new();
	search::archives(&root, &paths, &query, None, &progress, &mut |name, hits| {
		groups.push((name.to_owned(), hits.len()));
	});
	assert_eq!(groups.len(), 65);
	assert_eq!(progress.archives_done.load(std::sync::atomic::Ordering::Relaxed), 65);
	assert_eq!(progress.archives_total.load(std::sync::atomic::Ordering::Relaxed), 66);
	for (i, (label, lines)) in groups.iter().enumerate() {
		assert_eq!(label, &format!("{i:02}.pak"));
		assert_eq!(*lines, if i == 64 { 1 } else { 2 });
	}
	fs::remove_dir_all(root).unwrap();
	fs::remove_file(path).unwrap();
}

#[test]
fn adding_a_file_restores_the_folder_without_switching_tabs() {
	let ctx = egui::Context::default();
	let mut shell = Shell::new(&ctx, Settings { reopen: false, ..Settings::default() }, None);
	let path = fixture("drop-commit", &[("Data/one", b"1")]);
	let dir = path.with_extension("drop");
	fs::create_dir_all(&dir).unwrap();
	let name = "Текстовый документ.txt";
	let source = dir.join(name);
	fs::write(&source, b"added").unwrap();
	shell.section = Section::Browse;
	shell.archive = Some(browse::load(&path).unwrap());
	shell.folder = Some(FolderView::open(&ctx, dir.clone(), None));
	shell.settings.last_archive = Some(path.clone());
	shell.set_folder("data/".into());
	shell.take_dropped(&ctx, vec![source.clone()]);
	let deadline = Instant::now() + Duration::from_secs(10);
	let mut click = None;
	while shell.add_dialog.is_some() {
		assert!(Instant::now() < deadline, "Add dialog never completed");
		let mut input = egui::RawInput::default();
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
		let mut output = ctx.run_ui(input, |ui| shell.show_add_dialog(ui.ctx(), &theme::pal(ui.ctx())));
		output.textures_delta.clear();
		click = output.shapes.iter().find_map(|s| match &s.shape {
			egui::Shape::Text(t) if t.galley.text() == "Add" => Some(t.pos + t.galley.size() * 0.5),
			_ => None,
		});
		std::thread::sleep(Duration::from_millis(5));
	}
	assert!(shell.busy());
	assert_eq!(shell.settings.last_archive.as_ref(), Some(&path));
	shell.section = Section::Search;
	while shell.busy() || shell.loading.is_some() {
		assert!(Instant::now() < deadline);
		shell.poll(&ctx);
		std::thread::sleep(Duration::from_millis(5));
	}
	assert!(shell.section == Section::Search);
	assert_eq!(shell.settings.last_archive.as_ref(), Some(&path));
	assert_eq!(shell.folder_key, "data/");
	let archive = shell.archive.as_ref().unwrap();
	assert_eq!(archive.rows[1].name, format!("Data/{name}"));
	assert_eq!(browse::filter(&archive.rows, "документ"), vec![1]);
	assert_eq!(dnd::relative(&archive.reader.entries()[1].name, 1).as_deref(), Some(Path::new(name)));
	drop(shell);
	fs::remove_file(source).unwrap();
	fs::remove_dir(dir).unwrap();
	fs::remove_file(path.with_extension("pak.bak")).unwrap();
	fs::remove_file(path).unwrap();
}

#[test]
fn finishing_an_add_does_not_override_a_new_location() {
	let ctx = egui::Context::default();
	let mut shell = Shell::new(&ctx, Settings { reopen: false, ..Settings::default() }, None);
	let path = PathBuf::from("old.pak");
	shell.settings.last_archive = Some(path.clone());
	shell.adding = Some((path, "data/".into()));
	shell.close_archive();
	shell.add_finished(&ctx, false);
	assert!(shell.loading.is_none());
	assert!(shell.settings.last_archive.is_none());
}
