//! The parts of one file (`docs/develop/review.md`, "Parts"): the changed places that a set of chosen operations made,
//! with the text from before, who wrote them, and what became of them.  One pure function, [`parts`], for the review
//! and for the undo card; it reads no file and no store.
//!
//! test-pattern: table and property (random writers, keeps, undos and take-backs)

use runstav::methods::review::{LineRange, PartState, ReviewProof, ReviewWriter};
use std::sync::Arc;

/// The id of an operation of the list.
pub type OpId = u64;

/// The place that names the part of a file's permissions, which is no line.
pub const MODE: LineRange = LineRange {
    start: u32::MAX,
    end: u32::MAX,
};

/// What a path holds at one moment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Content {
    /// No file.
    Absent,
    /// A text.
    Text(Arc<str>),
    /// Binary, too large, a link: one part, told apart by its id (with the mode).
    Whole(Arc<str>),
    /// A text with a secret inside, of which no state has a copy and which the disk no longer has: one part, told apart
    /// by the id of its entry. It cannot be restored.
    Secret(Arc<str>),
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
            Content::Whole(_) | Content::Secret(_) => 1,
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
        /// The session in whose review or card it was made.
        session: String,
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
    /// The permission bits before and after, when it changed them.
    pub mode: Option<(u32, u32)>,
}

/// What an undo of a part writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Old {
    Lines(Vec<String>),
    /// The whole file was another one: no file, another kind, or a state that is not there (`Unknown`).
    File(Content),
    /// The file had other permission bits.
    Mode {
        old: u32,
        new: u32,
    },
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
}

impl Part {
    /// Whether an undo of it is possible: there is a state from before.
    pub fn undoable(&self) -> bool {
        !matches!(self.old, Old::File(Content::Unknown | Content::Secret(_)))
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

/// Where the lines R are after EDITS (in order, of one text), and whether an edit reached them.  A line that is added
/// directly before or after R is not in it.
fn moved(r: LineRange, edits: &[(LineRange, LineRange)]) -> (LineRange, bool) {
    let reaches = |a: LineRange| {
        (a.start < r.end && r.start < a.end) || (a.start < r.start && r.start < a.end) || a == r
    };
    let delta =
        |a: LineRange, b: LineRange| i64::from(b.end - b.start) - i64::from(a.end - a.start);
    let at = |line: u32, by: i64| u32::try_from(i64::from(line) + by).unwrap_or(0);
    let start = match edits
        .iter()
        .find(|(a, _)| reaches(*a) && a.start <= r.start)
    {
        Some((_, b)) => b.start,
        None => {
            let by = edits
                .iter()
                .filter(|(a, _)| a.end <= r.start)
                .map(|(a, b)| delta(*a, *b))
                .sum();
            at(r.start, by)
        }
    };
    let end = match edits
        .iter()
        .rev()
        .find(|(a, _)| reaches(*a) && a.end >= r.end)
    {
        Some((_, b)) => b.end,
        None => {
            let by = edits
                .iter()
                .filter(|(a, _)| a.end < r.end || (a.end == r.end && a.start < a.end))
                .map(|(a, b)| delta(*a, *b))
                .sum();
            at(r.end, by)
        }
    };
    let range = LineRange {
        start,
        end: end.max(start),
    };
    (range, edits.iter().any(|(a, _)| reaches(*a)))
}

/// Whether EDITS take every line of R.
fn covers(r: LineRange, edits: &[(LineRange, LineRange)]) -> bool {
    let mut at = r.start;
    for (a, _) in edits {
        if a.end >= at && a.start <= at {
            at = a.end;
        }
    }
    at >= r.end && edits.iter().any(|(a, _)| moved(r, &[(*a, *a)]).1)
}

/// Where each of RANGES of the text FROM is after the states LATER, each with its operation, and the operations that
/// changed its lines.
pub fn follow(
    from: &Content,
    later: &[(OpId, Content)],
    ranges: &[LineRange],
) -> Vec<(LineRange, Vec<OpId>)> {
    let mut out: Vec<(LineRange, Vec<OpId>)> = ranges.iter().map(|r| (*r, Vec::new())).collect();
    let mut at = from.clone();
    for (op, next) in later {
        if *next == at {
            continue;
        }
        match (at.lines(), next.lines()) {
            (Some(a), Some(b)) => {
                let hunks = hunks(&a, &b);
                for (r, ops) in &mut out {
                    let (now, hit) = moved(*r, &hunks);
                    *r = now;
                    if hit {
                        push(ops, *op);
                    }
                }
            }
            _ => {
                for (r, ops) in &mut out {
                    *r = LineRange {
                        start: 0,
                        end: next.len(),
                    };
                    push(ops, *op);
                }
            }
        }
        at = next.clone();
    }
    out
}

/// The parts as they were before one undo.
struct Before {
    undo: OpId,
    text: Content,
    /// The number of changes then.
    changes: u64,
    live: Vec<Live>,
    mode: Option<Live>,
}

struct Walk {
    now: Content,
    live: Vec<Live>,
    /// The part of the permissions.
    mode: Option<Live>,
    /// The sessions that wrote a chosen change.
    mine: Vec<String>,
    undone: Vec<Before>,
    changes: u64,
}

impl Walk {
    fn open(&self) -> Vec<Part> {
        self.live
            .iter()
            .filter(|l| l.part.open())
            .map(|l| l.part.clone())
            .collect()
    }

    /// The permissions part after a change of the bits.
    fn change_mode(&mut self, c: &Change, chosen: bool, (from, to): (u32, u32)) {
        match self.mode.take() {
            Some(mut l) if l.part.open() => {
                let Old::Mode { old, .. } = l.part.old else {
                    return;
                };
                if old == to {
                    return;
                }
                l.part.old = Old::Mode { old, new: to };
                self.writer(&mut l.part, c, chosen, true, None);
                self.mode = Some(l);
            }
            closed => {
                if !chosen {
                    // what is closed and changed by another shows no more
                    self.mode = closed.map(|mut l| {
                        l.hidden = true;
                        l
                    });
                    return;
                }
                let mut part = merged(&[], MODE, Old::Mode { old: from, new: to });
                self.writer(&mut part, c, chosen, false, None);
                self.mode = Some(Live {
                    part,
                    hidden: false,
                });
            }
        }
    }

    /// An undo: a part whose lines it all takes is closed; one of which it takes some stays open (rule 7).
    fn undo(
        &mut self,
        op: OpId,
        session: &str,
        edits: &[(LineRange, LineRange)],
        after: &Content,
        of_agent: Option<&str>,
    ) {
        self.undone.push(Before {
            undo: op,
            text: self.now.clone(),
            changes: self.changes,
            live: self.live.clone(),
            mode: self.mode.clone(),
        });
        // the agent of the undo is not one of this review's: it never wrote here, or it wrote as another writer
        let together = |part: &Part| {
            of_agent.map(str::to_owned).filter(|name| {
                let named = |w: &ReviewWriter| matches!(w, ReviewWriter::Agent { name: n, .. } if n == name);
                !part.writers.iter().any(named) || part.others.iter().any(named)
            })
        };
        if edits.iter().any(|(a, _)| *a == MODE)
            && let Some(l) = self.mode.as_mut().filter(|l| l.part.open())
        {
            let together = together(&l.part);
            l.part.state = PartState::Undone {
                operation: op,
                together,
            };
        }
        let edits: Vec<(LineRange, LineRange)> =
            edits.iter().filter(|(a, _)| *a != MODE).copied().collect();
        let same = self.mine.iter().any(|s| s == session);
        let was = self.now.lines().unwrap_or_default();
        let is = after.lines().unwrap_or_default();
        for l in &mut self.live {
            let r = l.part.now;
            let (now, hit) = moved(r, &edits);
            l.part.now = now;
            if !hit {
                continue;
            }
            if !l.part.open() {
                l.hidden = true;
                continue;
            }
            let whole = matches!(l.part.old, Old::File(_));
            let back = |old: &[String]| *old == own(&is, now.start, now.end).collect::<Vec<_>>();
            let closes = covers(r, &edits)
                || matches!(&l.part.old, Old::Lines(o) if back(o))
                || (whole && matches!(&l.part.old, Old::File(f) if f == after));
            if closes {
                let together = together(&l.part);
                l.part.state = PartState::Undone {
                    operation: op,
                    together,
                };
                continue;
            }
            // the lines that the undo reached outside the part are part of it now
            let union =
                edits
                    .iter()
                    .filter(|(a, _)| moved(r, &[(*a, *a)]).1)
                    .fold(r, |u, (a, _)| LineRange {
                        start: u.start.min(a.start),
                        end: u.end.max(a.end),
                    });
            if union != r && matches!(l.part.old, Old::Lines(_)) {
                l.part.old = Old::Lines(before_parts(&was, union, &[&l.part]));
            }
            if !same {
                l.part.mixed = true;
                push(&mut l.part.others, ReviewWriter::You);
                push(&mut l.part.also, op);
                if l.part.after.is_none() {
                    l.part.after = Some(own(&was, r.start, r.end).collect());
                }
            }
        }
        self.now = after.clone();
    }

    /// An undo taken back.  With nothing changed since, the parts are as they were before it.
    fn take_back(&mut self, of: OpId, edits: &[(LineRange, LineRange)], after: &Content) {
        let exact = self
            .undone
            .iter()
            .rposition(|b| b.undo == of && b.text == *after && b.changes == self.changes);
        if let Some(at) = exact {
            let before = self.undone.remove(at);
            self.now = before.text;
            self.live = before.live;
            self.mode = before.mode;
            return;
        }
        let reopen = |l: &mut Live, hit: bool| {
            if matches!(&l.part.state, PartState::Undone { operation, .. } if *operation == of) {
                // rule 10: what changed these lines since makes it mixed
                l.part.mixed = l.part.mixed || l.hidden;
                l.part.state = PartState::Open;
                l.hidden = false;
            } else if hit && !l.part.open() {
                l.hidden = true;
            }
        };
        if let Some(l) = self.mode.as_mut() {
            reopen(l, edits.iter().any(|(a, _)| *a == MODE));
        }
        let edits: Vec<(LineRange, LineRange)> =
            edits.iter().filter(|(a, _)| *a != MODE).copied().collect();
        for l in &mut self.live {
            let (now, hit) = moved(l.part.now, &edits);
            l.part.now = now;
            reopen(l, hit);
        }
        self.now = after.clone();
    }

    /// A Keep of LINES, also in what an exact take-back brings back.
    fn keep(&mut self, op: OpId, lines: &[LineRange]) {
        let kept = |l: &mut Live| {
            let named = match l.part.now == MODE {
                true => lines.contains(&MODE),
                false => lines.iter().any(|r| *r != MODE && hits(l.part.now, *r)),
            };
            if l.part.open() && named {
                l.part.state = PartState::Kept { keep: op };
                l.part.mixed = false;
                l.part.after = None;
                l.part.others.clear();
                l.part.also.clear();
            }
        };
        self.live.iter_mut().chain(&mut self.mode).for_each(kept);
        for before in &mut self.undone {
            before
                .live
                .iter_mut()
                .chain(&mut before.mode)
                .for_each(kept);
        }
    }

    fn change(&mut self, c: &Change, chosen: bool) {
        if let Some(mode) = c.mode {
            self.change_mode(c, chosen, mode);
        }
        if c.after == self.now {
            return;
        }
        self.changes += 1;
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
            Old::Lines(_) | Old::Mode { .. } => None,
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
        let by_lines = |at: u32, by: i64| u32::try_from(i64::from(at) + by).unwrap_or(0);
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
                start: by_lines(g.start, before),
                end: by_lines(g.end, before + inside),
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
                Old::Lines(_) | Old::Mode { .. } => None,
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
            let mut l = l.clone();
            let (now, changed) = moved(l.part.now, hunks);
            l.part.now = now;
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
    let entries = joined_over_gaps(entries, chosen);
    let mine = entries
        .iter()
        .filter(|(_, mine)| *mine)
        .filter_map(|(e, _)| match e {
            Entry::Change(c) => Some(&c.writers),
            _ => None,
        })
        .flatten()
        .filter_map(|w| match w {
            ReviewWriter::Agent { session, .. } => Some(session.clone()),
            _ => None,
        })
        .collect();
    let mut walk = Walk {
        now: initial.clone(),
        live: Vec::new(),
        mode: None,
        mine,
        undone: Vec::new(),
        changes: 0,
    };
    for (entry, mine) in entries {
        match entry {
            Entry::Change(c) => walk.change(&c, mine),
            Entry::Keep { op, lines } => walk.keep(op, &lines),
            Entry::Undo {
                op,
                edits,
                after,
                of_agent,
                session,
            } => walk.undo(op, &session, &edits, &after, of_agent.as_deref()),
            Entry::TakeBack {
                of, edits, after, ..
            } => walk.take_back(of, &edits, &after),
        }
    }
    Parts {
        now: walk.now,
        parts: walk
            .live
            .into_iter()
            .chain(walk.mode)
            .filter(|l| !l.hidden)
            .map(|l| l.part)
            .collect(),
    }
}

/// What an undo of the TAKEN parts writes over NOW: the file then, and the lines before and after of each (rule 9).
/// None when a part has no state to go back to.
pub fn undone(now: &Content, taken: &[&Part]) -> Option<(Content, Vec<(LineRange, LineRange)>)> {
    // the permissions are no line: their edit stands beside the lines'
    let mode: Vec<(LineRange, LineRange)> = taken
        .iter()
        .filter(|p| p.now == MODE)
        .map(|_| (MODE, MODE))
        .collect();
    let mut taken: Vec<&&Part> = taken.iter().filter(|p| p.now != MODE).collect();
    if taken.is_empty() {
        return Some((now.clone(), mode));
    }
    taken.sort_by_key(|p| (p.now.start, p.now.end));
    if let Some(Old::File(old)) = taken
        .iter()
        .map(|p| &p.old)
        .find(|o| matches!(o, Old::File(_)))
    {
        if matches!(old, Content::Unknown | Content::Secret(_)) {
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
        return Some((old.clone(), [vec![edit], mode].concat()));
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
    edits.extend(mode);
    Some((joined(&out), edits))
}

#[cfg(test)]
mod tests;
