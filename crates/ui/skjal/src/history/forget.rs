//! A text that the user deletes everywhere, in the undo steps that are in memory. The steps are taken back one after the
//! other in a copy, off the UI thread, and each side of a writer ends above the newest one that would show the text.

use skra::EventId;
use vefr::{Buffer, Edit, Stamp, WriterKey};

use super::{End, History, Item, Side, Whose};

/// The undo steps of a document, and its text, to look for a text in: it holds no document, so it runs on any thread.
pub struct UndoLook {
    history: History,
    text: Buffer,
}

/// The newest step of each side of each writer that would bring the text back ([`UndoLook::run`]).
#[derive(Clone, Debug, Default)]
pub struct UndoHits(Vec<(Whose, bool, EventId)>);

impl UndoHits {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl UndoLook {
    pub(crate) fn new(history: &History, text: &Buffer) -> UndoLook {
        UndoLook {
            history: history.clone(),
            text: Buffer::from_rope(text.rope().clone()),
        }
    }

    pub fn run(self, needle: &str) -> UndoHits {
        let mut hits = UndoHits::default();
        if needle.is_empty() {
            return hits;
        }
        for (whose, stack) in self.history.stacks {
            for (redo, side) in [(false, stack.undo), (true, stack.redo)] {
                let text = Buffer::from_rope(self.text.rope().clone());
                let first = first_with(side, text, needle);
                hits.0.extend(first.map(|id| (whose, redo, id)));
            }
        }
        hits
    }
}

/// The newest step of `side` that brings `needle` into `text`, or that cannot be taken back.
fn first_with(mut side: Side, mut text: Buffer, needle: &str) -> Option<EventId> {
    let nobody = Stamp {
        writer: WriterKey([0; 16]),
        seq: 0,
    };
    let beside = needle.chars().count() - 1;
    while let Some((g, _)) = side.pop() {
        let edits = g.back.edits();
        for (at, del, ins) in edits.iter().rev() {
            let edit = Edit {
                at: *at,
                del: *del,
                ins: ins.clone(),
            };
            if at + del > text.len_chars() || text.apply(edit, nobody).is_err() {
                return Some(g.id);
            }
        }
        let (mut came, mut went) = (0, 0);
        for (at, del, ins) in &edits {
            let (at, n) = (at + came - went, ins.chars().count());
            let near = at.saturating_sub(beside)..(at + n + beside).min(text.len_chars());
            if text.slice(near).contains(needle) {
                return Some(g.id);
            }
            came += n;
            went += del;
        }
    }
    None
}

impl History {
    /// The steps of `hits` go, with those below them. `parked`: the file's older changes had the text, so what is kept of
    /// other branches goes too.
    pub(crate) fn forget(&mut self, hits: &UndoHits, parked: bool) {
        for (whose, redo, id) in &hits.0 {
            let Some(stack) = self.stacks.get_mut(whose) else {
                continue;
            };
            let side = if *redo {
                &mut stack.redo
            } else {
                &mut stack.undo
            };
            let is = |i: &Item| matches!(i, Item::Own(g) if g.id == *id);
            let Some(at) = side.items.iter().rposition(is) else {
                continue;
            };
            // what others did after the step stands on it
            let n = at + 1 + usize::from(matches!(side.items.get(at + 1), Some(Item::Others(_))));
            *side = Side::of(side.items.split_off(n));
            stack.open = None;
            if *whose == Whose::User && !redo {
                self.saved_len = self.saved_len.saturating_sub(n);
                self.end = Some(End::Secret);
            }
        }
        if parked {
            self.parked.clear();
        }
    }
}
