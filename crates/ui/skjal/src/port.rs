//! How a document reaches the hub. Every call returns at once; what the hub answers comes back as remote events
//! (`Document::apply_remote`). The wire implementation is the viewer plan's hub link; tests use a stub.

use std::path::PathBuf;

/// One request's id: the answer carries it back.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct ReqId(pub u64);

/// What an undo takes back.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum UndoScope {
    /// The writer's latest change.
    Last,
    /// These events only.
    Group(Vec<skra::EventId>),
}

pub trait StreamPort: Send + Sync {
    /// Asks the hub to undo `scope` of `writer`'s changes in `stream`. Returns at once.
    fn undo(&self, stream: skra::StreamId, writer: skra::WriterId, scope: UndoScope, req: ReqId);

    /// The folder of the editor's journals: known at start, never asked per edit.
    fn journal_root(&self) -> PathBuf;

    /// How far the hub has taken the journal of `doc` (the `taken` rows of the hub's `streams/journal` answer). This asks
    /// the hub and waits: only a save job's worker calls it, never the UI thread. `None`: the hub has not taken any of it,
    /// or it did not answer; the caller then retires nothing.
    fn taken(&self, doc: skra::DocId) -> Option<skra::JournalPos>;
}
