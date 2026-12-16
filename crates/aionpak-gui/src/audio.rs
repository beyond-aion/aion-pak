//! Sounds of the client in the preview: Ogg Vorbis and PCM WAV, decoded whole into 16-bit samples, and played
//! through what the system has without linking anything for it: PulseAudio's simple API loaded at run time on
//! Linux (PipeWire serves it too), the waveOut functions of winmm on Windows.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

/// Longer sounds are cut: the preview is for listening in, and an ambient loop of ten minutes would take 100 MB.
const MAX_SECONDS: u64 = 180;
/// Columns of the waveform drawn in the pane.
pub const ENVELOPE: usize = 240;

/// How loud the preview plays, from 0 to 100, for every clip; a change is heard while one plays.
static VOLUME: AtomicU32 = AtomicU32::new(DEFAULT_VOLUME);
pub const DEFAULT_VOLUME: u32 = 80;

pub fn volume() -> u32 {
	VOLUME.load(Relaxed)
}

pub fn set_volume(volume: u32) {
	VOLUME.store(volume.min(100), Relaxed);
}

/// The factor the samples are scaled by: the square of the slider, so its steps sound even.
fn gain() -> f32 {
	let volume = volume() as f32 / 100.0;
	volume * volume
}

pub struct Clip {
	samples: Arc<Vec<i16>>,
	pub rate: u32,
	pub channels: u16,
	/// The loudest sample, positive and negative, of each column of the waveform, from -1 to 1.
	pub envelope: Vec<(f32, f32)>,
	pub truncated: bool,
	playing: Mutex<Option<Playing>>,
}

struct Playing {
	stop: Arc<AtomicBool>,
	/// Milliseconds played so far, kept by the output thread; `u64::MAX` once it is over.
	played: Arc<AtomicU64>,
	from: f32,
	error: Arc<OnceLock<String>>,
}

impl Clip {
	pub fn seconds(&self) -> f32 {
		let frames = self.samples.len() / self.channels.max(1) as usize;
		frames as f32 / self.rate.max(1) as f32
	}

	/// Where playback is, in seconds, or `None` when nothing plays.
	pub fn position(&self) -> Option<f32> {
		let guard = self.playing.lock().unwrap();
		let playing = guard.as_ref()?;
		let played = playing.played.load(std::sync::atomic::Ordering::Acquire);
		if played == u64::MAX {
			return None;
		}
		Some((playing.from + played as f32 / 1000.0).min(self.seconds()))
	}

	pub fn error(&self) -> Option<String> {
		self.playing.lock().unwrap().as_ref()?.error.get().cloned()
	}

	pub fn play(&self, from: f32) {
		self.stop();
		let channels = self.channels.max(1) as usize;
		let first = ((from.max(0.0) * self.rate as f32) as usize * channels).min(self.samples.len());
		let stop = Arc::new(AtomicBool::new(false));
		let played = Arc::new(AtomicU64::new(0));
		let (samples, rate, chans) = (Arc::clone(&self.samples), self.rate, self.channels);
		let (thread_stop, thread_played) = (Arc::clone(&stop), Arc::clone(&played));
		let error = Arc::new(OnceLock::new());
		let output_error = Arc::clone(&error);
		std::thread::spawn(move || {
			let result = output::play(&samples[first..], rate, chans, &thread_stop, &thread_played);
			if let Err(err) = result {
				let _ = output_error.set(err);
			}
			thread_played.store(u64::MAX, std::sync::atomic::Ordering::Release);
		});
		*self.playing.lock().unwrap() = Some(Playing {
			stop,
			played,
			from,
			error,
		});
	}

	pub fn stop(&self) {
		if let Some(playing) = self.playing.lock().unwrap().take() {
			playing.stop.store(true, Relaxed);
		}
	}
}

impl Drop for Clip {
	fn drop(&mut self) {
		self.stop();
	}
}

pub fn is_sound(name: &str) -> bool {
	let lower = name.to_ascii_lowercase();
	lower.ends_with(".ogg") || lower.ends_with(".wav")
}

pub fn decode(data: &[u8], cancelled: &dyn Fn() -> bool) -> Result<Clip, String> {
	let (samples, rate, channels, truncated) = if data.starts_with(b"OggS") {
		ogg(data, cancelled)?
	} else if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WAVE" {
		wav(data, cancelled)?
	} else {
		return Err("neither Ogg Vorbis nor WAV".into());
	};
	if samples.is_empty() {
		return Err("no samples".into());
	}
	let envelope = envelope(&samples, channels as usize, cancelled)?;
	Ok(Clip {
		samples: Arc::new(samples),
		rate,
		channels,
		envelope,
		truncated,
		playing: Mutex::new(None),
	})
}

fn ogg(data: &[u8], cancelled: &dyn Fn() -> bool) -> Result<(Vec<i16>, u32, u16, bool), String> {
	let mut reader =
		lewton::inside_ogg::OggStreamReader::new(std::io::Cursor::new(data)).map_err(|e| format!("Ogg Vorbis: {e}"))?;
	let rate = reader.ident_hdr.audio_sample_rate;
	let channels = reader.ident_hdr.audio_channels as u16;
	let limit = MAX_SECONDS as usize * rate as usize * channels as usize;
	let mut samples = Vec::new();
	let mut truncated = false;
	while let Some(packet) = reader.read_dec_packet_itl().map_err(|e| format!("Ogg Vorbis: {e}"))? {
		if cancelled() {
			return Err("Cancelled".into());
		}
		samples.extend_from_slice(&packet);
		if samples.len() >= limit {
			samples.truncate(limit);
			truncated = true;
			break;
		}
	}
	Ok((samples, rate, channels, truncated))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WavInfo {
	pub rate: u32,
	pub channels: u16,
	pub seconds: f32,
	pub truncated: bool,
}

struct WavFormat {
	tag: u16,
	channels: u16,
	rate: u32,
	bits: u16,
}

fn wav_data(data: &[u8]) -> Result<(WavFormat, &[u8], usize), String> {
	let u16_at = |at: usize| u16::from_le_bytes([data[at], data[at + 1]]);
	let u32_at = |at: usize| u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]);
	let mut at = 12;
	let mut format = None;
	while at + 8 <= data.len() {
		let id = &data[at..at + 4];
		let size = u32_at(at + 4) as usize;
		let body = at + 8;
		let end = body.saturating_add(size).min(data.len());
		if id == b"fmt " && end - body >= 16 {
			format = Some(WavFormat {
				tag: u16_at(body),
				channels: u16_at(body + 2),
				rate: u32_at(body + 4),
				bits: u16_at(body + 14),
			});
		} else if id == b"data" {
			let format = format.ok_or("WAV: data before its format")?;
			return Ok((format, &data[body..end], size));
		}
		at = body.saturating_add(size).saturating_add(size & 1);
	}
	Err("WAV: no data".into())
}

/// Header facts only: enough for the Details tab without decoding the whole sound.
pub fn wav_info(data: &[u8]) -> Option<WavInfo> {
	if data.len() < 12 || &data[..4] != b"RIFF" || &data[8..12] != b"WAVE" {
		return None;
	}
	let (format, _, size) = wav_data(data).ok()?;
	if (format.tag != 1 && format.tag != 0xFFFE) || format.rate == 0 || format.channels == 0 {
		return None;
	}
	let width = usize::from(format.bits).div_ceil(8).max(1);
	let total = size / width;
	if total == 0 {
		return None;
	}
	let limit = MAX_SECONDS as usize * format.rate as usize * format.channels as usize;
	let count = total.min(limit);
	Some(WavInfo {
		rate: format.rate,
		channels: format.channels,
		seconds: count as f32 / f32::from(format.channels) / format.rate as f32,
		truncated: total > limit,
	})
}

/// PCM only, 8, 16, 24 or 32 bits: what the client ships.
fn wav(data: &[u8], cancelled: &dyn Fn() -> bool) -> Result<(Vec<i16>, u32, u16, bool), String> {
	let (format, bytes, _) = wav_data(data)?;
	if format.tag != 1 && format.tag != 0xFFFE {
		return Err(format!("WAV: format {} is not PCM", format.tag));
	}
	let width = usize::from(format.bits).div_ceil(8).max(1);
	let limit = MAX_SECONDS as usize * format.rate as usize * format.channels as usize;
	let total = bytes.len() / width;
	let count = total.min(limit);
	let mut samples = Vec::with_capacity(count);
	for i in 0..count {
		if i & 0x3fff == 0 && cancelled() {
			return Err("Cancelled".into());
		}
		let s = &bytes[i * width..i * width + width];
		samples.push(match width {
			1 => ((s[0] as i16) - 128) << 8,
			2 => i16::from_le_bytes([s[0], s[1]]),
			3 => i16::from_le_bytes([s[1], s[2]]),
			_ => i16::from_le_bytes([s[2], s[3]]),
		});
	}
	Ok((samples, format.rate, format.channels, total > limit))
}

fn envelope(samples: &[i16], channels: usize, cancelled: &dyn Fn() -> bool) -> Result<Vec<(f32, f32)>, String> {
	let frames = samples.len() / channels.max(1);
	let per = frames.div_ceil(ENVELOPE).max(1);
	let mut out = Vec::with_capacity(ENVELOPE);
	for column in 0..ENVELOPE {
		if column & 15 == 0 && cancelled() {
			return Err("Cancelled".into());
		}
		let from = (column * per * channels).min(samples.len());
		let to = ((column + 1) * per * channels).min(samples.len());
		let (mut low, mut high) = (0i16, 0i16);
		for &s in &samples[from..to] {
			low = low.min(s);
			high = high.max(s);
		}
		out.push((low as f32 / 32768.0, high as f32 / 32768.0));
	}
	Ok(out)
}

#[cfg(target_os = "linux")]
mod output {
	use std::ffi::{c_char, c_int, c_void};
	use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

	#[repr(C)]
	struct SampleSpec {
		format: c_int,
		rate: u32,
		channels: u8,
	}

	#[repr(C)]
	struct BufferAttr {
		maxlength: u32,
		tlength: u32,
		prebuf: u32,
		minreq: u32,
		fragsize: u32,
	}

	const PA_STREAM_PLAYBACK: c_int = 1;
	const PA_SAMPLE_S16LE: c_int = 3;

	type New = unsafe extern "C" fn(
		*const c_char,
		*const c_char,
		c_int,
		*const c_char,
		*const c_char,
		*const SampleSpec,
		*const c_void,
		*const BufferAttr,
		*mut c_int,
	) -> *mut c_void;
	type Write = unsafe extern "C" fn(*mut c_void, *const c_void, usize, *mut c_int) -> c_int;
	type Simple = unsafe extern "C" fn(*mut c_void, *mut c_int) -> c_int;
	type Free = unsafe extern "C" fn(*mut c_void);

	pub fn play(
		samples: &[i16],
		rate: u32,
		channels: u16,
		stop: &AtomicBool,
		played: &AtomicU64,
	) -> Result<(), String> {
		// SAFETY: a system library with a stable C interface; the signatures are those of pulse/simple.h.
		unsafe {
			let library = libloading::Library::new("libpulse-simple.so.0")
				.map_err(|_| "no sound output: libpulse-simple.so.0 (PulseAudio or PipeWire) is not installed".to_owned())?;
			let new: libloading::Symbol<New> = library.get(b"pa_simple_new\0").map_err(|e| e.to_string())?;
			let write: libloading::Symbol<Write> = library.get(b"pa_simple_write\0").map_err(|e| e.to_string())?;
			let drain: libloading::Symbol<Simple> = library.get(b"pa_simple_drain\0").map_err(|e| e.to_string())?;
			let flush: libloading::Symbol<Simple> = library.get(b"pa_simple_flush\0").map_err(|e| e.to_string())?;
			let free: libloading::Symbol<Free> = library.get(b"pa_simple_free\0").map_err(|e| e.to_string())?;
			let spec = SampleSpec {
				format: PA_SAMPLE_S16LE,
				rate,
				channels: channels as u8,
			};
			// A fifth of a second in the server's buffer instead of its default two, so the volume slider is heard
			// at once; u32::MAX leaves the rest to the server.
			let attr = BufferAttr {
				maxlength: u32::MAX,
				tlength: rate * u32::from(channels.max(1)) * 2 / 5,
				prebuf: u32::MAX,
				minreq: u32::MAX,
				fragsize: u32::MAX,
			};
			let mut error = 0;
			let stream = new(
				std::ptr::null(),
				c"Aion Pak".as_ptr(),
				PA_STREAM_PLAYBACK,
				std::ptr::null(),
				c"preview".as_ptr(),
				&spec,
				std::ptr::null(),
				&attr,
				&mut error,
			);
			if stream.is_null() {
				return Err(format!("no sound output: PulseAudio error {error}"));
			}
			// A twentieth of a second at a time, so Stop is heard at once.
			let chunk = (rate as usize / 20).max(1) * channels.max(1) as usize;
			let mut done = 0usize;
			let mut scaled = Vec::with_capacity(chunk);
			for part in samples.chunks(chunk) {
				if stop.load(Relaxed) {
					flush(stream, &mut error);
					free(stream);
					return Ok(());
				}
				let gain = super::gain();
				let part = if gain < 1.0 {
					scaled.clear();
					scaled.extend(part.iter().map(|&sample| (f32::from(sample) * gain) as i16));
					&scaled[..]
				} else {
					part
				};
				if write(stream, part.as_ptr().cast(), part.len() * 2, &mut error) < 0 {
					free(stream);
					return Err(format!("sound output failed: PulseAudio error {error}"));
				}
				done += part.len();
				played.store((done as u64 * 1000) / (rate as u64 * channels.max(1) as u64), Relaxed);
			}
			drain(stream, &mut error);
			free(stream);
			Ok(())
		}
	}
}

#[cfg(windows)]
mod output {
	use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
	use std::time::Duration;
	use windows_sys::Win32::Media::Audio::{
		CALLBACK_NULL, HWAVEOUT, WAVE_FORMAT_PCM, WAVE_MAPPER, WAVEFORMATEX, WAVEHDR, WHDR_DONE, waveOutClose,
		waveOutOpen, waveOutPrepareHeader, waveOutReset, waveOutSetVolume, waveOutUnprepareHeader, waveOutWrite,
	};

	/// The device volume for both channels: the low word is the left one, the high word the right.
	fn level() -> u32 {
		let level = (super::gain() * f32::from(u16::MAX)) as u32;
		level | (level << 16)
	}

	pub fn play(
		samples: &[i16],
		rate: u32,
		channels: u16,
		stop: &AtomicBool,
		played: &AtomicU64,
	) -> Result<(), String> {
		let align = channels * 2;
		let format = WAVEFORMATEX {
			wFormatTag: WAVE_FORMAT_PCM as u16,
			nChannels: channels,
			nSamplesPerSec: rate,
			nAvgBytesPerSec: rate * align as u32,
			nBlockAlign: align,
			wBitsPerSample: 16,
			cbSize: 0,
		};
		let mut device: HWAVEOUT = std::ptr::null_mut();
		// SAFETY: the format and the header outlive the device, which is reset and closed before they go.
		unsafe {
			if waveOutOpen(&mut device, WAVE_MAPPER, &format, 0, 0, CALLBACK_NULL) != 0 {
				return Err("no sound output device".into());
			}
			if stop.load(Relaxed) {
				waveOutClose(device);
				return Ok(());
			}
			let mut header = WAVEHDR {
				lpData: samples.as_ptr() as *mut u8,
				dwBufferLength: (samples.len() * 2) as u32,
				..Default::default()
			};
			let size = size_of::<WAVEHDR>() as u32;
			// The whole clip goes to the device at once, so the volume is the device's, set again when it changes.
			let mut set = level();
			waveOutSetVolume(device, set);
			waveOutPrepareHeader(device, &mut header, size);
			waveOutWrite(device, &mut header, size);
			let started = std::time::Instant::now();
			loop {
				let flags = std::ptr::read_unaligned(std::ptr::addr_of!(header.dwFlags));
				if flags & WHDR_DONE != 0 {
					break;
				}
				if stop.load(Relaxed) {
					waveOutReset(device);
					break;
				}
				if level() != set {
					set = level();
					waveOutSetVolume(device, set);
				}
				played.store(started.elapsed().as_millis() as u64, Relaxed);
				std::thread::sleep(Duration::from_millis(15));
			}
			waveOutUnprepareHeader(device, &mut header, size);
			waveOutClose(device);
		}
		Ok(())
	}
}

#[cfg(not(any(target_os = "linux", windows)))]
mod output {
	pub fn play(
		_: &[i16],
		_: u32,
		_: u16,
		_: &std::sync::atomic::AtomicBool,
		_: &std::sync::atomic::AtomicU64,
	) -> Result<(), String> {
		Err("no sound output on this system".into())
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn reads_pcm_wav() {
		let mut data = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
		data.extend_from_slice(&16u32.to_le_bytes());
		data.extend_from_slice(&1u16.to_le_bytes());
		data.extend_from_slice(&1u16.to_le_bytes());
		data.extend_from_slice(&8000u32.to_le_bytes());
		data.extend_from_slice(&16000u32.to_le_bytes());
		data.extend_from_slice(&2u16.to_le_bytes());
		data.extend_from_slice(&16u16.to_le_bytes());
		data.extend_from_slice(b"data");
		data.extend_from_slice(&4u32.to_le_bytes());
		data.extend_from_slice(&1000i16.to_le_bytes());
		data.extend_from_slice(&(-2000i16).to_le_bytes());
		let clip = decode(&data, &|| false).unwrap();
		assert_eq!((clip.rate, clip.channels), (8000, 1));
		assert_eq!(clip.samples.as_slice(), &[1000, -2000]);
		let info = wav_info(&data).unwrap();
		assert_eq!((info.rate, info.channels, info.truncated), (8000, 1, false));
		assert!((info.seconds - 2.0 / 8000.0).abs() < 1e-6);
	}

	#[test]
	fn wav_info_reads_the_declared_size_from_a_header_prefix() {
		let mut data = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
		data.extend_from_slice(&16u32.to_le_bytes());
		data.extend_from_slice(&1u16.to_le_bytes());
		data.extend_from_slice(&2u16.to_le_bytes());
		data.extend_from_slice(&8000u32.to_le_bytes());
		data.extend_from_slice(&32000u32.to_le_bytes());
		data.extend_from_slice(&4u16.to_le_bytes());
		data.extend_from_slice(&16u16.to_le_bytes());
		data.extend_from_slice(b"data");
		data.extend_from_slice(&16000u32.to_le_bytes());
		let info = wav_info(&data).unwrap();
		assert_eq!((info.rate, info.channels, info.truncated), (8000, 2, false));
		assert!((info.seconds - 0.5).abs() < 1e-6);
	}
}
