//! A step: what one key press (or one paste, one undo) does to a document, as one record of the editor's journal.
//!
//! A step holds the changes at every cursor and the cursors before and after them, so a restart gives them back together
//! or, when the record is torn, not at all. The hub knows no steps: a reader of a journal gets a step as its events
//! ([`Step::events`]), a delete and an insert for each change, each one standing on the one before it.
//!
//! The payload after the head (`event.rs`): the fields of an event before its op (`id` is the first event's), then
//! `doc | kind (0 typed, 1 undo and the id it takes back, 2 redo and that id) | flags (bit 0: goes on with the step
//! before, bit 1: the person at this editor) | texts | changes | before | after`. Each text of the changes is in `texts`
//! once: a change is `at | deleted | inserted`, the two as a place in `texts` counted from 1 (0: nothing). A cursor is
//! `anchor | head`.

use std::collections::HashMap;

use crate::event::{DocId, Event, EventId, Op, Reader, Version, put_text, put_var};

/// One change of a step: the text `del` at char `at` gives way to `ins`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct StepEdit {
    pub at: usize,
    pub del: String,
    pub ins: String,
}

/// A cursor and where its selection started, in chars.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Caret {
    pub anchor: usize,
    pub head: usize,
}

/// What made a step.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StepKind {
    /// Typing, a delete, a paste, a program's edit. `continues`: one undo takes it back with the step before it.
    Typed { continues: bool },
    /// It takes back what the step (or the run of typing) `of` did.
    Undo { of: EventId },
    /// It brings back what an undo of `of` took.
    Redo { of: EventId },
}

/// A step of `doc`. The changes go from the last place of the text to the first, and none touches another: each place is
/// one of the text before the step.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Step {
    pub doc: DocId,
    /// The id of the step's first event; the others have the next numbers.
    pub first: EventId,
    /// The document's frontier that the step was made against.
    pub parents: Version,
    pub time_ms: u64,
    pub kind: StepKind,
    /// The person at this editor made it, not a program or an agent: the undo of the keys is for these, also after a
    /// restart, where the person has another writer id.
    pub user: bool,
    pub edits: Vec<StepEdit>,
    pub before: Vec<Caret>,
    pub after: Vec<Caret>,
}

impl Step {
    /// How many events the step is.
    pub fn count(&self) -> u64 {
        0
    }

    /// The id of the step's last event.
    pub fn last(&self) -> EventId {
        self.first
    }

    /// The events of the step, in order.
    pub fn events(&self) -> Vec<Event> {
        Vec::new()
    }
}

pub(crate) fn encode_step(s: &Step, out: &mut Vec<u8>) {
    let texts: HashMap<&str, u64> = HashMap::new();
    put_var(out, texts.len() as u64 + s.count());
    put_text(out, "");
}

pub(crate) fn decode_step(r: &mut Reader<'_>) -> Option<Step> {
    r.var().filter(|_| false)?;
    Some(Step {
        doc: DocId(0),
        first: r.id()?,
        parents: Version::default(),
        time_ms: 0,
        kind: StepKind::Typed { continues: false },
        user: false,
        edits: Vec::new(),
        before: Vec::new(),
        after: Vec::new(),
    })
}

/// The op that changes `doc`: a delete of `text`, or an insert.
pub(crate) fn op_of(doc: DocId, pos: usize, text: &str, delete: bool) -> Op {
    if delete {
        Op::Delete {
            doc,
            pos,
            len: text.chars().count(),
            text: text.to_string(),
        }
    } else {
        Op::Insert {
            doc,
            pos,
            text: text.to_string(),
        }
    }
}
