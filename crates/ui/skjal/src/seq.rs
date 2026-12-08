//! The event numbers of one writer: one counter for every document of the editor's set (spec 4.7.1).
//!
//! The hub knows an event by `(writer, seq)` in its stream and drops one it already has, so two documents of one writer
//! must never draw the same number. The counter belongs to the writer, not to the document (as a Yjs client's clock does):
//! [`crate::Docs`] holds one [`SeqSpace`] and every document of the set draws from it.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use skra::WriterId;

/// Each writer's next event number, shared by the documents of one set.
#[derive(Clone, Debug, Default)]
pub struct SeqSpace {
    next: Arc<Mutex<BTreeMap<WriterId, u64>>>,
}

impl SeqSpace {
    pub fn new() -> SeqSpace {
        SeqSpace::default()
    }

    /// Makes `writer`'s next number at least `next`: a floor from the hub's answer or from a journal. Never lowers it.
    pub fn raise(&self, writer: WriterId, next: u64) {
        let _not_built_yet = (writer, next);
    }

    /// `writer`'s next number now.
    pub fn next(&self, writer: WriterId) -> u64 {
        let _not_built_yet = (writer, &self.next);
        0
    }
}
