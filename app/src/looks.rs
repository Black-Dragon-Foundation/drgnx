//! The looks at the disk that run off the UI thread for a window: an open ([`crate::open`]) and the read of a tab's
//! file ([`crate::pane`]). This is their one owner (docs/develop/ui.md). Each ask starts a look of its own, on a thread
//! of its own: nothing joins another look. A look that nobody waits for any more (a newer ask of the window, "Cancel",
//! a closed window or tab) is abandoned. A thread on a mount that hangs cannot be stopped, so only the abandoned looks
//! that still run are counted, with [`MOST_ABANDONED`] for the app: at that number a new ask waits until one ends.

use std::collections::{BTreeMap, VecDeque};

use crate::frame::App;
use crate::inbox::Post;
use crate::link::Msg;

/// The most abandoned looks that run while a new ask still starts at once. A thread that waits on a disk costs a stack
/// only, so the number is small in memory and large beside the drives that hang at one time.
pub(crate) const MOST_ABANDONED: usize = 32;

#[derive(Default)]
pub(crate) struct Looks {
    last: u64,
    /// The looks on a thread; true: abandoned.
    running: BTreeMap<u64, bool>,
    /// Asked at the limit: they start when an abandoned look ends.
    held: VecDeque<u64>,
}

impl Looks {
    /// A new look: its number, and whether it starts now.
    pub(crate) fn ask(&mut self) -> (u64, bool) {
        self.last += 1;
        let look = self.last;
        let now = self.abandoned() < MOST_ABANDONED;
        if now {
            self.running.insert(look, false);
        } else {
            self.held.push_back(look);
        }
        (look, now)
    }

    /// Nobody waits for LOOK any more. One that no thread has yet is forgotten.
    pub(crate) fn abandon(&mut self, look: u64) {
        match self.running.get_mut(&look) {
            Some(abandoned) => *abandoned = true,
            None => self.held.retain(|held| *held != look),
        }
    }

    /// The thread of LOOK ended. The held looks that start now.
    pub(crate) fn ended(&mut self, look: u64) -> Vec<u64> {
        self.running.remove(&look);
        let mut start = Vec::new();
        while self.abandoned() < MOST_ABANDONED
            && let Some(look) = self.held.pop_front()
        {
            self.running.insert(look, false);
            start.push(look);
        }
        start
    }

    /// The abandoned looks that still run.
    pub(crate) fn abandoned(&self) -> usize {
        self.running
            .values()
            .filter(|abandoned| **abandoned)
            .count()
    }
}

/// Held by the thread of a look: it says that the thread ended, also when it ends in a panic.
pub(crate) struct Ends {
    pub(crate) post: Post<Msg>,
    pub(crate) look: u64,
}

impl Drop for Ends {
    fn drop(&mut self) {
        self.post.send(Msg::LookEnded(self.look));
    }
}

impl App {
    /// The thread of LOOK ended ([`Msg::LookEnded`]): the looks that waited for its place start.
    pub(crate) fn look_ended(&mut self, look: u64) {
        self.opens.ended(look);
        self.read_ended(look);
        for next in self.asks.ended(look) {
            if !self.start_held_open(next) {
                self.start_held_read(next);
            }
        }
    }

    /// How many looks run, how many of them nobody waits for, and how many asks wait for a place (a test reads it).
    #[doc(hidden)]
    pub fn looks_now(&self) -> (usize, usize, usize) {
        (
            self.asks.running.len(),
            self.asks.abandoned(),
            self.asks.held.len(),
        )
    }
}
