//! Cursors: per writer, a list of selections held as anchors, so an edit by anyone moves every writer's cursors. The
//! first of a list is the main one, the newest; the others follow from newer to older. Selections that meet are one
//! ([`join`]), whoever put them there and whatever edit moved them together.
//!
//! An anchor can be carried across the last `vefr::ANCHOR_WINDOW` edits; the owner of the view calls `rebase` after each
//! batch of edits (it is cheap) so none gets older.

use std::collections::BTreeMap;

use skra::WriterId;
use vefr::{Anchor, Bias, Buffer};

/// The most cursors of one writer in one view. A command that would make more changes nothing, and says so.
pub const CURSORS_MOST: usize = 10_000;

thread_local! {
    /// How many cursors this thread has looked at (the tests' measure of the work of a key press).
    static WALKED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many cursors the walks of this thread over lists of cursors have looked at so far.
pub fn walked() -> u64 {
    WALKED.with(std::cell::Cell::get)
}

fn walk(cursors: usize) {
    WALKED.with(|n| n.set(n.get() + cursors as u64));
}

/// One selection: where it started and where the cursor is, in chars.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Sel {
    pub anchor: usize,
    pub head: usize,
}

impl Sel {
    /// A cursor at AT with nothing selected.
    pub fn caret(at: usize) -> Sel {
        Sel {
            anchor: at,
            head: at,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    /// The chars that are selected.
    pub fn range(&self) -> std::ops::Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }
}

/// SELS (the newest first) with those that meet as one: two that share a char, a cursor on a selection or at its side, two
/// cursors at one place. Two selections that only touch stay two. What two become covers both, has its cursor at the side
/// where the newer selection of them has it, and is as new as the newer one. Each comes with the number in SELS of its
/// newest part.
pub fn join(sels: &[Sel]) -> Vec<(usize, Sel)> {
    walk(sels.len());
    let mut order: Vec<usize> = (0..sels.len()).collect();
    order.sort_by_key(|i| (sels[*i].range().start, sels[*i].range().end));
    // each joined one: its range, its newest part, and its newest part that selects
    let mut out: Vec<(std::ops::Range<usize>, usize, Option<usize>)> = Vec::new();
    for i in order {
        let (r, selects) = (sels[i].range(), (!sels[i].is_empty()).then_some(i));
        match out.last_mut() {
            Some((last, newest, last_selects))
                if r.start < last.end
                    || (r.start == last.end && (r.is_empty() || last.start == last.end)) =>
            {
                last.end = last.end.max(r.end);
                *newest = (*newest).min(i);
                *last_selects = match (*last_selects, selects) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
            }
            _ => out.push((r, i, selects)),
        }
    }
    out.sort_by_key(|(_, newest, _)| *newest);
    out.into_iter()
        .map(|(r, newest, selects)| {
            let back = selects.is_some_and(|i| sels[i].head < sels[i].anchor);
            let sel = if back {
                Sel {
                    anchor: r.end,
                    head: r.start,
                }
            } else {
                Sel {
                    anchor: r.start,
                    head: r.end,
                }
            };
            (newest, sel)
        })
        .collect()
}

#[derive(Clone, Copy, Debug)]
struct Held {
    anchor: Anchor,
    head: Anchor,
}

#[derive(Clone, Debug, Default)]
pub struct Cursors {
    by_writer: BTreeMap<WriterId, Vec<Held>>,
}

impl Cursors {
    pub fn new() -> Cursors {
        Cursors::default()
    }

    /// Puts `writer`'s selections, the newest first (replacing the ones it had), anchored in `buf` now. Those that meet
    /// are one.
    pub fn set(&mut self, writer: WriterId, buf: &Buffer, sels: &[Sel]) {
        let len = buf.len_chars();
        let sels: Vec<Sel> = sels
            .iter()
            .map(|s| Sel {
                anchor: s.anchor.min(len),
                head: s.head.min(len),
            })
            .collect();
        let held = join(&sels)
            .into_iter()
            .map(|(_, s)| Held {
                anchor: buf.anchor(s.anchor, Bias::Left),
                head: buf.anchor(s.head, Bias::Left),
            })
            .collect();
        self.by_writer.insert(writer, held);
    }

    /// Removes `writer`'s cursors (it left the document).
    pub fn clear(&mut self, writer: WriterId) {
        self.by_writer.remove(&writer);
    }

    /// The writers that have cursors here.
    pub fn writers(&self) -> Vec<WriterId> {
        self.by_writer.keys().copied().collect()
    }

    /// `writer`'s selections in `buf` now. `Conflict` when an anchor is older than the window: `rebase` was not called
    /// in time.
    pub fn get(&self, writer: WriterId, buf: &Buffer) -> villa::Result<Vec<Sel>> {
        let Some(held) = self.by_writer.get(&writer) else {
            return Ok(Vec::new());
        };
        walk(held.len());
        held.iter()
            .map(|h| {
                Ok(Sel {
                    anchor: buf.resolve(&h.anchor)?,
                    head: buf.resolve(&h.head)?,
                })
            })
            .collect()
    }

    /// Anchors every writer's selections again at the buffer's version now.
    pub fn rebase(&mut self, buf: &Buffer) -> villa::Result<()> {
        let writers = self.writers();
        for w in writers {
            let sels = self.get(w, buf)?;
            self.set(w, buf, &sels);
        }
        Ok(())
    }
}
