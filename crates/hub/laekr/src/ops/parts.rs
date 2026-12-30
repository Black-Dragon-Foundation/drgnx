//! The parts of one file (`docs/develop/review.md`, "Parts"): the changed places that a set of chosen operations made,
//! with the text from before, who wrote them, and what became of them.  One pure function, [`parts`], for the review
//! and for the undo card; it reads no file and no store.
//!
//! test-pattern: table and property (random writers, keeps, undos and take-backs)

use runstav::methods::review::{LineRange, PartState, ReviewProof, ReviewWriter};
use std::sync::Arc;

/// The id of an operation of the list.
pub type OpId = u64;

/// What a path holds at one moment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Content {
    /// No file.
    Absent,
    /// A text.
    Text(Arc<str>),
    /// Binary, too large, a link: one part, told apart by its id (with the mode).
    Whole(Arc<str>),
    /// There is no state: it cannot be restored.
    Unknown,
}

impl Content {
    fn lines(&self) -> Option<Vec<&str>> {
        match self {
            Content::Text(t) => Some(t.split_inclusive('\n').collect()),
            _ => None,
        }
    }

    /// The number of lines; a file that is not text is one.
    pub(crate) fn len(&self) -> u32 {
        match self {
            Content::Absent | Content::Unknown => 0,
            Content::Text(t) => count(t.split_inclusive('\n').count()),
            Content::Whole(_) => 1,
        }
    }
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// The text of LINES.
fn joined(lines: &[String]) -> Content {
    Content::Text(lines.concat().into())
}

/// One entry of a file's history, the oldest first.
#[derive(Clone, Debug)]
pub enum Entry {
    /// An operation that changed the file.
    Change(Change),
    /// Parts that the user kept: LINES of the text at that time.
    Keep { op: OpId, lines: Vec<LineRange> },
    /// Parts that the user undid: each pair is the lines before and after; AFTER is the file then.  FOR is the name of
    /// the agent whose work was undone.
    Undo {
        op: OpId,
        edits: Vec<(LineRange, LineRange)>,
        after: Content,
        of_agent: Option<String>,
    },
    /// An undo taken back, the same way.
    TakeBack {
        op: OpId,
        of: OpId,
        edits: Vec<(LineRange, LineRange)>,
        after: Content,
    },
}

/// A normal operation on one file.
#[derive(Clone, Debug)]
pub struct Change {
    pub op: OpId,
    pub writers: Vec<ReviewWriter>,
    pub proof: ReviewProof,
    /// The file after it.
    pub after: Content,
    /// For a proof that is not certain: who else may have written it, and their operations.
    pub maybe: Vec<(ReviewWriter, OpId)>,
}

/// What an undo of a part writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Old {
    Lines(Vec<String>),
    /// The whole file was another one: no file, another kind, or a state that is not there (`Unknown`).
    File(Content),
}

/// One changed place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    /// The lines in the file now.
    pub now: LineRange,
    pub old: Old,
    /// The text after the last chosen operation, when a later writer changed it.
    pub after: Option<Vec<String>>,
    /// The writers in order, chosen or not.
    pub writers: Vec<ReviewWriter>,
    /// The writers that are not chosen but changed it, and who else may have.
    pub others: Vec<ReviewWriter>,
    /// The operations that a question names.
    pub also: Vec<OpId>,
    /// The weakest proof of the chosen operations.
    pub proof: ReviewProof,
    pub mixed: bool,
    pub state: PartState,
    /// For an undone part: which of its undo's edits it is.
    pub nth: usize,
}

impl Part {
    /// Whether an undo of it is possible: there is a state from before.
    pub fn undoable(&self) -> bool {
        !matches!(self.old, Old::File(Content::Unknown))
    }

    pub fn open(&self) -> bool {
        self.state == PartState::Open
    }
}

/// The file now and its parts.
#[derive(Clone, Debug)]
pub struct Parts {
    pub now: Content,
    pub parts: Vec<Part>,
    /// The undone parts whose lines a later operation changed: they show no more, and a take-back of one asks first.
    pub changed_since: Vec<Part>,
}

#[derive(Clone, Debug)]
struct Live {
    part: Part,
    /// A later writer changed the lines of a closed part: it shows no more, and a take-back of it is mixed.
    hidden: bool,
}

/// Whether two ranges share a line, or are the same place.
fn hits(a: LineRange, b: LineRange) -> bool {
    (a.start < b.end && b.start < a.end) || a == b
}

fn weaker(a: ReviewProof, b: ReviewProof) -> ReviewProof {
    a.max(b)
}

fn push<T: PartialEq>(list: &mut Vec<T>, item: T) {
    if !list.contains(&item) {
        list.push(item);
    }
}

/// The hunks from OLD to NEW: (lines of OLD, lines of NEW).
fn hunks(old: &[&str], new: &[&str]) -> Vec<(LineRange, LineRange)> {
    similar::capture_diff_slices(similar::Algorithm::Myers, old, new)
        .into_iter()
        .filter(|op| op.tag() != similar::DiffTag::Equal)
        .map(|op| {
            let (a, b) = (op.old_range(), op.new_range());
            (
                LineRange {
                    start: count(a.start),
                    end: count(a.end),
                },
                LineRange {
                    start: count(b.start),
                    end: count(b.end),
                },
            )
        })
        .collect()
}

/// The lines RANGE of LINES with each of PARTS replaced by its old lines.
fn before_parts(lines: &[&str], range: LineRange, inside: &[&Part]) -> Vec<String> {
    let mut out = Vec::new();
    let mut at = range.start;
    let mut inside: Vec<&&Part> = inside.iter().collect();
    inside.sort_by_key(|p| (p.now.start, p.now.end));
    for p in inside {
        out.extend(own(lines, at, p.now.start));
        if let Old::Lines(old) = &p.old {
            out.extend(old.iter().cloned());
        }
        at = p.now.end;
    }
    out.extend(own(lines, at, range.end));
    out
}

fn own<'a>(lines: &'a [&str], from: u32, to: u32) -> impl Iterator<Item = String> + 'a {
    lines
        .iter()
        .take(to as usize)
        .skip(from as usize)
        .map(|l| (*l).to_owned())
}

struct Walk {
    now: Content,
    live: Vec<Live>,
}

impl Walk {
    fn open(&self) -> Vec<Part> {
        self.live
            .iter()
            .filter(|l| l.part.open())
            .map(|l| l.part.clone())
            .collect()
    }

    fn change(&mut self, c: &Change, chosen: bool) {
        if c.after == self.now {
            return;
        }
        let was = self.now.clone();
        match (was.lines(), c.after.lines()) {
            (Some(old), Some(new)) => {
                let hunks = hunks(&old, &new);
                self.by_lines(c, chosen, &old, &new, &hunks);
            }
            _ => self.whole(c, chosen),
        }
        self.now = c.after.clone();
    }

    /// A change that is not one of lines: every open part becomes one part of the whole file.
    fn whole(&mut self, c: &Change, chosen: bool) {
        let open = self.open();
        let mut closed: Vec<Live> = self.live.drain(..).filter(|l| !l.part.open()).collect();
        for l in &mut closed {
            l.hidden = true;
            for w in &c.writers {
                push(&mut l.part.others, w.clone());
            }
            push(&mut l.part.also, c.op);
        }
        self.live = closed;
        if open.is_empty() && !chosen {
            return;
        }
        // the file from before the first chosen change
        let old = match open.iter().find_map(|p| match &p.old {
            Old::File(f) => Some(f.clone()),
            Old::Lines(_) => None,
        }) {
            Some(f) => f,
            None => match self.now.lines() {
                Some(lines) => {
                    let inside: Vec<&Part> = open.iter().collect();
                    let all = LineRange {
                        start: 0,
                        end: count(lines.len()),
                    };
                    joined(&before_parts(&lines, all, &inside))
                }
                None => self.now.clone(),
            },
        };
        if old == c.after {
            return;
        }
        let now = LineRange {
            start: 0,
            end: c.after.len(),
        };
        let mut part = merged(&open, now, Old::File(old));
        self.writer(&mut part, c, chosen, !open.is_empty(), None);
        self.live.push(Live {
            part,
            hidden: false,
        });
    }

    fn writer(
        &self,
        part: &mut Part,
        c: &Change,
        chosen: bool,
        had: bool,
        region: Option<(Vec<String>, Vec<String>)>,
    ) {
        for w in &c.writers {
            push(&mut part.writers, w.clone());
        }
        if chosen {
            part.proof = weaker(part.proof, c.proof);
            if c.proof == ReviewProof::During {
                part.mixed = true;
                for (w, op) in &c.maybe {
                    push(&mut part.others, w.clone());
                    push(&mut part.also, *op);
                }
            }
            if let (Some(after), Some((_, new))) = (part.after.as_mut(), region) {
                *after = new;
            }
        } else if had {
            part.mixed = true;
            for w in &c.writers {
                push(&mut part.others, w.clone());
            }
            push(&mut part.also, c.op);
            if let (None, Some((before, _))) = (&part.after, region) {
                part.after = Some(before);
            }
        }
    }

    fn by_lines(
        &mut self,
        c: &Change,
        chosen: bool,
        old: &[&str],
        new: &[&str],
        hunks: &[(LineRange, LineRange)],
    ) {
        // how far a line of OLD moved: by the hunks that end at or before it
        let shift = |line: u32| -> i64 {
            hunks
                .iter()
                .filter(|(a, _)| a.end <= line)
                .map(|(a, b)| i64::from(b.end - b.start) - i64::from(a.end - a.start))
                .sum()
        };
        let moved = |at: u32, by: i64| u32::try_from(i64::from(at) + by).unwrap_or(0);
        // the open parts and the hunks that touch, one group each
        enum Item {
            Part(usize),
            Hunk(usize),
        }
        let mut items: Vec<(LineRange, Item)> = self
            .live
            .iter()
            .enumerate()
            .filter(|(_, l)| l.part.open())
            .map(|(i, l)| (l.part.now, Item::Part(i)))
            .chain(
                hunks
                    .iter()
                    .enumerate()
                    .map(|(i, (a, _))| (*a, Item::Hunk(i))),
            )
            .collect();
        items.sort_by_key(|(r, _)| (r.start, r.end));
        let mut groups: Vec<(LineRange, Vec<usize>, Vec<usize>)> = Vec::new();
        for (r, item) in items {
            if groups.last().is_none_or(|(g, _, _)| r.start > g.end) {
                groups.push((r, Vec::new(), Vec::new()));
            }
            if let Some((g, parts, in_hunks)) = groups.last_mut() {
                g.end = g.end.max(r.end);
                match item {
                    Item::Part(i) => parts.push(i),
                    Item::Hunk(i) => in_hunks.push(i),
                }
            }
        }
        let mut out = Vec::new();
        for (g, part_at, hunk_at) in groups {
            if part_at.is_empty() && !chosen {
                continue;
            }
            // the hunks before the group, and those inside it (an insert at its end is inside)
            let before: i64 = hunks
                .iter()
                .enumerate()
                .filter(|(i, (a, _))| !hunk_at.contains(i) && a.end <= g.start)
                .map(|(_, (a, b))| i64::from(b.end - b.start) - i64::from(a.end - a.start))
                .sum();
            let inside: i64 = hunk_at
                .iter()
                .filter_map(|i| hunks.get(*i))
                .map(|(a, b)| i64::from(b.end - b.start) - i64::from(a.end - a.start))
                .sum();
            let now = LineRange {
                start: moved(g.start, before),
                end: moved(g.end, before + inside),
            };
            let parts: Vec<Part> = part_at
                .iter()
                .filter_map(|i| self.live.get(*i))
                .map(|l| l.part.clone())
                .collect();
            if hunk_at.is_empty() {
                out.extend(parts.into_iter().map(|mut p| {
                    p.now = now;
                    Live {
                        part: p,
                        hidden: false,
                    }
                }));
                continue;
            }
            let whole = parts.iter().find_map(|p| match &p.old {
                Old::File(f) => Some(Old::File(f.clone())),
                Old::Lines(_) => None,
            });
            let refs: Vec<&Part> = parts.iter().collect();
            let from = whole.unwrap_or_else(|| Old::Lines(before_parts(old, g, &refs)));
            let after: Vec<String> = own(new, now.start, now.end).collect();
            // rule 8: a part that has its old text again is gone
            if matches!(&from, Old::Lines(l) if *l == after) {
                continue;
            }
            let mut part = merged(&parts, now, from);
            let region = (own(old, g.start, g.end).collect(), after);
            self.writer(&mut part, c, chosen, !parts.is_empty(), Some(region));
            out.push(Live {
                part,
                hidden: false,
            });
        }
        // closed parts move with their lines; a change in them ends their showing
        for l in self.live.iter().filter(|l| !l.part.open()) {
            let at = l.part.now;
            let mut l = l.clone();
            let changed = hunks.iter().any(|(a, _)| {
                (a.start < at.end && at.start < a.end) || (a.start < at.start && at.start < a.end)
            });
            let start = moved(at.start, shift(at.start));
            let end = if at.end == at.start {
                start
            } else {
                moved(at.end, shift(at.end)).max(start)
            };
            l.part.now = LineRange { start, end };
            if changed {
                l.hidden = true;
                for w in &c.writers {
                    push(&mut l.part.others, w.clone());
                }
                push(&mut l.part.also, c.op);
            }
            out.push(l);
        }
        out.sort_by_key(|l| (l.part.now.start, l.part.now.end));
        self.live = out;
    }

    /// Applies an entry's own lines (rule 9): no comparison.  TAKES says what becomes of a part that an edit hits.
    fn apply(&mut self, edits: &[(LineRange, LineRange)], mut takes: impl FnMut(&mut Live, usize)) {
        for l in &mut self.live {
            if let Some((nth, (_, after))) = edits
                .iter()
                .enumerate()
                .find(|(_, (before, _))| hits(l.part.now, *before))
            {
                l.part.now = *after;
                takes(l, nth);
                continue;
            }
            let by: i64 = edits
                .iter()
                .filter(|(before, _)| before.end <= l.part.now.start)
                .map(|(a, b)| i64::from(b.end - b.start) - i64::from(a.end - a.start))
                .sum();
            let moved = |at: u32| u32::try_from(i64::from(at) + by).unwrap_or(0);
            l.part.now = LineRange {
                start: moved(l.part.now.start),
                end: moved(l.part.now.end),
            };
        }
    }
}

/// PARTS as one part at NOW with OLD.
fn merged(parts: &[Part], now: LineRange, old: Old) -> Part {
    let mut out = Part {
        now,
        old,
        after: None,
        writers: Vec::new(),
        others: Vec::new(),
        also: Vec::new(),
        proof: ReviewProof::Recorded,
        mixed: false,
        state: PartState::Open,
        nth: 0,
    };
    for p in parts {
        for w in &p.writers {
            push(&mut out.writers, w.clone());
        }
        for w in &p.others {
            push(&mut out.others, w.clone());
        }
        for op in &p.also {
            push(&mut out.also, *op);
        }
        out.proof = weaker(out.proof, p.proof);
        out.mixed |= p.mixed;
        if out.after.is_none() {
            out.after.clone_from(&p.after);
        }
    }
    out
}

/// Rule 11: a change after which there is no state counts as one with the next one.
fn joined_over_gaps(entries: &[Entry], chosen: &dyn Fn(OpId) -> bool) -> Vec<(Entry, bool)> {
    let mut out = Vec::new();
    let mut pending: Option<(Change, bool)> = None;
    for e in entries {
        match e {
            Entry::Change(c) => {
                let mut c = c.clone();
                let mut mine = chosen(c.op);
                if let Some((p, p_mine)) = pending.take() {
                    for w in p.writers.into_iter().rev() {
                        if !c.writers.contains(&w) {
                            c.writers.insert(0, w);
                        }
                    }
                    push(&mut c.writers, ReviewWriter::Outside);
                    c.proof = ReviewProof::During;
                    c.maybe.push((ReviewWriter::Outside, p.op));
                    mine |= p_mine;
                }
                if c.after == Content::Unknown {
                    pending = Some((c, mine));
                } else {
                    out.push((Entry::Change(c), mine));
                }
            }
            other => out.push((other.clone(), false)),
        }
    }
    if let Some((c, mine)) = pending {
        out.push((Entry::Change(c), mine));
    }
    out
}

/// The parts that the CHOSEN operations made in a file that was INITIAL before the first of ENTRIES.
pub fn parts(initial: &Content, entries: &[Entry], chosen: &dyn Fn(OpId) -> bool) -> Parts {
    let mut walk = Walk {
        now: initial.clone(),
        live: Vec::new(),
    };
    for (entry, mine) in joined_over_gaps(entries, chosen) {
        match entry {
            Entry::Change(c) => walk.change(&c, mine),
            Entry::Keep { op, lines } => {
                for l in &mut walk.live {
                    if l.part.open() && lines.iter().any(|r| hits(l.part.now, *r)) {
                        l.part.state = PartState::Kept { keep: op };
                        l.part.mixed = false;
                        l.part.after = None;
                        l.part.others.clear();
                        l.part.also.clear();
                    }
                }
            }
            Entry::Undo {
                op,
                edits,
                after,
                of_agent,
            } => {
                walk.apply(&edits, |l, nth| {
                    if l.part.open() {
                        l.part.nth = nth;
                        // the agent of the undo is not one of this review's: it never wrote here, or it wrote
                        // as another writer
                        let together = of_agent.clone().filter(|name| {
                            let named = |w: &ReviewWriter| matches!(w, ReviewWriter::Agent { name: n, .. } if n == name);
                            !l.part.writers.iter().any(named) || l.part.others.iter().any(named)
                        });
                        l.part.state = PartState::Undone {
                            operation: op,
                            together,
                        };
                    } else {
                        l.hidden = true;
                    }
                });
                walk.now = after;
            }
            Entry::TakeBack {
                of, edits, after, ..
            } => {
                walk.apply(&edits, |l, _| {
                    if matches!(&l.part.state, PartState::Undone { operation, .. } if *operation == of)
                    {
                        // rule 10: what changed these lines since makes it mixed
                        l.part.mixed = l.part.mixed || l.hidden;
                        l.part.state = PartState::Open;
                        l.hidden = false;
                    } else {
                        l.hidden = true;
                    }
                });
                walk.now = after;
            }
        }
    }
    let (hidden, shown): (Vec<Live>, Vec<Live>) = walk.live.into_iter().partition(|l| l.hidden);
    Parts {
        now: walk.now,
        parts: shown.into_iter().map(|l| l.part).collect(),
        changed_since: hidden
            .into_iter()
            .map(|l| l.part)
            .filter(|p| matches!(p.state, PartState::Undone { .. }))
            .collect(),
    }
}

/// What an undo of the TAKEN parts writes over NOW: the file then, and the lines before and after of each (rule 9).
/// None when a part has no state to go back to.
pub fn undone(now: &Content, taken: &[&Part]) -> Option<(Content, Vec<(LineRange, LineRange)>)> {
    if taken.is_empty() {
        return Some((now.clone(), Vec::new()));
    }
    let mut taken: Vec<&&Part> = taken.iter().collect();
    taken.sort_by_key(|p| (p.now.start, p.now.end));
    if let Some(Old::File(old)) = taken
        .iter()
        .map(|p| &p.old)
        .find(|o| matches!(o, Old::File(_)))
    {
        if *old == Content::Unknown {
            return None;
        }
        let edit = (
            LineRange {
                start: 0,
                end: now.len(),
            },
            LineRange {
                start: 0,
                end: old.len(),
            },
        );
        return Some((old.clone(), vec![edit]));
    }
    let lines = now.lines()?;
    let mut out: Vec<String> = Vec::new();
    let mut edits = Vec::new();
    let mut at = 0;
    for p in taken {
        let Old::Lines(old) = &p.old else {
            return None;
        };
        out.extend(own(&lines, at, p.now.start));
        let start = count(out.len());
        out.extend(old.iter().cloned());
        edits.push((
            p.now,
            LineRange {
                start,
                end: count(out.len()),
            },
        ));
        at = p.now.end;
    }
    out.extend(own(&lines, at, count(lines.len())));
    Some((joined(&out), edits))
}

#[cfg(test)]
mod tests;
