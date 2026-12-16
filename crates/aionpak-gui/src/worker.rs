//! Serial work for a single consumer. Each queue is independent, so a slow editor cannot stall previews.

use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

type Work = Box<dyn FnOnce() + Send>;

pub struct Queue {
	sender: Option<Sender<Work>>,
	thread: Option<JoinHandle<()>>,
	_alive: Arc<()>,
}

impl Default for Queue {
	fn default() -> Self {
		let (sender, receiver) = mpsc::channel::<Work>();
		let alive = Arc::new(());
		let owner = Arc::downgrade(&alive);
		let thread = thread::spawn(move || {
			for work in receiver {
				if owner.strong_count() == 0 {
					break;
				}
				work();
			}
		});
		Self {
			sender: Some(sender),
			thread: Some(thread),
			_alive: alive,
		}
	}
}

impl Queue {
	/// On close, discard queued requests and let any running system call finish independently.
	pub fn background() -> Self {
		let mut queue = Self::default();
		queue.thread.take();
		queue
	}

	pub fn submit(&self, work: impl FnOnce() + Send + 'static) {
		let _ = self.sender.as_ref().unwrap().send(Box::new(work));
	}
}

impl Drop for Queue {
	fn drop(&mut self) {
		// In particular, the last settings write must finish before the process exits.
		self.sender.take();
		if let Some(thread) = self.thread.take() {
			let _ = thread.join();
		}
	}
}

/// One running task and at most one waiting. Never hold the slot lock while doing work.
pub struct Latest {
	queue: Queue,
	slot: Arc<Mutex<Option<Work>>>,
}

impl Default for Latest {
	fn default() -> Self {
		Self {
			queue: Queue::background(),
			slot: Default::default(),
		}
	}
}

impl Latest {
	/// Coalesce pending snapshots but flush the most recent one before exit.
	pub fn flushing() -> Self {
		Self {
			queue: Queue::default(),
			slot: Default::default(),
		}
	}

	pub fn submit(&self, work: impl FnOnce() + Send + 'static) {
		let replaced = self.slot.lock().unwrap().replace(Box::new(work));
		if replaced.is_none() {
			let slot = Arc::clone(&self.slot);
			self.queue.submit(move || {
				let work = slot.lock().unwrap().take();
				if let Some(work) = work {
					work();
				}
			});
		}
	}
}

#[cfg(test)]
mod tests {
	#[test]
	fn drains_in_order_on_close() {
		let (tx, rx) = std::sync::mpsc::channel();
		let queue = super::Queue::default();
		for n in 0..10 {
			let tx = tx.clone();
			queue.submit(move || tx.send(n).unwrap());
		}
		drop(queue);
		assert_eq!(rx.try_iter().collect::<Vec<_>>(), (0..10).collect::<Vec<_>>());
	}

	#[test]
	fn only_the_last_waiting_task_runs() {
		let queue = super::Latest::default();
		let (start, started) = std::sync::mpsc::channel();
		let (release, gate) = std::sync::mpsc::channel();
		let (tx, rx) = std::sync::mpsc::channel();
		let timeout = std::time::Duration::from_secs(5);
		queue.submit(move || {
			start.send(()).unwrap();
			gate.recv_timeout(timeout).unwrap();
		});
		started.recv_timeout(timeout).unwrap();
		for n in 0..64 {
			let tx = tx.clone();
			queue.submit(move || tx.send(n).unwrap());
		}
		drop(tx);
		release.send(()).unwrap();
		assert_eq!(rx.recv_timeout(timeout).unwrap(), 63);
		assert!(matches!(
			rx.recv_timeout(timeout),
			Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
		));
	}

	#[test]
	fn latest_snapshot_is_flushed_on_close() {
		let queue = super::Latest::flushing();
		let (tx, rx) = std::sync::mpsc::channel();
		for n in 0..100 {
			let tx = tx.clone();
			queue.submit(move || tx.send(n).unwrap());
		}
		drop(queue);
		assert_eq!(rx.try_iter().last(), Some(99));
	}

	#[test]
	fn background_close_does_not_wait_for_a_blocked_task() {
		let queue = super::Queue::background();
		let (start, started) = std::sync::mpsc::channel();
		let (release, gate) = std::sync::mpsc::channel();
		let (tx, rx) = std::sync::mpsc::channel();
		let timeout = std::time::Duration::from_secs(5);
		queue.submit(move || {
			start.send(()).unwrap();
			let _ = gate.recv_timeout(timeout);
		});
		started.recv_timeout(timeout).unwrap();
		queue.submit(move || tx.send(()).unwrap());
		drop(queue);
		release.send(()).unwrap();
		assert!(matches!(
			rx.recv_timeout(timeout),
			Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
		));
	}
}
