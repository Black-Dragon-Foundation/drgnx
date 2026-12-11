//! Cursors: per writer, a list of selections held as anchors, so an edit by anyone moves every writer's cursors.
//! An anchor can be carried across the last `vefr::ANCHOR_WINDOW` edits; the owner of the view calls `rebase` after each
//! batch of edits (it is cheap) so none gets older.

use std::collections::BTreeMap;

use skra::WriterId;
use vefr::{Anchor, Bias, Buffer};

/// One selection: where it started and where the cursor is, in chars.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Sel {
    pub anchor: usize,
    pub head: usize,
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

    /// Puts `writer`'s selections (replacing the ones it had), anchored in `buf` now.
    pub fn set(&mut self, writer: WriterId, buf: &Buffer, sels: &[Sel]) {
        let held = sels
            .iter()
            .map(|s| Held {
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
