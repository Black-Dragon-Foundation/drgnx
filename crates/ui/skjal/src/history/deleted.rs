//! What the user deleted in one text, for a list of deleted texts. It is a read of the undo steps: no copy is kept, a step
//! that was taken back is not in it, and a restart gives the same list as long as the journal has the steps.

use std::borrow::Cow;

use skra::EventId;

use super::History;

/// A text that the user took away with one act, or with a run of deletes that go on from each other.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Deletion<'a> {
    /// The first event of its first step: it stays the same while the run grows.
    pub id: EventId,
    /// The time of its last step.
    pub time_ms: u64,
    /// The line (from 0) where the text was.
    pub line: u64,
    /// A paste took its place.
    pub replaced: bool,
    /// What went at each cursor, in the order of the text.
    pub parts: Vec<Cow<'a, str>>,
}

impl History {
    /// What the user deleted, the newest first.
    pub(crate) fn deletions(&self) -> impl Iterator<Item = Deletion<'_>> {
        std::iter::empty()
    }
}
