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
			replace: HashMap::new(),
			conflicts: vec![],
		};
		let mut seen = HashSet::new();
		let target = path.canonicalize()?;
		let temp = target.with_extension("pak.tmp");
		let mut prefix = names::from_text(folder)?;
		if !prefix.is_empty() {
			prefix.push(b'/');
		}
		for root in paths {
			let parent = root
				.parent()
				.ok_or_else(|| Error::Format("Choose files or folders below the drive root".into()))?;
			for item in walkdir::WalkDir::new(root).follow_root_links(false).sort_by_file_name() {
				progress.check()?;
				let item = item.map_err(|e| Error::Io(e.into()))?;
				if !item.file_type().is_file() || item.file_name() == manifest::FILE_NAME {
					continue;
				}
				let path = item.into_path();
				let source = path.canonicalize()?;
				if source == target || source == temp {
					return Err(Error::Format(
						"The selection includes the destination archive or its temporary file".into(),
					));
				}
				let mut name = prefix.clone();
				name.extend(names::path_name(path.strip_prefix(parent).unwrap())?);
				names::entry_path(Path::new(""), &name)?;
				let key = names::lookup_key(&name);
				if dirs.contains(&key) || !seen.insert(key.clone()) {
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
				let size = path.metadata()?.len();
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
		if plan.new.is_empty() && plan.replace.is_empty() {
			return Err(Error::Format("No files to add".into()));
		}
		Ok(plan)
	}

	pub fn conflicts(&self) -> &[String] {
		&self.conflicts
	}

	pub fn new_count(&self) -> usize {
		self.new.len()
	}

	pub fn apply(mut self, replace: bool, progress: &Progress) -> Result<usize> {
		if !replace {
			self.replace.clear();
		}
		let count = self.new.len() + self.replace.len();
		if count == 0 {
			return Ok(0);
		}
		progress.check()?;
		let path = &self.path;
		let reader = PakReader::open(path)?;
		let flavor = reader.flavor();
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
			(entries.len() + self.new.len()) as u64,
			bytes + self.new.iter().map(|f| f.size).sum::<u64>(),
		);
		let mut codec = Codec::new(9);
		write_archive(path, flavor, move |writer| {
			for (i, e) in reader.entries().iter().enumerate() {
				progress.check()?;
				if let Some(file) = self.replace.get(&i) {
					file.write(writer, &e.name, &mut codec, progress)?;
				} else {
					Prepared::copy(&reader, e)?.write(writer, &e.name, e.time)?;
					progress.advance(1, u64::from(e.compressed_size));
				}
			}
			for file in self.new {
				progress.check()?;
				file.write(writer, &file.name, &mut codec, progress)?;
			}
			progress.check()?;
			keep_backup(path)
		})?;
		Ok(count)
	}
}

impl File {
	fn write(&self, writer: &mut FileWriter, name: &[u8], codec: &mut Codec, progress: &Progress) -> Result<()> {
		let label = names::to_text(name);
		progress.set_current(&label);
		let bytes = fs::read(&self.path).map_err(|e| Error::Format(format!("{}: {e}", self.path.display())))?;
		Prepared::compress(bytes, codec, &label)?.write(writer, name, crate::pak::dos_now())?;
		progress.advance(1, self.size);
		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;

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
		assert!(!path.with_extension("pak.tmp").exists());
		let cancelled = plan(&[dir.join("Sub")])?;
		progress.cancel();
		assert!(matches!(cancelled.apply(true, &progress), Err(Error::Cancelled)));
		assert_eq!(fs::read(&path)?, before);
		fs::remove_dir_all(dir)?;
		Ok(())
	}
}
