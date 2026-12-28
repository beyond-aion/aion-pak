//! Plan a whole drop before asking for permission to replace any entries.
use super::*;

struct File {
	path: PathBuf,
	name: Vec<u8>,
	size: u64,
}

pub struct Addition {
	path: PathBuf,
	snapshot: Vec<(Vec<u8>, u32)>,
	new: Vec<File>,
	empty_dirs: Vec<Vec<u8>>,
	replace: HashMap<usize, File>,
	conflicts: Vec<String>,
}

impl Addition {
	pub fn plan(path: &Path, folder: &str, paths: &[PathBuf], progress: &Progress) -> Result<Self> {
		let reader = PakReader::open(path)?;
		let mut existing = HashMap::new();
		let mut dirs = HashSet::new();
		let mut snapshot = Vec::new();
		for (index, entry) in reader.entries().iter().enumerate() {
			progress.check()?;
			snapshot.push((entry.name.clone(), entry.crc));
			let key = names::lookup_key(&entry.name);
			for (i, &byte) in key.iter().enumerate() {
				if byte == b'/' {
					dirs.insert(key[..i].to_vec());
				}
			}
			if !key.ends_with(b"/") {
				existing.entry(key).and_modify(|v| *v = None).or_insert(Some(index));
			}
		}
		let mut plan = Self {
			path: path.into(),
			snapshot,
			new: vec![],
			empty_dirs: vec![],
			replace: HashMap::new(),
			conflicts: vec![],
		};
		let mut seen = HashSet::new();
		let target = path.canonicalize()?;
		let temp = temp_path(path).canonicalize().ok();
		let mut prefix = names::from_text(folder)?;
		if !prefix.is_empty() {
			prefix.push(b'/');
		}
		for root in paths {
			let parent = root
				.parent()
				.ok_or_else(|| Error::Format("Choose files or folders below the drive root".into()))?;
			let mut pending = vec![root.clone()];
			while let Some(path) = pending.pop() {
				progress.check()?;
				let metadata = fs::symlink_metadata(&path)?;
				if metadata.is_symlink() {
					continue;
				}
				#[cfg(windows)]
				{
					use std::os::windows::fs::MetadataExt;
					// Junctions and other reparse points can lead outside the selected tree.
					if metadata.file_attributes() & 0x400 != 0 {
						continue;
					}
				}
				if metadata.is_dir() {
					let mut children = Vec::new();
					for child in fs::read_dir(&path)? {
						progress.check()?;
						children.push(child?.path());
					}
					if !children.is_empty() {
						children.sort_unstable();
						pending.extend(children.into_iter().rev());
						continue;
					}
				} else if !metadata.is_file() || path.file_name().is_some_and(|n| n == manifest::FILE_NAME) {
					continue;
				}
				let source = path.canonicalize()?;
				if source == target || temp.as_ref() == Some(&source) {
					return Err(Error::Format(
						"The selection includes the destination archive or its temporary file".into(),
					));
				}
				let mut name = prefix.clone();
				name.extend(names::path_name(path.strip_prefix(parent).unwrap())?);
				names::entry_path(Path::new(""), &name)?;
				let mut key = names::lookup_key(&name);
				if metadata.is_dir() {
					if dirs.contains(&key) {
						continue;
					}
					name.push(b'/');
					key.push(b'/');
				} else if dirs.contains(&key) || !seen.insert(key.clone()) {
					return Err(Error::Format(format!(
						"{}: conflicting destination",
						names::to_text(&name)
					)));
				}
				for (i, &byte) in key.iter().enumerate() {
					if byte == b'/' {
						let dir = &key[..i];
						if existing.contains_key(dir) || seen.contains(dir) {
							return Err(Error::Format(format!("{} is a file", names::to_text(dir))));
						}
						dirs.insert(dir.to_vec());
					}
				}
				if metadata.is_dir() {
					plan.empty_dirs.push(name);
					continue;
				}
				let size = metadata.len();
				if size > u32::MAX as u64 {
					return Err(Error::Format(format!("{}: larger than 4 GiB", path.display())));
				}
				let file = File { path, name, size };
				match existing.get(&key) {
					None => plan.new.push(file),
					Some(Some(index)) => {
						plan.conflicts.push(names::to_text(&reader.entries()[*index].name));
						plan.replace.insert(*index, file);
					}
					Some(None) => {
						return Err(Error::Format(format!(
							"{} occurs twice in the archive",
							names::to_text(&file.name)
						)));
					}
				}
			}
		}
		if plan.new_count() == 0 && plan.replace.is_empty() {
			return Err(Error::Format("No new files or empty folders to add".into()));
		}
		Ok(plan)
	}

	pub fn conflicts(&self) -> &[String] {
		&self.conflicts
	}

	pub fn new_count(&self) -> usize {
		self.new.len() + self.empty_dirs.len()
	}

	pub fn apply(mut self, replace: bool, progress: &Progress) -> Result<usize> {
		if !replace {
			self.replace.clear();
		}
		let new_count = self.new_count();
		let count = new_count + self.replace.len();
		if count == 0 {
			return Ok(0);
		}
		progress.check()?;
		let path = &self.path;
		let flavor = PakReader::open(path)?.flavor();
		write_archive(path, flavor, move |writer| {
			let reader = PakReader::open(path)?;
			if reader
				.entries()
				.iter()
				.map(|e| (&e.name, e.crc))
				.ne(self.snapshot.iter().map(|(name, crc)| (name, *crc)))
			{
				return Err(Error::Format(
					"Archive changed. Drop the files again to review conflicts.".into(),
				));
			}
			let entries = reader.entries();
			let bytes = entries
				.iter()
				.enumerate()
				.map(|(i, e)| self.replace.get(&i).map_or(u64::from(e.compressed_size), |f| f.size))
				.sum::<u64>();
			progress.add_total(
				(entries.len() + new_count) as u64,
				bytes + self.new.iter().map(|f| f.size).sum::<u64>(),
			);
			let mut codec = Codec::new(9);
			for (i, e) in reader.entries().iter().enumerate() {
				progress.check()?;
				if let Some(file) = self.replace.get(&i) {
					file.write(writer, &e.name, Some((&reader, e)), &mut codec, progress)?;
				} else {
					Prepared::copy(&reader, e)?.write(writer, &e.name, e.time)?;
					progress.advance(1, u64::from(e.compressed_size));
				}
			}
			for file in self.new {
				progress.check()?;
				file.write(writer, &file.name, None, &mut codec, progress)?;
			}
			for dir in self.empty_dirs {
				progress.check()?;
				Prepared::empty().write(writer, &dir, crate::pak::dos_now())?;
				progress.advance(1, 0);
			}
			progress.check()?;
			keep_backup(path)
		})?;
		Ok(count)
	}
}

impl File {
	fn write(
		&self,
		writer: &mut FileWriter,
		name: &[u8],
		original: Option<(&PakReader, &Entry)>,
		codec: &mut Codec,
		progress: &Progress,
	) -> Result<()> {
		let label = names::to_text(name);
		progress.set_current(&label);
		let mut bytes = fs::read(&self.path).map_err(|e| Error::Format(format!("{}: {e}", self.path.display())))?;
		if let Some((reader, entry)) = original
			&& xml::is_xml_name(&label)
		{
			let old = match reader.read(entry, codec) {
				Ok(old) => Some(old),
				// Replacing a damaged entry is how it gets repaired; its format is lost with it.
				Err(Error::Format(e)) => {
					progress.warn(format!("{e}; the damaged file was replaced with the new one as supplied"));
					None
				}
				Err(e) => return Err(e),
			};
			if let Some(old) = old
				&& old != bytes
			{
				let source = self.path.file_name().unwrap().to_string_lossy();
				let encoded =
					replacement(&old, &label, &bytes, &source).map_err(|e| Error::Format(format!("{label}: {e}")))?;
				if encoded.converted {
					progress.warn(format!("{label}: stored UTF-8 text as UTF-16 for the client"));
				}
				bytes = encoded.data;
			}
		}
		Prepared::compress(bytes, codec, &label)?.write(writer, name, crate::pak::dos_now())?;
		progress.advance(1, self.size);
		Ok(())
	}
}

fn replacement(old: &[u8], name: &str, data: &[u8], source: &str) -> Result<xml::Encoded> {
	let form = xml::detect(old);
	if form == Form::Compiled {
		// The archive already holds this file compiled, so its name does not matter: Material.pak ships materials.xml so.
		// Decoding also checks compiled input, and needs the source name for encrypted input.
		let incoming = match xml::detect(data) {
			Form::Encrypted | Form::Compiled => Some(xml::decode_view(data, source, Encoding::Utf8)?),
			_ => None,
		};
		let data = match &incoming {
			Some(decoded) if decoded.form == Form::Encrypted => &decoded.text,
			_ => data,
		};
		return xml::restore(data, form, None, name, true);
	}
	let original = xml::decode_view(old, name, Encoding::Utf8)?;
	let incoming = xml::decode_view(data, source, Encoding::Utf8)?;
	// Some client files use XML fragments. Require a full document only if the previous one was valid.
	if !xml::is_html_name(name) && xml::encode(&original.text, Form::Compiled, "check.xml").is_ok() {
		xml::encode(&incoming.text, Form::Compiled, "check.xml")?;
	}
	xml::restore(&incoming.text, form, original.utf8.as_ref(), name, true)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn encoded_sources_are_not_wrapped_twice() -> Result<()> {
		let name = "items.xml";
		let compiled = xml::encode(b"<old/>", Form::Compiled, name)?.data;
		let new = xml::encode(b"<new/>", Form::Compiled, name)?.data;
		assert_eq!(replacement(&compiled, name, &new, name)?.data, new);
		let encrypted = xml::encode(b"<new/>", Form::Encrypted, name)?.data;
		let converted = replacement(&compiled, name, &encrypted, name)?.data;
		assert_eq!(converted, new);

		for input in [&b"<new/>"[..], &new, &encrypted] {
			assert_eq!(replacement(&compiled, "materials.xml", input, name)?.data, new);
		}
		let renamed = replacement(&compiled, "other.xml", &encrypted, name)?.data;
		assert_eq!(renamed, new);

		let page = "quest.html";
		let old = xml::encode(b"<br>old", Form::Encrypted, page)?.data;
		let input = xml::encode(b"<br>new", Form::Encrypted, page)?.data;
		let encoded = replacement(&old, page, &input, page)?.data;
		assert_eq!(xml::detect(&encoded), Form::Encrypted);
		assert_eq!(xml::decode(&encoded, page, Encoding::Utf8)?.text, b"<br>new");
		Ok(())
	}

	#[test]
	fn replacements_restore_the_archive_form_and_reject_broken_xml() -> Result<()> {
		let dir = std::env::temp_dir().join(format!("aionpak-drop-xml-{}", std::process::id()));
		fs::create_dir_all(&dir)?;
		let path = dir.join("test.pak");
		let progress = Progress::default();
		let forms = [Form::Compiled, Form::Encrypted, Form::Utf16, Form::Text];
		let mut paths = Vec::new();
		write_archive(&path, Flavor::Aion, |writer| {
			for form in forms {
				let name = format!("items-{form:?}.xml");
				let stored = xml::encode(b"<old/>", form, &name)?.data;
				Prepared::compress(stored, &mut Codec::new(1), &name)?.write(
					writer,
					name.as_bytes(),
					DosTime::default(),
				)?;
				let source = dir.join(name);
				fs::write(&source, b"<new/>")?;
				paths.push(source);
			}
			Ok(())
		})?;
		let new = dir.join("added.xml");
		fs::write(&new, b"<added/>")?;
		paths.push(new);
		let apply = || Addition::plan(&path, "", &paths, &progress)?.apply(true, &progress);
		assert_eq!(apply()?, 5);
		let reader = PakReader::open(&path)?;
		let mut codec = Codec::new(1);
		for (entry, form) in reader.entries().iter().zip(forms) {
			let bytes = reader.read(entry, &mut codec)?;
			assert_eq!(xml::detect(&bytes), form);
			let decoded = xml::decode(&bytes, &entry.name_lossy(), Encoding::Utf8)?;
			assert!(String::from_utf8_lossy(&decoded.text).contains("<new"));
		}
		assert_eq!(reader.read(&reader.entries()[4], &mut codec)?, b"<added/>");
		drop(reader);
		let before = fs::read(&path)?;
		fs::write(&paths[0], b"<another/>")?;
		fs::write(&paths[2], b"<broken></other>")?;
		assert!(apply().is_err());
		assert_eq!(fs::read(&path)?, before);
		fs::remove_dir_all(dir)?;
		Ok(())
	}

	#[test]
	fn a_damaged_entry_can_be_replaced() -> Result<()> {
		let dir = std::env::temp_dir().join(format!("aionpak-damaged-{}", std::process::id()));
		fs::create_dir_all(&dir)?;
		let path = dir.join("test.pak");
		write_archive(&path, Flavor::Aion, |w| {
			let mut entry = Prepared::compress(b"<old/>".to_vec(), &mut Codec::new(1), "a.xml")?;
			entry.crc ^= 1;
			entry.write(w, b"a.xml", DosTime::default())
		})?;
		let source = dir.join("a.xml");
		fs::write(&source, b"<new/>")?;
		let progress = Progress::default();
		assert_eq!(Addition::plan(&path, "", &[source], &progress)?.apply(true, &progress)?, 1);
		let reader = PakReader::open(&path)?;
		assert_eq!(reader.read(&reader.entries()[0], &mut Codec::new(1))?, b"<new/>");
		assert_eq!(progress.problems_from(0).len(), 1);
		drop(reader);
		fs::remove_dir_all(dir)?;
		Ok(())
	}

	#[test]
	fn an_empty_folder_survives_add_and_extract() -> Result<()> {
		let dir = std::env::temp_dir().join(format!("aionpak-empty-{}", std::process::id()));
		let path = dir.join("test.pak");
		let root = dir.join("Tree");
		fs::create_dir_all(root.join("Empty"))?;
		write_archive(&path, Flavor::Aion, |w| {
			Prepared::empty().write(w, b"file", DosTime::default())
		})?;
		let progress = Progress::default();
		let plan = |folder| Addition::plan(&path, folder, std::slice::from_ref(&root), &progress);
		assert!(plan("file").is_err());
		let drop = plan("Data")?;
		assert_eq!(drop.new_count(), 1);
		assert_eq!(drop.apply(false, &progress)?, 1);
		assert!(plan("Data").is_err());
		let out = dir.join("out");
		let opts = ExtractOptions {
			decode: None,
			filter: None,
			force: false,
		};
		extract(&PakReader::open(&path)?, "test", &out, &opts, &progress)?;
		assert!(out.join("Data/Tree/Empty").is_dir());
		fs::remove_dir_all(dir)?;
		Ok(())
	}

	#[cfg(any(unix, windows))]
	#[test]
	fn a_dropped_link_cannot_import_an_external_tree() -> Result<()> {
		let dir = std::env::temp_dir().join(format!("aionpak-links-{}", std::process::id()));
		let path = dir.join("test.pak");
		let root = dir.join("Tree");
		let outside = dir.join("Outside");
		let link = root.join("Link");
		fs::create_dir_all(&root)?;
		fs::create_dir_all(&outside)?;
		fs::write(outside.join("hidden.txt"), b"outside")?;
		fs::write(root.join("inside.txt"), b"inside")?;
		#[cfg(unix)]
		std::os::unix::fs::symlink(&outside, &link)?;
		#[cfg(windows)]
		{
			// A junction works even when Windows denies unprivileged symlink creation.
			let result = std::process::Command::new("powershell.exe")
				.args([
					"-NoProfile",
					"-NonInteractive",
					"-Command",
					"New-Item -ItemType Junction -Path $env:TEST_LINK -Target $env:TEST_TARGET -ErrorAction Stop",
				])
				.env("TEST_LINK", &link)
				.env("TEST_TARGET", &outside)
				.output()?;
			assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
		}
		write_archive(&path, Flavor::Aion, |w| {
			Prepared::empty().write(w, b"file", DosTime::default())
		})?;
		let progress = Progress::default();
		assert!(Addition::plan(&path, "", &[link], &progress).is_err());
		let plan = Addition::plan(&path, "", &[root], &progress)?;
		assert_eq!(plan.new_count(), 1);
		assert_eq!(plan.new[0].name, b"Tree/inside.txt");
		fs::remove_dir_all(dir)?;
		Ok(())
	}

	#[test]
	fn a_drop_is_one_update_with_a_single_original_backup() -> Result<()> {
		let dir = std::env::temp_dir().join(format!("aionpak-drop-{}", std::process::id()));
		fs::create_dir_all(dir.join("Sub/deep"))?;
		let path = dir.join("test.pak");
		let backup = dir.join("test.pak.bak");
		let progress = Progress::default();
		write_archive(&path, Flavor::Aion, |writer| {
			let old = Prepared::compress(b"original".to_vec(), &mut Codec::new(1), "old")?;
			old.write(writer, b"Data\\Old.txt", DosTime::default())?;
			old.write(writer, b"keep", DosTime::default())
		})?;
		let original = fs::read(&path)?;
		let old = dir.join("old.txt");
		fs::write(&old, b"replacement")?;
		fs::write(dir.join("Sub/deep/in.pak"), b"nested")?;
		fs::write(dir.join("Sub/.aionpak"), b"manifest")?;
		let plan = |paths: &[PathBuf]| Addition::plan(&path, "Data", paths, &progress);
		assert!(plan(std::slice::from_ref(&path)).is_err());
		assert!(plan(&[old.clone(), old.clone()]).is_err());
		let single = || plan(std::slice::from_ref(&old));
		assert_eq!(single()?.apply(false, &progress)?, 0);
		assert!(!backup.exists());
		let stale = single()?;
		let batch = plan(&[old.clone(), dir.join("Sub")])?;
		assert_eq!(batch.new_count(), 1);
		assert_eq!(batch.conflicts(), &["Data\\Old.txt"]);
		assert_eq!(batch.apply(false, &progress)?, 1);
		assert!(stale.apply(true, &progress).is_err());
		assert_eq!(fs::read(&backup)?, original);
		let check = |expected: &[u8]| -> Result<()> {
			let reader = PakReader::open(&path)?;
			let entries = reader.entries();
			assert_eq!(entries.len(), 3);
			assert_eq!(entries[0].name, b"Data\\Old.txt");
			assert_eq!(entries[2].name, b"Data/Sub/deep/in.pak");
			let mut codec = Codec::new(1);
			assert_eq!(reader.read(&entries[0], &mut codec)?, expected);
			assert_eq!(reader.read(&entries[1], &mut codec)?, b"original");
			assert_eq!(reader.read(&entries[2], &mut codec)?, b"nested");
			Ok(())
		};
		check(b"original")?;
		assert_eq!(single()?.apply(true, &progress)?, 1);
		check(b"replacement")?;
		assert_eq!(fs::read(&backup)?, original);
		let before = fs::read(&path)?;
		let missing = single()?;
		fs::remove_file(&old)?;
		assert!(missing.apply(true, &progress).is_err());
		assert_eq!(fs::read(&path)?, before);
		assert!(!temp_path(&path).exists());
		let cancelled = plan(&[dir.join("Sub")])?;
		progress.cancel();
		assert!(matches!(cancelled.apply(true, &progress), Err(Error::Cancelled)));
		assert_eq!(fs::read(&path)?, before);
		fs::remove_dir_all(dir)?;
		Ok(())
	}
}
