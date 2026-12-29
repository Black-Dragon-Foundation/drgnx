//! Anchors that resolve across versions. The buffer keeps its recent edits as `(at, del, ins_len)`, so an anchor taken at
//! an older local version moves through the edits made since: the last [`ANCHOR_WINDOW`] edits, and always the whole of the
//! last `RUNS_KEPT` runs, so that one step at many cursors never puts the anchors before it out of reach. The window is
//! keyed by the local version: an anchor older than the window is a typed `Conflict`, never a wrong position.
//!
//! The rule: an anchor at or inside a deleted range goes to the range's start, and an insertion at the anchor puts it
//! before the new text for `Left` and after it for `Right`.
//!
//! Edits that go from the end of the text to its start, as those of a step do, are one **run**: none of them moves the
//! place of the next one, so an anchor goes through the whole run by one search ([`Run::carry`]). Ten thousand cursors
//! that move through a step of ten thousand edits are ten thousand searches.

use std::collections::VecDeque;

use crate::buffer::Buffer;

/// How many recent edits an anchor can be carried across, at least.
pub const ANCHOR_WINDOW: usize = 4096;

/// How many of the last runs of edits are kept whole, however many edits they have.
const RUNS_KEPT: usize = 16;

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

thread_local! {
    /// How many times this thread carried a place through a run of edits (the tests' measure of the work of a key press).
    static CARRIES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many times this thread has carried an anchor through a run of edits so far.
pub fn carries() -> u64 {
    CARRIES.with(std::cell::Cell::get)
}

/// Edits that each stand before the one made before it, with text between them that stays: every place is the same in the
/// text before the run. Each has the sum of what it and the ones made before it in the run add to the text.
#[derive(Clone, Debug, Default)]
struct Run(Vec<(Moved, isize)>);

impl Run {
    /// Whether the edit `m`, made next, goes on with the run.
    fn takes(&self, m: &Moved) -> bool {
        self.0
            .last()
            .is_none_or(|(before, _)| m.at + m.del < before.at)
    }

    fn push(&mut self, m: Moved) {
        let sum = self.0.last().map_or(0, |(_, sum)| *sum);
        self.0.push((m, sum + m.ins as isize - m.del as isize));
    }

    /// `p` carried through the edits of the run from its number `from` on.
    fn carry(&self, from: usize, p: usize, bias: Bias) -> usize {
        CARRIES.with(|n| n.set(n.get() + 1));
        // the edits from `first` on are at or before `p`; the ones made before them are after it
        let first = self.0.partition_point(|(m, _)| m.at > p).max(from);
        let (Some((m, sum)), Some((_, all))) = (self.0.get(first), self.0.last()) else {
            return p;
        };
        let at = if p > m.at + m.del {
            p + m.ins - m.del
        } else {
            match bias {
                Bias::Left => m.at,
                Bias::Right => m.at + m.ins,
            }
        };
        at.saturating_add_signed(all - sum)
    }
}

/// The recent edits, newest last. `len()` is how many versions back an anchor may be.
#[derive(Clone, Debug, Default)]
pub(crate) struct Window {
    runs: VecDeque<Run>,
    kept: usize,
}

impl Window {
    pub(crate) fn push(&mut self, at: usize, del: usize, ins: usize) {
        let m = Moved { at, del, ins };
        match self.runs.back_mut().filter(|r| r.takes(&m)) {
            Some(run) => run.push(m),
            None => {
                let mut run = Run::default();
                run.push(m);
                self.runs.push_back(run);
            }
        }
        self.kept += 1;
        while self.runs.len() > RUNS_KEPT
            && let Some(oldest) = self.runs.front().map(|r| r.0.len())
            && self.kept - oldest >= ANCHOR_WINDOW
        {
            self.runs.pop_front();
            self.kept -= oldest;
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.kept
    }

    /// The run that the last `back` edits start in, and the number of the first of them there.
    fn start(&self, back: usize) -> (usize, usize) {
        let (mut run, mut left) = (self.runs.len(), back);
        while left > 0 && run > 0 {
            run -= 1;
            let n = self.runs[run].0.len();
            if n >= left {
                return (run, n - left);
            }
            left -= n;
        }
        (run, 0)
    }

    /// The last `back` edits, oldest first.
    fn since(&self, back: usize) -> Vec<Moved> {
        let (run, from) = self.start(back);
        let mut out = Vec::with_capacity(back);
        for (i, r) in self.runs.iter().enumerate().skip(run) {
            let from = if i == run { from } else { 0 };
            out.extend(r.0[from..].iter().map(|(m, _)| *m));
        }
        out
    }

    /// `p` carried through the last `back` edits.
    fn carry(&self, back: usize, mut p: usize, bias: Bias) -> usize {
        let (run, from) = self.start(back);
        for (i, r) in self.runs.iter().enumerate().skip(run) {
            p = r.carry(if i == run { from } else { 0 }, p, bias);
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
        Ok(self.window().since((now - version) as usize))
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
        Ok(self
            .window()
            .carry((now - a.version) as usize, a.at, a.bias)
            .min(self.len_chars()))
    }
}
