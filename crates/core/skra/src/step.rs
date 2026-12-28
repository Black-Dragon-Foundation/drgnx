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

use crate::event::{
    DocId, Event, EventId, Op, Reader, Version, put_header, put_id, put_text, put_var,
};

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

impl StepEdit {
    /// How many events the change is: a delete, an insert, or both.
    fn count(&self) -> u64 {
        u64::from(!self.del.is_empty()) + u64::from(!self.ins.is_empty())
    }
}

impl Step {
    /// How many events the step is.
    pub fn count(&self) -> u64 {
        self.edits.iter().map(StepEdit::count).sum()
    }

    /// The id of the step's last event.
    pub fn last(&self) -> EventId {
        EventId {
            writer: self.first.writer,
            seq: self.first.seq + self.count().saturating_sub(1),
        }
    }

    /// The events of the step, in order.
    pub fn events(&self) -> Vec<Event> {
        let ops = self.edits.iter().flat_map(|e| {
            [(&e.del, true), (&e.ins, false)]
                .into_iter()
                .filter(|(text, _)| !text.is_empty())
                .map(|(text, delete)| op_of(self.doc, e.at, text, delete))
        });
        let mut parents = self.parents.clone();
        let mut id = self.first;
        ops.map(|op| {
            let ev = Event {
                id,
                parents: std::mem::replace(&mut parents, Version(vec![id])),
                task: None,
                time_ms: self.time_ms,
                op,
            };
            id.seq += 1;
            ev
        })
        .collect()
    }
}

const CONTINUES: u8 = 1;
const USER: u8 = 2;

fn put_carets(out: &mut Vec<u8>, carets: &[Caret]) {
    put_var(out, carets.len() as u64);
    for c in carets {
        put_var(out, c.anchor as u64);
        put_var(out, c.head as u64);
    }
}

fn carets(r: &mut Reader<'_>) -> Option<Vec<Caret>> {
    let n = r.var()? as usize;
    let mut out = Vec::with_capacity(n.min(1 << 14));
    for _ in 0..n {
        out.push(Caret {
            anchor: r.var()? as usize,
            head: r.var()? as usize,
        });
    }
    Some(out)
}

pub(crate) fn encode_step(s: &Step, out: &mut Vec<u8>) {
    put_header(out, &s.first, None, s.time_ms, &s.parents);
    put_var(out, s.doc.0);
    let mut flags = if s.user { USER } else { 0 };
    match &s.kind {
        StepKind::Typed { continues } => {
            flags |= if *continues { CONTINUES } else { 0 };
            out.push(0);
        }
        StepKind::Undo { of } => {
            out.push(1);
            put_id(out, of);
        }
        StepKind::Redo { of } => {
            out.push(2);
            put_id(out, of);
        }
    }
    out.push(flags);
    let mut texts: Vec<&str> = Vec::new();
    let mut known: HashMap<&str, u64> = HashMap::from([("", 0)]);
    let mut place = |text| {
        *known.entry(text).or_insert_with(|| {
            texts.push(text);
            texts.len() as u64
        })
    };
    let changes: Vec<[u64; 3]> = s
        .edits
        .iter()
        .map(|e| [e.at as u64, place(&e.del), place(&e.ins)])
        .collect();
    put_var(out, texts.len() as u64);
    for t in texts {
        put_text(out, t);
    }
    put_var(out, changes.len() as u64);
    for n in changes.into_iter().flatten() {
        put_var(out, n);
    }
    put_carets(out, &s.before);
    put_carets(out, &s.after);
}

pub(crate) fn decode_step(r: &mut Reader<'_>) -> Option<Step> {
    let (first, _, time_ms, parents) = r.event_header()?;
    let doc = DocId(r.var()?);
    let kind = match r.u8()? {
        0 => None,
        1 => Some(StepKind::Undo { of: r.id()? }),
        2 => Some(StepKind::Redo { of: r.id()? }),
        _ => return None,
    };
    let flags = r.u8()?;
    let n = r.var()? as usize;
    let mut texts = Vec::with_capacity(n.min(1 << 10));
    for _ in 0..n {
        texts.push(r.text(false)?);
    }
    let text = |i: u64| match i.checked_sub(1) {
        None => Some(String::new()),
        Some(i) => texts.get(usize::try_from(i).ok()?).cloned(),
    };
    let n = r.var()? as usize;
    let mut edits: Vec<StepEdit> = Vec::with_capacity(n.min(1 << 14));
    for _ in 0..n {
        let e = StepEdit {
            at: r.var()? as usize,
            del: text(r.var()?)?,
            ins: text(r.var()?)?,
        };
        // from the last place to the first, and none touches another
        let end = e.at.checked_add(e.del.chars().count())?;
        if e.count() == 0 || edits.last().is_some_and(|after| end >= after.at) {
            return None;
        }
        edits.push(e);
    }
    if edits.is_empty() {
        return None;
    }
    Some(Step {
        doc,
        first,
        parents,
        time_ms,
        kind: kind.unwrap_or(StepKind::Typed {
            continues: flags & CONTINUES != 0,
        }),
        user: flags & USER != 0,
        edits,
        before: carets(r)?,
        after: carets(r)?,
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
