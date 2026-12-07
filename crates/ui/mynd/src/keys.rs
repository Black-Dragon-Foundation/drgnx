//! Keys in context: the focus's terms for `lykill`'s `when` (`focus == File`, `doc == Palette`), and the list keys
//! that move the selection inside the event, with no frame in between. A list's selection is a key (it survives a
//! resync: the new items find it again); lists of one group share one.

use lykill::KeyContext;
use tafl::{Engine, Key};

use crate::block::BlockId;
use crate::host::Documents;
use crate::layout::Hit;

/// The key context of a focus: `focus` is the innermost presentation's type, `doc` the document's name.
pub fn context_terms(_focus: &Hit, _doc: &str) -> KeyContext {
    KeyContext::new()
}

impl Documents {
    /// List block B's selected item (its group's, when it has one), while the item is in the list.
    pub fn selection(&self, _e: &mut Engine, _b: BlockId) -> Option<Key> {
        None
    }

    /// Select the item with key K in list block B (and in every list of its group).
    pub fn select(&mut self, _b: BlockId, _k: Key) {}
}
