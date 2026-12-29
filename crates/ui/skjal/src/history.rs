//! What an undo takes back: for the person at this editor, and for each other writer, the steps they made, as the changes
//! that take them back. It is worked out from the steps alone, live and at a restart by the same call
//! ([`History::record`]), so a restart gives the same undo steps.
//!
//! What others wrote after a step lies between that step and the text: an undo goes through it and leaves it
//! ([`crate::delta::Delta::cross`]). A run of typing or of deletes ([`Grow`]) is one undo step for each word: the first
//! character after a blank starts the next one. [`History::seal`] ends a run.

mod deleted;
mod forget;

use std::collections::BTreeMap;

use skra::history::{Entry, Gone, MASK, Why};
use skra::{Caret, EventId, Step, StepEdit, StepKind, WriterId};
use vefr::Buffer;

use self::deleted::Took;
pub use self::deleted::{Deletion, deletions_of};
pub use self::forget::{UndoHits, UndoLook};
use crate::delta::Delta;
pub use crate::timeline::{
    Amount, Cannot, Change, Did, Gap, Kind, Line, Mark, MarkKind, Picture, Place, Row, Scope, Spot,
    Stop, TakeOut, Then, Timeline, moved_along,
};

/// Whose undo steps: those of the person at this editor (over restarts, where the person has another writer id), or those
/// of another writer.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Whose {
    User,
    Other(WriterId),
}

impl Whose {
    /// Whose undo steps a step of `by` is among; `user`: the person at this editor made it.
    pub(crate) fn of(by: WriterId, user: bool) -> Whose {
        if user { Whose::User } else { Whose::Other(by) }
    }
}

/// A run of changes that one undo takes back, word by word.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Grow {
    Type,
    DeleteBack,
    DeleteForward,
}

impl Grow {
    /// Whether the first and the last character that EDITS type or delete, in the order of the keys, are blanks. With
    /// several cursors the first one in the text says it: EDITS are from the last place to the first.
    fn blanks(self, edits: &[StepEdit]) -> (bool, bool) {
        let Some(e) = edits.last() else {
            return (false, false);
        };
        let text = if self == Grow::Type { &e.ins } else { &e.del };
        let blank = |c: Option<char>| c.is_some_and(char::is_whitespace);
        let (start, end) = (blank(text.chars().next()), blank(text.chars().next_back()));
        if self == Grow::DeleteBack {
            (end, start)
        } else {
            (start, end)
        }
    }
}

/// The run that the newest undo step may still grow by.
#[derive(Clone, Debug)]
struct Run {
    grow: Grow,
    /// Where it left the cursors.
    after: Vec<Caret>,
    /// Its last character is a blank: a word that comes now is a step of its own.
    blank: bool,
}

/// What an undo (or a redo) would do now.
pub(crate) enum Way {
    /// There is no step to take back.
    Nothing,
    /// The step did something that others have taken away since: the text stays.
    Gone,
    /// The undo steps end here, and this is why.
    End(End),
    Do {
        of: EventId,
        change: Delta,
        carets: Vec<Caret>,
        /// Whether what goes, and what comes, is a secret.
        secret: (bool, bool),
    },
}

/// One undo step (or, on the redo side, one that was taken back).
#[derive(Clone, Debug)]
struct Group {
    /// The first event of the step, or of the run's first step.
    id: EventId,
    /// What takes it back, over the text right after it.
    back: Delta,
    /// The cursors before it, and after it.
    before: Vec<Caret>,
    after: Vec<Caret>,
    /// The numbers of the text before it, and after it.
    from: u64,
    to: u64,
    /// Whether a text that it took away, and one that it put in, was a secret.
    secret: (bool, bool),
    /// What it took away as a deletion of the user; none when it is no deletion.
    took: Option<Took>,
    /// Taking it back needs a secret text that was not kept.
    masked: bool,
    /// When it was made, and whether that was before this start.
    time_ms: u64,
    old: bool,
}

#[derive(Clone, Debug)]
enum Item {
    Own(Group),
    /// What others did after the step below it. No two follow each other.
    Others(Delta),
}

impl Item {
    /// How much memory it takes.
    fn bytes(&self) -> usize {
        let held = match self {
            Item::Own(g) => g.back.bytes() + (g.before.len() + g.after.len()) * size_of::<Caret>(),
            Item::Others(r) => r.bytes(),
        };
        size_of::<Item>() + held
    }
}

/// The steps of one side, the newest last: each one's way back is over the text that the items above it leave when they
/// are taken back.
#[derive(Clone, Debug, Default)]
struct Side {
    items: Vec<Item>,
    /// How much memory the items take.
    bytes: usize,
}

impl Side {
    fn of(items: Vec<Item>) -> Side {
        let bytes = items.iter().map(Item::bytes).sum();
        Side { items, bytes }
    }

    fn push(&mut self, item: Item) {
        self.bytes += item.bytes();
        self.items.push(item);
    }

    fn pop_item(&mut self) -> Option<Item> {
        let item = self.items.pop()?;
        self.bytes -= item.bytes();
        Some(item)
    }

    /// The oldest steps go when the side takes more than MOST bytes, down to a little less, so that not each new step
    /// moves them all. The newest step stays, however large it is. The answer is how many items went.
    fn trim(&mut self, most: usize) -> usize {
        if self.bytes <= most {
            return 0;
        }
        let own = |i: &Item| matches!(i, Item::Own(_));
        let newest = self.items.iter().rposition(own).unwrap_or(0);
        let mut n = 0;
        // what others did stands on a step: it goes with it
        while n < newest && (self.bytes > most - most / 8 || !own(&self.items[n])) {
            self.bytes -= self.items[n].bytes();
            n += 1;
        }
        self.items.drain(..n);
        n
    }

    /// The newest step, and what others did after it.
    fn top(&self) -> Option<(&Group, Option<&Delta>)> {
        match self.items.as_slice() {
            [.., Item::Own(g)] => Some((g, None)),
            [.., Item::Own(g), Item::Others(r)] => Some((g, Some(r))),
            _ => None,
        }
    }

    /// Others changed the text by `change`.
    fn others(&mut self, change: &Delta) {
        match self.pop_item() {
            None => {}
            Some(Item::Others(r)) => self.push(Item::Others(r.compose(change))),
            Some(own) => {
                self.push(own);
                self.push(Item::Others(change.clone()));
            }
        }
    }

    /// Takes the newest step off. What others did after it stays, as it is with the step taken back. Also gives what they
    /// did after the step, over the text with the step.
    fn pop(&mut self) -> Option<(Group, Delta)> {
        let (r, own) = match self.pop_item() {
            Some(Item::Others(r)) => (r, self.pop_item()),
            own => (Delta::default(), own),
        };
        let Some(Item::Own(mut g)) = own else {
            *self = Side::default();
            return None;
        };
        let (back, left) = g.back.cross(&r);
        if !left.is_nothing() {
            self.others(&left);
        }
        g.back = back;
        carry(&mut g.before, &left);
        carry(&mut g.after, &r);
        Some((g, r))
    }

    /// Takes the step `id` off, and those above it: they were dropped when the user went past them
    /// ([`History::drop_gone`]).
    fn take(&mut self, id: EventId) -> Option<(Group, Delta)> {
        let has = |i: &Item| matches!(i, Item::Own(g) if g.id == id);
        if !self.items.iter().any(has) {
            return None;
        }
        loop {
            let (g, r) = self.pop()?;
            if g.id == id {
                return Some((g, r));
            }
        }
    }
}

fn carry(carets: &mut [Caret], change: &Delta) {
    for c in carets {
        c.anchor = change.carry(c.anchor);
        c.head = change.carry(c.head);
    }
}

#[derive(Clone, Debug, Default)]
struct Stack {
    undo: Side,
    redo: Side,
    open: Option<Run>,
}

impl Stack {
    fn side(&self, redo: bool) -> &Side {
        if redo { &self.redo } else { &self.undo }
    }
}

/// How much memory the undo steps of one writer in one text may take, and the steps that were taken back as much again.
const UNDO_BYTES: usize = 64 << 20;

/// Why an undo cannot go further back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    /// The older changes are of the text of this branch.
    Branch(String),
    /// Nothing was kept between these times (milliseconds).
    Gap { from: u64, to: u64 },
    /// The change has a secret text that is not kept.
    Secret,
    /// The change was too large to keep.
    TooLarge,
    /// Changes older than this many days are removed.
    Aged(u64),
    /// Older changes are removed: the history is at its size limit.
    Full,
    /// They are on the disk, and not in memory.
    MoreOnDisk,
}

/// The undo steps of a branch that is not checked out.
#[derive(Clone, Debug)]
struct Parked {
    side: Side,
    /// The hash of the text that the file had on it.
    hash: [u8; 32],
    end: Option<End>,
}

#[derive(Clone, Debug)]
pub(crate) struct History {
    stacks: BTreeMap<Whose, Stack>,
    /// The number of the text now, and the last number that was given.
    node: u64,
    last: u64,
    /// [`UNDO_BYTES`].
    most: usize,
    /// What is below the oldest step of the user; none when nothing ever was.
    end: Option<End>,
    /// How many items of the user's undo side are of saved text, and the hash of that text.
    saved_len: usize,
    saved_hash: Option<[u8; 32]>,
    parked: BTreeMap<String, Parked>,
    /// The branch and the text that [`History::moved`] goes to.
    arriving: Option<(String, [u8; 32])>,
}

impl Default for History {
    fn default() -> History {
        History {
            stacks: BTreeMap::new(),
            node: 0,
            last: 0,
            most: UNDO_BYTES,
            end: None,
            saved_len: 0,
            saved_hash: None,
            parked: BTreeMap::new(),
            arriving: None,
        }
    }
}

impl History {
    /// Whether a step of `whose` that does `edits` and grows by `grow` goes on with the step before it: the same kind of
    /// change, with the cursors where that one left them, and no new word after a blank.
    pub(crate) fn continues(
        &self,
        whose: Whose,
        grow: Grow,
        before: &[Caret],
        edits: &[StepEdit],
    ) -> bool {
        let open = self.stacks.get(&whose).and_then(|s| s.open.as_ref());
        open.is_some_and(|run| {
            let word = run.blank && !grow.blanks(edits).0;
            run.grow == grow && run.after == before && !word
        })
    }

    /// The next step of `whose` starts an undo step of its own.
    pub(crate) fn seal(&mut self, whose: Whose) {
        if let Some(s) = self.stacks.get_mut(&whose) {
            s.open = None;
        }
    }

    /// [`History::seal`] for everyone: a save.
    pub(crate) fn seal_all(&mut self) {
        for s in self.stacks.values_mut() {
            s.open = None;
        }
    }

    /// The text has a number that no text had before.
    fn fresh(&mut self) -> u64 {
        self.last += 1;
        self.node = self.last;
        self.node
    }

    /// The text took `step`. `grow`: a run it may be the start or the next part of. `text`: the text after it, for the
    /// place of a deletion in its line.
    pub(crate) fn record(&mut self, step: &Step, grow: Option<Grow>, text: Option<&Buffer>) {
        let whose = Whose::of(step.first.writer, step.user);
        self.others_than(Some(whose), &Delta::of_step(&step.edits));
        let back = Delta::back_of_step(&step.edits);
        let secret = (
            step.edits.iter().any(|e| e.secret.0),
            step.edits.iter().any(|e| e.secret.1),
        );
        // a secret that the history on the disk has not: what would put it back cannot
        let masked = step
            .edits
            .iter()
            .any(|e| e.secret.0 && e.del.contains(MASK));
        let took = if masked { None } else { Took::of(step, text) };
        let was = self.node;
        let mut stack = self.stacks.remove(&whose).unwrap_or_default();
        match step.kind {
            StepKind::Typed { continues } => {
                let to = self.fresh();
                stack.redo = Side::default();
                match stack.undo.pop_item() {
                    Some(Item::Own(mut g)) if continues => {
                        g.back = back.compose(&g.back);
                        g.after.clone_from(&step.after);
                        g.to = to;
                        g.secret = (g.secret.0 | secret.0, g.secret.1 | secret.1);
                        g.took = g.took.zip(took).map(|(run, last)| run.grown(last));
                        g.masked |= masked;
                        g.time_ms = step.time_ms;
                        stack.undo.push(Item::Own(g));
                    }
                    top => {
                        if let Some(top) = top {
                            stack.undo.push(top);
                        }
                        stack.undo.push(Item::Own(Group {
                            id: step.first,
                            back,
                            before: step.before.clone(),
                            after: step.after.clone(),
                            from: was,
                            to,
                            secret,
                            took,
                            masked,
                            time_ms: step.time_ms,
                            old: false,
                        }));
                    }
                }
                stack.open = grow.map(|grow| Run {
                    grow,
                    after: step.after.clone(),
                    blank: grow.blanks(&step.edits).1,
                });
            }
            StepKind::Undo { of } | StepKind::Redo { of } => {
                let undo = matches!(step.kind, StepKind::Undo { .. });
                let (from_side, to_side) = if undo {
                    (&mut stack.undo, &mut stack.redo)
                } else {
                    (&mut stack.redo, &mut stack.undo)
                };
                let taken = from_side.take(of);
                if taken.is_none() {
                    // a step from before the last save, after a restart: only what this one did is known
                    from_side.others(&Delta::of_step(&step.edits));
                }
                let to = match &taken {
                    Some((g, r)) if r.is_nothing() && g.to == was => {
                        self.node = g.from;
                        g.from
                    }
                    _ => self.fresh(),
                };
                let (before, after, took) = match taken {
                    Some((g, _)) => (g.after, g.before, g.took),
                    None => (step.before.clone(), step.after.clone(), None),
                };
                to_side.push(Item::Own(Group {
                    id: of,
                    back,
                    before,
                    after,
                    from: was,
                    to,
                    secret,
                    took,
                    masked,
                    time_ms: step.time_ms,
                    old: false,
                }));
                stack.open = None;
            }
        }
        for side in [&mut stack.undo, &mut stack.redo] {
            let gone = side.trim(self.most);
            if gone > 0 && whose == Whose::User {
                self.saved_len = self.saved_len.saturating_sub(gone);
                self.end = Some(End::MoreOnDisk);
            }
        }
        self.stacks.insert(whose, stack);
    }

    /// The steps of everyone but `whose` have `change` above them now, and their runs have ended.
    fn others_than(&mut self, whose: Option<Whose>, change: &Delta) {
        for (w, s) in &mut self.stacks {
            if Some(*w) != whose {
                for side in [&mut s.undo, &mut s.redo] {
                    side.others(change);
                    side.trim(self.most);
                }
                s.open = None;
            }
        }
    }

    /// The text took a change that is no step of this editor.
    pub(crate) fn others(&mut self, change: &Delta) {
        self.others_than(None, change);
        self.fresh();
    }

    /// The next undo of `whose` (or, with `redo`, the next redo).
    pub(crate) fn way(&self, whose: Whose, redo: bool) -> Way {
        let top = self.stacks.get(&whose).and_then(|s| s.side(redo).top());
        let Some((g, r)) = top else {
            return match &self.end {
                Some(end) if whose == Whose::User && !redo => Way::End(end.clone()),
                _ => Way::Nothing,
            };
        };
        if g.masked {
            return Way::End(End::Secret);
        }
        let mut carets = g.before.clone();
        let change = match r {
            None => g.back.clone(),
            Some(r) => {
                let (change, left) = g.back.cross(r);
                carry(&mut carets, &left);
                change
            }
        };
        if change.is_nothing() {
            return Way::Gone;
        }
        Way::Do {
            of: g.id,
            change,
            carets,
            secret: (g.secret.1, g.secret.0),
        }
    }

    /// The step that [`Way::Gone`] is about is dropped.
    pub(crate) fn drop_gone(&mut self, whose: Whose, redo: bool) {
        if let Some(s) = self.stacks.get_mut(&whose) {
            if redo {
                s.redo.pop();
            } else {
                s.undo.pop();
            }
            s.open = None;
        }
    }

    /// The number of the text now: the same number is the same text, back by undo and redo.
    pub(crate) fn node(&self) -> u64 {
        self.node
    }

    /// When the step that the next undo takes back was made, when it is one of before this start.
    pub(crate) fn old_time(&self, whose: Whose, redo: bool) -> Option<u64> {
        let (g, _) = self.stacks.get(&whose)?.side(redo).top()?;
        g.old.then_some(g.time_ms)
    }

    /// The file has the text with `hash`: what is below is of saved text.
    pub(crate) fn saved(&mut self, hash: [u8; 32]) {
        self.saved_len = self
            .stacks
            .get(&Whose::User)
            .map_or(0, |s| s.undo.items.len());
        self.saved_hash = Some(hash);
    }

    /// The file got the text with `hash` from the disk, on the branch `to`; `from` had the saved text. The changes of
    /// that text stay with its branch, and those that no save wrote come along. The step that takes the new text in is
    /// recorded next, and [`History::arrived`] follows it.
    pub(crate) fn moved(&mut self, from: Option<&str>, to: Option<&str>, hash: [u8; 32]) {
        let (Some(from), Some(to)) = (from, to) else {
            return;
        };
        if from == to {
            return;
        }
        let Some(stack) = self.stacks.get_mut(&Whose::User) else {
            self.arriving = Some((to.to_owned(), hash));
            return;
        };
        let at = self.saved_len.min(stack.undo.items.len());
        let above = stack.undo.items.split_off(at);
        let below = std::mem::replace(&mut stack.undo, Side::of(above));
        stack.redo = Side::default();
        stack.open = None;
        if let Some(left) = self.saved_hash {
            let parked = Parked {
                side: below,
                hash: left,
                end: self.end.take(),
            };
            self.parked.insert(from.to_owned(), parked);
        }
        self.end = Some(End::Branch(from.to_owned()));
        self.saved_len = 0;
        self.arriving = Some((to.to_owned(), hash));
    }

    /// The step of [`History::moved`] is in: a branch that was left with the same text takes its changes back.
    pub(crate) fn arrived(&mut self) {
        let Some((branch, hash)) = self.arriving.take() else {
            return;
        };
        self.saved_hash = Some(hash);
        if self.parked.get(&branch).is_none_or(|p| p.hash != hash) {
            return;
        }
        let Some(parked) = self.parked.remove(&branch) else {
            return;
        };
        let stack = self.stacks.entry(Whose::User).or_default();
        let above = std::mem::take(&mut stack.undo);
        stack.undo = parked.side;
        self.saved_len = stack.undo.items.len();
        for item in above.items {
            match item {
                // the step that took the branch's text in changed nothing of what stands below
                Item::Others(_) => {}
                own => stack.undo.push(own),
            }
        }
        self.end = parked.end;
    }

    /// Nothing below is known: all of it goes, and `end` says why.
    fn break_off(&mut self, end: End) {
        self.stacks.clear();
        self.parked.clear();
        self.saved_len = 0;
        self.end = Some(end);
    }

    /// The undo steps of the saved text of a file, from its history: `entries` with the oldest first, `gone` as
    /// [`skra::history::read`] gives it, and `now`: the hash of the text that they must end at.
    /// `head`: the branch that is checked out now.
    pub(crate) fn older(
        entries: &[Entry],
        gone: Option<Gone>,
        now: [u8; 32],
        head: Option<&str>,
    ) -> History {
        let mut h = History {
            end: gone.map(|gone| match gone {
                Gone::Days(days) => End::Aged(days),
                Gone::Size => End::Full,
            }),
            ..History::default()
        };
        // the hash of the text after what was read, when a record says it
        let mut known: Option<[u8; 32]> = None;
        let mut branch: Option<String> = None;
        let mut at = 0;
        for entry in entries {
            let before = std::mem::replace(&mut at, entry.time_ms());
            match entry {
                Entry::Step(step) => {
                    if step.made == skra::Made::Disk {
                        h.others(&Delta::of_step(&step.edits));
                    } else {
                        h.record(step, None, None);
                    }
                    h.arrived();
                    known = None;
                }
                Entry::Other(ev) => {
                    h.others(&Delta::of_op(&ev.op));
                    known = None;
                }
                Entry::Saved {
                    hash, branch: on, ..
                } => {
                    h.arrived();
                    h.saved(*hash);
                    known = Some(*hash);
                    branch.clone_from(on);
                }
                Entry::Moved {
                    hash, branch: on, ..
                } => {
                    h.moved(branch.as_deref(), on.as_deref(), *hash);
                    branch.clone_from(on);
                }
                Entry::Base {
                    hash,
                    branch: on,
                    time_ms,
                } => {
                    if known.is_some_and(|k| k != *hash) {
                        h.break_off(End::Gap {
                            from: before,
                            to: *time_ms,
                        });
                    }
                    h.saved(*hash);
                    known = Some(*hash);
                    branch.clone_from(on);
                }
                Entry::Gap { time_ms, why } => {
                    h.break_off(match why {
                        Why::TooLarge => End::TooLarge,
                        Why::Secret => End::Secret,
                        Why::Paused | Why::Off => End::Gap {
                            from: before,
                            to: *time_ms,
                        },
                    });
                    known = None;
                }
            }
        }
        h.arrived();
        if known.is_some_and(|k| k != now) {
            if branch.is_some() && head.is_some() && branch.as_deref() != head {
                // another branch was checked out while the file was closed
                h.moved(branch.as_deref(), head, now);
                h.arrived();
            } else {
                h.break_off(End::Gap { from: at, to: at });
            }
        }
        for stack in h.stacks.values_mut() {
            stack.open = None;
            for side in [&mut stack.undo, &mut stack.redo] {
                for item in &mut side.items {
                    if let Item::Own(g) = item {
                        g.old = true;
                    }
                }
            }
        }
        h
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (memory).

    use skra::{DocId, Made, StepEdit, Version};

    use super::*;

    fn typed(by: u8, seq: u64, at: usize, text: String) -> Step {
        let caret = |p| vec![Caret { anchor: p, head: p }];
        Step {
            doc: DocId(1),
            first: EventId {
                writer: WriterId([by; 16]),
                seq,
            },
            parents: Version::default(),
            time_ms: 0,
            kind: StepKind::Typed { continues: false },
            user: by == 1,
            made: Made::Typed,
            group: None,
            line: 0,
            before: caret(at),
            after: caret(at + text.chars().count()),
            edits: vec![StepEdit {
                at,
                del: text,
                ins: String::new(),
                secret: (false, false),
            }],
        }
    }

    fn held(h: &History) -> usize {
        let items = &h.stacks[&Whose::User].undo.items;
        items.iter().map(Item::bytes).sum()
    }

    #[test]
    fn the_oldest_steps_go_when_the_undo_steps_take_too_much_memory() {
        let mut h = History {
            most: 100_000,
            ..History::default()
        };
        for i in 0..500 {
            h.record(&typed(1, i, 0, "x".repeat(1_000)), None, None);
            // what another writer does between them counts too
            h.record(&typed(2, i, 0, "y".repeat(100)), None, None);
            let undo = &h.stacks[&Whose::User].undo;
            assert!(undo.bytes <= 100_000, "{} bytes", undo.bytes);
            assert_eq!(undo.bytes, held(&h), "the sum is the items'");
            assert!(matches!(undo.items.first(), Some(Item::Own(_))));
        }
        let undo = &h.stacks[&Whose::User].undo;
        let ids: Vec<u64> = undo
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Own(g) => Some(g.id.seq),
                Item::Others(_) => None,
            })
            .collect();
        assert!(ids.len() > 50, "{} steps are kept", ids.len());
        let newest: Vec<u64> = (500 - ids.len() as u64..500).collect();
        assert_eq!(ids, newest, "the oldest went");
    }

    #[test]
    fn the_newest_step_stays_however_large_it_is() {
        let mut h = History {
            most: 1_000,
            ..History::default()
        };
        h.record(&typed(1, 0, 0, "a".to_owned()), None, None);
        h.record(&typed(1, 1, 0, "b".repeat(5_000)), None, None);
        assert!(matches!(h.way(Whose::User, false), Way::Do { of, .. } if of.seq == 1));
        assert_eq!(h.stacks[&Whose::User].undo.items.len(), 1);
    }

    /// A save on the branch `on` of the text whose hash is `n` times 32.
    fn saved(n: u8, on: &str) -> Entry {
        Entry::Saved {
            time_ms: 0,
            hash: [n; 32],
            branch: Some(on.to_owned()),
        }
    }

    /// A checkout of `on` brings the text `n` in.
    fn checkout(n: u8, on: &str, seq: u64, text: &str) -> [Entry; 2] {
        let moved = Entry::Moved {
            time_ms: 0,
            hash: [n; 32],
            branch: Some(on.to_owned()),
        };
        let mut step = typed(2, seq, 0, text.to_owned());
        step.made = Made::Disk;
        [moved, Entry::Step(step)]
    }

    #[test]
    fn an_undo_stops_at_a_branch_change_and_on_the_first_branch_it_goes_on() {
        let mut entries = vec![
            Entry::Step(typed(1, 0, 0, "a".to_owned())),
            saved(1, "main"),
        ];
        entries.extend(checkout(2, "side", 0, "s"));
        entries.push(saved(2, "side"));
        let h = History::older(&entries, None, [2; 32], Some("side"));
        assert!(matches!(h.way(Whose::User, false), Way::End(End::Branch(b)) if b == "main"));

        entries.extend(checkout(1, "main", 1, "m"));
        entries.push(saved(1, "main"));
        let h = History::older(&entries, None, [1; 32], Some("main"));
        assert!(matches!(h.way(Whose::User, false), Way::Do { of, .. } if of.seq == 0));
    }

    #[test]
    fn another_branch_checked_out_while_the_file_was_closed_is_said_at_the_undo() {
        let entries = [
            Entry::Step(typed(1, 0, 0, "a".to_owned())),
            saved(1, "main"),
        ];
        let h = History::older(&entries, None, [2; 32], Some("side"));
        assert!(matches!(h.way(Whose::User, false), Way::End(End::Branch(b)) if b == "main"));
    }
}
