//! Wayland drag and drop over the window's own connection, with an event queue of its own: winit 0.30 has none.
//!
//! A drag offers `text/uri-list`, so the files must exist when the receiver reads it. They are unpacked into the
//! cache folder from the moment the drag starts, and the list is handed over once they are all there.

use super::{Event, Selection, roots};
use aionpak_commons::pak::Codec;
use rayon::prelude::*;
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime};
use wayland_backend::client::{Backend, ObjectId};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
use wayland_client::protocol::wl_data_device_manager::{self, DndAction, WlDataDeviceManager};
use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
use wayland_client::protocol::wl_data_source::{self, WlDataSource};
use wayland_client::protocol::wl_pointer::{self, ButtonState, WlPointer};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, Capability, WlSeat};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, event_created_child};

const URI_LIST: &str = "text/uri-list";
const BTN_LEFT: u32 = 0x110;
/// A list of files takes a few bytes each; anything longer is not one.
const MAX_LIST: u64 = 16 << 20;
/// Unpacked files are kept this long: the receiver goes on copying after it has said it is done.
const KEEP: Duration = Duration::from_secs(24 * 60 * 60);

pub struct Bridge {
	conn: Connection,
	queue: QueueHandle<State>,
	manager: WlDataDeviceManager,
	device: WlDataDevice,
	surface: WlSurface,
	shared: Arc<Shared>,
	events: Receiver<Event>,
	send: Sender<Event>,
	ctx: egui::Context,
	thread: Option<std::thread::JoinHandle<()>>,
}

#[derive(Default)]
struct Shared {
	/// The serial of the left button's press plus one while it is down, else 0. A drag must name it.
	press: AtomicU64,
	/// A drag of ours is under way.
	dragging: AtomicBool,
	quit: AtomicBool,
}

struct State {
	shared: Arc<Shared>,
	pointer: Option<WlPointer>,
	/// The files held over the window.
	offer: Option<WlDataOffer>,
	send: Sender<Event>,
	ctx: egui::Context,
}

impl State {
	fn emit(&self, event: Event) {
		if self.send.send(event).is_ok() {
			self.ctx.request_repaint();
		}
	}
}

/// What an offer from another program holds, as far as it has told.
struct Offer {
	files: AtomicBool,
	action: Mutex<DndAction>,
}

impl Default for Offer {
	fn default() -> Self {
		Offer {
			files: AtomicBool::new(false),
			action: Mutex::new(DndAction::empty()),
		}
	}
}

/// The files of one drag of ours, unpacked in the background.
#[derive(Default)]
struct Staged {
	list: Mutex<Option<Vec<u8>>>,
	ready: Condvar,
	cancelled: AtomicBool,
	dropped: AtomicBool,
}

impl Bridge {
	/// `None` when the window is not on Wayland, or the compositor has no drag and drop.
	pub fn new(cc: &eframe::CreationContext) -> Option<Self> {
		let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(window)) =
			(cc.display_handle().ok()?.as_raw(), cc.window_handle().ok()?.as_raw())
		else {
			return None;
		};
		// SAFETY: both pointers belong to the window, which outlives the app and this bridge in it; the surface
		// pointer is a wl_surface of that display.
		let (conn, surface) = unsafe {
			let conn = Connection::from_backend(Backend::from_foreign_display(display.display.as_ptr().cast()));
			let id = ObjectId::from_ptr(WlSurface::interface(), window.surface.as_ptr().cast()).ok()?;
			let surface = WlSurface::from_id(&conn, id).ok()?;
			(conn, surface)
		};
		let (globals, mut events) = registry_queue_init::<State>(&conn).ok()?;
		let queue = events.handle();
		// Version 3 brought the actions and `finish`; every current desktop has it.
		let manager: WlDataDeviceManager = globals.bind(&queue, 3..=3, ()).ok()?;
		let seat: WlSeat = globals.bind(&queue, 1..=5, ()).ok()?;
		let device = manager.get_data_device(&seat, &queue, ());
		let _ = conn.flush();

		let shared = Arc::<Shared>::default();
		let (send, receive) = mpsc::channel();
		let mut state = State {
			shared: Arc::clone(&shared),
			pointer: None,
			offer: None,
			send: send.clone(),
			ctx: cc.egui_ctx.clone(),
		};
		let thread = std::thread::Builder::new()
			.name("drag and drop".into())
			.spawn(move || {
				clean_cache();
				while !state.shared.quit.load(SeqCst) {
					if events.blocking_dispatch(&mut state).is_err() {
						break;
					}
				}
			})
			.ok()?;
		Some(Bridge {
			conn,
			queue,
			manager,
			device,
			surface,
			shared,
			events: receive,
			send,
			ctx: cc.egui_ctx.clone(),
			thread: Some(thread),
		})
	}

	/// Hands the pressed pointer over to the compositor, which moves the drag from here on.
	pub fn start(&self, selection: Selection) -> Result<(), String> {
		let press = self.shared.press.swap(0, SeqCst);
		if press == 0 || self.shared.dragging.swap(true, SeqCst) {
			// Let go in the meantime: there is nothing to drag any more.
			return Ok(());
		}
		let staged = Arc::<Staged>::default();
		let source = self.manager.create_data_source(&self.queue, Arc::clone(&staged));
		source.offer(URI_LIST.into());
		source.set_actions(DndAction::Copy);
		self.device.start_drag(Some(&source), &self.surface, None, (press - 1) as u32);
		let _ = self.conn.flush();

		let (send, ctx) = (self.send.clone(), self.ctx.clone());
		std::thread::spawn(move || {
			let result = stage(&selection, &staged);
			let list = match result {
				Ok(list) => list,
				Err(error) => {
					if !staged.cancelled.load(SeqCst) && send.send(Event::Failed(error)).is_ok() {
						ctx.request_repaint();
					}
					Vec::new()
				}
			};
			*staged.list.lock().unwrap() = Some(list);
			staged.ready.notify_all();
		});
		Ok(())
	}

	pub fn poll(&mut self) -> Vec<Event> {
		self.events.try_iter().collect()
	}
}

impl Drop for Bridge {
	fn drop(&mut self) {
		self.shared.quit.store(true, SeqCst);
		// The answer to this wakes the thread out of its wait.
		self.conn.display().sync(&self.queue, ());
		let _ = self.conn.flush();
		if let Some(thread) = self.thread.take() {
			let _ = thread.join();
		}
	}
}

/// On disk rather than in `/tmp`, which is often memory.
fn cache() -> PathBuf {
	std::env::var_os("XDG_CACHE_HOME")
		.map(PathBuf::from)
		.filter(|path| path.is_absolute())
		.or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
		.unwrap_or_else(std::env::temp_dir)
		.join("aionpak")
		.join("drag")
}

/// Removes what earlier drags left behind.
fn clean_cache() {
	let Ok(entries) = std::fs::read_dir(cache()) else {
		return;
	};
	for entry in entries.flatten() {
		let old = entry
			.metadata()
			.and_then(|meta| meta.modified())
			.is_ok_and(|at| SystemTime::now().duration_since(at).is_ok_and(|age| age > KEEP));
		if old {
			let _ = std::fs::remove_dir_all(entry.path());
		}
	}
}

/// Unpacks the files and returns the list of what was dragged.
fn stage(selection: &Selection, staged: &Staged) -> Result<Vec<u8>, String> {
	static COUNT: AtomicUsize = AtomicUsize::new(0);
	let dir = cache().join(format!("{}-{}", std::process::id(), COUNT.fetch_add(1, SeqCst)));
	// A process of the same number may have left one.
	let _ = std::fs::remove_dir_all(&dir);
	let result = selection.items.par_iter().try_for_each_init(
		|| Codec::new(0),
		|codec, item| {
			if staged.cancelled.load(SeqCst) {
				return Err("cancelled".to_owned());
			}
			let path = dir.join(&item.path);
			let describe = |e: std::io::Error| format!("{}: {e}", path.display());
			if let Some(parent) = path.parent() {
				std::fs::create_dir_all(parent).map_err(describe)?;
			}
			let data = selection.read(item.index, codec)?;
			std::fs::write(&path, data).map_err(describe)
		},
	);
	if let Err(error) = result {
		let _ = std::fs::remove_dir_all(&dir);
		return Err(error);
	}
	let mut list = Vec::new();
	for root in roots(&selection.items) {
		list.extend_from_slice(file_uri(&dir.join(root)).as_bytes());
		list.extend_from_slice(b"\r\n");
	}
	Ok(list)
}

fn file_uri(path: &Path) -> String {
	let mut uri = String::from("file://");
	for &byte in path.as_os_str().as_bytes() {
		if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
			uri.push(byte as char);
		} else {
			uri.push_str(&format!("%{byte:02X}"));
		}
	}
	uri
}

/// The local files of a `text/uri-list`; anything else in it is skipped.
fn parse_list(list: &[u8]) -> Vec<PathBuf> {
	list.split(|byte| *byte == b'\n')
		.map(|line| line.trim_ascii())
		.filter(|line| !line.starts_with(b"#"))
		.filter_map(|line| {
			let rest = line.strip_prefix(b"file://")?;
			// A host name may come before the path.
			let path = &rest[rest.iter().position(|byte| *byte == b'/')?..];
			Some(PathBuf::from(std::ffi::OsString::from_vec(percent_decode(path))))
		})
		.collect()
}

fn percent_decode(text: &[u8]) -> Vec<u8> {
	let hex = |byte: Option<&u8>| byte.and_then(|b| (*b as char).to_digit(16));
	let mut out = Vec::with_capacity(text.len());
	let mut at = 0;
	while at < text.len() {
		if text[at] == b'%'
			&& let (Some(high), Some(low)) = (hex(text.get(at + 1)), hex(text.get(at + 2)))
		{
			out.push((high * 16 + low) as u8);
			at += 3;
		} else {
			out.push(text[at]);
			at += 1;
		}
	}
	out
}

impl Dispatch<WlDataSource, Arc<Staged>> for State {
	fn event(
		state: &mut Self,
		source: &WlDataSource,
		event: wl_data_source::Event,
		staged: &Arc<Staged>,
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
		match event {
			// Off this thread: the files may still be on their way, and the reader may be slow.
			wl_data_source::Event::Send { fd, .. } => {
				let staged = Arc::clone(staged);
				std::thread::spawn(move || {
					let list = {
						let held = staged.list.lock().unwrap();
						let held = staged.ready.wait_while(held, |list| list.is_none()).unwrap();
						held.clone().unwrap_or_default()
					};
					let _ = std::fs::File::from(fd).write_all(&list);
				});
			}
			wl_data_source::Event::DndDropPerformed => staged.dropped.store(true, SeqCst),
			wl_data_source::Event::Cancelled => {
				// Some receivers end an accepted drop this way and copy on, so only one let go over nothing stops.
				if !staged.dropped.load(SeqCst) {
					staged.cancelled.store(true, SeqCst);
				}
				source.destroy();
				state.shared.dragging.store(false, SeqCst);
			}
			wl_data_source::Event::DndFinished => {
				source.destroy();
				state.shared.dragging.store(false, SeqCst);
			}
			_ => {}
		}
	}
}

impl Dispatch<WlDataDevice, ()> for State {
	fn event(
		state: &mut Self,
		_: &WlDataDevice,
		event: wl_data_device::Event,
		_: &(),
		conn: &Connection,
		_: &QueueHandle<Self>,
	) {
		match event {
			wl_data_device::Event::Enter { serial, id: Some(offer), .. } => {
				let files = offer.data::<Offer>().is_some_and(|data| data.files.load(SeqCst));
				// What was dragged out of here is not for opening here.
				if files && !state.shared.dragging.load(SeqCst) {
					offer.accept(serial, Some(URI_LIST.into()));
					offer.set_actions(DndAction::Copy, DndAction::Copy);
					state.emit(Event::Hover(true));
					state.offer = Some(offer);
				} else {
					offer.accept(serial, None);
					offer.destroy();
				}
			}
			wl_data_device::Event::Leave => {
				if let Some(offer) = state.offer.take() {
					offer.destroy();
				}
				state.emit(Event::Hover(false));
			}
			wl_data_device::Event::Drop => {
				state.emit(Event::Hover(false));
				if let Some(offer) = state.offer.take() {
					receive(offer, conn.clone(), state.send.clone(), state.ctx.clone());
				}
			}
			// The clipboard is egui's.
			wl_data_device::Event::Selection { id: Some(offer) } => offer.destroy(),
			_ => {}
		}
	}

	event_created_child!(State, WlDataDevice, [
		wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, Offer::default()),
	]);
}

/// Reads the dropped list on a thread of its own, as its sender may take its time.
fn receive(offer: WlDataOffer, conn: Connection, send: Sender<Event>, ctx: egui::Context) {
	std::thread::spawn(move || {
		let read = || -> std::io::Result<Vec<u8>> {
			let (reader, writer) = std::io::pipe()?;
			offer.receive(URI_LIST.into(), writer.as_fd());
			let _ = conn.flush();
			// Ours has to close, or the end never comes.
			drop(writer);
			let mut list = Vec::new();
			reader.take(MAX_LIST).read_to_end(&mut list)?;
			Ok(list)
		};
		let event = match read() {
			Ok(list) => Event::Dropped(parse_list(&list)),
			Err(error) => Event::Failed(format!("The dropped files could not be read: {error}")),
		};
		// Finishing without an agreed action is a protocol error, which would end the program.
		let agreed = offer.data::<Offer>().is_some_and(|data| !data.action.lock().unwrap().is_empty());
		if agreed {
			offer.finish();
		}
		offer.destroy();
		let _ = conn.flush();
		if send.send(event).is_ok() {
			ctx.request_repaint();
		}
	});
}

impl Dispatch<WlDataOffer, Offer> for State {
	fn event(
		_: &mut Self,
		_: &WlDataOffer,
		event: wl_data_offer::Event,
		data: &Offer,
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
		match event {
			wl_data_offer::Event::Offer { mime_type } if mime_type == URI_LIST => data.files.store(true, SeqCst),
			wl_data_offer::Event::Action { dnd_action: WEnum::Value(action) } => *data.action.lock().unwrap() = action,
			_ => {}
		}
	}
}

impl Dispatch<WlSeat, ()> for State {
	fn event(
		state: &mut Self,
		seat: &WlSeat,
		event: wl_seat::Event,
		_: &(),
		_: &Connection,
		queue: &QueueHandle<Self>,
	) {
		if let wl_seat::Event::Capabilities {
			capabilities: WEnum::Value(capabilities),
		} = event
		{
			if !capabilities.contains(Capability::Pointer) {
				state.pointer = None;
			} else if state.pointer.is_none() {
				state.pointer = Some(seat.get_pointer(queue, ()));
			}
		}
	}
}

impl Dispatch<WlPointer, ()> for State {
	fn event(
		state: &mut Self,
		_: &WlPointer,
		event: wl_pointer::Event,
		_: &(),
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
		if let wl_pointer::Event::Button {
			serial,
			button: BTN_LEFT,
			state: WEnum::Value(button),
			..
		} = event
		{
			let pressed = button == ButtonState::Pressed;
			state.shared.press.store(if pressed { u64::from(serial) + 1 } else { 0 }, SeqCst);
			if pressed {
				// The pointer is ours again, so a drag the compositor refused without a word is over.
				state.shared.dragging.store(false, SeqCst);
			}
		}
	}
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
	fn event(
		_: &mut Self,
		_: &WlRegistry,
		_: wl_registry::Event,
		_: &GlobalListContents,
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
	}
}

impl Dispatch<WlDataDeviceManager, ()> for State {
	fn event(
		_: &mut Self,
		_: &WlDataDeviceManager,
		_: wl_data_device_manager::Event,
		_: &(),
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
	}
}

impl Dispatch<WlCallback, ()> for State {
	fn event(
		_: &mut Self,
		_: &WlCallback,
		_: wl_callback::Event,
		_: &(),
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn paths_survive_the_uri_list() {
		let path = Path::new("/run/media/user/Новый том/50% #1.pak");
		let uri = file_uri(path);
		assert!(uri.is_ascii() && !uri.contains(' ') && !uri.contains('#'), "{uri}");
		let list = format!("# copied\r\n{uri}\r\nhttps://example.org/a\r\nfile://localhost/tmp/b.pak\r\n");
		assert_eq!(parse_list(list.as_bytes()), [path, Path::new("/tmp/b.pak")]);
	}
}
