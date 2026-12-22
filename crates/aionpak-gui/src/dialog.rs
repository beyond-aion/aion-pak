//! The system's file dialogs, kept off the UI thread: while one is open the window goes on drawing and running jobs.

use egui::{Context, Id};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Mutex};

type Answer = Arc<Mutex<Receiver<Vec<PathBuf>>>>;

/// One dialog at a time: a second click while it is open does nothing.
static OPEN: AtomicBool = AtomicBool::new(false);

/// Shows a dialog; `answer` with the same `id` picks up what was chosen, on whichever frame that is.
pub fn ask(ctx: &Context, id: Id, show: impl FnOnce() -> Vec<PathBuf> + Send + 'static) {
	if OPEN.swap(true, Ordering::AcqRel) {
		return;
	}
	let (sender, receiver) = channel();
	ctx.data_mut(|data| data.insert_temp::<Answer>(id, Arc::new(Mutex::new(receiver))));
	let wake = ctx.clone();
	let run = move || {
		let _ = sender.send(show());
		OPEN.store(false, Ordering::Release);
		wake.request_repaint();
	};
	// AppKit shows its panels on the main thread only.
	if cfg!(target_os = "macos") {
		run();
	} else {
		std::thread::spawn(run);
	}
}

/// What was chosen, once; empty when the dialog was cancelled. `None` while it is open, and when none was asked for.
pub fn answer(ctx: &Context, id: Id) -> Option<Vec<PathBuf>> {
	let pending = ctx.data(|data| data.get_temp::<Answer>(id))?;
	let result = pending.lock().unwrap().try_recv();
	if matches!(result, Err(TryRecvError::Empty)) {
		return None;
	}
	ctx.data_mut(|data| data.remove::<Answer>(id));
	Some(result.unwrap_or_default())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn an_answer_arrives_once_and_a_second_dialog_waits_for_the_first() {
		let ctx = Context::default();
		let (first, second) = (Id::unique("first"), Id::unique("second"));
		let (close, closed) = channel::<()>();
		ask(&ctx, first, move || {
			let _ = closed.recv();
			vec!["a.pak".into()]
		});
		ask(&ctx, second, || unreachable!("two dialogs at once"));
		assert_eq!(answer(&ctx, first), None);
		assert_eq!(answer(&ctx, second), None);
		close.send(()).unwrap();
		let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
		let chosen = loop {
			if let Some(chosen) = answer(&ctx, first) {
				break chosen;
			}
			assert!(std::time::Instant::now() < deadline);
			std::thread::yield_now();
		};
		assert_eq!(chosen, [PathBuf::from("a.pak")]);
		assert_eq!(answer(&ctx, first), None);
	}
}
