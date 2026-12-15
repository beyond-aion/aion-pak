use super::*;
use aionpak_commons::pak::{Codec, Flavor, PakWriter, WriteEntry};
use std::fs;

fn fixture(label: &str, entries: &[(&str, &[u8])]) -> PathBuf {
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
	keys.insert(RowKey::Entry(2));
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
	theme::install(&ctx, &settings.look, settings.density);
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
