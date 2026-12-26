//! Searching inside archives: the text of every entry, with compiled, encrypted and UTF-16 XML and HTML turned into
//! UTF-8 first, so a search sees what a decoded extraction would show and not the stored bytes.

use crate::names;
use crate::ops::NameFilter;
use crate::ops::{BIG_BYTES, WINDOW_BYTES};
use crate::pak::{Codec, CodecPool, Entry, PakReader};
use crate::progress::Progress;
use crate::xml::{self, Encoding, Form};
use rayon::prelude::*;
use regex::bytes::{Regex, RegexBuilder};
use regex_syntax::hir::{Class, Hir, HirKind};
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

/// Lines longer than this are cut around the match in a hit.
const LINE_CHARS: usize = 240;
/// Data with a NUL byte in its first 8 KiB, after decoding, is binary and not searched, as grep and ripgrep do.
const BINARY_PROBE: usize = 8192;

/// Words of the markup a rendering of compiled XML adds around the strings of its pool: the declaration, the
/// entities and CDATA. One per line, as the pool text is.
const MARKUP_WORDS: &str = "xml\nversion\n1.0\nencoding\nUTF-8\namp\nlt\ngt\nquot\nCDATA\n";

/// Files of these kinds are never text: they are skipped without being unpacked.
const BINARY_EXTENSIONS: [&str; 18] = [
	"dds", "tga", "png", "jpg", "jpeg", "bmp", "ogg", "wav", "mp3", "cgf", "cga", "caf", "chr", "anm", "ttf", "otf",
	"fsb", "swf",
];

fn is_binary_name(name: &str) -> bool {
	name.rsplit_once('.')
		.is_some_and(|(_, extension)| BINARY_EXTENSIONS.iter().any(|known| extension.eq_ignore_ascii_case(known)))
}

/// What to look for.
pub struct Query {
	limit: Option<usize>,
	regex: Regex,
	/// Text that every match contains, one of several alternatives, as a regex in the case the query uses. `None`
	/// when the pattern requires no text (`\d+`, `.`).
	required: Option<Regex>,
	/// Every alternative of `required` is plain text without markup characters or white space, so where a match
	/// in a rendering of compiled XML holds it, it lies inside one string of the pool or one word of the markup: a
	/// file whose pool holds none of them is skipped without being rendered.
	pool_check: bool,
	/// `required` as UTF-16LE bytes, so UTF-16 files without it are skipped unconverted.
	utf16: Option<Regex>,
	/// No match can take in a line break, so the line where `utf16` finds the required text is the line of the
	/// match, and only that line needs converting; and UTF-16 text can be searched in pieces split at line breaks.
	line_local: bool,
	/// No match lies in an XML declaration, so UTF-16 XML can be searched without rewriting its declaration to say
	/// UTF-8, as decoding does.
	declaration_safe: bool,
}

/// A byte pattern (source) for `text` encoded as UTF-16LE, at any alignment. With `ignore_case` only ASCII text gets
/// one: its case variants are known (with the Kelvin sign and the long s, which fold to k and s), while other
/// scripts fold in ways not worth reproducing for a shortcut.
fn utf16_source(text: &str, ignore_case: bool) -> Option<String> {
	if text.is_empty() || (ignore_case && !text.is_ascii()) {
		return None;
	}
	let mut source = String::new();
	for c in text.chars() {
		let mut variants = vec![c];
		if ignore_case && c.is_ascii_alphabetic() {
			variants = vec![c.to_ascii_lowercase(), c.to_ascii_uppercase()];
			match c.to_ascii_lowercase() {
				'k' => variants.push('\u{212a}'),
				's' => variants.push('\u{17f}'),
				_ => {}
			}
		}
		let alternatives: Vec<String> = variants
			.iter()
			.map(|v| {
				let mut units = [0u16; 2];
				v.encode_utf16(&mut units).iter().flat_map(|u| u.to_le_bytes()).map(|b| format!("\\x{b:02x}")).collect()
			})
			.collect();
		source.push_str(&format!("(?:{})", alternatives.join("|")));
	}
	Some(source)
}

/// Whether plain text `text` can only match inside one string of a compiled XML's pool (or `MARKUP_WORDS`).
/// Markup characters and white space could join a pool string to the markup around it, and text made only of
/// digits, hex letters, `x` and `#` could match inside a character reference like `&#x1F;`.
fn fits_pool(text: &str) -> bool {
	!text.is_empty()
		&& !text.chars().any(|c| c.is_whitespace() || "<>&;\"'=/!?[]".contains(c))
		&& !text.chars().all(|c| c.is_ascii_hexdigit() || matches!(c, 'x' | 'X' | '#'))
}

/// More alternatives than this make a shortcut not worth its own search.
const MAX_REQUIRED: usize = 16;

/// Texts of which every match of `hir` contains at least one, or `None`. Of the parts of a sequence the one with the
/// longest shortest alternative is taken; an alternation needs every branch to require something.
fn required(hir: &Hir) -> Option<Vec<String>> {
	match hir.kind() {
		HirKind::Literal(literal) => std::str::from_utf8(&literal.0).ok().map(|s| vec![s.to_owned()]),
		HirKind::Capture(capture) => required(&capture.sub),
		HirKind::Repetition(repetition) if repetition.min >= 1 => required(&repetition.sub),
		HirKind::Concat(parts) => {
			let score = |set: &Vec<String>| set.iter().map(|s| s.chars().count()).min().unwrap_or(0);
			parts.iter().filter_map(required).max_by_key(score)
		}
		HirKind::Alternation(branches) => {
			let mut all = Vec::new();
			for branch in branches {
				all.extend(required(branch)?);
			}
			all.sort();
			all.dedup();
			(all.len() <= MAX_REQUIRED).then_some(all)
		}
		_ => None,
	}
}

/// Whether some match of `hir` can contain a line break.
fn spans_lines(hir: &Hir) -> bool {
	match hir.kind() {
		HirKind::Literal(literal) => literal.0.contains(&b'\n'),
		HirKind::Class(Class::Unicode(class)) => class.ranges().iter().any(|r| r.start() <= '\n' && '\n' <= r.end()),
		HirKind::Class(Class::Bytes(class)) => class.ranges().iter().any(|r| r.start() <= b'\n' && b'\n' <= r.end()),
		HirKind::Capture(capture) => spans_lines(&capture.sub),
		HirKind::Repetition(repetition) => spans_lines(&repetition.sub),
		HirKind::Concat(parts) | HirKind::Alternation(parts) => parts.iter().any(spans_lines),
		HirKind::Empty | HirKind::Look(_) => false,
	}
}

impl Query {
	/// Return at most the first `limit` matching lines in archive order. CLI searches are unlimited.
	pub fn with_limit(mut self, limit: usize) -> Self {
		self.limit = Some(limit);
		self
	}

	/// `literal` takes the pattern as plain text; otherwise it is a regular expression in the syntax of the
	/// `regex` crate. Case is ignored with `ignore_case`.
	pub fn new(pattern: &str, literal: bool, ignore_case: bool) -> Result<Self, regex::Error> {
		// A leading (?i) is the same as ignoring case, which the shortcuts know how to do.
		if !literal && let Some(rest) = pattern.strip_prefix("(?i)") {
			return Query::new(rest, false, true);
		}
		let source = if literal { Cow::Owned(regex::escape(pattern)) } else { Cow::Borrowed(pattern) };
		let regex = RegexBuilder::new(&source)
			.case_insensitive(ignore_case)
			// `.` and `$` work on lines, as in a text editor's search.
			.multi_line(true)
			.size_limit(64 << 20)
			.build()?;
		// The shortcuts read the pattern case-sensitively and apply the case themselves; a (?i) inside it turns
		// letters into classes, which simply require less.
		let hir = regex_syntax::ParserBuilder::new().multi_line(true).build().parse(&source).ok();
		let texts = hir.as_ref().and_then(required).filter(|texts| texts.iter().all(|t| !t.is_empty()));
		let line_local = hir.as_ref().is_some_and(|hir| !spans_lines(hir));
		let escaped = |texts: &[String]| texts.iter().map(|t| regex::escape(t)).collect::<Vec<_>>().join("|");
		let required = texts.as_ref().and_then(|texts| {
			RegexBuilder::new(&escaped(texts)).case_insensitive(ignore_case).build().ok()
		});
		// A UTF-16 file is searched after its declaration is rewritten to say UTF-8 (or one is added); a pattern
		// that matches a declaration must see the converted text.
		let declarations: [&[u8]; 2] =
			[b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>", b"<?xml version=\"1.0\" encoding=\"UTF-16\"?>"];
		let declaration_safe = !declarations.iter().any(|d| regex.is_match(d));
		let utf16 = texts
			.as_ref()
			.filter(|_| declaration_safe)
			.and_then(|texts| texts.iter().map(|t| utf16_source(t, ignore_case)).collect::<Option<Vec<_>>>())
			.and_then(|sources| RegexBuilder::new(&format!("(?-u){}", sources.join("|"))).unicode(false).build().ok());
		Ok(Query {
			limit: None,
			regex,
			pool_check: required.is_some() && texts.as_ref().is_some_and(|texts| texts.iter().all(|t| fits_pool(t))),
			required,
			utf16,
			line_local,
			declaration_safe,
		})
	}
}

/// A line of an entry that matches.
#[derive(Clone, Debug)]
pub struct Hit {
	/// The entry's name inside the archive.
	pub entry: String,
	/// From 1.
	pub line: usize,
	/// The line, cut to about `LINE_CHARS` characters around the first match in it.
	pub text: String,
	/// Where the first match lies in `text`, in bytes.
	pub at: std::ops::Range<usize>,
}

/// Parallel entries share one allowance. If later entries used it up first, the ordered consumer
/// finishes the interrupted entry with its own remaining allowance.
#[derive(Default)]
struct Scan<'a> {
	progress: Option<&'a Progress>,
	room: Option<&'a AtomicUsize>,
	interrupted: AtomicBool,
}

impl Scan<'_> {
	fn stopped(&self) -> bool {
		if self.progress.is_some_and(Progress::cancelled) {
			return true;
		}
		if self.room.is_some_and(|room| room.load(Relaxed) == 0) {
			self.interrupted.store(true, Relaxed);
			return true;
		}
		false
	}

	fn reserve(&self) -> bool {
		if let Some(room) = self.room
			&& room.try_update(Relaxed, Relaxed, |n| n.checked_sub(1)).is_err()
		{
			self.interrupted.store(true, Relaxed);
			return false;
		}
		true
	}
}

struct Render<'a> {
	text: String,
	scan: &'a Scan<'a>,
}

impl xml::text::Out for Render<'_> {
	fn cancelled(&self) -> bool {
		self.scan.stopped()
	}

	fn push(&mut self, c: char) {
		self.text.push(c);
	}

	fn push_str(&mut self, s: &str) {
		self.text.push_str(s);
	}
}

/// The text a search looks at: decoded XML and HTML, UTF-16 as UTF-8, other data as it is. `None` for binary data,
/// and for compiled XML that cannot match `query` (see `Query::pool_check`).
fn searchable<'a>(name: &str, data: &'a [u8], query: &Query, scan: &Scan) -> Option<Cow<'a, [u8]>> {
	let form = xml::detect(data);
	if form == Form::Compiled
		&& query.pool_check
		&& xml::is_xml_name(name)
		&& let Ok(pool) = xml::compiled::pool_text(data)
		&& let Some(required) = &query.required
		&& !required.is_match(pool.as_bytes())
		&& !required.is_match(MARKUP_WORDS.as_bytes())
	{
		return None;
	}
	let decoded = match form {
		Form::Compiled | Form::Encrypted if !xml::is_xml_name(name) => None,
		Form::Compiled => {
			let mut output = Render {
				text: String::with_capacity(data.len() * 5),
				scan,
			};
			xml::text::write(data, "UTF-8", &mut output)
				.ok()
				.map(|()| output.text.into_bytes())
		}
		// UTF-16 text that is not XML is only converted: decoding would put an XML declaration in front of it.
		Form::Text | Form::Utf16 if !xml::is_xml_name(name) => match xml::as_text(data) {
			Ok(text) if text.as_ptr() != data.as_ptr() => Some(text.into_owned().into_bytes()),
			_ => None,
		},
		Form::Text if !data.starts_with(&[0xff, 0xfe]) && !data.starts_with(&[0xfe, 0xff]) => None,
		_ => xml::decode(data, name, Encoding::Utf8).ok().map(|d| d.text),
	};
	let text = match decoded {
		Some(text) => Cow::Owned(text),
		None => Cow::Borrowed(data),
	};
	let probe = &text[..text.len().min(BINARY_PROBE)];
	(!probe.contains(&0)).then_some(text)
}

const LF: [u8; 2] = [b'\n', 0];

/// Whether a UTF-16LE code unit `LF` starts at `i` of `units`, which starts at a unit boundary.
fn lf_at(units: &[u8], i: usize) -> bool {
	i.is_multiple_of(2) && units.get(i..i + 2) == Some(&LF)
}

fn count_lf(units: &[u8]) -> usize {
	memchr::memchr_iter(b'\n', units).filter(|&i| lf_at(units, i)).count()
}

/// The matching lines of UTF-16LE text (without its byte order mark), found in the UTF-16 itself with `utf16`; only
/// those lines are converted, to be matched again with the query and cut as `lines` cuts them. The same hits as
/// `lines` over the converted text, without converting a 200 MB file to find three lines in it.
fn utf16_lines(entry: &str, units: &[u8], query: &Query, utf16: &Regex, scan: &Scan) -> Vec<Hit> {
	let mut hits = Vec::new();
	// Decoding XML without a declaration puts one in front, on a line of its own, and the lines are numbered as the
	// decoded file shows them (in the preview, or extracted).
	let (mut at, mut line, mut counted) = (0, first_line(entry, units), 0);
	while !scan.stopped()
		&& let Some(found) = utf16.find_at(units, at)
	{
		// A match across two code units is no match; one starting a byte later may still be.
		if !found.start().is_multiple_of(2) {
			at = found.start() + 1;
			continue;
		}
		let start = memchr::memrchr_iter(b'\n', &units[..found.start()])
			.find(|&i| lf_at(units, i))
			.map_or(0, |i| i + 2);
		let end = memchr::memchr_iter(b'\n', &units[found.start()..])
			.map(|i| found.start() + i)
			.find(|&i| lf_at(units, i))
			.unwrap_or(units.len());
		line += count_lf(&units[counted..start]);
		counted = start;
		at = end + 2;
		let text: String = char::decode_utf16(
			units[start..end]
				.as_chunks::<2>()
				.0
				.iter()
				.map(|u| u16::from_le_bytes(*u)),
		)
		.map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
		.collect();
		hits.extend(
			lines(entry, text.as_bytes(), query, scan)
				.into_iter()
				.map(|hit| Hit { line, ..hit }),
		);
		if at >= units.len() {
			break;
		}
	}
	hits
}

/// UTF-16 text is converted and searched in pieces of about this many bytes, in parallel, so one 200 MB file does
/// not keep a single thread busy while the others wait.
const PIECE_BYTES: usize = 4 << 20;

/// Line 1 of UTF-16LE `units` as decoding shows it: XML without a declaration gets one in front.
fn first_line(entry: &str, units: &[u8]) -> usize {
	if xml::is_xml_name(entry) && !utf16_declares(units) {
		2
	} else {
		1
	}
}

/// The matching lines of UTF-16LE text (without its byte order mark) for a query no match of which crosses a line
/// break: the text is split at line breaks into pieces that are converted and searched in parallel.
fn utf16_pieces(entry: &str, units: &[u8], query: &Query, piece_bytes: usize, scan: &Scan) -> Vec<Hit> {
	let mut bounds = vec![0];
	while let Some(&last) = bounds.last()
		&& units.len() - last > piece_bytes
	{
		let from = last + piece_bytes;
		let next = memchr::memchr_iter(b'\n', &units[from..])
			.map(|i| from + i)
			.find(|&i| lf_at(units, i))
			.map_or(units.len(), |i| i + 2);
		bounds.push(next);
	}
	if bounds.last() != Some(&units.len()) {
		bounds.push(units.len());
	}
	let search_piece = |w: &[usize]| {
		if scan.stopped() {
			return (0, Vec::new());
		}
		let piece = &units[w[0]..w[1]];
		let (text, _) = encoding_rs::UTF_16LE.decode_without_bom_handling(piece);
		(count_lf(piece), lines(entry, text.as_bytes(), query, scan))
	};
	let mut line = first_line(entry, units) - 1;
	let mut hits = Vec::new();
	let mut append = |(breaks, piece): (usize, Vec<Hit>)| {
		hits.extend(piece.into_iter().map(|hit| Hit {
			line: line + hit.line,
			..hit
		}));
		line += breaks;
	};
	if scan.room.is_some() {
		// Only a prefix of this file may fit. Keep its pieces in order.
		for w in bounds.windows(2) {
			if scan.stopped() {
				break;
			}
			append(search_piece(w));
		}
	} else {
		let pieces: Vec<_> = bounds.par_windows(2).map(search_piece).collect();
		pieces.into_iter().for_each(append);
	}
	hits
}

/// Whether UTF-16LE text opens with an XML declaration, after white space.
fn utf16_declares(units: &[u8]) -> bool {
	let head = &units[..units.len().min(256)];
	let text: String = char::decode_utf16(head.as_chunks::<2>().0.iter().map(|u| u16::from_le_bytes(*u)))
		.map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
		.collect();
	text.trim_start_matches(['\u{feff}', ' ', '\t', '\r', '\n'])
		.starts_with("<?xml")
}

/// The matching lines of `text`, one hit per line.
fn lines(entry: &str, text: &[u8], query: &Query, scan: &Scan) -> Vec<Hit> {
	let mut hits = Vec::new();
	let mut line = 1;
	let mut counted = 0;
	let mut next = 0;
	for found in query.regex.find_iter(text) {
		if scan.stopped() {
			break;
		}
		if found.start() < next {
			continue;
		}
		if !scan.reserve() {
			break;
		}
		let start = memchr::memrchr(b'\n', &text[..found.start()]).map_or(0, |i| i + 1);
		let end = memchr::memchr(b'\n', &text[found.start()..]).map_or(text.len(), |i| found.start() + i);
		line += text[counted..start].iter().filter(|&&b| b == b'\n').count();
		counted = start;
		next = end + 1;
		let content = &text[start..end];
		let content = content.strip_suffix(b"\r").unwrap_or(content);
		// A zero-width match at the LF of CRLF lies past the stripped CR.
		let from = (found.start() - start).min(content.len());
		let to = (found.end() - start).min(content.len());
		hits.push(cut(entry, line, content, from, to));
	}
	hits
}

/// A hit for the match at `from..to` of `content`, which is cut to the match and some text on either side.
fn cut(entry: &str, line: usize, content: &[u8], from: usize, to: usize) -> Hit {
	let (mut start, mut end) = (0, content.len());
	if end > LINE_CHARS * 2 {
		let margin = LINE_CHARS / 3;
		start = from.saturating_sub(margin);
		end = (to.max(from + 1) + LINE_CHARS - margin).min(content.len());
	}
	let before = String::from_utf8_lossy(&content[start..from]);
	let matched = String::from_utf8_lossy(&content[from..to]);
	let after = String::from_utf8_lossy(&content[to..end]);
	let lead = if start > 0 { "…" } else { "" };
	let tail = if end < content.len() { "…" } else { "" };
	let head = format!("{lead}{}", before.trim_start());
	let at = head.len()..head.len() + matched.len();
	Hit {
		entry: entry.to_owned(),
		line,
		text: format!("{head}{matched}{}{tail}", after.trim_end()),
		at,
	}
}

fn entry_hits(
	pak: &PakReader,
	entry: &Entry,
	query: &Query,
	codec: &mut Codec,
	buffer: &mut Vec<u8>,
	scan: &Scan,
) -> crate::Result<Vec<Hit>> {
	if scan.stopped() {
		return Ok(Vec::new());
	}
	let name = names::to_text(&entry.name);
	if is_binary_name(&name) {
		return Ok(Vec::new());
	}
	pak.read_into(entry, codec, buffer)?;
	if scan.stopped() {
		return Ok(Vec::new());
	}
	if let Some(utf16) = &query.utf16
		&& buffer.starts_with(&[0xff, 0xfe])
		&& buffer.len().is_multiple_of(2)
	{
		if query.line_local {
			return Ok(utf16_lines(&name, &buffer[2..], query, utf16, scan));
		}
		if !utf16.is_match(&buffer[2..]) {
			return Ok(Vec::new());
		}
	}
	if query.line_local && query.declaration_safe && buffer.starts_with(&[0xff, 0xfe]) && buffer.len().is_multiple_of(2)
	{
		return Ok(utf16_pieces(&name, &buffer[2..], query, PIECE_BYTES, scan));
	}
	Ok(match searchable(&name, buffer, query, scan) {
		Some(text) if !scan.stopped() => lines(&name, &text, query, scan),
		_ => Vec::new(),
	})
}

/// Searches the entries of one archive that pass `filter` and returns the hits in the archive's order.
pub fn archive(
	pak: &PakReader,
	label: &str,
	query: &Query,
	filter: Option<&NameFilter>,
	progress: &Progress,
) -> Vec<Hit> {
	let mut hits = Vec::new();
	let mut remaining = query.limit.unwrap_or(usize::MAX);
	search_batch(&[(label, pak)], query, filter, progress, &mut remaining, &mut |_, h| {
		hits = h
	});
	hits
}

/// Searches the archives `paks` under `root` and hands the hits of each archive to `found` once it is done,
/// with the archive's path relative to the root. A batch shares the worker pool across archives.
pub fn archives(
	root: &Path,
	paks: &[PathBuf],
	query: &Query,
	filter: Option<&NameFilter>,
	progress: &Progress,
	found: &mut dyn FnMut(&str, Vec<Hit>),
) {
	progress.archives_total.fetch_add(paks.len() as u64, Relaxed);
	let mut remaining = query.limit.unwrap_or(usize::MAX);
	// Limited searches can stop after the first batch. Unlimited CLI runs count the full input
	// up front so their byte-based progress bar has a stable total.
	let batch_size = if query.limit.is_some() { 64 } else { paks.len().max(1) };
	for batch in paks.chunks(batch_size) {
		if remaining == 0 || progress.cancelled() {
			break;
		}
		let readers: Vec<(String, PakReader)> = batch
			.par_iter()
			.filter_map(|rel| {
				if progress.cancelled() {
					return None;
				}
				let label = rel.display().to_string();
				match PakReader::open(&root.join(rel)) {
					Ok(reader) => {
						let (files, bytes) = crate::ops::totals(&reader, filter);
						progress.add_total(files, bytes);
						Some((label, reader))
					}
					Err(err) => {
						match err {
							crate::Error::NotArchive => progress.warn(format!("{label}: not a zip archive, skipped")),
							err => progress.error(format!("{label}: {err}")),
						}
						progress.archives_done.fetch_add(1, Relaxed);
						None
					}
				}
			})
			.collect();
		let inputs: Vec<_> = readers.iter().map(|(label, reader)| (label.as_str(), reader)).collect();
		search_batch(&inputs, query, filter, progress, &mut remaining, &mut |label, hits| {
			if !hits.is_empty() {
				found(label, hits);
			}
			progress.archives_done.fetch_add(1, Relaxed);
		});
	}
}

fn search_batch(
	readers: &[(&str, &PakReader)],
	query: &Query,
	filter: Option<&NameFilter>,
	progress: &Progress,
	remaining: &mut usize,
	found: &mut dyn FnMut(&str, Vec<Hit>),
) {
	// Every entry to search, as (archive, entry), archive after archive; an empty archive still gets a marker
	// (`None`), so it is counted done in its turn.
	let mut items: Vec<(usize, Option<&Entry>)> = Vec::new();
	for (index, (_, reader)) in readers.iter().enumerate() {
		if progress.cancelled() || *remaining == 0 {
			return;
		}
		let before = items.len();
		items.extend(
			reader
				.entries()
				.iter()
				.take_while(|_| !progress.cancelled())
				.filter(|e| !e.is_dir() && filter.is_none_or(|f| f(&names::to_text(&e.name))))
				.map(|e| (index, Some(e))),
		);
		if items.len() == before {
			items.push((index, None));
		}
	}
	let codecs = CodecPool::new(0);
	let room = query.limit.map(|_| AtomicUsize::new(*remaining));
	let search = |&(index, entry): &(usize, Option<&Entry>), room: Option<&AtomicUsize>| {
		let Some(entry) = entry else {
			return (Vec::new(), false);
		};
		let (label, reader) = readers[index];
		let scan = Scan {
			progress: Some(progress),
			room,
			..Default::default()
		};
		let hits = codecs
			.with(|codec| entry_hits(reader, entry, query, codec, &mut Vec::new(), &scan))
			.unwrap_or_else(|err| {
				progress.error(format!("{label}: {}: {err}", names::to_text(&entry.name)));
				Vec::new()
			});
		(hits, scan.interrupted.load(Relaxed))
	};
	let mut current = (0, Vec::new());
	// Bound the queue even when thousands of tiny or empty entries fit in the byte window.
	const MIN_COST: u64 = WINDOW_BYTES / 4096;
	let _ = crate::ordered::run(
		&items,
		|&(_, entry)| entry.map_or(0, |e| e.size as u64).max(MIN_COST),
		WINDOW_BYTES,
		BIG_BYTES,
		|item| search(item, room.as_ref()),
		|(hits, _)| {
			hits.iter()
				.map(|h| (size_of::<Hit>() + h.text.len() + h.entry.len()) as u64)
				.sum::<u64>()
				.max(MIN_COST)
		},
		|i, (mut hits, interrupted)| -> Result<(), ()> {
			if progress.cancelled() {
				return Err(());
			}
			let (index, entry) = items[i];
			if index != current.0 {
				found(readers[current.0].0, std::mem::take(&mut current.1));
				current.0 = index;
			}
			if interrupted && hits.len() < *remaining {
				// Later entries exhausted the shared slots. Only the missing prefix still matters.
				hits = search(&items[i], Some(&AtomicUsize::new(*remaining))).0;
			}
			if let Some(entry) = entry {
				progress.advance(1, entry.size as u64);
			}
			hits.truncate(*remaining);
			*remaining -= hits.len();
			current.1.extend(hits);
			if *remaining == 0 || progress.cancelled() {
				return Err(());
			}
			Ok(())
		},
	);
	if !items.is_empty() && !progress.cancelled() {
		found(readers[current.0].0, current.1);
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn lines(entry: &str, text: &[u8], query: &Query) -> Vec<Hit> {
		super::lines(entry, text, query, &Scan::default())
	}

	fn searchable<'a>(name: &str, data: &'a [u8], query: &Query) -> Option<Cow<'a, [u8]>> {
		super::searchable(name, data, query, &Scan::default())
	}

	#[test]
	fn matches_at_line_end_have_valid_ranges() {
		for pattern in ["$", r"\n", r"\r", r"\s+$"] {
			let query = Query::new(pattern, false, false).unwrap();
			let hits = lines("x", b"a\r\n\r\nb   \r\nc\r", &query);
			assert!(!hits.is_empty());
			for hit in hits {
				assert!(hit.text.get(hit.at.clone()).is_some());
			}
		}
	}

	#[test]
	fn a_budget_stops_each_text_path_and_respects_cancellation() {
		let query = Query::new("q", true, false).unwrap();
		let data = b"q\n".repeat(100);
		let units = b"q\0\n\0".repeat(100);
		let room = AtomicUsize::new(4);
		let scan = Scan {
			room: Some(&room),
			..Default::default()
		};
		assert_eq!(super::lines("x", &data, &query, &scan).len(), 4);
		room.store(4, Relaxed);
		assert_eq!(
			utf16_lines("x", &units, &query, query.utf16.as_ref().unwrap(), &scan).len(),
			4
		);
		room.store(4, Relaxed);
		let hits = utf16_pieces("x", &units, &query, 6, &scan);
		assert_eq!(hits.iter().map(|h| h.line).collect::<Vec<_>>(), [1, 2, 3, 4]);
		let progress = Progress::default();
		progress.cancel();
		let scan = Scan {
			progress: Some(&progress),
			..Default::default()
		};
		assert!(super::lines("x", &data, &query, &scan).is_empty());
	}

	#[test]
	fn one_hit_per_line_with_numbers() {
		let query = Query::new("b+", false, false).unwrap();
		let hits = lines("x.txt", b"a\nbb b\r\nc\nab\n", &query);
		let found: Vec<(usize, &str, &str)> =
			hits.iter().map(|h| (h.line, h.text.as_str(), &h.text[h.at.clone()])).collect();
		assert_eq!(found, [(2, "bb b", "bb"), (4, "ab", "b")]);
	}

	#[test]
	fn literal_and_case() {
		let query = Query::new("A.B", true, true).unwrap();
		assert_eq!(lines("x", b"axb\na.b\n", &query).len(), 1);
	}

	#[test]
	fn long_lines_are_cut_around_the_match() {
		let mut text = vec![b'x'; 5000];
		text[3000..3006].copy_from_slice(b"needle");
		let hit = &lines("x", &text, &Query::new("needle", true, false).unwrap())[0];
		assert!(hit.text.len() < 400);
		assert_eq!(&hit.text[hit.at.clone()], "needle");
		assert!(hit.text.starts_with('…') && hit.text.ends_with('…'));
	}

	#[test]
	fn pool_check_finds_what_a_rendering_does() {
		let source = "<root a=\"x&amp;y\" b=\"tab&#9;\"><Kaisinel_npc id=\"7\">Text &lt; more</Kaisinel_npc>\
			<note><![CDATA[raw <b>]]></note></root>";
		let compiled = xml::encode(source.as_bytes(), Form::Compiled, "x.xml").unwrap().data;
		assert_eq!(xml::detect(&compiled), Form::Compiled);
		let rendered = xml::decode(&compiled, "x.xml", Encoding::Utf8).unwrap().text;
		for (needle, case) in [
			("kaisinel", false),
			("Kaisinel_npc", true),
			("kaisinel_npcs", false),
			("amp", true),
			("lt", false),
			("CDATA", true),
			("version", true),
			("UTF", false),
			("raw", true),
			("more", false),
			("nothing", false),
			("x", true),
			("9", true),
		] {
			let query = Query::new(needle, true, !case).unwrap();
			let expected = lines("x.xml", &rendered, &query).len();
			let found = searchable("x.xml", &compiled, &query).map_or(0, |text| lines("x.xml", &text, &query).len());
			assert_eq!(found, expected, "{needle}");
		}
		assert!(Query::new("Kaisinel", true, true).unwrap().pool_check);
		assert!(!Query::new("<name>", true, true).unwrap().pool_check);
		assert!(!Query::new("a b", true, true).unwrap().pool_check);
		assert!(!Query::new("1F", true, true).unwrap().pool_check);
		assert!(Query::new("Kaisinel\\w", false, true).unwrap().pool_check);
		assert!(!Query::new(r"\d+", false, true).unwrap().pool_check);
	}

	#[test]
	fn utf16_shortcut_finds_what_converting_does() {
		let text = "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\r\n<a>Kaisinel \u{212a}ey Straße</a>\r\n\
			<b>x</b>\r\n<c>kaisinel kaisinel</c>\n<d>Kai</d>";
		let mut data = vec![0xff, 0xfe];
		for unit in text.encode_utf16() {
			data.extend_from_slice(&unit.to_le_bytes());
		}
		let converted = xml::decode(&data, "x.xml", Encoding::Utf8).unwrap().text;
		for (needle, case) in [
			("kaisinel", false),
			("Kaisinel", true),
			("kaisinel", true),
			("key", false),
			("Straße", true),
			("strasse", false),
			("UTF-8", true),
			("UTF-16", true),
			("encoding", false),
			("> <", true),
			("nothing", false),
		] {
			let query = Query::new(needle, true, !case).unwrap();
			let expected: Vec<(usize, String)> =
				lines("x.xml", &converted, &query).into_iter().map(|h| (h.line, h.text)).collect();
			let found: Vec<(usize, String)> = match &query.utf16 {
				Some(utf16) => utf16_lines("x.xml", &data[2..], &query, utf16, &Scan::default()),
				None => lines("x.xml", &searchable("x.xml", &data, &query).unwrap(), &query),
			}
			.into_iter()
			.map(|h| (h.line, h.text))
			.collect();
			assert_eq!(found, expected, "{needle}");
		}
		assert!(Query::new("kaisinel", true, true).unwrap().utf16.is_some());
		assert!(Query::new("straße", true, true).unwrap().utf16.is_none());
		assert!(Query::new("UTF-8", true, false).unwrap().utf16.is_none());
	}

	/// Line number and text of each hit.
	type Found = Vec<(usize, String)>;

	/// The hits of `query` over `data` as the search finds them, and as a plain search over the decoded text does.
	fn both_ways(name: &str, data: &[u8], query: &Query) -> (Found, Found) {
		let pairs = |hits: Vec<Hit>| hits.into_iter().map(|h| (h.line, h.text)).collect::<Vec<_>>();
		let decoded = match xml::detect(data) {
			Form::Compiled | Form::Encrypted | Form::Utf16 => xml::decode(data, name, Encoding::Utf8).unwrap().text,
			Form::Text => searchable(name, data, &Query::new("", true, false).unwrap()).unwrap().into_owned(),
		};
		let expected = pairs(lines(name, &decoded, query));
		let mut fast = Vec::new();
		if let Some(utf16) = &query.utf16
			&& data.starts_with(&[0xff, 0xfe])
			&& query.line_local
		{
			fast = utf16_lines(name, &data[2..], query, utf16, &Scan::default());
		} else if query.utf16.is_none() && query.line_local && query.declaration_safe && data.starts_with(&[0xff, 0xfe]) {
			// Pieces of a few lines, to see the line numbers carried across them.
			fast = utf16_pieces(name, &data[2..], query, 16, &Scan::default());
		} else if !(data.starts_with(&[0xff, 0xfe]) && query.utf16.as_ref().is_some_and(|u| !u.is_match(&data[2..]))) {
			fast = searchable(name, data, query).map_or_else(Vec::new, |text| lines(name, &text, query));
		}
		(pairs(fast), expected)
	}

	#[test]
	fn regex_shortcuts_find_what_decoding_does() {
		let text = "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\r\n<items>\r\n\t<item id=\"700012\" name=\"Kaisinel_sword\"/>\r\n\
			\t<item id=\"700013\" name=\"Marchutan_bow\"/>\r\n\t<desc>Kaisinel &amp; Marchutan</desc>\r\n\
			\t<desc>line one\nKAISINEL two</desc>\r\n</items>\r\n";
		let mut utf16 = vec![0xff, 0xfe];
		for unit in text.encode_utf16() {
			utf16.extend_from_slice(&unit.to_le_bytes());
		}
		let compiled = xml::encode(text.replace("UTF-16", "UTF-8").as_bytes(), Form::Compiled, "x.xml").unwrap().data;
		for (pattern, case) in [
			(r"Kaisinel_\w+", true),
			(r"kaisinel\w*", false),
			(r"(Kaisinel|Marchutan)_\w+", true),
			(r#"id="7000\d+""#, true),
			(r"\d{6}", true),
			(r"one\s+kaisinel", false),
			(r"one\nKAISINEL", true),
			(r"^\s*<desc>", true),
			(r"bow\S*$", true),
			(r"&amp; Mar", true),
			(r"amp;", true),
			(r"utf-\d+", false),
			(r"(?i)marchutan", true),
			(r"nothing\w+", false),
		] {
			let query = Query::new(pattern, false, !case).unwrap();
			for (name, data) in [("x.xml", &utf16), ("x.xml", &compiled)] {
				let (found, expected) = both_ways(name, data, &query);
				assert_eq!(found, expected, "{pattern} over {:?}", xml::detect(data));
			}
		}
		assert!(Query::new(r"Kaisinel_\w+", false, false).unwrap().utf16.is_some());
		assert!(Query::new(r"one\s+kaisinel", false, false).unwrap().utf16.is_some());
		assert!(!Query::new(r"one\s+kaisinel", false, false).unwrap().line_local);
		assert!(Query::new(r"\d{6}", false, false).unwrap().utf16.is_none());
	}

	#[test]
	fn utf16_lines_are_numbered_as_decoded() {
		let utf16 = |text: &str| {
			let mut data = vec![0xff, 0xfe];
			for unit in text.encode_utf16() {
				data.extend_from_slice(&unit.to_le_bytes());
			}
			data
		};
		let query = Query::new("needle", true, false).unwrap();
		let slow = |name: &str, data: &[u8]| -> Vec<usize> {
			lines(name, &searchable(name, data, &query).unwrap(), &query).iter().map(|h| h.line).collect()
		};
		let fast = |name: &str, data: &[u8]| -> Vec<usize> {
			utf16_lines(name, &data[2..], &query, query.utf16.as_ref().unwrap(), &Scan::default()).iter().map(|h| h.line).collect()
		};
		let plain = utf16("a\r\nneedle\r\n");
		let declared = utf16("<?xml version=\"1.0\" encoding=\"UTF-16\"?>\r\n<a>needle</a>");
		// Text is not given a declaration; XML without one is, as decoding does.
		assert_eq!((slow("x.txt", &plain), fast("x.txt", &plain)), (vec![2], vec![2]));
		assert_eq!((slow("x.xml", &plain), fast("x.xml", &plain)), (vec![3], vec![3]));
		assert_eq!((slow("x.xml", &declared), fast("x.xml", &declared)), (vec![2], vec![2]));
	}

	#[test]
	fn utf16_is_searched_as_text_and_binary_is_skipped() {
		let mut utf16 = vec![0xff, 0xfe];
		for unit in "<a>Привет</a>".encode_utf16() {
			utf16.extend_from_slice(&unit.to_le_bytes());
		}
		let query = Query::new("Привет", true, false).unwrap();
		let text = searchable("x.xml", &utf16, &query).unwrap();
		assert_eq!(lines("x.xml", &text, &query).len(), 1);
		assert!(searchable("x.dds", b"DDS \0\0\0", &query).is_none());
		assert!(is_binary_name("Textures/a.DDS") && !is_binary_name("a.xml"));
	}
}
