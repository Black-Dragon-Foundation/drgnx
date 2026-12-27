//! Key contexts: the terms a key binding's `when` expression reads, from the document, the view and the features.

use lykill::KeyContext;

use crate::document::Document;
use crate::features::Features;
use crate::scope::PaneId;

/// What a pane shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ViewKind {
    Document,
    Excerpts,
    Output,
}

impl ViewKind {
    /// The value of the `view` term.
    pub fn name(self) -> &'static str {
        match self {
            ViewKind::Document => "document",
            ViewKind::Excerpts => "excerpts",
            ViewKind::Output => "output",
        }
    }
}

/// The context of key presses in `pane` showing `doc` as `view`: the terms `language`, `view`, `pane`, the flag
/// `readonly`, and a flag for each feature (true when it is on).
pub fn context_of(doc: &Document, view: ViewKind, pane: PaneId, f: &Features) -> KeyContext {
    let mut cx = KeyContext::new()
        .with("language", &doc.language.0)
        .with("view", view.name())
        .with("pane", &pane.0.to_string())
        .with_flag("readonly", doc.read_only());
    for (name, on) in f.states() {
        cx = cx.with_flag(name, on);
    }
    cx
}
