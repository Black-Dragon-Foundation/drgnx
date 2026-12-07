//! The Eg-walker engine against a naive oracle. The oracle is a second implementation of the same rule (the paper's
//! YjsMod) that shares no code with the engine: one record for each char, in one list; no retreat, no advance, no runs, no
//! order keys. It finds a version's visible chars by the full set of ancestors of the version, and it is quadratic. Each
//! property builds a random history with the oracle beside the graph, and compares the text of the engine at a version
//! with the text of the oracle there.
//!
//! test-pattern: property (P) against an oracle, and pure scenarios (D).

use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::*;
use spor::egwalker::{CharId, Frontier, Graph, ListOp, Loc, Lv, XfOp};
use vefr::WriterKey;

fn key(w: u8) -> WriterKey {
    WriterKey([w; 16])
}

/// One event of the scene, as the log would hold it.
#[derive(Clone)]
struct Ev {
    writer: u8,
    seq: u64,
    parents: Vec<usize>,
    op: ListOp,
    text: Vec<char>,
    last: Lv,
}

/// The ancestors of `roots`, and the roots.
fn closure(evs: &[Ev], roots: &[usize]) -> BTreeSet<usize> {
    let mut seen = BTreeSet::new();
    let mut stack: Vec<usize> = roots.to_vec();
    while let Some(e) = stack.pop() {
        if seen.insert(e) {
            stack.extend(evs[e].parents.iter().copied());
        }
    }
    seen
}

struct Rec {
    ev: usize,
    ch: char,
    ol: Option<usize>,
    or: Option<usize>,
    dels: Vec<usize>,
    tie: (WriterKey, u64, u32),
}

/// One record for each char of every insert, in document order.
#[derive(Default)]
struct Oracle {
    arena: Vec<Rec>,
    order: Vec<usize>,
    by_char: BTreeMap<(usize, usize), usize>,
}

impl Oracle {
    fn index(&self, id: usize) -> usize {
        self.order
            .iter()
            .position(|x| *x == id)
            .expect("a record in the list")
    }

    fn inserted(&self, id: usize, anc: &BTreeSet<usize>) -> bool {
        anc.contains(&self.arena[id].ev)
    }

    fn visible(&self, id: usize, anc: &BTreeSet<usize>) -> bool {
        self.inserted(id, anc) && !self.arena[id].dels.iter().any(|d| anc.contains(d))
    }

    fn visible_ids(&self, anc: &BTreeSet<usize>) -> Vec<usize> {
        self.order
            .iter()
            .copied()
            .filter(|id| self.visible(*id, anc))
            .collect()
    }

    fn text(&self, anc: &BTreeSet<usize>) -> String {
        self.visible_ids(anc)
            .iter()
            .map(|id| self.arena[*id].ch)
            .collect()
    }

    fn len(&self, anc: &BTreeSet<usize>) -> usize {
        self.visible_ids(anc).len()
    }

    fn loc(&self, id: usize, anc: &BTreeSet<usize>) -> Loc {
        if !self.inserted(id, anc) {
            return Loc::Absent;
        }
        let before = self
            .order
            .iter()
            .take_while(|x| **x != id)
            .filter(|x| self.visible(**x, anc))
            .count();
        if self.visible(id, anc) {
            Loc::At(before)
        } else {
            Loc::Deleted(before)
        }
    }

    /// YjsMod over the records `order[st..end]`, one by one, with the positions of the origins in `order`.
    fn place(&self, st: usize, end: usize, id: usize) -> usize {
        let me = self.arena[id].tie;
        let (l, r) = (self.arena[id].ol, self.arena[id].or);
        let lp = l.map_or(-1, |l| self.index(l) as i64);
        let rp = r.map_or(i64::MAX, |r| self.index(r) as i64);
        let (mut scanning, mut saved, mut dest) = (false, st, end);
        for i in st..end {
            let rec = &self.arena[self.order[i]];
            if rec.ol == l {
                if rec.or == r {
                    if me < rec.tie {
                        dest = i;
                        break;
                    }
                    scanning = false;
                } else {
                    let orp = rec.or.map_or(i64::MAX, |x| self.index(x) as i64);
                    if orp < rp {
                        if !scanning {
                            scanning = true;
                            saved = i;
                        }
                    } else {
                        scanning = false;
                    }
                }
            } else {
                let olp = rec.ol.map_or(-1, |x| self.index(x) as i64);
                if olp < lp {
                    dest = i;
                    break;
                }
            }
        }
        if scanning { saved } else { dest }
    }

    fn integrate(&mut self, evs: &[Ev], e: usize) {
        let ev = &evs[e];
        let anc = closure(evs, &ev.parents);
        match ev.op {
            ListOp::Ins { pos, len } => {
                let mut l = if pos == 0 {
                    None
                } else {
                    Some(self.visible_ids(&anc)[pos - 1])
                };
                let st = l.map_or(0, |l| self.index(l) + 1);
                let r = self.order[st..]
                    .iter()
                    .copied()
                    .find(|id| self.inserted(*id, &anc));
                for k in 0..len {
                    let id = self.arena.len();
                    self.arena.push(Rec {
                        ev: e,
                        ch: ev.text[k],
                        ol: l,
                        or: r,
                        dels: Vec::new(),
                        tie: (key(ev.writer), ev.seq, k as u32),
                    });
                    self.by_char.insert((e, k), id);
                    let st = l.map_or(0, |l| self.index(l) + 1);
                    let end = r.map_or(self.order.len(), |r| self.index(r));
                    let at = self.place(st, end, id);
                    self.order.insert(at, id);
                    l = Some(id);
                }
            }
            ListOp::Del { pos, len } => {
                let vis = self.visible_ids(&anc);
                for id in &vis[pos..pos + len] {
                    self.arena[*id].dels.push(e);
                }
            }
        }
    }
}

/// The scene: the graph under test, the events, and the oracle.
struct Sim {
    g: Graph,
    evs: Vec<Ev>,
    chars: BTreeMap<u32, char>,
    seqs: BTreeMap<u8, u64>,
    ora: Oracle,
}

fn apply(text: &mut Vec<char>, chars: &BTreeMap<u32, char>, ops: &[XfOp]) {
    for op in ops {
        match *op {
            XfOp::Ins { pos, lv, len } => {
                let new: Vec<char> = (0..len as u32).map(|k| chars[&(lv.0 + k)]).collect();
                text.splice(pos..pos, new);
            }
            XfOp::Del { pos, len, .. } => {
                text.drain(pos..pos + len);
            }
        }
    }
}

impl Sim {
    fn new() -> Sim {
        Sim {
            g: Graph::new(),
            evs: Vec::new(),
            chars: BTreeMap::new(),
            seqs: BTreeMap::new(),
            ora: Oracle::default(),
        }
    }

    fn version(&self, evs: &[usize]) -> Frontier {
        let mut v: Vec<Lv> = evs.iter().map(|i| self.evs[*i].last).collect();
        v.sort();
        v.dedup();
        Frontier(v)
    }

    fn add(&mut self, writer: u8, parents: &[usize], op: ListOp, text: &str) -> usize {
        let seq = {
            let s = self.seqs.entry(writer).or_insert(0);
            *s += 1;
            *s
        };
        let pf = self.version(parents);
        let len = match op {
            ListOp::Ins { len, .. } | ListOp::Del { len, .. } => len,
        };
        let last = self
            .g
            .add(key(writer), seq, &pf, op)
            .expect("the graph takes the event")
            .0[0];
        let first = last.0 + 1 - len as u32;
        let text: Vec<char> = text.chars().collect();
        if matches!(op, ListOp::Ins { .. }) {
            assert_eq!(text.len(), len, "the text has the op's length");
            for (k, c) in text.iter().enumerate() {
                self.chars.insert(first + k as u32, *c);
            }
        }
        let idx = self.evs.len();
        self.evs.push(Ev {
            writer,
            seq,
            parents: parents.to_vec(),
            op,
            text,
            last,
        });
        self.ora.integrate(&self.evs, idx);
        idx
    }

    fn ins(&mut self, writer: u8, parents: &[usize], pos: usize, text: &str) -> usize {
        self.add(
            writer,
            parents,
            ListOp::Ins {
                pos,
                len: text.chars().count(),
            },
            text,
        )
    }

    fn del(&mut self, writer: u8, parents: &[usize], pos: usize, len: usize) -> usize {
        self.add(writer, parents, ListOp::Del { pos, len }, "")
    }

    /// The text of the engine at a version: the ops from the start of time, applied to nothing.
    fn engine_text(&self, v: &Frontier) -> String {
        let ops = self
            .g
            .transform(&Frontier::root(), v, 0)
            .expect("a transform from the start");
        let mut t = Vec::new();
        apply(&mut t, &self.chars, &ops);
        t.into_iter().collect()
    }

    fn oracle_text(&self, roots: &[usize]) -> String {
        self.ora.text(&closure(&self.evs, roots))
    }

    /// The engine's text at `roots`, which must be the oracle's.
    fn same(&self, roots: &[usize]) -> String {
        let got = self.engine_text(&self.version(roots));
        assert_eq!(
            got,
            self.oracle_text(roots),
            "the engine and the oracle at {roots:?}"
        );
        got
    }

    /// The text at `from` with the ops to `to` applied.
    fn moved(&self, from: &[usize], to: &[usize]) -> String {
        let mut t: Vec<char> = self.engine_text(&self.version(from)).chars().collect();
        let ops = self
            .g
            .transform(&self.version(from), &self.version(to), t.len())
            .expect("a transform");
        apply(&mut t, &self.chars, &ops);
        t.into_iter().collect()
    }

    /// The engine's text at `v` with the order keys' largest step set to `step`.
    fn text_step(&self, v: &Frontier, step: u64) -> String {
        let (ops, _) = self
            .g
            .transform_with_key_step(&Frontier::root(), v, 0, step)
            .expect("a transform from the start");
        let mut t = Vec::new();
        apply(&mut t, &self.chars, &ops);
        t.into_iter().collect()
    }

    /// `moved` with the order keys' largest step set to `step`.
    fn moved_step(&self, from: &[usize], to: &[usize], step: u64) -> String {
        let fv = self.version(from);
        let mut t: Vec<char> = self.text_step(&fv, step).chars().collect();
        let (ops, _) = self
            .g
            .transform_with_key_step(&fv, &self.version(to), t.len(), step)
            .expect("a transform");
        apply(&mut t, &self.chars, &ops);
        t.into_iter().collect()
    }

    fn all(&self) -> Vec<usize> {
        (0..self.evs.len()).collect()
    }

    /// The engine and the oracle agree at every event and at the whole history.
    fn check_all(&self) {
        for e in 0..self.evs.len() {
            self.same(&[e]);
        }
        self.same(&self.all());
    }
}

/// One step of a random history.
#[derive(Clone, Debug)]
struct Step {
    writer: u8,
    mode: u8,
    picks: [u16; 3],
    ins: bool,
    pos: u16,
    len: u8,
}

fn step() -> impl Strategy<Value = Step> {
    (
        0u8..4,
        any::<u8>(),
        any::<[u16; 3]>(),
        any::<bool>(),
        any::<u16>(),
        any::<u8>(),
    )
        .prop_map(|(writer, mode, picks, ins, pos, len)| Step {
            writer,
            mode,
            picks,
            ins,
            pos,
            len,
        })
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    proptest::collection::vec(step(), 1..48)
}

/// A history from steps: each event's parents are the writer's last event, or one to three events taken by the picks;
/// each op is valid at the parents' text. Every char is a different char, so a text names where its chars came from.
fn build(steps: &[Step]) -> Sim {
    let mut s = Sim::new();
    for st in steps {
        let n = s.evs.len();
        let mut parents: Vec<usize> = if n == 0 {
            Vec::new()
        } else {
            let pick = |i: usize| usize::from(st.picks[i]) % n;
            match st.mode % 4 {
                0 => s
                    .evs
                    .iter()
                    .rposition(|e| e.writer == st.writer % 4)
                    .into_iter()
                    .collect(),
                1 => vec![pick(0)],
                2 => vec![pick(0), pick(1)],
                _ => vec![pick(0), pick(1), pick(2)],
            }
        };
        parents.sort_unstable();
        parents.dedup();
        let len = s.ora.len(&closure(&s.evs, &parents));
        if len == 0 || st.ins {
            let k = 1 + usize::from(st.len) % 3;
            let pos = usize::from(st.pos) % (len + 1);
            let text: String = (0..k)
                .map(|j| char::from_u32(0x100 + (n * 4 + j) as u32).expect("a char"))
                .collect();
            s.ins(st.writer % 4, &parents, pos, &text);
        } else {
            let pos = usize::from(st.pos) % len;
            let k = 1 + usize::from(st.len) % (len - pos).min(3);
            s.del(st.writer % 4, &parents, pos, k);
        }
    }
    s
}

/// A history that starts with a chain of three events by one writer (an insert, a delete and an insert), and then takes
/// random steps whose parents are all that chain's last event or later: a merge of two versions after it starts at a
/// version that is not the empty one. Returns the history and the index of the chain's last event.
fn build_after_prefix(steps: &[Step]) -> (Sim, usize) {
    let mut s = Sim::new();
    let a = s.ins(9, &[], 0, "pqrs");
    let b = s.del(9, &[a], 1, 1);
    let base = s.ins(9, &[b], 2, "tu");
    for st in steps {
        let n = s.evs.len();
        let pick = |i: usize| base + usize::from(st.picks[i]) % (n - base);
        let mut parents: Vec<usize> = match st.mode % 3 {
            0 => vec![pick(0)],
            1 => vec![pick(0), pick(1)],
            _ => vec![pick(0), pick(1), pick(2)],
        };
        parents.sort_unstable();
        parents.dedup();
        let len = s.ora.len(&closure(&s.evs, &parents));
        if len == 0 || st.ins {
            let k = 1 + usize::from(st.len) % 3;
            let pos = usize::from(st.pos) % (len + 1);
            let text: String = (0..k)
                .map(|j| char::from_u32(0x100 + (n * 4 + j) as u32).expect("a char"))
                .collect();
            s.ins(st.writer % 4, &parents, pos, &text);
        } else {
            let pos = usize::from(st.pos) % len;
            let k = 1 + usize::from(st.len) % (len - pos).min(3);
            s.del(st.writer % 4, &parents, pos, k);
        }
    }
    (s, base)
}

/// A version of a history: the events its picks name.
fn roots(s: &Sim, picks: &[u16]) -> Vec<usize> {
    let n = s.evs.len();
    let mut r: Vec<usize> = picks.iter().map(|p| usize::from(*p) % n).collect();
    r.sort_unstable();
    r.dedup();
    r
}

fn picks() -> impl Strategy<Value = Vec<u16>> {
    proptest::collection::vec(any::<u16>(), 1..4)
}

/// A second replica: the same events added in another causal order, so the local versions differ.
struct Replica {
    g: Graph,
    chars: BTreeMap<u32, char>,
}

fn replica(s: &Sim, order: &[usize]) -> Replica {
    let mut g = Graph::new();
    let mut chars = BTreeMap::new();
    let mut at: BTreeMap<usize, Lv> = BTreeMap::new();
    for &e in order {
        let ev = &s.evs[e];
        let mut pf: Vec<Lv> = ev.parents.iter().map(|p| at[p]).collect();
        pf.sort();
        let len = match ev.op {
            ListOp::Ins { len, .. } | ListOp::Del { len, .. } => len,
        };
        let last = g
            .add(key(ev.writer), ev.seq, &Frontier(pf), ev.op)
            .expect("add")
            .0[0];
        let first = last.0 + 1 - len as u32;
        if matches!(ev.op, ListOp::Ins { .. }) {
            for (k, c) in ev.text.iter().enumerate() {
                chars.insert(first + k as u32, *c);
            }
        }
        at.insert(e, last);
    }
    Replica { g, chars }
}

impl Replica {
    fn text(&self) -> String {
        let ops = self
            .g
            .transform(&Frontier::root(), self.g.frontier(), 0)
            .expect("transform");
        let mut t = Vec::new();
        apply(&mut t, &self.chars, &ops);
        t.into_iter().collect()
    }
}

/// A causal order of all the events, picked by `seed`.
fn causal_order(s: &Sim, mut seed: u64) -> Vec<usize> {
    let n = s.evs.len();
    let mut done = vec![false; n];
    let mut order = Vec::with_capacity(n);
    while order.len() < n {
        let ready: Vec<usize> = (0..n)
            .filter(|e| !done[*e] && s.evs[*e].parents.iter().all(|p| done[*p]))
            .collect();
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let e = ready[(seed >> 33) as usize % ready.len()];
        done[e] = true;
        order.push(e);
    }
    order
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 96, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn the_engine_matches_the_oracle_at_every_version(
        st in steps(),
        vs in proptest::collection::vec(picks(), 4),
    ) {
        let s = build(&st);
        s.check_all();
        for v in &vs {
            s.same(&roots(&s, v));
        }
    }

    #[test]
    fn transform_of_from_to_gives_text_of_the_union(
        st in steps(),
        from in picks(),
        to in picks(),
    ) {
        let s = build(&st);
        let (from, to) = (roots(&s, &from), roots(&s, &to));
        let union: Vec<usize> = from.iter().chain(&to).copied().collect();
        prop_assert_eq!(s.moved(&from, &to), s.oracle_text(&union));
    }

    // The order keys are spread again whenever two neighbours have no gap. A step of 1 fills the gaps at once, so these
    // runs meet that path all the time.
    #[test]
    fn small_key_steps_give_the_same_texts_as_the_oracle(
        st in steps(),
        from in picks(),
        to in picks(),
    ) {
        let s = build(&st);
        for e in 0..s.evs.len() {
            prop_assert_eq!(s.text_step(&s.version(&[e]), 1), s.oracle_text(&[e]));
        }
        prop_assert_eq!(s.text_step(&s.version(&s.all()), 1), s.oracle_text(&s.all()));
        let (from, to) = (roots(&s, &from), roots(&s, &to));
        let union: Vec<usize> = from.iter().chain(&to).copied().collect();
        prop_assert_eq!(s.moved_step(&from, &to, 1), s.oracle_text(&union));
    }

    // Two versions after a shared prefix: the merge starts at a version that is not the empty one, so the start text is
    // a run, and a char of it is cut, retreated and advanced.
    #[test]
    fn merges_after_a_shared_prefix_match_the_oracle(
        st in steps(),
        from in picks(),
        to in picks(),
        small in any::<bool>(),
    ) {
        let (s, base) = build_after_prefix(&st);
        let n = s.evs.len();
        let after = |ps: &Vec<u16>| {
            let mut r: Vec<usize> = ps.iter().map(|p| base + usize::from(*p) % (n - base)).collect();
            r.sort_unstable();
            r.dedup();
            r
        };
        let (from, to) = (after(&from), after(&to));
        let union: Vec<usize> = from.iter().chain(&to).copied().collect();
        let step = if small { 1 } else { 1 << 20 };
        prop_assert_eq!(s.moved_step(&from, &to, step), s.oracle_text(&union));
    }

    #[test]
    fn concurrent_inserts_converge_in_any_delivery_order(st in steps(), seed in any::<u64>()) {
        let s = build(&st);
        let want = s.oracle_text(&s.all());
        for k in 0..3 {
            let order = causal_order(&s, seed.wrapping_add(k));
            prop_assert_eq!(replica(&s, &order).text(), want.clone());
        }
    }

    #[test]
    fn locate_matches_the_oracle(st in steps(), v in picks(), which in any::<u16>(), off in any::<u8>()) {
        let s = build(&st);
        let inserts: Vec<usize> = (0..s.evs.len())
            .filter(|e| matches!(s.evs[*e].op, ListOp::Ins { .. }))
            .collect();
        prop_assume!(!inserts.is_empty());
        let e = inserts[usize::from(which) % inserts.len()];
        let off = usize::from(off) % s.evs[e].text.len();
        let rs = roots(&s, &v);
        let id = CharId { writer: key(s.evs[e].writer), seq: s.evs[e].seq, off: off as u32 };
        let got = s.g.locate(&[id], &s.version(&rs)).expect("locate");
        let want = s.ora.loc(s.ora.by_char[&(e, off)], &closure(&s.evs, &rs));
        prop_assert_eq!(got, vec![want]);
    }
}

// The start version: the review's case. x and y are concurrent; a follows both; e follows x only. From a to {y, e}: the
// common ancestor is {x, y}, and e must retreat y, which a state that starts there holds inside its start text.
#[test]
fn start_version_splits_both_sides() {
    let mut s = Sim::new();
    let x = s.ins(1, &[], 0, "x");
    let y = s.ins(2, &[], 0, "y");
    let a = s.ins(3, &[x, y], 1, "a");
    let e = s.ins(4, &[x], 1, "e");
    s.check_all();
    let moved = s.moved(&[a], &[y, e]);
    assert_eq!(moved, s.oracle_text(&[a, y, e]));
    // and the other way, with a deleted char in the mix
    let d = s.del(5, &[a], 0, 1);
    assert_eq!(s.moved(&[d, e], &[y, a]), s.oracle_text(&[d, e, y, a]));
    s.check_all();
}

#[test]
fn criss_cross_merges_with_3_to_8_writers_converge() {
    let mut seed = 7u64;
    let mut rnd = move || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as u16
    };
    for writers in 3u8..=8 {
        let mut st = Vec::new();
        for _ in 0..(14 * usize::from(writers)) {
            st.push(Step {
                writer: (rnd() % u16::from(writers)) as u8,
                mode: 2 + (rnd() % 2) as u8,
                picks: [rnd(), rnd(), rnd()],
                ins: rnd() % 4 != 0,
                pos: rnd(),
                len: rnd() as u8,
            });
        }
        // the steps' writers are 0..4 in `build`; spread them over all the writers by the event index
        let mut s = Sim::new();
        for (i, step) in st.iter().enumerate() {
            let n = s.evs.len();
            let mut parents: Vec<usize> = if n == 0 {
                Vec::new()
            } else {
                let pick = |j: usize| usize::from(step.picks[j]) % n;
                if step.mode % 2 == 0 {
                    vec![pick(0), pick(1)]
                } else {
                    vec![pick(0), pick(1), pick(2)]
                }
            };
            parents.sort_unstable();
            parents.dedup();
            let len = s.ora.len(&closure(&s.evs, &parents));
            let w = step.writer;
            if len == 0 || step.ins {
                let text: String = (0..2)
                    .map(|j| char::from_u32(0x100 + (i * 2 + j) as u32).expect("a char"))
                    .collect();
                let pos = usize::from(step.pos) % (len + 1);
                s.ins(w, &parents, pos, &text);
            } else {
                let pos = usize::from(step.pos) % len;
                s.del(w, &parents, pos, 1);
            }
        }
        s.check_all();
    }
}

/// A word typed by one writer, one char for each event.
fn typed(s: &mut Sim, w: u8, base: &[usize], at: usize, word: &str, backward: bool) -> usize {
    let mut prev: Vec<usize> = base.to_vec();
    for (i, c) in word.chars().enumerate() {
        let pos = if backward { at } else { at + i };
        let e = s.ins(w, &prev, pos, &c.to_string());
        prev = vec![e];
    }
    prev[0]
}

/// The text is the two words, one after the other (in any order), never mixed.
fn is_two_blocks(text: &str, a: &str, b: &str) -> bool {
    text == format!("{a}{b}") || text == format!("{b}{a}")
}

#[test]
fn two_writers_typing_at_one_place_do_not_interleave() {
    for (fa, fb) in [(false, false), (false, true), (true, false), (true, true)] {
        // at the start of an empty text
        let mut s = Sim::new();
        let a = typed(&mut s, 1, &[], 0, "ABCD", fa);
        let b = typed(&mut s, 2, &[], 0, "wxyz", fb);
        let text = s.same(&[a, b]);
        // a word typed backward is typed in reverse: the block is the word's letters in the order they end up
        let (wa, wb) = ("ABCD", "wxyz");
        let ra = if fa {
            wa.chars().rev().collect::<String>()
        } else {
            wa.to_string()
        };
        let rb = if fb {
            wb.chars().rev().collect::<String>()
        } else {
            wb.to_string()
        };
        assert!(is_two_blocks(&text, &ra, &rb), "two blocks, got {text:?}");
        // inside a text, between two chars
        let mut s = Sim::new();
        let base = s.ins(9, &[], 0, "01");
        let a = typed(&mut s, 1, &[base], 1, "ABCD", fa);
        let b = typed(&mut s, 2, &[base], 1, "wxyz", fb);
        let text = s.same(&[a, b]);
        let inner: String = text.chars().skip(1).take(8).collect();
        assert!(
            is_two_blocks(&inner, &ra, &rb),
            "two blocks inside, got {text:?}"
        );
        assert!(text.starts_with('0') && text.ends_with('1'));
        s.check_all();
    }
}

#[test]
fn three_writers_at_one_position_converge_in_every_delivery_order_with_any_intern_order() {
    let mut s = Sim::new();
    let base = s.ins(9, &[], 0, "01");
    let c1 = s.ins(1, &[base], 1, "p");
    let c2 = s.ins(2, &[base], 1, "q");
    let c3 = s.ins(3, &[base], 1, "r");
    let want = s.same(&[c1, c2, c3]);
    let perms = [
        [c1, c2, c3],
        [c1, c3, c2],
        [c2, c1, c3],
        [c2, c3, c1],
        [c3, c1, c2],
        [c3, c2, c1],
    ];
    for p in perms {
        let order = [base, p[0], p[1], p[2]];
        assert_eq!(replica(&s, &order).text(), want, "delivery order {order:?}");
    }
}

#[test]
fn one_char_deleted_by_two_and_by_three_writers() {
    for deleters in [2u8, 3] {
        let mut s = Sim::new();
        let base = s.ins(9, &[], 0, "abc");
        let ds: Vec<usize> = (0..deleters).map(|w| s.del(w + 1, &[base], 1, 1)).collect();
        assert_eq!(s.same(&ds), "ac");
        // one deleter has nothing to do for the other's delete
        let ops =
            s.g.transform(&s.version(&[ds[0]]), &s.version(&[ds[1]]), 2)
                .expect("transform");
        assert!(
            ops.is_empty(),
            "a char deleted already gives no op: {ops:?}"
        );
        // and a later event that follows all of them sees the char gone, and can retreat and advance each deleter
        let after = s.ins(7, &ds, 1, "Z");
        assert_eq!(s.same(&[after]), "aZc");
        s.check_all();
    }
}

#[test]
fn delete_of_a_base_char() {
    let mut s = Sim::new();
    let e0 = s.ins(9, &[], 0, "abcdef");
    let e1 = s.del(2, &[e0], 1, 1);
    let e2 = s.ins(3, &[e0], 1, "x");
    let e3 = s.del(4, &[e0], 0, 2);
    let e4 = s.del(5, &[e0], 4, 2);
    // from e1 to the others: the merge starts at e0, with the whole text as one run, and cuts it
    assert_eq!(
        s.moved(&[e1], &[e2, e3, e4]),
        s.oracle_text(&[e1, e2, e3, e4])
    );
    assert_eq!(
        s.moved(&[e2, e3], &[e1, e4]),
        s.oracle_text(&[e1, e2, e3, e4])
    );
    s.check_all();
}

#[test]
fn inserts_next_to_a_base_char_in_two_branches() {
    let mut s = Sim::new();
    let e0 = s.ins(9, &[], 0, "abc");
    let e1 = s.ins(1, &[e0], 1, "X");
    let e2 = s.ins(2, &[e0], 1, "Y");
    let e3 = s.ins(3, &[e0], 0, "Z");
    let e4 = s.ins(4, &[e0], 3, "W");
    let all = [e1, e2, e3, e4];
    let want = s.oracle_text(&all);
    assert_eq!(s.moved(&[e1], &[e2, e3, e4]), want);
    assert_eq!(s.moved(&[e2], &[e1, e3, e4]), want);
    assert_eq!(s.moved(&[e1, e2], &[e3, e4]), want);
    s.check_all();
}

#[test]
fn linear_history_of_200k_events_takes_the_fast_path_with_no_state() {
    let mut g = Graph::new();
    let mut at = Frontier::root();
    for i in 0..200_000usize {
        at = g
            .add(key(1), i as u64 + 1, &at, ListOp::Ins { pos: i, len: 1 })
            .expect("add");
    }
    let (ops, stats) = g
        .transform_with_stats(&Frontier::root(), &at, 0)
        .expect("transform");
    assert_eq!(ops.len(), 200_000);
    assert_eq!(stats.states, 0, "a linear history builds no state");
    assert_eq!(stats.applied, 0);
    // a middle version to the end: the tail only
    let mid = Frontier::one(Lv(99_999));
    let (tail, stats) = g
        .transform_with_stats(&mid, &at, 100_000)
        .expect("transform");
    assert_eq!(tail.len(), 100_000);
    assert_eq!(stats.states, 0);
}

#[test]
fn long_linear_prefix_with_a_short_fork_walks_only_the_fork() {
    let mut g = Graph::new();
    let mut at = Frontier::root();
    for i in 0..50_000usize {
        at = g
            .add(key(1), i as u64 + 1, &at, ListOp::Ins { pos: i, len: 1 })
            .expect("add");
    }
    let a = g
        .add(key(2), 1, &at, ListOp::Ins { pos: 5, len: 1 })
        .expect("add");
    let b = g
        .add(key(3), 1, &at, ListOp::Ins { pos: 5, len: 1 })
        .expect("add");
    let (ops, stats) = g.transform_with_stats(&a, &b, 50_001).expect("transform");
    assert_eq!(ops.len(), 1);
    assert_eq!(stats.states, 1);
    assert!(
        stats.applied <= 2,
        "the merge applied {} events: only the fork",
        stats.applied
    );
}

#[test]
fn overflow_gives_errors_not_panics() {
    // local versions: a graph with a small limit refuses the op that goes past it
    let mut g = Graph::with_lv_limit(5);
    let a = g
        .add(key(1), 1, &Frontier::root(), ListOp::Ins { pos: 0, len: 3 })
        .expect("3 of 5");
    let err = g
        .add(key(1), 2, &a, ListOp::Ins { pos: 3, len: 3 })
        .expect_err("6 of 5");
    assert_eq!(err.kind(), villa::Kind::Invalid);
    g.add(key(1), 3, &a, ListOp::Ins { pos: 3, len: 2 })
        .expect("5 of 5");
    // an op of no chars, a known id, and a parent that is not in the graph
    assert!(
        g.add(key(1), 9, &a, ListOp::Del { pos: 0, len: 0 })
            .is_err()
    );
    assert!(
        g.add(key(1), 1, &Frontier::root(), ListOp::Ins { pos: 0, len: 1 })
            .is_err()
    );
    assert!(
        g.add(
            key(1),
            10,
            &Frontier::one(Lv(77)),
            ListOp::Ins { pos: 0, len: 1 }
        )
        .is_err()
    );
    // a position beyond the text, where the merge knows the text (it starts at the empty version)
    let mut g = Graph::new();
    let x = g
        .add(key(1), 1, &Frontier::root(), ListOp::Ins { pos: 0, len: 1 })
        .expect("x");
    let y = g
        .add(key(2), 1, &Frontier::root(), ListOp::Ins { pos: 5, len: 1 })
        .expect("y");
    let err = g
        .transform(&Frontier::root(), &x.union(&y), 0)
        .expect_err("a position beyond the text");
    assert_eq!(err.kind(), villa::Kind::Invalid);
    // a delete past the end of the text is an error too
    let mut g = Graph::new();
    let x = g
        .add(key(1), 1, &Frontier::root(), ListOp::Ins { pos: 0, len: 2 })
        .expect("x");
    let d = g
        .add(key(2), 1, &x, ListOp::Del { pos: 1, len: 4 })
        .expect("d");
    let z = g
        .add(key(3), 1, &x, ListOp::Ins { pos: 0, len: 1 })
        .expect("z");
    assert!(g.transform(&Frontier::root(), &d.union(&z), 0).is_err());
    // a char deleted by 65,536 events at once: the advance of the last one is an error, not a wrap
    let mut g = Graph::new();
    let base = g
        .add(key(1), 1, &Frontier::root(), ListOp::Ins { pos: 0, len: 1 })
        .expect("base");
    let mut dels = Vec::new();
    for i in 0..65_536u32 {
        let mut w = [0u8; 16];
        w[..4].copy_from_slice(&i.to_le_bytes());
        w[15] = 2;
        let d = g
            .add(WriterKey(w), 1, &base, ListOp::Del { pos: 0, len: 1 })
            .expect("del");
        dels.push(d.0[0]);
    }
    let last = g
        .add(key(3), 1, &Frontier(dels), ListOp::Ins { pos: 0, len: 1 })
        .expect("the event after them all");
    let err = g
        .transform(&Frontier::root(), &last, 0)
        .expect_err("65,536 deletes of one char");
    assert_eq!(err.kind(), villa::Kind::Invalid);
}

const MAX_RESPREADS_36K: u64 = 2;

#[test]
fn key_respreads_stay_few() {
    // 36k one-char events typed at one place, forward, backward at the start (pos 0) and backward after the first char
    // (pos 1), with one concurrent event so that the merge builds a state: the order keys of the runs take steps of 2^20
    // from the neighbour that was typed later, and never need all the keys spread again
    for (name, at_pos) in [
        ("forward", None),
        ("backward at 0", Some(0)),
        ("backward at 1", Some(1)),
    ] {
        let mut g = Graph::new();
        let mut at = Frontier::root();
        for i in 0..36_000usize {
            let pos = match at_pos {
                None => i,
                Some(p) => p.min(i),
            };
            at = g
                .add(key(1), i as u64 + 1, &at, ListOp::Ins { pos, len: 1 })
                .expect("add");
        }
        let z = g
            .add(key(2), 1, &Frontier::root(), ListOp::Ins { pos: 0, len: 1 })
            .expect("z");
        let (_, stats) = g
            .transform_with_stats(&Frontier::root(), &at.union(&z), 0)
            .expect("merge");
        assert_eq!(stats.states, 1);
        assert!(
            stats.respreads <= MAX_RESPREADS_36K,
            "{} respreads typing {name}",
            stats.respreads,
        );
    }
}

#[test]
fn a_key_step_of_1_makes_the_keys_spread_again() {
    // the same typing with the smallest step: each new run takes the next key, the gaps close, and the keys are spread
    // again: the path that the large step never meets in the other tests
    let mut g = Graph::new();
    let mut at = Frontier::root();
    for i in 0..200usize {
        at = g
            .add(
                key(1),
                i as u64 + 1,
                &at,
                ListOp::Ins {
                    pos: i.min(1),
                    len: 1,
                },
            )
            .expect("add");
    }
    let z = g
        .add(key(2), 1, &Frontier::root(), ListOp::Ins { pos: 0, len: 1 })
        .expect("z");
    let to = at.union(&z);
    let (small, a) = g
        .transform_with_key_step(&Frontier::root(), &to, 0, 1)
        .expect("merge");
    let (large, b) = g
        .transform_with_stats(&Frontier::root(), &to, 0)
        .expect("merge");
    assert!(
        a.respreads > b.respreads && a.respreads > 10,
        "a step of 1 spread the keys again {} times, the large step {} times",
        a.respreads,
        b.respreads
    );
    assert_eq!(small, large, "the keys do not change the ops");
}

#[test]
fn branches_that_interleave_are_walked_one_after_the_other() {
    // two branches of n events from one base; their local versions interleave (a, b, a, b, ...). Taken in that order,
    // each event would switch branch and retreat and advance the whole branch it leaves: n squared steps. Branch by
    // branch, the merge leaves each branch once.
    let n = 3_000usize;
    let mut g = Graph::new();
    let base = g
        .add(
            key(9),
            1,
            &Frontier::root(),
            ListOp::Ins { pos: 0, len: 10 },
        )
        .expect("base");
    let (mut a, mut b) = (base.clone(), base.clone());
    for i in 0..n {
        a = g
            .add(key(1), i as u64 + 1, &a, ListOp::Ins { pos: 2 + i, len: 1 })
            .expect("a");
        b = g
            .add(key(2), i as u64 + 1, &b, ListOp::Ins { pos: 8 + i, len: 1 })
            .expect("b");
    }
    let (ops, stats) = g
        .transform_with_stats(&base, &a.union(&b), 10)
        .expect("merge");
    assert_eq!(ops.len(), 2 * n);
    assert_eq!(stats.applied, 2 * n as u64);
    assert!(
        stats.moved <= 2 * n as u64,
        "the merge moved the prepare version {} times for {} events",
        stats.moved,
        2 * n
    );
}

#[test]
fn an_op_beyond_the_text_is_an_error_on_every_path() {
    // the fast path (a chain): the length is followed op by op
    let mut g = Graph::new();
    let x = g
        .add(key(1), 1, &Frontier::root(), ListOp::Ins { pos: 0, len: 1 })
        .expect("x");
    let y = g
        .add(key(2), 1, &x, ListOp::Ins { pos: 5, len: 1 })
        .expect("y");
    for (from, len) in [(Frontier::root(), 0), (x.clone(), 1)] {
        let err = g.transform(&from, &y, len).expect_err("pos 5 of 1 char");
        assert_eq!(err.kind(), villa::Kind::Invalid);
    }
    let d = g
        .add(key(3), 1, &x, ListOp::Del { pos: 0, len: 2 })
        .expect("d");
    assert!(g.transform(&x, &d, 1).is_err(), "a delete of 2 in 1 char");
    // a merge that starts at a text (not the empty one): "abc", then q at the start in one branch, and in the other an
    // insert at 3 (the end: fine), an insert at 9, and a delete of 5 at 2
    let mut g = Graph::new();
    let e0 = g
        .add(key(9), 1, &Frontier::root(), ListOp::Ins { pos: 0, len: 3 })
        .expect("e0");
    let q = g
        .add(key(2), 1, &e0, ListOp::Ins { pos: 0, len: 1 })
        .expect("q");
    let end = g
        .add(key(3), 1, &e0, ListOp::Ins { pos: 3, len: 1 })
        .expect("at the end");
    let far = g
        .add(key(4), 1, &e0, ListOp::Ins { pos: 9, len: 1 })
        .expect("far");
    let long = g
        .add(key(5), 1, &e0, ListOp::Del { pos: 2, len: 5 })
        .expect("long");
    assert!(
        g.transform(&q, &end, 4).is_ok(),
        "an insert at the end of the text"
    );
    for bad in [&far, &long] {
        // from the start version, from a version after another branch, and from the start of time: all refuse it
        let err = g.transform(&q, bad, 4).expect_err("beyond the text");
        assert_eq!(err.kind(), villa::Kind::Invalid);
        let err = g.transform(&e0, bad, 3).expect_err("beyond the text");
        assert_eq!(err.kind(), villa::Kind::Invalid);
        let err = g
            .transform(&Frontier::root(), &bad.union(&q), 0)
            .expect_err("beyond the text");
        assert_eq!(err.kind(), villa::Kind::Invalid);
    }
    // a length that cannot be the length of the text at the start version
    assert!(
        g.transform(&q, &end, 1 << 33).is_err(),
        "a text of 2^32 chars or more"
    );
    assert!(
        g.transform(&Frontier::root(), &q.union(&end), 5).is_err(),
        "the start of time is an empty text"
    );
}

#[test]
fn locate_reports_at_deleted_and_absent() {
    let mut s = Sim::new();
    let e0 = s.ins(1, &[], 0, "abc");
    let e1 = s.del(2, &[e0], 1, 1);
    let e2 = s.ins(3, &[e0], 0, "x");
    let id = |e: usize, off: u32| CharId {
        writer: key(s.evs[e].writer),
        seq: s.evs[e].seq,
        off,
    };
    let b = id(e0, 1);
    let x = id(e2, 0);
    let at = |v: &[usize]| s.version(v);
    assert_eq!(
        s.g.locate(&[b, x], &at(&[e1])).expect("locate"),
        [Loc::Deleted(1), Loc::Absent]
    );
    assert_eq!(
        s.g.locate(&[b, x], &at(&[e2])).expect("locate"),
        [Loc::At(2), Loc::At(0)]
    );
    assert_eq!(
        s.g.locate(&[b, x], &at(&[e1, e2])).expect("locate"),
        [Loc::Deleted(2), Loc::At(0)]
    );
    assert_eq!(
        s.g.locate(&[b], &Frontier::root()).expect("locate"),
        [Loc::Absent]
    );
    // a char of a delete event is an error
    let bad = CharId {
        writer: key(2),
        seq: s.evs[e1].seq,
        off: 0,
    };
    assert!(s.g.locate(&[bad], &at(&[e1])).is_err());
}
