//! The merge state against a model: the same random inserts, deletes, changes of the prepare version and lookups. And
//! large random graphs: a merge from any version gives the text that the whole history gives.
//!
//! test-pattern: property (P). The model is a plain list of the runs in document order; it takes the place of a new run
//! from the state, and checks that the place is one that the insert allows. The order of concurrent runs is checked
//! against the oracle in `tests/egwalker.rs`.

use proptest::prelude::*;
use vefr::WriterKey;

use super::graph::{Frontier, Graph, ListOp, Tie};
use super::state::{BASE_SPAN, Cid, Pieces, Prep, Spans, State};
use super::walk::XfOp;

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

/// The retreat of an insert or an advance of it, and the retreat of one delete.
fn flip(p: Prep) -> Prep {
    match p {
        Prep::NotYet => Prep::Ins,
        Prep::Ins => Prep::NotYet,
        Prep::Del(1) => Prep::Ins,
        Prep::Del(k) => Prep::Del(k - 1),
    }
}

/// A run of the model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Piece {
    first: Cid,
    len: u64,
    prep: Prep,
    eff: bool,
}

impl Piece {
    fn prep_len(&self) -> u64 {
        if self.prep == Prep::Ins { self.len } else { 0 }
    }

    fn eff_len(&self) -> u64 {
        if self.eff { self.len } else { 0 }
    }
}

/// Adjacent pieces that are one stretch of chars with one state are one piece.
fn joined(pieces: impl IntoIterator<Item = Piece>) -> Vec<Piece> {
    let mut out: Vec<Piece> = Vec::new();
    for p in pieces {
        match out.last_mut() {
            Some(l) if l.first + l.len == p.first && l.prep == p.prep && l.eff == p.eff => {
                l.len += p.len;
            }
            _ => out.push(p),
        }
    }
    out
}

/// Cuts the piece at index `i` after `at` chars (0 < at < len).
fn cut(model: &mut Vec<Piece>, i: usize, at: u64) {
    let mut rest = model[i];
    rest.first += at;
    rest.len -= at;
    model[i].len = at;
    model.insert(i + 1, rest);
}

/// What the state holds, run by run.
fn pieces(state: &State) -> Vec<Piece> {
    let runs = state.runs().expect("a walk of the runs");
    runs.into_iter()
        .map(|(first, len, prep, eff)| Piece {
            first,
            len,
            prep,
            eff,
        })
        .collect()
}

/// The chars `[from, from + len)` of the pieces, and all the others. A run of the state holds either new chars or old
/// ones, so the split is made before the pieces are joined.
fn without(pieces: &[Piece], from: Cid, len: u64) -> (Vec<Piece>, Vec<Piece>) {
    let (new, old): (Vec<Piece>, Vec<Piece>) = pieces
        .iter()
        .partition(|p| p.first >= from && p.first < from + len);
    (joined(new), joined(old))
}

/// Deletes `n` chars from prepare position `p` in the model. Gives the deleted ids and the spans of the effect text.
fn delete(model: &mut Vec<Piece>, p: u64, n: u64) -> (Pieces, Spans) {
    let (mut targets, mut out) = (Vec::new(), Vec::<(u64, u64)>::new());
    let (mut skip, mut left, mut pos, mut i) = (p, n, 0, 0);
    while left > 0 {
        let at = model[i];
        if skip >= at.prep_len() {
            skip -= at.prep_len();
        } else if skip > 0 {
            cut(model, i, skip);
            skip = 0;
        } else {
            if at.len > left {
                cut(model, i, left);
            }
            let q = &mut model[i];
            if q.eff {
                match out.last_mut() {
                    Some(last) if last.0 == pos => last.1 += q.len,
                    _ => out.push((pos, q.len)),
                }
            }
            (q.prep, q.eff) = (Prep::Del(1), false);
            targets.push((q.first, q.len));
            left -= q.len;
        }
        pos += model[i].eff_len();
        i += 1;
    }
    (targets, out)
}

/// Changes the prepare state of the chars `[c, c + n)` in the model.
fn change(model: &mut Vec<Piece>, c: Cid, n: u64) {
    let mut i = 0;
    while i < model.len() {
        let p = model[i];
        let (start, end) = (p.first.max(c), (p.first + p.len).min(c + n));
        if start >= end {
        } else if start > p.first {
            cut(model, i, start - p.first);
        } else {
            if end < p.first + p.len {
                cut(model, i, end - p.first);
            }
            model[i].prep = flip(model[i].prep);
        }
        i += 1;
    }
}

/// Where a char is in the model, as `State::locate` says it.
fn locate(model: &[Piece], c: Cid) -> Option<(bool, u64)> {
    let mut pos = 0;
    for p in model {
        if c >= p.first && c < p.first + p.len {
            return Some((p.eff, if p.eff { pos + c - p.first } else { pos }));
        }
        pos += p.eff_len();
    }
    None
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn the_merge_state_gives_what_a_list_of_runs_gives(
        base in any::<bool>(),
        ops in proptest::collection::vec(op(), 1..200),
    ) {
        let mut state = State::new(base).expect("a state");
        let mut model = pieces(&state);
        let mut inserts: Vec<(Cid, u64)> = Vec::new();
        let mut next = BASE_SPAN;
        let mut base_end = 0;
        for o in &ops {
            let prep: u64 = model.iter().map(Piece::prep_len).sum();
            // the start text is one run of 2^32 chars: places are taken near its start, where the small ones are
            let near = if base { prep.min(64) } else { prep };
            match *o {
                Op::Insert(at, len) => {
                    let p = (at * near as f64) as u64;
                    let pos = state.insert(p, next, len, &tie).expect("an insert");
                    let now = pieces(&state);
                    let (new, old) = without(&now, next, len);
                    prop_assert_eq!(old, joined(model.clone()), "the other chars keep their places");
                    prop_assert_eq!(&new, &[Piece { first: next, len, prep: Prep::Ins, eff: true }]);
                    let k = now.iter().position(|q| q.first == next).expect("the new run");
                    // after the char before `p`, and with only `NotYet` chars between the two
                    let before = &now[..k];
                    prop_assert_eq!(before.iter().map(Piece::prep_len).sum::<u64>(), p);
                    let left = before.iter().rposition(|q| q.prep == Prep::Ins);
                    let between = &before[left.map_or(0, |j| j + 1)..];
                    prop_assert!(
                        between.iter().all(|q| q.prep == Prep::NotYet),
                        "the run stands past a char that was there: {:?}",
                        between
                    );
                    prop_assert_eq!(before.iter().map(Piece::eff_len).sum::<u64>(), pos);
                    if let Some(q) = left.map(|j| before[j]) {
                        let l = q.first + q.len - 1;
                        if l < BASE_SPAN {
                            base_end = base_end.max(l + 1);
                        }
                    }
                    model = now;
                    inserts.push((next, len));
                    next += len;
                }
                Op::Delete(at, n) => {
                    let p = (at * near as f64) as u64;
                    let n = n.min(prep - p);
                    let (targets, spans) = state.delete(p, n).expect("a delete");
                    let (want, want_spans) = delete(&mut model, p, n);
                    let whole = |t: &[(Cid, u64)]| {
                        joined(t.iter().map(|&(first, len)| Piece { first, len, prep: Prep::Ins, eff: true }))
                    };
                    prop_assert_eq!(whole(&targets), whole(&want), "the chars of a delete of {} at {}", n, p);
                    prop_assert_eq!(spans, want_spans, "the spans of a delete of {} at {}", n, p);
                    for (c, len) in targets {
                        if c < BASE_SPAN {
                            base_end = base_end.max(c + len);
                        }
                    }
                }
                Op::Change(which, at, n) => {
                    if inserts.is_empty() {
                        continue;
                    }
                    let (first, len) = inserts[(which * inserts.len() as f64) as usize % inserts.len()];
                    let off = (at * len as f64) as u64 % len;
                    let (c, n) = (first + off, n.min(len - off));
                    state.update(c, n, &|p| Ok(flip(p))).expect("a change");
                    change(&mut model, c, n);
                }
            }
            prop_assert_eq!(joined(pieces(&state)), joined(model.clone()));
            prop_assert_eq!(state.prep_len(), model.iter().map(Piece::prep_len).sum::<u64>());
            prop_assert_eq!(state.eff_len(), model.iter().map(Piece::eff_len).sum::<u64>());
            prop_assert_eq!(state.base_end(), base_end);
            prop_assert_eq!(state.audit(), Ok(()));
        }
        let base_chars = if base { 0..64 } else { 0..0 };
        for c in base_chars.chain(BASE_SPAN..next + 2) {
            prop_assert_eq!(state.locate(c), locate(&model, c), "where char {} is", c);
        }
    }
}

// Large random graphs through the walk.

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

/// A graph of the steps, with each writer's version and the length of its text.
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
                let ops = g.transform(&at[w].0, &to, at[w].1)?;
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

/// The text as the chars' local versions, after the ops.
fn apply(mut text: Vec<usize>, ops: &[XfOp]) -> Vec<usize> {
    for op in ops {
        match *op {
            XfOp::Ins { pos, lv, len } => {
                text.splice(pos..pos, (0..len).map(|k| lv.0 as usize + k));
            }
            XfOp::Del { pos, len, .. } => {
                text.drain(pos..pos + len);
            }
        }
    }
    text
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 6, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn a_merge_from_any_version_of_a_large_graph_gives_the_same_text(
        steps in proptest::collection::vec(step(), 2000..3000),
    ) {
        let (g, at) = build(&steps).expect("a graph");
        let all = at.iter().fold(Frontier::root(), |v, (f, _)| v.union(f));
        let root = Frontier::root();
        let whole = apply(Vec::new(), &g.transform(&root, &all, 0).expect("the merge of all"));
        // from the version of each writer
        for (from, len) in &at {
            let had = apply(Vec::new(), &g.transform(&root, from, 0).expect("the text of a version"));
            prop_assert_eq!(had.len(), *len);
            let (ops, _, state) = g.merge_with_state(from, &all, *len).expect("the merge");
            prop_assert!(apply(had, &ops) == whole, "the text from {:?} is another one", from);
            if let Some(state) = state {
                prop_assert_eq!(state.audit(), Ok(()));
            }
        }
    }
}
