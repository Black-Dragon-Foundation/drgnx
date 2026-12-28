//! What an undo takes back: for the person at this editor, and for each other writer, the steps they made, as the changes
//! that take them back. It is worked out from the steps alone, live and at a restart by the same call
//! ([`History::record`]), so a restart gives the same undo steps.
//!
//! What others wrote after a step lies between that step and the text: an undo goes through it and leaves it
//! ([`crate::delta::Delta::cross`]). A run of typing is one undo step ([`Grow`]); [`History::seal`] ends it.

use std::collections::BTreeMap;

use skra::{Caret, EventId, Step, StepKind, WriterId};

use crate::delta::Delta;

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

/// A run of changes that one undo takes back.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Grow {
    Type,
    DeleteBack,
    DeleteForward,
}

/// What an undo (or a redo) would do now.
pub(crate) enum Way {
    /// There is no step to take back.
    Nothing,
    /// The step did something that others have taken away since: the text stays.
    Gone,
    Do {
        of: EventId,
        change: Delta,
        carets: Vec<Caret>,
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
}

#[derive(Clone, Debug)]
enum Item {
    Own(Group),
    /// What others did after the step below it. No two follow each other.
    Others(Delta),
}

/// The steps of one side, the newest last: each one's way back is over the text that the items above it leave when they
/// are taken back.
#[derive(Clone, Debug, Default)]
struct Side(Vec<Item>);

impl Side {
    /// The newest step, and what others did after it.
    fn top(&self) -> Option<(&Group, Option<&Delta>)> {
        match self.0.as_slice() {
            [.., Item::Own(g)] => Some((g, None)),
            [.., Item::Own(g), Item::Others(r)] => Some((g, Some(r))),
            _ => None,
        }
    }

    /// Others changed the text by `change`.
    fn others(&mut self, change: &Delta) {
        match self.0.last_mut() {
            None => {}
            Some(Item::Others(r)) => *r = r.compose(change),
            Some(Item::Own(_)) => self.0.push(Item::Others(change.clone())),
        }
    }

    /// Takes the newest step off. What others did after it stays, as it is with the step taken back. Also gives what they
    /// did after the step, over the text with the step.
    fn pop(&mut self) -> Option<(Group, Delta)> {
        let r = match self.0.last() {
            Some(Item::Others(_)) => self.0.pop(),
            _ => None,
        };
        let r = match r {
            Some(Item::Others(r)) => r,
            _ => Delta::default(),
        };
        let Some(Item::Own(mut g)) = self.0.pop() else {
            self.0.clear();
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
        if !self.0.iter().any(has) {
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
    /// The run that the newest undo step may still grow by, and where it left the cursors.
    open: Option<(Grow, Vec<Caret>)>,
}

impl Stack {
    fn side(&self, redo: bool) -> &Side {
        if redo { &self.redo } else { &self.undo }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct History {
    stacks: BTreeMap<Whose, Stack>,
    /// The number of the text now, and the last number that was given.
    node: u64,
    last: u64,
}

impl History {
    /// Whether a step of `whose` that grows by `grow` goes on with the step before it: the same kind of change, with the
    /// cursors where that one left them.
    pub(crate) fn continues(&self, whose: Whose, grow: Grow, before: &[Caret]) -> bool {
        let open = self.stacks.get(&whose).and_then(|s| s.open.as_ref());
        open.is_some_and(|(g, after)| *g == grow && after == before)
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

    /// The text took `step`. `grow`: a run it may be the start or the next part of.
    pub(crate) fn record(&mut self, step: &Step, grow: Option<Grow>) {
        let whose = Whose::of(step.first.writer, step.user);
        self.others_than(Some(whose), &Delta::of_step(&step.edits));
        let back = Delta::back_of_step(&step.edits);
        let was = self.node;
        let mut stack = self.stacks.remove(&whose).unwrap_or_default();
        match step.kind {
            StepKind::Typed { continues } => {
                let to = self.fresh();
                stack.redo = Side::default();
                match stack.undo.0.last_mut() {
                    Some(Item::Own(g)) if continues => {
                        g.back = back.compose(&g.back);
                        g.after.clone_from(&step.after);
                        g.to = to;
                    }
                    _ => stack.undo.0.push(Item::Own(Group {
                        id: step.first,
                        back,
                        before: step.before.clone(),
                        after: step.after.clone(),
                        from: was,
                        to,
                    })),
                }
                stack.open = grow.map(|g| (g, step.after.clone()));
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
                let (before, after) = match taken {
                    Some((g, _)) => (g.after, g.before),
                    None => (step.before.clone(), step.after.clone()),
                };
                to_side.0.push(Item::Own(Group {
                    id: of,
                    back,
                    before,
                    after,
                    from: was,
                    to,
                }));
                stack.open = None;
            }
        }
        self.stacks.insert(whose, stack);
    }

    /// The steps of everyone but `whose` have `change` above them now, and their runs have ended.
    fn others_than(&mut self, whose: Option<Whose>, change: &Delta) {
        for (w, s) in &mut self.stacks {
            if Some(*w) != whose {
                s.undo.others(change);
                s.redo.others(change);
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
            return Way::Nothing;
        };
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
}
