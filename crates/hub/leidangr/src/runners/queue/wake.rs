//! What wakes the queue's owner (the queue on events, `drgnx/AGENTS.md` "Events, not timers"). A stub: the pass runs at the
//! end of every batch and the deadline is now.

use super::*;

/// What a message or a deadline asks of the owner at the end of its batch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Wake {
    /// The clock half runs.
    pub(super) pass: bool,
    /// The placement runs.
    pub(super) place: bool,
}

impl Wake {
    /// Nothing asked.
    pub(super) const NONE: Wake = Wake {
        pass: false,
        place: false,
    };
    /// A pass and a placement.
    pub(super) const BOTH: Wake = Wake {
        pass: true,
        place: true,
    };

    /// What either asks.
    pub(super) fn or(self, other: Wake) -> Wake {
        Wake {
            pass: self.pass || other.pass,
            place: self.place || other.place,
        }
    }
}

impl Core {
    /// The end of a batch: the pass that the batch's messages asked for, none when they asked for none.
    pub(super) fn end_batch(&mut self, b: &saman::Blocking, q: &Queue, now: u64) -> Option<Ticked> {
        Some(self.pass(b, q, now))
    }

    /// The pass that the messages so far asked for, at NOW.
    pub(super) fn pass(&mut self, b: &saman::Blocking, q: &Queue, now: u64) -> Ticked {
        self.wake = Wake::NONE;
        let t = q.tick_in(b, self, now);
        q.graph_in(self, now);
        t
    }

    /// A fingerprint of what placement reads.
    pub(super) fn wake_key(&self) -> u64 {
        0
    }
}

impl Queue {
    /// The least time the state waits for, none when it waits for none.
    pub(super) fn next_due_in(&self, _st: &Core, now: u64) -> Option<u64> {
        Some(now)
    }
}
