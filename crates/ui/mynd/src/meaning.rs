//! Meaning: the blocks as an accessibility tree (spec §9.7). A block's role comes from its kind (a list is a list box
//! and its items carry their place in the whole collection; a presentation with a default command is a link in flow
//! and a button in a track), its name from its text projection or its `.label()`. Built only while an assistive
//! technology listens: with none, the meaning costs nothing.

use tafl::Engine;

use crate::block::{BlockName, InstanceId};
use crate::host::Documents;

/// The meaning's counters.
#[derive(Default)]
pub(crate) struct Meaning {
    /// Meaning builds run (one per instance per frame while active).
    pub runs: u64,
}

impl Documents {
    /// The meaning of window T's instances into T: built and handed over only while T is active.
    pub fn meaning(&mut self, _e: &mut Engine, _t: &mut greidi::Tree) {}

    /// How many meaning builds ran.
    pub fn meaning_runs(&self) -> u64 {
        self.mean.runs
    }

    /// The interactive blocks of instance I that have no name (no text and no `.label()`): each fails the
    /// accessibility check.
    pub fn unnamed_controls(&self, _e: &mut Engine, _i: InstanceId) -> Vec<BlockName> {
        vec![BlockName {
            instance: InstanceId(u32::MAX),
            part: 0,
        }]
    }
}
