//! The changes of a file as a list, for the views of its history: what each one did, when, and the text before it.
//! Read from the disk at each call, off the UI thread. It has the saved changes; those that no save wrote are the
//! document's.

use std::path::Path;

use skra::history::{Entry, Gone, History, MASK};
use skra::{Event, EventId, Made, Op, Step, StepEdit, StepKind, WriterId};
use vefr::Edit;

/// One change.
#[derive(Clone, Debug)]
pub struct Change {
    pub id: EventId,
    pub time_ms: u64,
    /// The person at the editor made it; else `writer` did.
    pub user: bool,
    pub writer: WriterId,
    pub made: Made,
    pub group: Option<[u8; 16]>,
    /// The line (from 0) of the change in the text before it.
    pub line: u64,
    /// From the last place of the text to the first, with the text that went and the text that came.
    pub edits: Vec<StepEdit>,
    /// It was taken back and not brought back.
    pub undone: bool,
    /// A save wrote the text right after it.
    pub saved_after: bool,
    /// The branch of git that it was made on.
    pub branch: Option<String>,
}

/// Why the text of an older time cannot be made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// Something between was not kept.
    Gap,
    /// A secret text between was not kept.
    Secret,
    /// The history has no change with this id.
    Unknown,
}

/// The changes of a file, the oldest first.
#[derive(Clone, Debug, Default)]
pub struct Timeline {
    pub changes: Vec<Change>,
    /// For each gap: how many changes are before it.
    pub gaps: Vec<usize>,
    /// Older changes were removed, and why.
    pub gone: Option<Gone>,
}

impl Timeline {
    /// The history of the file `path`.
    pub fn read(b: &saman::Blocking, history: &History, path: &Path) -> villa::Result<Timeline> {
        let (entries, gone) = history.read(b, path)?;
        let mut out = Timeline {
            gone,
            ..Timeline::default()
        };
        let mut branch = None;
        for entry in entries {
            match entry {
                Entry::Step(step) => out.step(step, branch.clone()),
                Entry::Saved { branch: on, .. } => {
                    if let Some(last) = out.changes.last_mut() {
                        last.saved_after = true;
                        last.branch.clone_from(&on);
                    }
                    branch = on;
                }
                Entry::Moved { branch: on, .. } | Entry::Base { branch: on, .. } => branch = on,
                Entry::Gap { .. } => out.gaps.push(out.changes.len()),
                Entry::Other(ev) => out.other(&ev, branch.clone()),
            }
        }
        Ok(out)
    }

    /// A change that another writer made, as the hub sent it.
    fn other(&mut self, ev: &Event, branch: Option<String>) {
        let (at, del, ins) = match &ev.op {
            Op::Insert { pos, text, .. } => (*pos, "", text.as_str()),
            Op::Delete { pos, text, .. } => (*pos, text.as_str(), ""),
            _ => return,
        };
        let edit = StepEdit {
            at,
            del: del.to_owned(),
            ins: ins.to_owned(),
            secret: (del.contains(MASK), ins.contains(MASK)),
        };
        self.changes.push(Change {
            id: ev.id,
            time_ms: ev.time_ms,
            user: false,
            writer: ev.id.writer,
            made: Made::Other,
            group: None,
            line: 0,
            edits: vec![edit],
            undone: false,
            saved_after: false,
            branch,
        });
    }

    fn step(&mut self, step: Step, branch: Option<String>) {
        if let StepKind::Undo { of } | StepKind::Redo { of } = step.kind {
            let undone = matches!(step.kind, StepKind::Undo { .. });
            if let Some(c) = self.changes.iter_mut().rev().find(|c| c.id == of) {
                c.undone = undone;
            }
        }
        self.changes.push(Change {
            id: step.first,
            time_ms: step.time_ms,
            user: step.user,
            writer: step.first.writer,
            made: step.made,
            group: step.group,
            line: step.line,
            edits: step.edits,
            undone: false,
            saved_after: false,
            branch,
        });
    }

    /// The text before the change `id`, from `now`: the text that the file has.
    pub fn state_before(&self, now: &str, id: EventId) -> Result<String, Stop> {
        let at = self.changes.iter().position(|c| c.id == id);
        let at = at.ok_or(Stop::Unknown)?;
        if self.gaps.iter().any(|g| *g > at) {
            return Err(Stop::Gap);
        }
        let mut text: Vec<char> = now.chars().collect();
        for change in self.changes[at..].iter().rev() {
            // from the first place to the last: what is before each one is as it was already
            for e in change.edits.iter().rev() {
                if e.secret.0 && e.del.contains(MASK) {
                    return Err(Stop::Secret);
                }
                let end = e.at + e.ins.chars().count();
                if end > text.len() {
                    return Err(Stop::Gap);
                }
                text.splice(e.at..end, e.del.chars());
            }
        }
        Ok(text.into_iter().collect())
    }

    /// What makes `now` the text before the change `id`: one edit, for one step of the document.
    pub fn back_to(&self, now: &str, id: EventId) -> Result<Vec<Edit>, Stop> {
        let then = self.state_before(now, id)?;
        let (old, new): (Vec<char>, Vec<char>) = (now.chars().collect(), then.chars().collect());
        let head = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
        let most = old.len().min(new.len()) - head;
        let tail = old
            .iter()
            .rev()
            .zip(new.iter().rev())
            .take(most)
            .take_while(|(a, b)| a == b)
            .count();
        let del = old.len() - head - tail;
        let ins: String = new[head..new.len() - tail].iter().collect();
        if del == 0 && ins.is_empty() {
            return Ok(Vec::new());
        }
        Ok(vec![Edit { at: head, del, ins }])
    }
}
