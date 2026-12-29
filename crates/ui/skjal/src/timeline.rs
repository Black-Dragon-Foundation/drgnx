//! The changes of a file as a list, for the views of its history: what each one did, when, and the text before it.
//! Read from the disk at each call, off the UI thread: the packs, and the journal with what no save wrote yet.
//!
//! A place in the list is a number: the text with the first `n` changes. The text of now has all of them, and an older
//! one is made from it by taking the changes back from the last to the first ([`Timeline::state`]).

mod picture;
mod rows;
mod scope;
mod take_out;

use std::path::Path;

use hlidskjalf::compare::compare;
use skra::history::{Entry, Gone, History, MASK, Why};
use skra::{Event, EventId, Made, Op, Step, StepEdit, StepKind, WriterId};
use vefr::Rope;

pub use self::picture::{Kind, Line, Picture, Spot, moved_along};
pub use self::rows::{Amount, Did, Row};
pub use self::scope::Scope;
pub use self::take_out::{Cannot, Place, TakeOut};

/// One change.
#[derive(Clone, Debug)]
pub struct Change {
    pub id: EventId,
    /// The first change of the undo step that it is a part of.
    pub head: EventId,
    pub time_ms: u64,
    /// The person at the editor made it; else `writer` did.
    pub user: bool,
    pub writer: WriterId,
    pub made: Made,
    pub group: Option<[u8; 16]>,
    /// Its line (from 0) in the text of now, once the list is settled; before a gap, in the text of its time.
    pub line: u64,
    /// From the last place of the text to the first, with the text that went and the text that came. Of a change of many
    /// lines, only the lines that differ.
    pub edits: Vec<StepEdit>,
    /// It took this one back, or brought it back.
    pub undoes: Option<EventId>,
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
    /// The history has no such change.
    Unknown,
}

/// Changes that were not kept: the text before it is not known from the text after it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gap {
    /// How many changes are before it.
    pub at: usize,
    pub from_ms: u64,
    pub to_ms: u64,
    /// None: the file changed while no editor had it.
    pub why: Option<Why>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MarkKind {
    Saved,
    /// This branch was checked out.
    Branch(String),
}

/// A moment between two changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    /// How many changes are before it.
    pub at: usize,
    pub time_ms: u64,
    pub kind: MarkKind,
}

/// The text of an older time.
#[derive(Clone, Debug)]
pub struct Then {
    pub text: Rope,
    /// It has a secret that was not kept: [`MASK`] stands for each character, and the text cannot be brought back.
    pub secret: bool,
}

/// The changes of a file, the oldest first.
#[derive(Clone, Debug, Default)]
pub struct Timeline {
    pub changes: Vec<Change>,
    pub gaps: Vec<Gap>,
    /// In the order of their places.
    pub marks: Vec<Mark>,
    /// Older changes were removed, and why.
    pub gone: Option<Gone>,
    /// The first change was made in an empty text.
    from_nothing: bool,
}

/// What the entries before the next one say.
#[derive(Default)]
struct Reading {
    branch: Option<String>,
    /// The hash of the text of the file, when no change came after it.
    known: Option<[u8; 32]>,
    /// The hash of the text that came from the disk, and the branch that came with it.
    moved: Option<[u8; 32]>,
    arrived: Option<String>,
    time_ms: u64,
}

impl Timeline {
    /// The history of the file `path`, with what no save wrote yet as far as the disk has it
    /// ([`History::caught_up`]).
    pub fn read(b: &saman::Blocking, history: &History, path: &Path) -> villa::Result<Timeline> {
        let (entries, gone) = history.read_now(b, path)?;
        Ok(Timeline::of(entries, gone))
    }

    /// [`Timeline::read`] for a file that the settings leave out of the history ([`History::read_left_out`]).
    pub fn read_left_out(
        b: &saman::Blocking,
        history: &History,
        path: &Path,
    ) -> villa::Result<Timeline> {
        let (entries, gone) = history.read_left_out(b, path)?;
        Ok(Timeline::of(entries, gone))
    }

    pub fn of(entries: Vec<Entry>, gone: Option<Gone>) -> Timeline {
        let mut out = Timeline {
            gone,
            ..Timeline::default()
        };
        let mut r = Reading::default();
        for entry in entries {
            let time = entry.time_ms();
            match entry {
                Entry::Step(step) => {
                    r.known = None;
                    out.step(step, r.branch.clone());
                    if let Some(name) = r.arrived.take() {
                        out.mark(time, MarkKind::Branch(name));
                    }
                }
                Entry::Other(ev) => {
                    r.known = None;
                    out.other(&ev, r.branch.clone());
                }
                Entry::Saved { hash, branch, .. } => {
                    out.on_branch(&mut r, branch.clone(), time);
                    if let Some(last) = out.changes.last_mut() {
                        last.saved_after = true;
                        last.branch = branch;
                    }
                    // the text that came from the disk is the file's: the user saved nothing
                    if r.moved.take() != Some(hash) {
                        out.mark(time, MarkKind::Saved);
                    }
                    r.known = Some(hash);
                }
                Entry::Moved { hash, branch, .. } => {
                    r.known = None;
                    r.moved = Some(hash);
                    if r.branch.is_some() && branch.is_some() && r.branch != branch {
                        r.arrived.clone_from(&branch);
                    }
                    r.branch = branch;
                }
                Entry::Base { hash, branch, .. } => {
                    out.from_nothing |=
                        r.time_ms == 0 && out.gone.is_none() && hash == skra::content_hash(b"");
                    if r.known.is_some_and(|k| k != hash) {
                        out.gap(r.time_ms, time, None);
                    }
                    out.on_branch(&mut r, branch, time);
                    r.known = Some(hash);
                }
                Entry::Gap { why, .. } => {
                    r.known = None;
                    out.gap(r.time_ms, time, Some(why));
                }
            }
            r.time_ms = time;
        }
        if out.changes.is_empty() && out.gaps.is_empty() {
            out.marks.clear();
        }
        out
    }

    fn on_branch(&mut self, r: &mut Reading, branch: Option<String>, time_ms: u64) {
        if let (Some(_), Some(new)) = (&r.branch, &branch)
            && r.branch != branch
        {
            self.mark(time_ms, MarkKind::Branch(new.clone()));
        }
        r.branch = branch;
    }

    fn gap(&mut self, from_ms: u64, to_ms: u64, why: Option<Why>) {
        let at = self.changes.len();
        // with no change between them, two gaps are one
        match self.gaps.last_mut() {
            Some(last) if last.at == at => last.to_ms = to_ms,
            _ => self.gaps.push(Gap {
                at,
                from_ms: if from_ms == 0 { to_ms } else { from_ms },
                to_ms,
                why,
            }),
        }
    }

    fn mark(&mut self, time_ms: u64, kind: MarkKind) {
        let at = self.changes.len();
        // with nothing known before it, a save is a text that nobody can go back to
        if kind == MarkKind::Saved && at == 0 && self.gaps.is_empty() {
            return;
        }
        let again = |m: &Mark| m.at == at && m.kind == kind;
        if !self.marks.last().is_some_and(again) {
            self.marks.push(Mark { at, time_ms, kind });
        }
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
            head: ev.id,
            time_ms: ev.time_ms,
            user: false,
            writer: ev.id.writer,
            made: Made::Other,
            group: None,
            line: 0,
            edits: vec![edit],
            undoes: None,
            undone: false,
            saved_after: false,
            branch,
        });
    }

    fn step(&mut self, step: Step, branch: Option<String>) {
        let (mut head, mut undoes) = (step.first, None);
        match step.kind {
            StepKind::Undo { of } | StepKind::Redo { of } => {
                let undone = matches!(step.kind, StepKind::Undo { .. });
                self.set_undone(of, undone);
                undoes = Some(of);
            }
            StepKind::Typed { continues: true } => {
                let whose = |c: &&Change| {
                    c.user == step.user && (step.user || c.writer == step.first.writer)
                };
                if let Some(last) = self.changes.iter().rev().find(whose) {
                    head = last.head;
                }
            }
            StepKind::Typed { continues: false } => {}
        }
        self.changes.push(Change {
            id: step.first,
            head,
            time_ms: step.time_ms,
            user: step.user,
            writer: step.first.writer,
            made: step.made,
            group: step.group,
            line: step.line,
            edits: only_what_differs(step.edits),
            undoes,
            undone: false,
            saved_after: false,
            branch,
        });
    }

    /// The changes of the undo step `head` are taken back, or are there again.
    fn set_undone(&mut self, head: EventId, undone: bool) {
        for c in self.changes.iter_mut().rev() {
            if c.head == head && c.undoes.is_none() {
                c.undone = undone;
            }
            if c.id == head {
                break;
            }
        }
    }

    /// The place of the change `id`.
    pub fn place(&self, id: EventId) -> Option<usize> {
        self.changes.iter().rposition(|c| c.id == id)
    }

    /// The first place whose text can be made from the text of now.
    pub fn reach(&self) -> usize {
        self.gaps.last().map_or(0, |g| g.at)
    }

    /// Goes back from `now`, the text with all changes: each change gets its line in the text of now, and a change that does
    /// not fit the text after it is a gap.
    pub fn settle(&mut self, now: &Rope) {
        let mut text = now.clone();
        let mut lines: Vec<u32> = (0..=text.row_of_offset(text.len())).collect();
        for i in (self.reach()..self.changes.len()).rev() {
            // its first place is at the same char before and after it
            let first = self.changes[i].edits.last();
            let row = first.map(|e| text.row_of_offset(text.offset_of_char(e.at)));
            let line = row.and_then(|row| lines.get(row as usize).copied());
            if take_back(&mut text, &self.changes[i], Some(&mut lines)).is_none() {
                let time = |i: usize| self.changes.get(i).map(|c| c.time_ms);
                let from_ms = time(i).unwrap_or_default();
                self.gaps.push(Gap {
                    at: i + 1,
                    from_ms,
                    to_ms: time(i + 1).unwrap_or(from_ms),
                    why: None,
                });
                return;
            }
            if let Some(line) = line {
                self.changes[i].line = u64::from(line);
            }
        }
    }

    /// The text at the place `at`, from `now`.
    pub fn state(&self, now: &Rope, at: usize) -> Result<Then, Stop> {
        if at > self.changes.len() {
            return Err(Stop::Unknown);
        }
        if at < self.reach() {
            return Err(Stop::Gap);
        }
        let mut text = now.clone();
        for change in self.changes[at..].iter().rev() {
            take_back(&mut text, change, None).ok_or(Stop::Gap)?;
        }
        // a secret that came back can have gone with an older change
        let secret = self.changes[at..].iter().any(masks)
            && text.chunks().any(|c| c.contains(&(MASK as u8)));
        Ok(Then { text, secret })
    }

    /// The text with all changes, when the history has the file from its start. None: a part of it is not known.
    pub fn last_text(&self) -> Option<String> {
        if !self.from_nothing || !self.gaps.is_empty() {
            return None;
        }
        let mut text = Rope::from_bytes(b"");
        for e in self.changes.iter().flat_map(|c| &c.edits) {
            let end = e.at + chars(&e.del);
            if end > text.char_len() {
                return None;
            }
            let at = text.offset_of_char(e.at)..text.offset_of_char(end);
            text.replace(at, e.ins.as_bytes()).ok()?;
        }
        let text = String::from_utf8(text.to_vec().ok()?).ok()?;
        (!text.contains(MASK)).then_some(text)
    }
}

/// Whether what the change took out is a secret that was not kept.
fn masks(c: &Change) -> bool {
    c.edits.iter().any(|e| e.secret.0 && e.del.contains(MASK))
}

pub(crate) fn chars(s: &str) -> usize {
    s.chars().count()
}

/// `text`, which the change is the last one of, is the text before it; none when the change does not fit. LINES has the
/// line in the text of now of each of its lines.
fn take_back(text: &mut Rope, change: &Change, mut lines: Option<&mut Vec<u32>>) -> Option<()> {
    // from the first place to the last: what is before each one is as it was already
    for e in change.edits.iter().rev() {
        let end = e.at + chars(&e.ins);
        if end > text.char_len() {
            return None;
        }
        let at = text.offset_of_char(e.at)..text.offset_of_char(end);
        if !e.ins.is_empty() {
            let have = String::from_utf8(text.bytes_in(at.clone()).ok()?).ok()?;
            if !same(&have, &e.ins) {
                return None;
            }
        }
        if let Some(lines) = &mut lines {
            lines_back(lines, text, at.start, e);
        }
        text.replace(at, e.del.as_bytes()).ok()?;
    }
    Some(())
}

/// LINES, which has the line in the text of now of each line of `text`, has those of the text before the edit `e` at the byte
/// `at`. A line that the edit took out has the place where it was.
fn lines_back(lines: &mut Vec<u32>, text: &Rope, at: usize, e: &StepEdit) {
    let count = |s: &str| s.matches('\n').count();
    let (went, came) = (count(&e.del), count(&e.ins));
    if went == came {
        return;
    }
    let row = text.row_of_offset(at);
    // whole lines came in before the line that was there
    let whole = e.ins.ends_with('\n') && text.offset_for_row(row) == Some(at);
    let row = row as usize;
    let old = (0..=went).map(|i| match i {
        i if i == went && (went > 0 || whole) => came,
        i => i.min(came),
    });
    let old: Vec<u32> = old.filter_map(|i| lines.get(row + i).copied()).collect();
    let end = (row + came + 1).min(lines.len());
    lines.splice(row.min(end)..end, old);
}

/// Whether two texts are one, as far as they were kept.
fn same(a: &str, b: &str) -> bool {
    a == b
        || (a.contains(MASK) || b.contains(MASK))
            && chars(a) == chars(b)
            && a.chars()
                .zip(b.chars())
                .all(|(x, y)| x == y || x == MASK || y == MASK)
}

/// A change of many lines at one place (a formatter, another program) as the changes of the lines that differ.
fn only_what_differs(edits: Vec<StepEdit>) -> Vec<StepEdit> {
    let mut out = Vec::with_capacity(edits.len());
    for e in edits {
        let many = e.del.contains('\n') && e.ins.contains('\n');
        if !many || e.secret.0 || e.secret.1 {
            out.push(e);
            continue;
        }
        let (del, ins): (Vec<&str>, Vec<&str>) = (
            e.del.split_inclusive('\n').collect(),
            e.ins.split_inclusive('\n').collect(),
        );
        let mut starts = Vec::with_capacity(del.len() + 1);
        let mut at = e.at;
        for l in &del {
            starts.push(at);
            at += chars(l);
        }
        starts.push(at);
        out.extend(compare(&e.del, &e.ins).into_iter().rev().map(|h| StepEdit {
            at: starts[h.a.start],
            del: del[h.a].concat(),
            ins: ins[h.b].concat(),
            secret: (false, false),
        }));
    }
    out
}
