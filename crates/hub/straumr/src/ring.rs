//! One store's ring (data-flow design §8.6): the recent changes, bounded by count and by bytes. Over a bound, the two
//! oldest entries of one kind and one cause are joined (coalesced per entity), so a large import is one entry and no cursor is
//! flushed; only when they cannot be joined is the oldest dropped, and a cursor behind it gets a [`crate::Reason::Behind`]
//! resync.
//!
//! The ring holds the changes after `floor` up to `head`, in version order. A cursor at `v >= floor` is served the first
//! entry after `v`; an entry that joined several commits has the last one's version, and a cursor inside the joined range
//! gets all of it (a delta names entities to read again, so reading one twice is harmless).

use crate::types::{Change, Cursor, StoreId};
use std::collections::VecDeque;

/// The bounds of every ring, and of a subscriber's wait on a cause.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Entries a ring holds.
    pub max_changes: usize,
    /// Bytes a ring holds (the newest entry may stand alone over it: it is then dropped, and every cursor resyncs).
    pub max_bytes: usize,
    /// Entries that may pile up behind a change that waits for its cause; one more resyncs the subscriber.
    pub max_held: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            max_changes: 1024,
            max_bytes: 4 << 20,
            max_held: 256,
        }
    }
}

/// What the bus did with a published change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pushed {
    /// Kept, in order.
    Kept,
    /// Kept; the store is another instance (or skipped versions), so every cursor of the old place resyncs.
    Restarted,
    /// Not kept: that version is already there (a replay).
    Duplicate,
}

/// What a push cost the ring.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Cost {
    pub coalesced: u64,
    pub dropped: u64,
}

pub(crate) struct Ring {
    pub(crate) instance: String,
    /// Cursors from this version on are served.
    pub(crate) floor: u64,
    pub(crate) head: u64,
    entries: VecDeque<Change>,
    pub(crate) bytes: usize,
}

impl Ring {
    /// A ring of INSTANCE whose owner is at VERSION: nothing before it is held.
    pub(crate) fn new(instance: String, version: u64) -> Ring {
        Ring {
            instance,
            floor: version,
            head: version,
            entries: VecDeque::new(),
            bytes: 0,
        }
    }

    pub(crate) fn cursor(&self, store: &StoreId) -> Cursor {
        Cursor {
            store: store.clone(),
            instance_id: self.instance.clone(),
            version: self.head,
        }
    }

    /// The newest entry.
    pub(crate) fn newest(&self) -> Option<&Change> {
        self.entries.back()
    }

    /// The first entry after version V.
    pub(crate) fn after(&self, v: u64) -> Option<&Change> {
        let i = self.entries.partition_point(|c| c.version <= v);
        self.entries.get(i)
    }

    /// How many entries come after version V.
    pub(crate) fn behind(&self, v: u64) -> usize {
        self.entries.len() - self.entries.partition_point(|c| c.version <= v)
    }

    /// Keeps C, then brings the ring back inside LIMITS.
    pub(crate) fn push(&mut self, c: Change, limits: &Limits) -> (Pushed, Cost) {
        let mut cost = Cost::default();
        let outcome = if c.instance_id != self.instance {
            self.reset(c.instance_id.clone(), c.version);
            Pushed::Restarted
        } else if c.version <= self.head {
            return (Pushed::Duplicate, cost);
        } else if c.version != self.head + 1 {
            // a version was skipped: what is between is unknown, so nobody before it is served
            self.reset(self.instance.clone(), c.version);
            Pushed::Restarted
        } else {
            Pushed::Kept
        };
        self.head = c.version;
        self.bytes += c.bytes();
        self.entries.push_back(c);
        while self.entries.len() > limits.max_changes || self.bytes > limits.max_bytes {
            if self.join_oldest() {
                cost.coalesced += 1;
            } else if let Some(old) = self.entries.pop_front() {
                self.bytes -= old.bytes();
                self.floor = old.version;
                cost.dropped += 1;
            }
        }
        (outcome, cost)
    }

    fn reset(&mut self, instance: String, version: u64) {
        self.instance = instance;
        self.entries.clear();
        self.bytes = 0;
        self.floor = version.saturating_sub(1);
    }

    /// Joins the two oldest entries when they are of one kind and have the same cause. The joined entry waits for its
    /// cause, so an older entry with another cause (or none) must not join: it would wait for a cause it did not have,
    /// and a change of another store that waits for it would wait for ever.
    fn join_oldest(&mut self) -> bool {
        if self.entries.len() < 2 {
            return false;
        }
        let joinable = {
            let (a, b) = (&self.entries[0], &self.entries[1]);
            a.delta.same_kind(&b.delta) && a.cause == b.cause
        };
        if !joinable {
            return false;
        }
        let Some(old) = self.entries.pop_front() else {
            return false;
        };
        self.bytes -= old.bytes();
        if let Some(next) = self.entries.front_mut() {
            self.bytes -= next.bytes();
            next.delta.join(&old.delta);
            self.bytes += next.bytes();
        }
        true
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }
}
