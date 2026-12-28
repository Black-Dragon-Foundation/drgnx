//! "Keep mine": the user keeps their lines in a file whose same lines another program changed, and an undo of that.
//!
//! Where only the other program changed lines, its lines come in: the user's win only where both changed the same ones.
//! What comes in is one step of the user, so one undo takes it out again. The choice goes back with it: the document knows
//! the file as it did before, and the question is there again. A choice that brings no lines has no step, and the undo at
//! the text that it was made at takes it back.
//!
//! With no base (nobody knows what the file had) or a comparison that came to its bound, no merge is possible
//! ([`Document::keeps_whole`]): then the user's whole text stays, and the words of the question say so.

use std::sync::Arc;

use skra::{Disk, EventId, Head, Journal, Unsaved};
use vefr::Rope;

use super::disk::{FileText, Merge, Seen, Turn, steps_from, text_of};
use super::replay::taken_text;
use super::{Document, now_ms};
use crate::history::{Way, Whose};
use crate::state::{Conflict, DocEvent, DocState};

/// The command that makes the choice: what the step of it is, for a list of what the user did.
pub const KEEP_MINE: &str = "file.keep-mine";

/// A "Keep mine" that no save has followed yet, to take it back.
#[derive(Clone, Debug)]
pub(super) struct Chosen {
    /// The file as the document knew it before the choice.
    file: FileText,
    head: Option<Head>,
    /// The step with the lines that came in; none when no line did.
    step: Option<EventId>,
    /// The history's number of the text after the choice.
    node: u64,
}

impl Chosen {
    pub(super) fn new(
        file: FileText,
        head: Option<Head>,
        step: Option<EventId>,
        node: u64,
    ) -> Chosen {
        Chosen {
            file,
            head,
            step,
            node,
        }
    }

    /// The last choice of the journal's UNSAVED steps that brought lines in. One that brought none is not told from
    /// another record: a restart cannot take it back.
    pub(super) fn of_journal(unsaved: &Unsaved) -> villa::Result<Option<Chosen>> {
        let is = |id: &EventId| {
            let step = unsaved.steps.get(id);
            step.is_some_and(|s| s.made == skra::Made::Command(KEEP_MINE.to_owned()))
        };
        let mut taken = unsaved.disk.iter().enumerate().rev();
        let found = taken.find_map(|(n, t)| Some((n, t.step.filter(is)?)));
        let Some((n, step)) = found else {
            return Ok(None);
        };
        let file = taken_text(unsaved, n)?;
        Ok(file.map(|file| Chosen {
            file,
            head: unsaved.head.clone(),
            step: Some(step),
            node: 0,
        }))
    }
}

/// A choice that an undo takes back, for the journal first. It holds no document.
#[derive(Debug)]
pub(super) struct Unchosen {
    record: Disk,
    journal: Option<Arc<Journal>>,
    from: Option<Rope>,
    to: Rope,
    /// The choice brought lines in, which the undo takes out.
    pub(super) has_step: bool,
}

impl Unchosen {
    /// The journal has it before the text changes: a crash after it leaves the question, with no line of anyone lost.
    /// Whether the journal took it.
    pub(super) fn keep(self, b: &saman::Blocking) -> villa::Result<bool> {
        let Some(journal) = self.journal else {
            return Ok(false);
        };
        let mut record = self.record;
        if let Some(from) = &self.from {
            record.edits = steps_from(&text_of(from)?, &text_of(&self.to)?);
        }
        let to = self.to;
        let put = journal.append_disk(b, record, Box::new(move || to.to_vec()));
        Ok(put.is_ok())
    }
}

impl Document {
    /// Whether "Keep mine" can only keep the user's whole text, with no line of the other program: no merge of the two is
    /// possible.
    pub fn keeps_whole(&self) -> bool {
        self.file.is_none() || self.seen.as_ref().is_some_and(|s| s.whole)
    }

    /// "Keep mine" for a file whose same lines changed: the lines that only the file changed come in. None when it is
    /// another question, or when no merge is possible: then [`super::keep_mine_in`] keeps the whole text.
    pub fn mine(&self) -> Option<Merge> {
        let DocState::Conflicted {
            why: Conflict::DiskChanged { .. },
            since: Some(_),
        } = &self.state
        else {
            return None;
        };
        let seen = self.seen.as_ref().filter(|_| !self.keeps_whole())?;
        let now = FileText {
            hash: seen.hash?,
            text: seen.text.clone()?,
        };
        Some(self.merge(now, seen.git.clone(), false, Turn::Mine))
    }

    /// The choice to keep the whole text, as an undo needs it: before the choice is made.
    pub(super) fn choosing(&self) -> Option<Chosen> {
        let DocState::Conflicted {
            why: Conflict::DiskChanged { .. },
            ..
        } = &self.state
        else {
            return None;
        };
        let (hash, text) = self.disk.zip(self.file.clone())?;
        let file = FileText { text, hash };
        Some(Chosen::new(
            file,
            self.head.clone(),
            None,
            self.history.node(),
        ))
    }

    /// Whether the next undo of the user takes back a choice.
    pub(super) fn at_choice(&self) -> bool {
        let open = matches!(
            self.state,
            DocState::Dirty { .. } | DocState::Conflicted { .. }
        );
        let at = |c: &Chosen| match c.step {
            Some(step) => {
                let way = self.history.way(Whose::User, false);
                matches!(way, Way::Do { of, .. } if of == step)
            }
            None => self.history.node() == c.node,
        };
        open && self.chosen.as_ref().is_some_and(at)
    }

    /// The choice that the next undo of the user takes back: the journal has it first.
    pub(super) fn unchoosing(&self) -> Option<Unchosen> {
        let chosen = self.chosen.as_ref().filter(|_| self.at_choice())?;
        Some(Unchosen {
            record: Disk {
                doc: self.id,
                path: self.binding.clone(),
                step: None,
                file: chosen.file.hash,
                edits: Vec::new(),
                clean: false,
                head: chosen.head.clone(),
                time_ms: now_ms(),
            },
            journal: self.journal_of_step(),
            from: self.file.clone(),
            to: chosen.file.text.clone(),
            has_step: chosen.step.is_some(),
        })
    }

    /// The document knows the file as it did before the choice; the journal has that (KEPT).
    pub(super) fn unchose(&mut self, kept: bool) {
        let Some(chosen) = self.chosen.take() else {
            return;
        };
        self.unkept |= !kept && self.journal_root.is_some();
        // a question that came after the choice stays the one that is asked
        if matches!(self.state, DocState::Dirty { .. }) {
            self.seen = Some(Seen {
                hash: self.disk,
                text: self.file.take(),
                git: self.head.clone().map(crate::head::Git::at),
                whole: false,
            });
        }
        self.disk = Some(chosen.file.hash);
        self.file = Some(chosen.file.text);
        self.head = chosen.head;
        self.saved_node = None;
        self.before = None;
        self.came.clear();
    }

    /// The end of an undo of a choice: the user is asked again.
    pub(super) fn ask_again(&mut self) -> villa::Result<()> {
        let hash = self.seen.as_ref().and_then(|s| s.hash);
        if let Some(hash) = hash.filter(|_| matches!(self.state, DocState::Dirty { .. })) {
            let why = Conflict::DiskChanged { hash };
            self.transition(DocEvent::Outside { why })?;
        }
        Ok(())
    }
}
