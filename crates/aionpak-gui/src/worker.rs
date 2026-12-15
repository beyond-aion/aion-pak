//! Serial work for a single consumer. Each queue is independent, so a slow editor cannot stall previews.

use std::sync::mpsc::{self, Sender};
use std::thread::{self, JoinHandle};

type Work = Box<dyn FnOnce() + Send>;

pub struct Queue {
	sender: Option<Sender<Work>>,
	thread: Option<JoinHandle<()>>,
}

impl Default for Queue {
	fn default() -> Self {
		let (sender, receiver) = mpsc::channel::<Work>();
		let thread = thread::spawn(move || {
			for work in receiver {
				work();
			}
		});
		Self {
			sender: Some(sender),
			thread: Some(thread),
		}
	}
}

impl Queue {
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
}
