//! The merge: `transform` moves the ops of one version to the positions they have in another, and `locate` says where
//! chars are at a version.
//!
//! A merge starts at the most recent version `v` that splits the events of both versions (`Graph::window`), with the text
//! there as one run. Phase 1 applies the events both versions share, then those of `from` only, and gives no output: the
//! effect text is then `from`'s text. Phase 2 applies the events of `to` only, and returns each op at its effect
//! position. To apply an event, the prepare version is first moved to the event's parents: the events it holds that the
//! parents lack are retreated (newest first), and the events the parents hold that it lacks are advanced (oldest first),
//! both over all ancestors, not over frontiers. A history with no concurrency is returned without a state.

use std::collections::{BTreeMap, BTreeSet};

use super::graph::{CharId, Frontier, Graph, Lv, Tie};
use super::state::{BASE_SPAN, Cid, Pieces, Prep, Spans, State};

/// An op moved to the position it has in the effect version (the text of `from` plus the ops before it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XfOp {
    /// The chars of the event that has local version `lv`, `len` of them, inserted at `pos`.
    Ins { pos: usize, lv: Lv, len: usize },
    /// `len` chars deleted at `pos`, by the event that has local version `lv` (its first one). A delete of a char that
    /// is gone already gives no op.
    Del { pos: usize, len: usize, lv: Lv },
}

/// Where a char is at a version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loc {
    /// In the text, at this position.
    At(usize),
    /// Deleted; this is the position where it would stand (the text length before it).
    Deleted(usize),
    /// Not in this version (the event that made it is not an ancestor).
    Absent,
}

/// What a merge did (for the tests and the benches).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// How many states were built (0 for a history with no concurrency).
    pub states: u64,
    /// How many events were applied to the state.
    pub applied: u64,
    /// How many retreats and advances of one event the merge made, to move the prepare version between events.
    pub moved: u64,
}

fn beyond() -> villa::Error {
    villa::Error::invalid("an op is at a position beyond the text")
}

fn wrong_len() -> villa::Error {
    villa::Error::invalid(
        "the length of the text at the start version is not the one given, or is 2^32 chars or more",
    )
}

fn broken(what: &str) -> villa::Error {
    villa::Error::internal(format!("the merge is inconsistent: {what}"))
}

/// What a merge needs of its state. [`State`] is the state; the tests also run the old state through the walk.
pub(super) trait MergeState: Sized {
    fn start(base: bool) -> villa::Result<Self>;
    fn insert(
        &mut self,
        p: u64,
        first: Cid,
        len: u64,
        tie: &dyn Fn(Cid) -> Tie,
    ) -> villa::Result<u64>;
    fn delete(&mut self, p: u64, n: u64) -> villa::Result<(Pieces, Spans)>;
    fn update(
        &mut self,
        c: Cid,
        len: u64,
        f: &dyn Fn(Prep) -> villa::Result<Prep>,
    ) -> villa::Result<()>;
    fn eff_len(&self) -> u64;
    fn base_end(&self) -> u64;
}

impl MergeState for State {
    fn start(base: bool) -> villa::Result<Self> {
        State::new(base)
    }
    fn insert(
        &mut self,
        p: u64,
        first: Cid,
        len: u64,
        tie: &dyn Fn(Cid) -> Tie,
    ) -> villa::Result<u64> {
        State::insert(self, p, first, len, tie)
    }
    fn delete(&mut self, p: u64, n: u64) -> villa::Result<(Pieces, Spans)> {
        State::delete(self, p, n)
    }
    fn update(
        &mut self,
        c: Cid,
        len: u64,
        f: &dyn Fn(Prep) -> villa::Result<Prep>,
    ) -> villa::Result<()> {
        State::update(self, c, len, f)
    }
    fn eff_len(&self) -> u64 {
        State::eff_len(self)
    }
    fn base_end(&self) -> u64 {
        State::base_end(self)
    }
}

struct Merge<'g, S> {
    g: &'g Graph,
    st: S,
    /// The prepare version, as nodes.
    vp: Vec<usize>,
    /// The chars each applied delete removed (a run-length list; local to this merge).
    targets: BTreeMap<usize, Vec<(Cid, u64)>>,
    out: Vec<XfOp>,
    applied: u64,
    moved: u64,
}

impl<'g, S: MergeState> Merge<'g, S> {
    /// A merge that starts at the version `v`.
    fn new(g: &'g Graph, v: &[usize]) -> villa::Result<Merge<'g, S>> {
        Ok(Merge {
            g,
            st: S::start(!v.is_empty())?,
            vp: v.to_vec(),
            targets: BTreeMap::new(),
            out: Vec::new(),
            applied: 0,
            moved: 0,
        })
    }

    /// Applies the events of `set` (ascending nodes), down one branch at a time.
    fn apply_set(&mut self, set: &[usize], emit: bool) -> villa::Result<()> {
        for n in self.g.branch_order(set) {
            self.apply(n, emit)?;
        }
        Ok(())
    }

    fn apply(&mut self, n: usize, emit: bool) -> villa::Result<()> {
        let g = self.g;
        let node = &g.nodes[n];
        let (retreat, advance) = g.diff(&self.vp, &node.pidx);
        self.moved += (retreat.len() + advance.len()) as u64;
        for m in retreat {
            self.retreat(m)?;
        }
        for m in advance.into_iter().rev() {
            self.advance(m)?;
        }
        self.vp = vec![n];
        self.applied += 1;
        let first = BASE_SPAN + u64::from(node.first.0);
        let len = u64::from(node.len);
        if node.ins {
            let tie = |cid: Cid| g.tie(Lv((cid - BASE_SPAN) as u32));
            let pos = self.st.insert(node.pos as u64, first, len, &tie)?;
            if emit {
                self.out.push(XfOp::Ins {
                    pos: pos as usize,
                    lv: node.first,
                    len: node.len as usize,
                });
            }
        } else {
            let (pieces, dels) = self.st.delete(node.pos as u64, len)?;
            self.targets.insert(n, pieces);
            if emit {
                for (pos, len) in dels {
                    self.out.push(XfOp::Del {
                        pos: pos as usize,
                        len: len as usize,
                        lv: node.first,
                    });
                }
            }
        }
        Ok(())
    }

    /// Takes event `m` out of the prepare version.
    fn retreat(&mut self, m: usize) -> villa::Result<()> {
        let g = self.g;
        let node = &g.nodes[m];
        if node.ins {
            let first = BASE_SPAN + u64::from(node.first.0);
            self.st.update(first, u64::from(node.len), &|p| match p {
                Prep::Ins => Ok(Prep::NotYet),
                _ => Err(broken("a retreated insert was not in the prepare version")),
            })
        } else {
            let pieces = self
                .targets
                .get(&m)
                .ok_or_else(|| broken("a delete has no targets"))?
                .clone();
            for (c, l) in pieces {
                self.st.update(c, l, &|p| match p {
                    Prep::Del(1) => Ok(Prep::Ins),
                    Prep::Del(k) if k > 1 => Ok(Prep::Del(k - 1)),
                    _ => Err(broken("a retreated delete had not deleted its char")),
                })?;
            }
            Ok(())
        }
    }

    /// Puts event `m` into the prepare version.
    fn advance(&mut self, m: usize) -> villa::Result<()> {
        let g = self.g;
        let node = &g.nodes[m];
        if node.ins {
            let first = BASE_SPAN + u64::from(node.first.0);
            self.st.update(first, u64::from(node.len), &|p| match p {
                Prep::NotYet => Ok(Prep::Ins),
                _ => Err(broken(
                    "an advanced insert was already in the prepare version",
                )),
            })
        } else {
            let pieces = self
                .targets
                .get(&m)
                .ok_or_else(|| broken("a delete has no targets"))?
                .clone();
            for (c, l) in pieces {
                self.st.update(c, l, &|p| match p {
                    Prep::Ins => Ok(Prep::Del(1)),
                    Prep::Del(k) => k.checked_add(1).map(Prep::Del).ok_or_else(|| {
                        villa::Error::invalid(
                            "a char is deleted by more than 65,535 events at once",
                        )
                    }),
                    Prep::NotYet => {
                        Err(broken("an advanced delete found its char not yet inserted"))
                    }
                })?;
            }
            Ok(())
        }
    }
}

impl Graph {
    /// Whether `only_b`, in order, is a chain of events that starts at the version `a` (nodes) and has no concurrency.
    fn is_chain(&self, only_b: &[usize], a: &[usize]) -> bool {
        let mut prev: Option<usize> = None;
        for &n in only_b {
            let p = self.nodes[n].pidx.as_slice();
            let ok = match prev {
                None => p == a,
                Some(q) => p == [q],
            };
            if !ok {
                return false;
            }
            prev = Some(n);
        }
        true
    }

    /// The ops of `to` that `from` lacks, as they apply to the text of `from`, which has `from_len` chars (the caller
    /// has the text). A history with no concurrency is returned as it is (no state). An op at a position beyond the
    /// text, a `from_len` that is not the length of the text at `from` or is 2^32 or more where the merge needs the
    /// start text, and a graph that holds more than the limits (a char deleted by 65,536 events at once), are errors.
    pub fn transform(
        &self,
        from: &Frontier,
        to: &Frontier,
        from_len: usize,
    ) -> villa::Result<Vec<XfOp>> {
        self.transform_with_stats(from, to, from_len)
            .map(|(ops, _)| ops)
    }

    /// `transform`, and what it did.
    pub fn transform_with_stats(
        &self,
        from: &Frontier,
        to: &Frontier,
        from_len: usize,
    ) -> villa::Result<(Vec<XfOp>, Stats)> {
        self.merge_on::<State>(from, to, from_len)
            .map(|(ops, stats, _)| (ops, stats))
    }

    /// The merge of `transform`, on a state of type `S`, which it also returns (none for a history with no
    /// concurrency).
    pub(super) fn merge_on<S: MergeState>(
        &self,
        from: &Frontier,
        to: &Frontier,
        from_len: usize,
    ) -> villa::Result<(Vec<XfOp>, Stats, Option<S>)> {
        let a = self.nodes_of(from)?;
        let b = self.nodes_of(to)?;
        let w = self.window(&a, &b, &BTreeSet::new())?;
        if w.only_b.is_empty() {
            return Ok((Vec::new(), Stats::default(), None));
        }
        if w.only_a.is_empty() && self.is_chain(&w.only_b, &a) {
            let mut len = from_len;
            let mut ops = Vec::with_capacity(w.only_b.len());
            for &n in &w.only_b {
                let node = &self.nodes[n];
                let count = node.len as usize;
                if node.ins {
                    if node.pos > len {
                        return Err(beyond());
                    }
                    len += count;
                    ops.push(XfOp::Ins {
                        pos: node.pos,
                        lv: node.first,
                        len: count,
                    });
                } else {
                    if node.pos.checked_add(count).is_none_or(|end| end > len) {
                        return Err(beyond());
                    }
                    len -= count;
                    ops.push(XfOp::Del {
                        pos: node.pos,
                        len: count,
                        lv: node.first,
                    });
                }
            }
            return Ok((ops, Stats::default(), None));
        }
        let mut m = Merge::<S>::new(self, &w.v)?;
        m.apply_set(&w.shared, false)?;
        m.apply_set(&w.only_a, false)?;
        // The start text is a placeholder of BASE_SPAN chars. Its real length is what `from_len` leaves after the
        // ops of phase 1; an op of either phase that named a char at or past it was at a position beyond the text.
        let eff = m.st.eff_len();
        let base_len = if w.v.is_empty() {
            if eff != from_len as u64 {
                return Err(wrong_len());
            }
            0
        } else {
            let real = (from_len as u64 + BASE_SPAN).checked_sub(eff);
            match real {
                Some(b) if b < BASE_SPAN => b,
                _ => return Err(wrong_len()),
            }
        };
        m.apply_set(&w.only_b, true)?;
        if m.st.base_end() > base_len {
            return Err(beyond());
        }
        let stats = Stats {
            states: 1,
            applied: m.applied,
            moved: m.moved,
        };
        Ok((m.out, stats, Some(m.st)))
    }

    /// Where each char is in the text at `at`. The merge starts before the events of the chars, runs over all the
    /// ancestors of `at`, and reads each char from its run. A char of a delete event is an error (it has none).
    pub fn locate(&self, ids: &[CharId], at: &Frontier) -> villa::Result<Vec<Loc>> {
        let a = self.nodes_of(at)?;
        let mut nodes: Vec<Option<usize>> = Vec::with_capacity(ids.len());
        for id in ids {
            let n = self.node_by_id(id.writer, id.seq);
            if let Some(n) = n {
                let node = &self.nodes[n];
                if !node.ins || id.off >= node.len {
                    return Err(villa::Error::invalid(
                        "a char id names no char of an insert",
                    ));
                }
            }
            nodes.push(n);
        }
        let mut b: Vec<usize> = nodes.iter().flatten().copied().collect();
        b.sort_unstable();
        b.dedup();
        let forbid: BTreeSet<usize> = b.iter().copied().collect();
        let w = self.window(&a, &b, &forbid)?;
        let mut m = Merge::<State>::new(self, &w.v)?;
        m.apply_set(&w.shared, false)?;
        m.apply_set(&w.only_a, false)?;
        let mut out = Vec::with_capacity(ids.len());
        for (id, n) in ids.iter().zip(nodes) {
            let loc = match n {
                Some(n) if w.only_b.binary_search(&n).is_err() => {
                    let cid = BASE_SPAN + u64::from(self.nodes[n].first.0) + u64::from(id.off);
                    match m.st.locate(cid)? {
                        Some((true, pos)) => Loc::At(pos as usize),
                        Some((false, pos)) => Loc::Deleted(pos as usize),
                        None => Loc::Absent,
                    }
                }
                _ => Loc::Absent,
            };
            out.push(loc);
        }
        Ok(out)
    }
}
