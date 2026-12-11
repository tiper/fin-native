//! **A queue another thread fills and the frame takes**: the socket's SyncPlay messages, the
//! remote's keys, and the answers to Watch Party's requests. A push wakes the frame; a take
//! with nothing waiting is one atomic swap, so a frame that finds nothing takes no lock.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};

pub struct Mailbox<T> {
    queue: Mutex<VecDeque<T>>,
    waiting: AtomicBool,
    /// The most items waiting; a stalled frame thread drops the oldest.
    keep: usize,
}

impl<T> Mailbox<T> {
    pub const fn new(keep: usize) -> Self {
        Self { queue: Mutex::new(VecDeque::new()), waiting: AtomicBool::new(false), keep }
    }

    /// Queue `item` for the frame, and wake it. ANY THREAD.
    pub fn push(&self, item: T) {
        let mut queue = self.lock();
        if queue.len() == self.keep {
            queue.pop_front();
        }
        queue.push_back(item);
        drop(queue);
        self.waiting.store(true, Ordering::Release);
        plx_machine::present::wake_from_worker();
    }

    /// Everything queued since the last call, oldest first. FRAME THREAD.
    pub fn take(&self) -> Vec<T> {
        if !self.waiting.swap(false, Ordering::Acquire) {
            return Vec::new();
        }
        self.lock().drain(..).collect()
    }

    fn lock(&self) -> MutexGuard<'_, VecDeque<T>> {
        self.queue.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl<T> Default for Mailbox<T> {
    fn default() -> Self {
        Self::new(usize::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_hands_over_in_order_and_keeps_the_newest() {
        let mailbox = Mailbox::new(2);
        assert!(mailbox.take().is_empty());
        for n in 1..=3 {
            mailbox.push(n);
        }
        assert_eq!(mailbox.take(), [2, 3], "the oldest went");
        assert!(mailbox.take().is_empty(), "taken once");
    }
}
