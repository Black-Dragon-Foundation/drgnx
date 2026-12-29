//! spor (*spor*, a trail): the hub's streams of events.
//!
//! - `egwalker`: the merge engine for the text list. It is our own Eg-walker (Gentle and Kleppmann, "Collaborative Text
//!   Editing with Eg-walker", EuroSys 2025): a graph of the events (structure, op positions and lengths only; the text is
//!   in the `skra` log), and a merge that moves the ops of one version to the positions they have in another. Docs:
//!   `docs/develop/streams.md`.
//! - The store of streams (`Store`): one log of events for each stream, one SQLite file (`streams.db`) for the rest, and
//!   the one `transition` that changes a stream's state. Reads, merges with conflicts as events, undo by one writer,
//!   compaction and redaction are the store's methods and functions.

mod anchor_rows;
pub mod egwalker;

pub mod coarse;
pub mod diff;
mod engine;
mod forget;
mod log;
mod merge;
pub mod overlay;
mod publish;
mod read;
mod redact;
mod request;
mod retain;
mod revert;
mod schema;
mod seal;
#[cfg(test)]
mod shape_tests;
mod store;
mod stream_settings;
mod stream_state;
mod types;
mod undo;
mod worktree;
mod writers;

pub use anchor_rows::{JournalBase, OnDisk};
pub use coarse::{
    COARSE_ABOVE_DEFAULT, CoarseWhy, HUB_MERGE_BUDGET, MERGE_MEM_FACTOR, MergeBudget, MergeMode,
    line_conflicts, merge_mode,
};
pub use forget::{Found, Lost};
pub use read::{
    CHANGED_OUTSIDE, DocAt, DocTake, NO_LIST, TakeRow, UNASKED, WITHHELD, Walk, no_history,
};
pub use redact::{Redacted, redact};
pub use retain::{Keep, Step, compact_step};
pub use revert::{RevertCmd, RevertEvent, RevertRow, RevertState, TakeHunk, UndoFile, revert_next};
pub use schema::SCHEMA_CHAIN;
pub use store::{Crash, EffectRow, Split, Staged, Store, doc_of, held_bytes};
pub use stream_state::{
    Effect, RewriteWrite, StreamEvent, TakeWrite, id_str, parse_id, transition,
};
pub use types::{
    Cause, CloseWhy, ConflictView, DropWhy, EDITOR_MACHINE, Kept, MergeReport, RepoBranch, Stream,
    StreamState, TakeFrom, Taken, UndoScope, WorktreeState, WriterKind, WriterSpec, WtEvent,
};

/// A SQLite or other error as the store's `villa::Error`.
pub(crate) fn db<E: std::error::Error + Send + Sync + 'static>(e: E) -> villa::Error {
    villa::Error::io("the streams store failed").with_source(e)
}
