//! The reads that run now over the read lanes of the stores that share a [`crate::disk::Disks`] (all of a hub), and who
//! waits for their end.
//!
//! SQLite cannot cut a log while a read uses it, and gives no event for the end of that read. Every read of a hub runs on a
//! thread of urdr, so urdr has the event. A read holds the files that it attached too (each question by meaning attaches the
//! cache of the vectors), so the record is one for the hub's stores together, not one for each store. A restart begins with
//! an empty record: the reads ended with the process.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

/// What runs when the reads it waits for have ended.
type Wake = Box<dyn FnOnce() + Send>;

/// The record; a clone is the same one. Its owner is the `Disks` of the stores.
#[derive(Clone, Default)]
pub(crate) struct Reads(Arc<Mutex<Record>>);

#[derive(Default)]
struct Record {
    /// The number of the next read: they are given in the order of the beginnings.
    next: u64,
    running: BTreeSet<u64>,
    /// Each wake with the number that every read it waits for is below.
    waits: Vec<(u64, Wake)>,
}

/// One read that runs, until its drop.
pub(crate) struct Read {
    of: Reads,
    id: u64,
}

impl Reads {
    /// A read begins. It is held until the connection has no state of a file any more.
    pub(crate) fn begin(&self) -> Read {
        let mut r = saman::lock(&self.0);
        let id = r.next;
        r.next += 1;
        r.running.insert(id);
        Read {
            of: self.clone(),
            id,
        }
    }

    /// None while a read runs, else a number that is the same for as long as none has begun.
    pub(crate) fn none_since(&self) -> Option<u64> {
        let r = saman::lock(&self.0);
        r.running.is_empty().then_some(r.next)
    }

    /// WAKE runs once every read that runs now has ended: at once when none does. A read that begins later is not waited
    /// for.
    pub(crate) fn after_these(&self, wake: Wake) {
        let mut r = saman::lock(&self.0);
        if r.running.is_empty() {
            drop(r);
            wake();
        } else {
            let below = r.next;
            r.waits.push((below, wake));
        }
    }
}

impl Drop for Read {
    fn drop(&mut self) {
        let due = {
            let mut r = saman::lock(&self.of.0);
            r.running.remove(&self.id);
            let first = r.running.first().copied();
            let (due, wait): (Vec<_>, Vec<_>) = std::mem::take(&mut r.waits)
                .into_iter()
                .partition(|(below, _)| first.is_none_or(|first| first >= *below));
            r.waits = wait;
            due
        };
        for (_, wake) in due {
            wake();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A read that ran in a time shows, also when it began and ended in it.
    #[test]
    fn a_time_with_no_read_is_known() {
        let reads = Reads::default();
        let quiet = reads.none_since();
        assert!(quiet.is_some());
        assert_eq!(reads.none_since(), quiet);
        let read = reads.begin();
        assert_eq!(reads.none_since(), None);
        drop(read);
        assert!(reads.none_since().is_some_and(|n| Some(n) != quiet));
    }

    /// A wait ends with the last of the reads that ran when it began, also when others began since.
    #[test]
    fn a_wait_ends_with_the_reads_that_ran_when_it_began() {
        let reads = Reads::default();
        let woken = Arc::new(AtomicUsize::new(0));
        let wake = || {
            let woken = woken.clone();
            Box::new(move || {
                woken.fetch_add(1, Ordering::SeqCst);
            })
        };
        reads.after_these(wake());
        assert_eq!(woken.load(Ordering::SeqCst), 1, "no read runs");
        let (a, b) = (reads.begin(), reads.begin());
        reads.after_these(wake());
        let later = reads.begin();
        drop(b);
        assert_eq!(woken.load(Ordering::SeqCst), 1, "one of them runs");
        drop(a);
        assert_eq!(woken.load(Ordering::SeqCst), 2);
        drop(later);
        assert_eq!(woken.load(Ordering::SeqCst), 2);
    }
}
