//! A step: what one key press (or one paste, one undo) does to a document, as one record of the editor's journal.
//!
//! A step holds the changes at every cursor and the cursors before and after them, so a restart gives them back together
//! or, when the record is torn, not at all. The hub knows no steps: a reader of a journal gets a step as its events
//! ([`Step::events`]), a delete and an insert for each change, each one standing on the one before it.
//!
//! The payload after the head (`event.rs`): the fields of an event before its op (`id` is the first event's), then
//! `doc | kind (0 typed, 1 undo and the id it takes back, 2 redo and that id) | flags (bit 0: goes on with the step
//! before, bit 1: the person at this editor) | how (u8) and a name | group (0, or 1 and 16 bytes) | line | texts | changes |
//! before | after`. Each text of the changes is in `texts` once: a change is `at | deleted | inserted`, the two as a place
//! in `texts` counted from 1 (0: nothing). When a text of them is secret, a byte 1 is before the changes and each one ends
//! with a byte: bit 0, the deleted text is, bit 1, the inserted one. A cursor is `anchor | head`.

use std::collections::HashMap;

use crate::event::{
    DocId, Event, EventId, Op, Reader, Version, put_header, put_id, put_text, put_var,
};

/// One change of a step: the text `del` at char `at` gives way to `ins`.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct StepEdit {
    pub at: usize,
    pub del: String,
    pub ins: String,
    /// `del`, and `ins`, is a text that its program called a secret (a password that was pasted): a list of past texts does
    /// not show it.
    pub secret: (bool, bool),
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

/// How a step was made, for a list of what a person did.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub enum Made {
    /// Nothing says it, or a later version wrote a kind that this one does not know.
    #[default]
    Other,
    Typed,
    Deleted,
    Cut,
    /// With a text in `del`: over a selection.
    Pasted,
    /// Text that went where a kill puts it (Emacs).
    Killed,
    /// A command of the registry, by its id.
    Command(String),
    /// The text went back to an earlier state.
    GoneBack,
    /// One earlier step was taken out, and the later ones stay.
    TakenOut,
    /// The file had another text, which the document took.
    Disk,
}

impl Made {
    /// Its number in a record, which never changes, and the name after it.
    fn wire(&self) -> (u8, &str) {
        match self {
            Made::Other => (0, ""),
            Made::Typed => (1, ""),
            Made::Deleted => (2, ""),
            Made::Cut => (3, ""),
            Made::Pasted => (4, ""),
            Made::Killed => (5, ""),
            Made::Command(id) => (6, id),
            Made::GoneBack => (7, ""),
            Made::TakenOut => (8, ""),
            Made::Disk => (9, ""),
        }
    }

    fn of_wire(n: u8, name: String) -> Made {
        match n {
            1 => Made::Typed,
            2 => Made::Deleted,
            3 => Made::Cut,
            4 => Made::Pasted,
            5 => Made::Killed,
            6 => Made::Command(name),
            7 => Made::GoneBack,
            8 => Made::TakenOut,
            9 => Made::Disk,
            _ => Made::Other,
        }
    }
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
    pub made: Made,
    /// The steps that one command made in several documents have the same one.
    pub group: Option<[u8; 16]>,
    /// The line (from 0) of the main cursor's change in the text before the step.
    pub line: u64,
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

/// The changes `edits`, each text once.
pub(crate) fn put_edits(out: &mut Vec<u8>, edits: &[StepEdit]) {
    let mut texts: Vec<&str> = Vec::new();
    let mut known: HashMap<&str, u64> = HashMap::from([("", 0)]);
    let mut place = |text| {
        *known.entry(text).or_insert_with(|| {
            texts.push(text);
            texts.len() as u64
        })
    };
    let changes: Vec<[u64; 3]> = edits
        .iter()
        .map(|e| [e.at as u64, place(&e.del), place(&e.ins)])
        .collect();
    put_var(out, texts.len() as u64);
    for t in texts {
        put_text(out, t);
    }
    put_var(out, changes.len() as u64);
    let secret = edits.iter().any(|e| e.secret != (false, false));
    out.push(u8::from(secret));
    for (n, e) in changes.into_iter().zip(edits) {
        for n in n {
            put_var(out, n);
        }
        if secret {
            out.push(u8::from(e.secret.0) | u8::from(e.secret.1) << 1);
        }
    }
}

/// The changes that [`put_edits`] wrote: from the last place to the first, and none touches another.
pub(crate) fn edits_of(r: &mut Reader<'_>) -> Option<Vec<StepEdit>> {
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
    let secret = r.u8()? != 0;
    let mut edits: Vec<StepEdit> = Vec::with_capacity(n.min(1 << 14));
    for _ in 0..n {
        let (at, del, ins) = (r.var()? as usize, text(r.var()?)?, text(r.var()?)?);
        let bits = if secret { r.u8()? } else { 0 };
        let e = StepEdit {
            at,
            del,
            ins,
            secret: (bits & 1 != 0, bits & 2 != 0),
        };
        let end = e.at.checked_add(e.del.chars().count())?;
        if e.count() == 0 || edits.last().is_some_and(|after| end >= after.at) {
            return None;
        }
        edits.push(e);
    }
    Some(edits)
}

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
    let (how, name) = s.made.wire();
    out.push(how);
    put_text(out, name);
    out.push(u8::from(s.group.is_some()));
    out.extend_from_slice(s.group.as_ref().map_or(&[], |g| g.as_slice()));
    put_var(out, s.line);
    put_edits(out, &s.edits);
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
    let (how, name) = (r.u8()?, r.text(false)?);
    let group = match r.u8()? {
        0 => None,
        1 => Some(r.take(16)?.try_into().ok()?),
        _ => return None,
    };
    let line = r.var()?;
    let edits = edits_of(r)?;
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
        made: Made::of_wire(how, name),
        group,
        line,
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
