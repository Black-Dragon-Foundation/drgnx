//! The internal state of one merge: the chars that exist, in document order, as runs on the merge tree (`tree.rs`).
//!
//! A run is a stretch of chars made by one insert (or one piece of it, or a piece of the start text). Each char has a
//! merge-local id (`Cid`): char `i` of the start text is `Cid(i)` (a placeholder range, never read char by char: the
//! start text is one run of 2^32 chars), and the char of the local version `lv` is `Cid(2^32 + lv)`. So every char has
//! a unique id, with a total order, also the chars of the start text.
//!
//! Each run has two flags: `prep`, the state in the prepare version (`NotYet`, `Ins`, or `Del(k)`: deleted by k events
//! of that version), and `eff`, whether the char is in the text of the effect version (inserted, and never deleted by an
//! applied event). The sums of a subtree are its prep chars and its eff chars, so a position in either space is found in
//! O(log n).
//!
//! The id index (`ids`, the paper's section 3.4) maps the first `Cid` of each run to the run's handle in the tree. A
//! char is found by its id (floor entry); its position comes from the path of its run to the root, and the order of two
//! chars from the first node that holds both.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use super::graph::Tie;
use super::tree::{RunId, RunTree};

/// A merge-local char id.
pub(crate) type Cid = u64;

/// Pieces of chars as `(first id, length)`.
pub(crate) type Pieces = Vec<(Cid, u64)>;

/// Spans of the effect text as `(position, length)`.
pub(crate) type Spans = Vec<(u64, u64)>;

/// The chars of the start text are `Cid(0)` up to this; the char of `lv` is `Cid(BASE_SPAN + lv)`.
pub(crate) const BASE_SPAN: u64 = 1 << 32;

/// A char's state in the prepare version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Prep {
    NotYet,
    Ins,
    /// Deleted by this many events of the prepare version (1 or more).
    Del(u16),
}

#[derive(Clone, Debug)]
pub(crate) struct Run {
    pub first: Cid,
    pub len: u64,
    /// The char before the first char when it was typed (none: the start of the document).
    pub origin_left: Option<Cid>,
    /// The first char after it, at that time, that was in the document (none: the end). All chars of the run share it.
    pub origin_right: Option<Cid>,
    pub prep: Prep,
    pub eff: bool,
}

impl Run {
    /// Cuts this run at char `at` (0 < at < len): this keeps the first part, and the rest is returned. The
    /// origin_left of the rest is the last char of the first part, and both keep the origin_right.
    fn split_off(&mut self, at: u64) -> Run {
        let rest = Run {
            first: self.first + at,
            len: self.len - at,
            origin_left: Some(self.first + at - 1),
            origin_right: self.origin_right,
            prep: self.prep,
            eff: self.eff,
        };
        self.len = at;
        rest
    }
}

/// A place in the document, to order two chars.
#[derive(Clone, Copy)]
enum Spot {
    Start,
    /// A run, and an offset in it.
    At(RunId, u64),
    End,
}

fn beyond() -> villa::Error {
    villa::Error::invalid("a position is beyond the text")
}

pub(super) fn broken(what: &str) -> villa::Error {
    villa::Error::internal(format!("the merge state is inconsistent: {what}"))
}

/// The state of one merge. A local value of one `transform` or `locate` call.
pub(crate) struct State {
    tree: RunTree,
    /// the run that starts with each `Cid`
    ids: BTreeMap<Cid, RunId>,
    /// One more than the largest char of the start text that an op named (the char an insert goes after, or a char a
    /// delete removed). The start text is a placeholder longer than the real one, so the caller checks this against
    /// the real length: an op that names a char at or past it was at a position beyond the text.
    base_end: u64,
}

impl State {
    /// A state that starts with the start text: one run of `BASE_SPAN` chars. With `base` false (the start of time) the
    /// text is empty and has no run.
    pub fn new(base: bool) -> villa::Result<State> {
        let mut s = State {
            tree: RunTree::default(),
            ids: BTreeMap::new(),
            base_end: 0,
        };
        if base {
            let run = Run {
                first: 0,
                len: BASE_SPAN,
                origin_left: None,
                origin_right: None,
                prep: Prep::Ins,
                eff: true,
            };
            s.add(None, run)?;
        }
        Ok(s)
    }

    pub(super) fn prep_len(&self) -> u64 {
        self.tree.total().0
    }

    /// The length of the effect text.
    pub fn eff_len(&self) -> u64 {
        self.tree.total().1
    }

    /// See `base_end`.
    pub fn base_end(&self) -> u64 {
        self.base_end
    }

    /// Where a char stands in the document. A char that the merge does not know counts as the start.
    fn spot(&self, cid: Cid) -> Spot {
        match self.ids.range(..=cid).next_back() {
            Some((first, &id)) => Spot::At(id, cid - first),
            None => Spot::Start,
        }
    }

    /// The spot of an `origin_left`: none is before every char.
    fn spot_left(&self, c: Option<Cid>) -> Spot {
        c.map_or(Spot::Start, |c| self.spot(c))
    }

    /// The spot of an `origin_right`: none is after every char.
    fn spot_right(&self, c: Option<Cid>) -> Spot {
        c.map_or(Spot::End, |c| self.spot(c))
    }

    /// The order of two spots: by their runs in the tree, then by the offset in one run.
    fn order(&self, a: Spot, b: Spot) -> villa::Result<Ordering> {
        Ok(match (a, b) {
            (Spot::At(x, i), Spot::At(y, j)) => self.tree.cmp(x, y)?.then(i.cmp(&j)),
            (Spot::Start, Spot::Start) | (Spot::End, Spot::End) => Ordering::Equal,
            (Spot::Start, _) | (_, Spot::End) => Ordering::Less,
            (Spot::End, _) | (_, Spot::Start) => Ordering::Greater,
        })
    }

    /// Puts `run` after the run `prev` (none: at the start), and keeps the index.
    fn add(&mut self, prev: Option<RunId>, run: Run) -> villa::Result<RunId> {
        let first = run.first;
        let id = self.tree.insert_after(prev, run)?;
        self.ids.insert(first, id);
        Ok(id)
    }

    /// Cuts the run `id` at char `at` (0 < at < len), and gives the handle of the second part.
    fn split(&mut self, id: RunId, at: u64) -> villa::Result<RunId> {
        let mut head = self.tree.run(id).clone();
        let rest = head.split_off(at);
        self.tree.change(id, |run| *run = head);
        self.add(Some(id), rest)
    }

    /// The run that holds the char `c`, with its first char.
    fn holder(&self, c: Cid) -> Option<(Cid, RunId)> {
        let (&first, &id) = self.ids.range(..=c).next_back()?;
        (c < first + self.tree.run(id).len).then_some((first, id))
    }

    /// The paper's YjsMod: where the new run goes among the `NotYet` runs from `at` (the run after `prev`), which stand
    /// between its `origin_left` `l` and its `origin_right` `r`, all of them concurrent with it. Gives the run to insert
    /// after (none: at the start). The walk ends at the first run that decides the place, so it does not read the runs
    /// after it. The runs are read by the origins of their first char.
    /// - Different origin_left: if it is before `l`, stop (the run hangs off an earlier char: the new run goes before it);
    ///   else go on.
    /// - Same origin_left and same origin_right: the smaller `(writer, seq)` goes first. If the new run is smaller, stop;
    ///   else it goes after this one (the saved point is dropped).
    /// - Same origin_left and a different origin_right: if the other's origin_right is before `r`, save this point, if
    ///   none is saved (the new run may have to go before the runs we pass); else drop it.
    ///
    /// At the end the point is the saved one, if there is one, else where the walk stopped.
    fn place(
        &self,
        mut prev: Option<RunId>,
        mut at: Option<RunId>,
        l: Option<Cid>,
        r: Option<Cid>,
        first: Cid,
        tie: &dyn Fn(Cid) -> Tie,
    ) -> villa::Result<Option<RunId>> {
        let (lp, rp, me) = (self.spot_left(l), self.spot_right(r), tie(first));
        let mut saved = None;
        while let Some(id) = at {
            let o = self.tree.run(id);
            if o.prep != Prep::NotYet {
                break;
            }
            if o.origin_left == l {
                if o.origin_right == r {
                    if me < tie(o.first) {
                        break;
                    }
                    saved = None;
                } else if self.order(self.spot_right(o.origin_right), rp)? == Ordering::Less {
                    saved.get_or_insert(prev);
                } else {
                    saved = None;
                }
            } else if self.order(self.spot_left(o.origin_left), lp)? == Ordering::Less {
                break;
            }
            prev = Some(id);
            at = self.tree.next(id)?;
        }
        Ok(saved.unwrap_or(prev))
    }

    /// Inserts a run of `len` chars with ids from `first` at prepare position `p`. Returns the position of the run in the
    /// effect text. The run's `origin_left` is the char before `p` (in the prepare version), its `origin_right` the first
    /// char after that is not `NotYet`; the runs between (all `NotYet`) were typed concurrently, and `place` orders the
    /// new run among them.
    pub fn insert(
        &mut self,
        p: u64,
        first: Cid,
        len: u64,
        tie: &dyn Fn(Cid) -> Tie,
    ) -> villa::Result<u64> {
        if p > self.prep_len() {
            return Err(beyond());
        }
        // the run that holds the char before `p`, and that char; the run is cut when `p` is inside it
        let (prev, l) = if p == 0 {
            (None, None)
        } else {
            let (id, off) = self
                .tree
                .at_prep(p - 1)
                .ok_or_else(|| broken("no run holds the char before the position"))?;
            let run = self.tree.run(id);
            let (l, inside) = (run.first + off, off + 1 < run.len);
            if inside {
                self.split(id, off + 1)?;
            }
            (Some(id), Some(l))
        };
        let at = match prev {
            Some(id) => self.tree.next(id)?,
            None => self.tree.first(),
        };
        let r = match at {
            Some(at) => self.tree.made_from(at)?,
            None => None,
        }
        .map(|id| self.tree.run(id).first);
        let after = self.place(prev, at, l, r, first, tie)?;
        let id = self.add(
            after,
            Run {
                first,
                len,
                origin_left: l,
                origin_right: r,
                prep: Prep::Ins,
                eff: true,
            },
        )?;
        if let Some(l) = l.filter(|l| *l < BASE_SPAN) {
            self.base_end = self.base_end.max(l + 1);
        }
        Ok(self.tree.before(id).1)
    }

    /// Deletes `n` chars from prepare position `p`: each char that is `Ins` in the prepare version becomes `Del(1)`.
    /// Returns the pieces it deleted (the delete's targets, as ids) and the deletes in the effect text, as `(pos, len)`
    /// in the order to apply them (a char that an applied event deleted before gives none).
    pub fn delete(&mut self, p: u64, n: u64) -> villa::Result<(Pieces, Spans)> {
        if p.checked_add(n).is_none_or(|end| end > self.prep_len()) {
            return Err(beyond());
        }
        let mut targets = Vec::new();
        let mut out: Vec<(u64, u64)> = Vec::new();
        if n == 0 {
            return Ok((targets, out));
        }
        let (mut id, mut off) = self
            .tree
            .at_prep(p)
            .ok_or_else(|| broken("no run holds the first char of a delete"))?;
        let mut remaining = n;
        loop {
            if self.tree.run(id).prep == Prep::Ins {
                if off > 0 {
                    id = self.split(id, off)?;
                    off = 0;
                }
                let len = self.tree.run(id).len;
                let take = remaining.min(len);
                if take < len {
                    self.split(id, take)?;
                }
                let (first, eff) = (self.tree.run(id).first, self.tree.run(id).eff);
                let pos = self.tree.before(id).1;
                self.tree.change(id, |run| {
                    run.prep = Prep::Del(1);
                    run.eff = false;
                });
                if eff {
                    match out.last_mut() {
                        Some(last) if last.0 == pos => last.1 += take,
                        _ => out.push((pos, take)),
                    }
                }
                targets.push((first, take));
                remaining -= take;
            }
            if remaining == 0 {
                break;
            }
            id = self
                .tree
                .next(id)?
                .ok_or_else(|| broken("a delete runs past the end"))?;
        }
        for (c, l) in &targets {
            if *c < BASE_SPAN {
                self.base_end = self.base_end.max(c + l);
            }
        }
        Ok((targets, out))
    }

    /// Changes the `prep` state of the chars `[c, c + len)` with `f` (a retreat or an advance of one event). The range
    /// is a union of whole runs, but a run is cut when it is not.
    pub fn update(
        &mut self,
        mut c: Cid,
        len: u64,
        f: &dyn Fn(Prep) -> villa::Result<Prep>,
    ) -> villa::Result<()> {
        let end = c + len;
        while c < end {
            let (first, mut id) = self
                .holder(c)
                .ok_or_else(|| broken("a char is not in the index"))?;
            let chunk_end = end.min(first + self.tree.run(id).len);
            let prep = f(self.tree.run(id).prep)?;
            if c > first {
                id = self.split(id, c - first)?;
            }
            if chunk_end - c < self.tree.run(id).len {
                self.split(id, chunk_end - c)?;
            }
            self.tree.change(id, |run| run.prep = prep);
            c = chunk_end;
        }
        Ok(())
    }

    /// Where a char is in the effect text: `Some((true, pos))` when it is there, `Some((false, pos))` when it was
    /// deleted (`pos` is where it stood), `None` when the merge never saw it.
    pub fn locate(&self, cid: Cid) -> Option<(bool, u64)> {
        let (first, id) = self.holder(cid)?;
        let before = self.tree.before(id).1;
        Some(if self.tree.run(id).eff {
            (true, before + (cid - first))
        } else {
            (false, before)
        })
    }

    /// The broken rule of the state's tree, if one.
    #[cfg(test)]
    pub(super) fn audit(&self) -> Result<(), String> {
        self.tree.audit()
    }

    /// Each run in document order: its first char, its chars and its two states.
    #[cfg(test)]
    pub(super) fn runs(&self) -> villa::Result<Vec<(Cid, u64, Prep, bool)>> {
        let mut out = Vec::new();
        let mut at = self.tree.first();
        while let Some(id) = at {
            let r = self.tree.run(id);
            out.push((r.first, r.len, r.prep, r.eff));
            at = self.tree.next(id)?;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The chars that each writer types.
    const N: u64 = 400;
    /// The first char of the writer with the smaller key, and of the writer with the larger key.
    const SMALL: Cid = BASE_SPAN;
    const LARGE: Cid = BASE_SPAN + N;

    fn tie(c: Cid) -> Tie {
        let writer = if c < LARGE { 1 } else { 2 };
        (vefr::WriterKey([writer; 16]), c, 0)
    }

    /// One writer types forward at position 500, and then the other one types at the same place, not knowing it.
    /// Gives the runs that the second writer's inserts visited, and where the first char of each writer stands.
    fn typed_at_one_place(first: Cid, second: Cid) -> (u64, [u64; 2]) {
        let mut s = State::new(true).expect("a state");
        for k in 0..N {
            s.insert(500 + k, first + k, 1, &tie).expect("an insert");
        }
        s.update(first, N, &|_| Ok(Prep::NotYet))
            .expect("a retreat");
        let before = s.tree.visited();
        for k in 0..N {
            s.insert(500 + k, second + k, 1, &tie).expect("an insert");
        }
        let visited = s.tree.visited() - before;
        assert_eq!(s.audit(), Ok(()));
        let at = |c| s.locate(c).expect("the char is there").1;
        (visited, [at(SMALL), at(LARGE)])
    }

    #[test]
    fn an_insert_does_not_walk_the_runs_of_the_other_writer() {
        for (first, second) in [(LARGE, SMALL), (SMALL, LARGE)] {
            let (visited, at) = typed_at_one_place(first, second);
            // the smaller writer goes first, whoever typed first
            assert_eq!(at, [500, 500 + N]);
            assert!(
                visited <= 4 * N,
                "{N} inserts after {N} concurrent ones visited {visited} runs"
            );
        }
    }
}
