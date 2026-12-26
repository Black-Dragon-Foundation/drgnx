//! The merge state on the merge tree against the state on the old tree: the same random inserts, deletes, changes of
//! the prepare version and lookups give the same results.
//!
//! test-pattern: property (P). The model is the old state.

use std::cell::Cell;

use proptest::prelude::*;
use vefr::WriterKey;

use super::graph::{Frontier, Graph, ListOp, Tie};
use super::old_state;
use super::state::{BASE_SPAN, Cid, Pieces, Prep, Spans, State};
use super::walk::{MergeState, XfOp};

#[derive(Clone, Debug)]
enum Op {
    /// Where (a share of the prepare text) and how many chars.
    Insert(f64, u64),
    Delete(f64, u64),
    /// Which insert, which of its chars and how many: each goes into the prepare version or out of it.
    Change(f64, f64, u64),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        5 => (0.0f64..=1.0, 1u64..6).prop_map(|(at, len)| Op::Insert(at, len)),
        3 => (0.0f64..1.0, 1u64..12).prop_map(|(at, n)| Op::Delete(at, n)),
        3 => (0.0f64..1.0, 0.0f64..1.0, 1u64..6).prop_map(|(which, at, n)| Op::Change(which, at, n)),
    ]
}

/// Concurrent chars at one place are ordered by a writer that the id gives.
fn tie(c: Cid) -> Tie {
    (WriterKey([(c % 3) as u8; 16]), c, 0)
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn the_merge_tree_and_the_old_tree_give_the_same_results(
        base in any::<bool>(),
        ops in proptest::collection::vec(op(), 1..200),
    ) {
        let mut new = State::new(base).expect("a state");
        let mut old = old_state::State::new(base, old_state::STEP);
        let mut inserts: Vec<(Cid, u64)> = Vec::new();
        let mut next = BASE_SPAN;
        for o in &ops {
            let prep = new.prep_len();
            prop_assert_eq!(prep, old.prep_len());
            // the start text is one run of 2^32 chars: places are taken near its start, where the small ones are
            let near = if base { prep.min(64) } else { prep };
            match *o {
                Op::Insert(at, len) => {
                    let p = (at * near as f64) as u64;
                    let a = new.insert(p, next, len, &tie).map_err(|e| e.kind());
                    let b = old.insert(p, next, len, &tie).map_err(|e| e.kind());
                    prop_assert_eq!(a, b, "insert at {}", p);
                    inserts.push((next, len));
                    next += len;
                }
                Op::Delete(at, n) => {
                    let p = (at * near as f64) as u64;
                    let n = n.min(prep - p);
                    let a = new.delete(p, n).map_err(|e| e.kind());
                    let b = old.delete(p, n).map_err(|e| e.kind());
                    prop_assert_eq!(a, b, "delete of {} at {}", n, p);
                }
                Op::Change(which, at, n) => {
                    if inserts.is_empty() {
                        continue;
                    }
                    let (first, len) = inserts[(which * inserts.len() as f64) as usize % inserts.len()];
                    let off = (at * len as f64) as u64 % len;
                    let (c, n) = (first + off, n.min(len - off));
                    let a = new.update(c, n, &|p| {
                        Ok(match p {
                            Prep::NotYet => Prep::Ins,
                            Prep::Ins => Prep::NotYet,
                            Prep::Del(1) => Prep::Ins,
                            Prep::Del(k) => Prep::Del(k - 1),
                        })
                    });
                    let b = old.update(c, n, &|p| {
                        Ok(match p {
                            old_state::Prep::NotYet => old_state::Prep::Ins,
                            old_state::Prep::Ins => old_state::Prep::NotYet,
                            old_state::Prep::Del(1) => old_state::Prep::Ins,
                            old_state::Prep::Del(k) => old_state::Prep::Del(k - 1),
                        })
                    });
                    prop_assert_eq!(a.map_err(|e| e.kind()), b.map_err(|e| e.kind()));
                }
            }
            prop_assert_eq!(new.eff_len(), old.eff_len());
            prop_assert_eq!(new.base_end(), old.base_end());
        }
        let base_chars = if base { 0..64 } else { 0..0 };
        for c in base_chars.chain(BASE_SPAN..next + 2) {
            prop_assert_eq!(new.locate(c).expect("locate"), old.locate(c), "where char {} is", c);
        }
        // a key step of 2^20 does not use up a gap in so few inserts
        prop_assert!(old.respreads <= ops.len() as u64);
    }
}

// The same random graphs through the walk on the new state and on the old one.

#[derive(Default)]
struct Seen {
    deletes_of_two: Cell<u64>,
    advanced_deletes: Cell<u64>,
    retreated_deletes: Cell<u64>,
}

/// The new state, which records what the walk does to the deletes.
struct Watched {
    st: State,
    seen: Seen,
}

impl MergeState for Watched {
    fn start(base: bool) -> villa::Result<Self> {
        Ok(Watched {
            st: State::new(base)?,
            seen: Seen::default(),
        })
    }
    fn insert(
        &mut self,
        p: u64,
        first: Cid,
        len: u64,
        tie: &dyn Fn(Cid) -> Tie,
    ) -> villa::Result<u64> {
        self.st.insert(p, first, len, tie)
    }
    fn delete(&mut self, p: u64, n: u64) -> villa::Result<(Pieces, Spans)> {
        self.st.delete(p, n)
    }
    fn update(
        &mut self,
        c: Cid,
        len: u64,
        f: &dyn Fn(Prep) -> villa::Result<Prep>,
    ) -> villa::Result<()> {
        let seen = &self.seen;
        self.st.update(c, len, &|p| {
            let q = f(p)?;
            if let Prep::Del(k) = q
                && k >= 2
            {
                seen.deletes_of_two.set(seen.deletes_of_two.get() + 1);
            }
            if p == Prep::Ins && q == Prep::Del(1) {
                seen.advanced_deletes.set(seen.advanced_deletes.get() + 1);
            }
            if p == Prep::Del(1) && q == Prep::Ins {
                seen.retreated_deletes.set(seen.retreated_deletes.get() + 1);
            }
            Ok(q)
        })
    }
    fn eff_len(&self) -> u64 {
        self.st.eff_len()
    }
    fn base_end(&self) -> u64 {
        self.st.base_end()
    }
}

struct Old(old_state::State);

fn to_old(p: Prep) -> old_state::Prep {
    match p {
        Prep::NotYet => old_state::Prep::NotYet,
        Prep::Ins => old_state::Prep::Ins,
        Prep::Del(k) => old_state::Prep::Del(k),
    }
}

fn from_old(p: old_state::Prep) -> Prep {
    match p {
        old_state::Prep::NotYet => Prep::NotYet,
        old_state::Prep::Ins => Prep::Ins,
        old_state::Prep::Del(k) => Prep::Del(k),
    }
}

impl MergeState for Old {
    fn start(base: bool) -> villa::Result<Self> {
        Ok(Old(old_state::State::new(base, old_state::STEP)))
    }
    fn insert(
        &mut self,
        p: u64,
        first: Cid,
        len: u64,
        tie: &dyn Fn(Cid) -> Tie,
    ) -> villa::Result<u64> {
        self.0.insert(p, first, len, tie)
    }
    fn delete(&mut self, p: u64, n: u64) -> villa::Result<(Pieces, Spans)> {
        self.0.delete(p, n)
    }
    fn update(
        &mut self,
        c: Cid,
        len: u64,
        f: &dyn Fn(Prep) -> villa::Result<Prep>,
    ) -> villa::Result<()> {
        self.0.update(c, len, &|p| f(from_old(p)).map(to_old))
    }
    fn eff_len(&self) -> u64 {
        self.0.eff_len()
    }
    fn base_end(&self) -> u64 {
        self.0.base_end()
    }
}

const WRITERS: usize = 5;
/// The chars of the start text, and the place where most of the edits are made.
const START: usize = 200;
const HOT: usize = 100;

#[derive(Clone, Debug)]
enum Step {
    /// Which writer, how far from the hot place, and how many chars.
    Type(usize, usize, usize),
    Delete(usize, usize, usize),
    /// This writer takes the versions of one or two others.
    Sync(usize, usize, usize),
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        6 => (0..WRITERS, 0usize..3, 1usize..4).prop_map(|(w, at, n)| Step::Type(w, at, n)),
        3 => (0..WRITERS, 0usize..8, 1usize..4).prop_map(|(w, at, n)| Step::Delete(w, at, n)),
        1 => (0..WRITERS, 0..WRITERS, 0..WRITERS).prop_map(|(w, a, b)| Step::Sync(w, a, b)),
    ]
}

fn key(w: usize) -> WriterKey {
    WriterKey([w as u8 + 1; 16])
}

/// A graph of the steps, with each writer's version and the length of its text. The lengths after a sync come from the
/// old state.
fn build(steps: &[Step]) -> villa::Result<(Graph, Vec<(Frontier, usize)>)> {
    let mut g = Graph::new();
    let mut seqs = [0u64; WRITERS];
    let mut seq = |w: usize| {
        seqs[w] += 1;
        seqs[w]
    };
    let start = g.add(
        key(0),
        seq(0),
        &Frontier::root(),
        ListOp::Ins { pos: 0, len: START },
    )?;
    let mut at: Vec<(Frontier, usize)> = vec![(start, START); WRITERS];
    for s in steps {
        match *s {
            Step::Type(w, off, n) => {
                let pos = (HOT + off).min(at[w].1);
                let v = g.add(key(w), seq(w), &at[w].0, ListOp::Ins { pos, len: n })?;
                at[w] = (v, at[w].1 + n);
            }
            Step::Delete(w, off, n) => {
                let len = at[w].1;
                if len == 0 {
                    continue;
                }
                let pos = (HOT + off).min(len - 1);
                let n = n.min(len - pos);
                let v = g.add(key(w), seq(w), &at[w].0, ListOp::Del { pos, len: n })?;
                at[w] = (v, len - n);
            }
            Step::Sync(w, a, b) => {
                let to = at[w].0.union(&at[a].0).union(&at[b].0);
                let (ops, _, _) = g.merge_on::<Old>(&at[w].0, &to, at[w].1)?;
                let len = ops.iter().fold(at[w].1, |len, op| match *op {
                    XfOp::Ins { len: n, .. } => len + n,
                    XfOp::Del { len: n, .. } => len - n,
                });
                at[w] = (to, len);
            }
        }
    }
    Ok((g, at))
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 6, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn random_graphs_merge_the_same_on_both_states(
        steps in proptest::collection::vec(step(), 2000..3000),
    ) {
        let (g, at) = build(&steps).expect("a graph");
        let all = at.iter().fold(Frontier::root(), |v, (f, _)| v.union(f));
        // from the start of time, and from the version of one writer
        for (from, len) in [(Frontier::root(), 0), at[1].clone()] {
            let (old, _, _) = g.merge_on::<Old>(&from, &all, len).expect("the old merge");
            let (new, _, state) = g.merge_on::<Watched>(&from, &all, len).expect("the new merge");
            prop_assert_eq!(new, old);
            let state = state.expect("a history with concurrency");
            prop_assert_eq!(state.st.audit(), Ok(()));
            prop_assert!(state.seen.deletes_of_two.get() > 0, "no char with two deletes");
            prop_assert!(state.seen.advanced_deletes.get() > 0, "no advance of a delete");
            prop_assert!(state.seen.retreated_deletes.get() > 0, "no retreat of a delete");
        }
    }
}
