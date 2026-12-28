//! How a document reaches the hub. No edit and no undo asks it; what others change comes back as remote events
//! (`Document::apply_remote`). The wire implementation is the viewer plan's hub link; tests use a stub.

use std::path::PathBuf;

pub trait StreamPort: Send + Sync {
    fn journal_root(&self) -> PathBuf;

    /// How far the hub has taken the journal of `doc` (the `taken` rows of the hub's `streams/journal` answer). This asks
    /// the hub and waits: only a save job's worker calls it, never the UI thread. `None`: no hub reads it; a save then
    /// retires all that the file has.
    fn taken(&self, doc: skra::DocId) -> Option<skra::JournalPos>;
}
