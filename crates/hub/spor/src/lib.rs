//! spor (*spor*, a trail): the hub's streams of events.
//!
//! - `egwalker`: the merge engine for the text list. It is our own Eg-walker (Gentle and Kleppmann, "Collaborative Text
//!   Editing with Eg-walker", EuroSys 2025): a graph of the events (structure, op positions and lengths only; the text is
//!   in the `skra` log), and a merge that moves the ops of one version to the positions they have in another. Docs:
//!   `docs/develop/streams.md`.
//! - The store of streams (`Store`): one log of events for each stream, one SQLite file (`streams.db`) for the rest, and
//!   the one `transition` that changes a stream's state.

pub mod egwalker;

mod coarse;
mod schema;
mod stream_state;
mod stub;
mod types;

pub use coarse::{
    COARSE_ABOVE_DEFAULT, CoarseWhy, HUB_MERGE_BUDGET, MERGE_MEM_FACTOR, MergeBudget, MergeMode,
    line_conflicts, merge_mode,
};
pub use schema::SCHEMA_CHAIN;
pub use stream_state::{Effect, RewriteWrite, StreamEvent, TakeWrite, transition};
pub use stub::{EffectRow, Keep, Redacted, Staged, Step, Store, compact_step, doc_of, redact};
pub use types::{
    Cause, CloseWhy, ConflictView, MergeReport, Stream, StreamState, TakeFrom, Taken, UndoScope,
    WriterKind, WriterSpec,
};
