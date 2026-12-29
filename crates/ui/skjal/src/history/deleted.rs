//! What the user deleted in one text, for a list of deleted texts. It is a read of the undo steps: no copy is kept, a step
//! that was taken back is not in it, and a restart gives the same list as long as the journal has the steps.
//!
//! A selection that a key deleted, a text that a paste took the place of, a whole line, and 20 characters or more are in
//! the list. Deletes that touch each other are one text: a word and then the word before it are one row.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::path::Path;

use skra::history::Entry;
use skra::{EventId, Made, Step};
use vefr::Buffer;

use super::{Group, History, Item, Whose};

/// A deletion with no selection has at least so many characters, or is a whole line.
const LEAST: usize = 20;

/// A text that the user took away with one act, or with a run of deletes that go on from each other.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Deletion<'a> {
    /// The first event of its first step: it stays the same while the run grows.
    pub id: EventId,
    /// The time of its last step.
    pub time_ms: u64,
    /// The line (from 0) where the text was.
    pub line: u64,
    /// A paste took its place.
    pub replaced: bool,
    /// What went at each cursor, in the order of the text.
    pub parts: Vec<Cow<'a, str>>,
}

impl Deletion<'_> {
    fn owned(self) -> Deletion<'static> {
        let part = |p: Cow<'_, str>| Cow::Owned(p.into_owned());
        Deletion {
            id: self.id,
            time_ms: self.time_ms,
            line: self.line,
            replaced: self.replaced,
            parts: self.parts.into_iter().map(part).collect(),
        }
    }
}

/// What the user deleted in the file `path`, which is not open, the newest first: what an open of the file would show.
/// It reads the disk.
pub fn deletions_of(
    b: &saman::Blocking,
    history: &skra::history::History,
    path: &Path,
) -> villa::Result<Vec<Deletion<'static>>> {
    let (entries, gone) = history.read(b, path)?;
    let text = entries.iter().rev().find_map(|e| match e {
        Entry::Saved { hash, .. } | Entry::Moved { hash, .. } | Entry::Base { hash, .. } => {
            Some(*hash)
        }
        _ => None,
    });
    let steps = History::older(&entries, gone, text.unwrap_or_default(), None);
    Ok(steps.deletions().map(Deletion::owned).collect())
}

/// What an undo step says of the text that it took away; the text itself is in its way back.
#[derive(Clone, Copy, Debug)]
pub(super) struct Took {
    time_ms: u64,
    line: u64,
    replaced: bool,
    /// The user had it selected.
    picked: bool,
    /// Another text came in for it: nothing goes on from it.
    alone: bool,
    /// Each place that it left is at the start, or at the end, of a line.
    at_start: bool,
    at_end: bool,
}

impl Took {
    /// What `step` took away, when it is a deletion; `text` is the text after it.
    pub(super) fn of(step: &Step, text: Option<&Buffer>) -> Option<Took> {
        let replaced = match step.made {
            Made::Deleted => false,
            Made::Pasted => true,
            _ => return None,
        };
        if step.edits.iter().all(|e| e.del.is_empty()) {
            return None;
        }
        let mut took = Took {
            time_ms: step.time_ms,
            line: step.line,
            replaced,
            picked: step.before.iter().any(|c| c.anchor != c.head),
            alone: step.edits.iter().any(|e| !e.ins.is_empty()),
            at_start: text.is_some(),
            at_end: text.is_some(),
        };
        if let Some(text) = text {
            let is = |at: usize, end: &[&str]| end.contains(&text.slice(at..at + 1).as_str());
            let (mut came, mut went) = (0, 0);
            for e in step.edits.iter().rev() {
                let at = e.at + came - went;
                came += e.ins.chars().count();
                went += e.del.chars().count();
                took.at_start &= at == 0 || is(at - 1, &["\n"]);
                took.at_end &= at >= text.len_chars() || is(at, &["\n", "\r"]);
            }
        }
        Some(took)
    }

    /// The run of deletes that this one starts, with the next one of it.
    pub(super) fn grown(self, last: Took) -> Took {
        Took {
            picked: self.picked,
            ..last
        }
    }
}

/// A text that went at one place, as the pieces that went one after the other.
struct Part<'a> {
    /// Where it was, in the text with it.
    start: usize,
    chars: usize,
    pieces: VecDeque<(&'a str, usize)>,
}

impl<'a> Part<'a> {
    /// The piece `text` of `n` chars was `at` chars after the start.
    fn insert(&mut self, at: usize, text: &'a str, n: usize) {
        self.chars += n;
        let (mut i, mut left) = (0, at);
        while let Some((_, m)) = self.pieces.get(i).filter(|p| p.1 <= left) {
            left -= m;
            i += 1;
        }
        if left > 0
            && let Some((whole, m)) = self.pieces.remove(i)
        {
            let cut = whole.char_indices().nth(left).map_or(whole.len(), |c| c.0);
            let (a, z) = whole.split_at(cut);
            self.pieces.insert(i, (z, m - left));
            self.pieces.insert(i, (a, left));
            i += 1;
        }
        self.pieces.insert(i, (text, n));
    }

    fn text(&self) -> Cow<'a, str> {
        match self.pieces.as_slices() {
            ([(one, _)], []) | ([], [(one, _)]) => Cow::Borrowed(one),
            _ => Cow::Owned(self.pieces.iter().map(|p| p.0).collect()),
        }
    }
}

/// Deletes that touch each other, read from the newest to the oldest.
struct Run<'a> {
    /// The oldest of them.
    id: EventId,
    /// The newest of them.
    took: Took,
    parts: Vec<Part<'a>>,
}

impl<'a> Run<'a> {
    /// The run that ends with `g`; none when that is no deletion, or one of a secret.
    fn of(g: &'a Group) -> Option<Run<'a>> {
        let took = g.took.filter(|_| !g.secret.0)?;
        let part = |(start, text, chars)| Part {
            start,
            chars,
            pieces: VecDeque::from([(text, chars)]),
        };
        Some(Run {
            id: g.id,
            took,
            parts: g.back.puts().map(part).collect(),
        })
    }

    /// The step `g` just before the run, when its text was at the places of the run: whether it is of the run now.
    fn join(&mut self, g: &'a Group) -> bool {
        let single = |t: &Took| t.picked || t.alone;
        let goes_on = g.took.is_some_and(|t| !single(&t)) && !single(&self.took) && !g.secret.0;
        let touches = |(p, (at, _, before)): (&Part<'_>, (usize, &str, usize))| {
            (p.start..=p.start + p.chars).contains(&(at - before))
        };
        // the places of `g` are in the text with its own texts: `before` is how much of them is left of each
        let puts = || {
            g.back.puts().scan(0, |sum, (at, text, n)| {
                let before = *sum;
                *sum += n;
                Some((at, text, before))
            })
        };
        if !goes_on
            || puts().count() != self.parts.len()
            || !self.parts.iter().zip(puts()).all(touches)
        {
            return false;
        }
        for (p, (at, text, before)) in self.parts.iter_mut().zip(puts()) {
            p.insert(at - before - p.start, text, text.chars().count());
            p.start += before;
        }
        self.id = g.id;
        true
    }

    /// Whether it is a row of the list.
    fn counts(&self) -> bool {
        let ends = |p: &Part<'_>| {
            let first = p
                .pieces
                .front()
                .is_some_and(|t| t.0.starts_with(['\n', '\r']));
            let last = p.pieces.back().is_some_and(|t| t.0.ends_with('\n'));
            self.took.at_start && last || self.took.at_end && first
        };
        let blank = |p: &Part<'_>| p.pieces.iter().all(|t| t.0.trim().is_empty());
        !self.parts.iter().all(blank)
            && (self.took.picked
                || self.took.replaced
                || self.parts.iter().map(|p| p.chars).sum::<usize>() >= LEAST
                || self.parts.iter().all(ends))
    }

    fn row(&self) -> Deletion<'a> {
        Deletion {
            id: self.id,
            time_ms: self.took.time_ms,
            line: self.took.line,
            replaced: self.took.replaced,
            parts: self.parts.iter().map(Part::text).collect(),
        }
    }
}

impl History {
    /// What the user deleted, the newest first.
    pub(crate) fn deletions(&self) -> impl Iterator<Item = Deletion<'_>> {
        let steps = self.stacks.get(&Whose::User);
        let steps: &[Item] = steps.map_or(&[], |s| &s.undo.items);
        let mut steps = steps.iter().rev().peekable();
        std::iter::from_fn(move || {
            loop {
                let Item::Own(newest) = steps.next()? else {
                    continue;
                };
                let Some(mut run) = Run::of(newest) else {
                    continue;
                };
                while let Some(Item::Own(older)) = steps.peek().copied() {
                    if !run.join(older) {
                        break;
                    }
                    steps.next();
                }
                if run.counts() {
                    return Some(run.row());
                }
            }
        })
    }
}
