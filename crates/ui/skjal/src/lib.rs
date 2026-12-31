//! skjal (*skjal*, a document): the editor's documents and views.
//!
//! - `document`: a text buffer (`vefr`) with the editor's journal (`skra`); an edit and an undo never call the hub,
//!   remote events come back from the bus. `Docs` is the set of open documents.
//! - `history`, `delta`: the undo steps, worked out from the document's steps.
//! - `view`, `cursors`: one pane's look at a document, with per-writer cursors held as anchors.
//! - `excerpt`, `projection`: live ranges of documents shown together, and one text projection for every view kind.
//! - `scope`, `context`, `features`: settings scopes, key contexts and feature switches from documents, views and panes.
//! - `port`: how a document reaches the hub (`StreamPort`); `head`: the branch that a file's text is of.
//!
//! Depends on no store and no blocking client (`ui-never-waits`). Docs: `docs/develop/documents.md`.

mod context;
mod cursors;
mod declared;
mod delta;
mod document;
mod excerpt;
mod features;
pub mod head;
pub mod history;
mod port;
mod projection;
mod scope;
mod seq;
mod state;
pub mod surface;
mod timeline;
mod view;

pub use context::{ViewKind, context_of};
pub use cursors::{CURSORS_MOST, Cursors, Sel, join, walked};
pub use declared::Declared;
pub use document::{
    AfterSave, Begins, CameLines, Docs, Document, FileText, Found, Given, Giving, How, JournalPlan,
    JournalSync, KEEP_MINE, Keeping, Kept, LANGUAGE_KEY, LanguageId, Merge, Merged, NewStep,
    OnDisk, SaveFailed, SaveJob, SaveReceipt, Slot, Staged, StagedDisk, Took, Undone, Unread,
    WhyUnread, edit_in, forget_saved, give_back_in, hand_over_closed, hand_over_in, keep_in,
    keep_mine_in, scratch_stream, step_in, take_in, undo_in, unsaved_files, unsaved_typing,
    waiting,
};
pub use excerpt::{ExcerptPos, Excerpts, ExcerptsView};
pub use features::{Features, feature_key};
pub use history::{Deletion, Grow, UndoHits, UndoLook, deletions_of};
pub use port::StreamPort;
pub use projection::{Output, TextProjection};
pub use scope::{PaneId, STREAM_VERSION_KEY, load_stream_level, scope_of};
pub use seq::{SeedLater, SeqSpace};
pub use state::{CloseWhy, Conflict, DocEvent, DocState, FileHash, ReadOnlyWhy, Unreadable};
pub use view::{Folds, Scroll, View, Wrap};
