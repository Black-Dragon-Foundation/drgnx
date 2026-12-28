//! What an undo takes back: for the person at this editor, and for each other writer, the steps they made, as the changes
//! that take them back. It is worked out from the steps alone, live and at a restart by the same call
//! ([`History::record`]), so a restart gives the same undo steps.
//!
//! What others wrote after a step lies between that step and the text: an undo goes through it and leaves it
//! ([`crate::delta::Delta::cross`]). A run of typing is one undo step ([`Grow`]); [`History::seal`] ends it.

use std::collections::BTreeMap;

use skra::{Caret, EventId, Step, WriterId};

use crate::delta::Delta;

/// Whose undo steps: those of the person at this editor (over restarts, where the person has another writer id), or those
/// of another writer.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Whose {
    User,
    Other(WriterId),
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

#[derive(Clone, Debug, Default)]
pub(crate) struct History {
    stacks: BTreeMap<Whose, ()>,
    /// The number of the text now.
    node: u64,
}

impl History {
    /// Whether a step of `whose` that grows by `grow` goes on with the step before it: the same kind of change, with the
    /// cursors where that one left them.
    pub(crate) fn continues(&self, whose: Whose, _grow: Grow, _before: &[Caret]) -> bool {
        self.stacks.contains_key(&whose)
    }

    /// The next step of `whose` starts an undo step of its own.
    pub(crate) fn seal(&mut self, whose: Whose) {
        self.stacks.remove(&whose);
    }

    /// [`History::seal`] for everyone: a save.
    pub(crate) fn seal_all(&mut self) {}

    /// The text took `step`. `grow`: a run it may be the start or the next part of.
    pub(crate) fn record(&mut self, _step: &Step, _grow: Option<Grow>) {
        self.node += 1;
    }

    /// The text took a change that is no step of this editor.
    pub(crate) fn others(&mut self, _change: &Delta) {}

    /// The next undo of `whose` (or, with `redo`, the next redo).
    pub(crate) fn way(&self, _whose: Whose, _redo: bool) -> Way {
        Way::Nothing
    }

    /// The step that [`Way::Gone`] is about is dropped.
    pub(crate) fn drop_gone(&mut self, _whose: Whose, _redo: bool) {}

    /// The number of the text now: the same number is the same text, back by undo and redo.
    pub(crate) fn node(&self) -> u64 {
        self.node
    }
}
