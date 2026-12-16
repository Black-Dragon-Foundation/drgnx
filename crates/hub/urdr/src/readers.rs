//! The readers a store's read lane runs now, and for how long each has held its snapshot.
//!
//! A WAL checkpoint cannot copy back the frames that a reader's snapshot still needs, so one long read keeps the log
//! growing. The lane records each read when it starts and drops the record when it ends (the read's own guard, so a panic
//! drops it too); [`Handle::held_readers`](crate::Handle::held_readers) names the reads that run past [`READER_LIMIT`]
//! (the caller's code line and the age), so `status` and the stack dump can say which read holds the log. The record is
//! the lane's own: nothing here reads the disk, and no timer runs (the age is the clock now less the start).

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// A read that runs longer than this holds its snapshot too long: it is named.
pub const READER_LIMIT: Duration = Duration::from_secs(30);

/// One read that holds a snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldReader {
    /// The code line that asked for the read (`file.rs:12`).
    pub label: String,
    /// How long the read has run.
    pub held: Duration,
}

/// The reads of one store's lane that run now: the id of each, its label and when it began (`stund::now`).
#[derive(Default)]
pub(crate) struct Log {
    next: AtomicU64,
    open: Mutex<Vec<(u64, String, Duration)>>,
}

/// The record of one running read: it ends with the guard.
pub(crate) struct Guard {
    log: Arc<Log>,
    id: u64,
}

impl Log {
    /// A read labelled LABEL begins.
    pub(crate) fn begin(self: &Arc<Self>, label: String) -> Guard {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        saman::lock(&self.open).push((id, label, stund::now()));
        Guard {
            log: Arc::clone(self),
            id,
        }
    }

    /// The reads that have run for LIMIT or more, the oldest first.
    pub(crate) fn held(&self, limit: Duration) -> Vec<HeldReader> {
        let now = stund::now();
        let mut out: Vec<HeldReader> = saman::lock(&self.open)
            .iter()
            .map(|(_, label, since)| HeldReader {
                label: label.clone(),
                held: now.saturating_sub(*since),
            })
            .filter(|r| r.held >= limit)
            .collect();
        out.sort_by_key(|r| std::cmp::Reverse(r.held));
        out
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        saman::lock(&self.log.open).retain(|(id, _, _)| *id != self.id);
    }
}
