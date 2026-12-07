//! skjal (*skjal*, a document): the editor's documents and views.
//!
//! - `document`: a text buffer (`vefr`) with the editor's journal (`skra`); an edit never calls the hub, remote events
//!   come back from the bus, an undo is sent and returns at once.
//! - `view`, `cursors`: one pane's look at a document, with per-writer cursors held as anchors.
//! - `port`: how a document reaches the hub (`StreamPort`).
//!
//! Depends on no store and no blocking client (`ui-never-waits`). Docs: `docs/develop/documents.md`.

mod cursors;
mod document;
mod port;
mod view;

pub use cursors::{Cursors, Sel};
pub use document::{Document, LANGUAGE_KEY, LanguageId};
pub use port::{ReqId, StreamPort, UndoScope};
pub use view::{Folds, Scroll, View, Wrap};
