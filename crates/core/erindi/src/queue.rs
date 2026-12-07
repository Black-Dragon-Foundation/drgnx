//! The bound on what a caller may queue: bytes of requests not answered yet. A full queue refuses at the caller's door, at
//! once; nothing here waits, so a stuck socket never blocks the UI thread.

use std::sync::atomic::{AtomicUsize, Ordering};

/// Bytes queued or in flight, against a cap.
#[derive(Debug)]
pub(crate) struct Bytes {
    used: AtomicUsize,
    cap: usize,
}

impl Bytes {
    pub(crate) fn new(cap: usize) -> Bytes {
        Bytes {
            used: AtomicUsize::new(0),
            cap,
        }
    }

    /// N more bytes, when they fit under the cap; false (nothing taken) when not.
    pub(crate) fn reserve(&self, n: usize) -> bool {
        self.used
            .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                used.checked_add(n).filter(|total| *total <= self.cap)
            })
            .is_ok()
    }

    /// N bytes given back (a call was answered, timed out or lost).
    pub(crate) fn release(&self, n: usize) {
        self.used.fetch_sub(n, Ordering::AcqRel);
    }

    #[cfg(test)]
    pub(crate) fn used(&self) -> usize {
        self.used.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (memory only).
    use super::*;

    #[test]
    fn the_cap_refuses_what_does_not_fit_and_takes_nothing() {
        let q = Bytes::new(100);
        assert!(q.reserve(60));
        assert!(!q.reserve(41), "over the cap");
        assert_eq!(q.used(), 60, "a refusal takes nothing");
        assert!(q.reserve(40));
        q.release(60);
        assert!(q.reserve(60));
        assert!(
            !q.reserve(usize::MAX),
            "an overflow is a refusal, not a wrap"
        );
    }
}
