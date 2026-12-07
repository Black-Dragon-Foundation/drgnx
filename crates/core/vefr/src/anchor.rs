//! Anchors that resolve across versions. The buffer keeps its last `ANCHOR_WINDOW` edits as `(at, del, ins_len)`
//! (24 bytes each), so an anchor taken at an older local version moves through the edits made since. The window is keyed
//! by the local version: an anchor older than the window is a typed `Conflict`, never a wrong position.
//!
//! The rule: an anchor at or inside a deleted range goes to the range's start, and an insertion at the anchor puts it
//! before the new text for `Left` and after it for `Right`.

use std::collections::VecDeque;

use crate::buffer::Buffer;

/// How many recent edits an anchor can be carried across.
pub const ANCHOR_WINDOW: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bias {
    Left,
    Right,
}

/// A position in chars, taken at a local version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Anchor {
    pub version: u64,
    pub at: usize,
    pub bias: Bias,
}

/// One kept edit: the chars from `at` to `at + del` were replaced by `ins` chars.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Moved {
    pub at: usize,
    pub del: usize,
    pub ins: usize,
}

/// The recent edits, newest last. `len()` is how many versions back an anchor may be.
#[derive(Clone, Debug, Default)]
pub(crate) struct Window(VecDeque<Moved>);

impl Window {
    pub(crate) fn push(&mut self, at: usize, del: usize, ins: usize) {
        if self.0.len() == ANCHOR_WINDOW {
            self.0.pop_front();
        }
        self.0.push_back(Moved { at, del, ins });
    }

    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    /// The kept edits from `from` on, oldest first.
    fn since(&self, from: usize) -> Vec<Moved> {
        self.0.iter().skip(from).copied().take(0).collect()
    }

    /// `p` carried through the edits `from..`, counted from the oldest kept one.
    fn carry(&self, from: usize, mut p: usize, bias: Bias) -> usize {
        for m in self.0.iter().skip(from) {
            p = if p < m.at {
                p
            } else if p > m.at + m.del {
                p + m.ins - m.del
            } else {
                match bias {
                    Bias::Left => m.at,
                    Bias::Right => m.at + m.ins,
                }
            };
        }
        p
    }
}

impl Buffer {
    /// An anchor at the char offset `at` (past the end: at the end), at the buffer's version now.
    pub fn anchor(&self, at: usize, b: Bias) -> Anchor {
        Anchor {
            version: self.local_version(),
            at: at.min(self.len_chars()),
            bias: b,
        }
    }

    /// The edits applied after local version `version`, oldest first: what a map derived from the text at that version
    /// needs to catch up. `Conflict` when `version` is older than the edits the text remembers, `Invalid` when this
    /// text has not reached it.
    pub fn edits_since(&self, version: u64) -> villa::Result<Vec<Moved>> {
        let now = self.local_version();
        if version > now {
            return Err(villa::Error::invalid(
                "the version is one this text has not reached",
            ));
        }
        let kept = self.window().len() as u64;
        let oldest = now - kept.min(now);
        if version < oldest {
            return Err(villa::Error::conflict(
                "the version is older than the edits the text remembers",
            ));
        }
        Ok(self.window().since((version - oldest) as usize))
    }

    /// The anchor's char offset now. `Conflict` when the anchor is older than the window (the caller re-anchors
    /// through the hub), `Invalid` when it is from a version this buffer has not reached.
    pub fn resolve(&self, a: &Anchor) -> villa::Result<usize> {
        let now = self.local_version();
        if a.version > now {
            return Err(villa::Error::invalid(
                "the anchor is from a version this text has not reached",
            ));
        }
        let kept = self.window().len() as u64;
        let oldest = now - kept.min(now);
        if a.version < oldest {
            return Err(villa::Error::conflict(
                "the anchor is older than the edits the text remembers",
            ));
        }
        let from = (a.version - oldest) as usize;
        Ok(self
            .window()
            .carry(from, a.at, a.bias)
            .min(self.len_chars()))
    }
}
