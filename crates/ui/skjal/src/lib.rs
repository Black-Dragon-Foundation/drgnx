//! skjal (*skjal*, a document): the editor's documents and views.
//!
//! - `document`: a text buffer (`vefr`) with the editor's journal (`skra`); an edit never calls the hub, remote events
//!   come back from the bus, an undo is sent and returns at once. `Docs` is the set of open documents.
//! - `view`, `cursors`: one pane's look at a document, with per-writer cursors held as anchors.
//! - `excerpt`, `projection`: live ranges of documents shown together, and one text projection for every view kind.
//! - `scope`, `context`, `features`: settings scopes, key contexts and feature switches from documents, views and panes.
//! - `port`: how a document reaches the hub (`StreamPort`).
//!
//! Depends on no store and no blocking client (`ui-never-waits`). Docs: `docs/develop/documents.md`.

mod context;
mod cursors;
mod document;
mod excerpt;
mod features;
mod port;
mod projection;
pub mod restore;
mod scope;
mod seq;
mod state;
pub mod surface;
mod view;

pub use context::{ViewKind, context_of};
pub use cursors::{Cursors, Sel};
pub use document::{
    Docs, Document, JournalPlan, JournalSync, LANGUAGE_KEY, LanguageId, SaveFailed, SaveJob,
    SaveReceipt, Slot, Staged, edit_in, scratch_stream,
};
pub use excerpt::{ExcerptPos, Excerpts, ExcerptsView};
pub use features::{Features, feature_key};
pub use port::{ReqId, StreamPort, UndoScope};
pub use projection::{Output, TextProjection};
pub use scope::{PaneId, STREAM_VERSION_KEY, load_stream_level, scope_of};
pub use seq::SeqSpace;
pub use state::{CloseWhy, Conflict, DocEvent, DocState, FileHash, ReadOnlyWhy};
pub use view::{Folds, Scroll, View, Wrap};
