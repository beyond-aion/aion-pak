//! Keep only the visible text while validating and counting the whole document.

use super::{Detected, HEX_LIMIT, Kind, Preview, TEXT_LIMIT, facts};
use crate::browse::{self, CHUNK, TextEncoding};
use aionpak_commons::pak::{Entry, PakReader};
use aionpak_commons::xml::{self, Form, crypt, text};
use encoding_rs::{Decoder, DecoderResult, UTF_16BE, UTF_16LE};

#[derive(Default)]
struct Summary {
	head: Vec<u8>,
	bytes: usize,
	newlines: usize,
	ends_with_lf: bool,
}

impl Summary {
	fn add(&mut self, data: &[u8]) {
		if data.is_empty() {
			return;
		}
		if self.head.len() < TEXT_LIMIT {
			let keep = data.len().min(TEXT_LIMIT - self.head.len());
			self.head.extend_from_slice(&data[..keep]);
		}
		self.bytes += data.len();
		self.newlines += data.iter().filter(|&&b| b == b'\n').count();
		self.ends_with_lf = data.ends_with(b"\n");
	}

	/// Text output is mostly characters: once the visible head is full only size and newlines matter.
	fn add_char(&mut self, c: char) {
		if self.head.len() < TEXT_LIMIT {
			self.add(c.encode_utf8(&mut [0; 4]).as_bytes());
		} else {
			self.bytes += c.len_utf8();
			self.newlines += usize::from(c == '\n');
			self.ends_with_lf = c == '\n';
		}
	}

	fn kind(&self, checking: bool) -> Kind {
		Kind::Text {
			text: String::from_utf8_lossy(&self.head).into_owned(),
			truncated: self.bytes > TEXT_LIMIT,
			note: if checking {
				"Checking file…".into()
			} else {
				format!("{} bytes", self.bytes)
			},
		}
	}
}

struct Compiled<'a> {
	summary: Summary,
	cancelled: &'a dyn Fn() -> bool,
}

impl text::Out for Compiled<'_> {
	fn push(&mut self, c: char) {
		self.summary.add_char(c);
	}

	fn push_str(&mut self, s: &str) {
		self.summary.add(s.as_bytes());
	}

	fn cancelled(&self) -> bool {
		(self.cancelled)()
	}
}

struct Utf16 {
	decoder: Decoder,
	buffer: Vec<u8>,
	header: Option<String>,
	summary: Summary,
}

impl Utf16 {
	fn new(big_endian: bool) -> Self {
		let encoding = if big_endian { UTF_16BE } else { UTF_16LE };
		Self {
			decoder: encoding.new_decoder_without_bom_handling(),
			buffer: vec![0; CHUNK * 3 / 2 + 8],
			header: Some(String::new()),
			summary: Summary::default(),
		}
	}

	fn add(&mut self, input: &[u8], last: bool) -> bool {
		let (result, read, written) = self
			.decoder
			.decode_to_utf8_without_replacement(input, &mut self.buffer, last);
		if !matches!(result, DecoderResult::InputEmpty) || read != input.len() {
			return false;
		}
		let bytes = &self.buffer[..written];
		if let Some(header) = &mut self.header {
			header.push_str(std::str::from_utf8(bytes).unwrap());
			let body = header.trim_start_matches(['\u{feff}', ' ', '\t', '\r', '\n']);
			// Limit lookahead for malformed declarations or whitespace-only files.
			if !last
				&& header.len() < TEXT_LIMIT
				&& ("<?xml".starts_with(body) || body.starts_with("<?xml") && !body.contains("?>"))
			{
				return true;
			}
			xml::set_utf8_declaration(header);
			self.summary.add(header.as_bytes());
			self.header = None;
		} else {
			self.summary.add(bytes);
		}
		true
	}
}

pub(super) fn preview(
	reader: &PakReader,
	entry: &Entry,
	name: &str,
	cancelled: &dyn Fn() -> bool,
	publish: impl FnOnce(Preview),
) -> Result<Preview, String> {
	let mut raw = Summary::default();
	let mut encoding = TextEncoding::default();
	let mut utf16 = None;
	let mut compiled = Vec::new();
	let mut encrypted = None;
	let mut plain = Summary::default();
	let mut decrypted = Vec::new();
	let mut first_preview = Some(publish);
	let mut form = Form::Text;
	let mut prefix = Vec::with_capacity(HEX_LIMIT);

	browse::read_checked(reader, entry, CHUNK, cancelled, |chunk, first, last| {
		if first {
			form = xml::detect(chunk);
			if form == Form::Encrypted {
				encrypted = crypt::Decryptor::new(chunk, crypt::stem(name));
			}
		}
		if prefix.len() < HEX_LIMIT {
			let keep = chunk.len().min(HEX_LIMIT - prefix.len());
			prefix.extend_from_slice(&chunk[..keep]);
		}
		if form == Form::Compiled {
			// Avoid doubling to the next power of two for the last allocation.
			let size = entry.size as usize;
			if compiled.len() + chunk.len() > compiled.capacity() && compiled.capacity() > size / 2 {
				compiled.reserve_exact(size - compiled.len());
			}
			compiled.extend_from_slice(chunk);
			return;
		}
		raw.add(chunk);
		let bytes = if let Some(cipher) = &mut encrypted {
			decrypted.clear();
			decrypted.extend_from_slice(if first { &chunk[2..] } else { chunk });
			cipher.apply(&mut decrypted);
			plain.add(&decrypted);
			decrypted.as_slice()
		} else {
			if form == Form::Encrypted {
				return;
			}
			encoding.push(chunk);
			chunk
		};
		if first && entry.size.is_multiple_of(2) && matches!(&bytes[..2], [0xff, 0xfe] | [0xfe, 0xff]) {
			utf16 = Some(Utf16::new(bytes[0] == 0xfe));
		}
		if let Some(decoder) = &mut utf16
			&& !decoder.add(if first { &bytes[2..] } else { bytes }, last)
		{
			// A malformed UTF-16 document falls back to the original bytes, as in the full preview.
			utf16 = None;
			encrypted = None;
		}
		let current = utf16.as_ref().map_or(&raw, |u| &u.summary);
		if form != Form::Encrypted
			&& !last
			&& current.bytes > TEXT_LIMIT
			&& let Some(send) = first_preview.take()
		{
			send(Preview {
				checking: true,
				kind: current.kind(true),
				hex: prefix.clone(),
				facts: Vec::new(),
			});
		}
	})?;

	let mut facts = facts(name, &prefix, Detected::Text);
	if !prefix.starts_with(&[0xef, 0xbb, 0xbf])
		&& !prefix.starts_with(&[0xff, 0xfe])
		&& !prefix.starts_with(&[0xfe, 0xff])
		&& let Some((_, label)) = facts.iter_mut().find(|(k, _)| *k == "ENCODING")
	{
		*label = encoding.label().into();
	}
	let summary = if form == Form::Compiled {
		// The compiled tree references its string pool by offset. Retain the input but never expand it into a full String.
		let mut output = Compiled {
			summary: Summary::default(),
			cancelled,
		};
		if text::write(&compiled, "UTF-8", &mut output).is_ok() {
			output.summary
		} else if cancelled() {
			return Err("Cancelled".into());
		} else {
			let mut fallback = Summary::default();
			for chunk in compiled.chunks(CHUNK) {
				if cancelled() {
					return Err("Cancelled".into());
				}
				fallback.add(chunk);
			}
			fallback
		}
	} else if let Some(decoded) = utf16 {
		decoded.summary
	} else if encrypted.is_some() {
		plain
	} else {
		raw
	};
	let lines = summary.newlines + usize::from(!summary.ends_with_lf);
	facts.push(("LINES", lines.to_string()));
	Ok(Preview {
		checking: false,
		kind: summary.kind(false),
		hex: prefix,
		facts,
	})
}
