//! The event graph of one text list, and the walks on it.
//!
//! The graph keeps structure only: for each event its id, its parents, and the op as a position and a length. The text of
//! an insert and the text a delete removed are in the `skra` log, which is their one owner. One event is one node; a node
//! of n chars covers n consecutive local versions (`Lv`): char k of an insert is at `pos + k`, and a delete of n chars
//! deletes n times at `pos`.

use std::collections::{BTreeMap, BTreeSet};

use vefr::WriterKey;

/// A local version: one per char operation, in the order the graph learned them (so a parent always has a lower one).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Lv(pub u32);

/// A version: the last `Lv` of each event of its frontier, sorted. The empty frontier is the start of time.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Frontier(pub Vec<Lv>);

impl Frontier {
    /// The empty version (no event, an empty text).
    pub fn root() -> Frontier {
        Frontier(Vec::new())
    }

    /// The version that holds one event and all its ancestors.
    pub fn one(last: Lv) -> Frontier {
        Frontier(vec![last])
    }

    /// The version that holds all the events of both.
    pub fn union(&self, other: &Frontier) -> Frontier {
        let mut all = self.0.clone();
        all.extend_from_slice(&other.0);
        all.sort();
        all.dedup();
        Frontier(all)
    }
}

/// An op on the text list: chars are counted in chars, never bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListOp {
    /// `len` chars inserted at `pos`.
    Ins { pos: usize, len: usize },
    /// `len` chars deleted at `pos`.
    Del { pos: usize, len: usize },
}

/// One char of an insert event: the event's id and the char's offset in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CharId {
    pub writer: WriterKey,
    pub seq: u64,
    pub off: u32,
}

/// The key two chars are ordered by when they were typed at one place concurrently: the writer's 16 bytes, then the
/// event's seq, then the offset. Never an `Lv` or an interned index (those differ on each replica).
pub(crate) type Tie = (WriterKey, u64, u32);

#[derive(Clone, Debug)]
pub(crate) struct Node {
    pub first: Lv,
    pub len: u32,
    pub writer: WriterKey,
    pub seq: u64,
    pub parents: Vec<Lv>,
    /// The nodes of `parents` (a parent is always the last `Lv` of a node).
    pub pidx: Vec<usize>,
    pub ins: bool,
    pub pos: usize,
}

impl Node {
    pub fn last(&self) -> Lv {
        Lv(self.first.0 + self.len - 1)
    }
}

/// What the walk back from two versions found (every list ascending by node).
#[derive(Debug, Default)]
pub(crate) struct Window {
    /// The most recent version that splits all the events of both versions: a merge starts from the text there.
    pub v: Vec<usize>,
    pub shared: Vec<usize>,
    pub only_a: Vec<usize>,
    pub only_b: Vec<usize>,
}

/// The events of one text list.
#[derive(Debug)]
pub struct Graph {
    pub(crate) nodes: Vec<Node>,
    by_id: BTreeMap<(WriterKey, u64), usize>,
    frontier: Frontier,
    next_lv: u64,
    lv_limit: u64,
}

impl Default for Graph {
    fn default() -> Graph {
        Graph::new()
    }
}

fn push(q: &mut BTreeMap<usize, u8>, key: usize, flags: u8) {
    *q.entry(key).or_insert(0) |= flags;
}

/// `push`, and keeps `open`: how many entries of the queue have a flag other than 3.
fn push_counted(q: &mut BTreeMap<usize, u8>, key: usize, flags: u8, open: &mut usize) {
    let e = q.entry(key).or_insert(0);
    let before = *e;
    *e |= flags;
    if before == 0 && *e != 3 {
        *open += 1;
    } else if before != 0 && before != 3 && *e == 3 {
        *open -= 1;
    }
}

impl Graph {
    pub fn new() -> Graph {
        Graph::with_lv_limit(u32::MAX)
    }

    /// A graph that refuses an op that would take its local versions past `limit` (a test's small limit; the real one
    /// is `u32::MAX`).
    pub fn with_lv_limit(limit: u32) -> Graph {
        Graph {
            nodes: Vec::new(),
            by_id: BTreeMap::new(),
            frontier: Frontier::root(),
            next_lv: 0,
            lv_limit: u64::from(limit),
        }
    }

    /// The events no other event follows.
    pub fn frontier(&self) -> &Frontier {
        &self.frontier
    }

    /// How many events the graph holds.
    pub fn events(&self) -> usize {
        self.nodes.len()
    }

    /// The node that holds `lv`.
    pub(crate) fn node_of(&self, lv: Lv) -> Option<usize> {
        let i = self.nodes.partition_point(|n| n.first <= lv);
        let i = i.checked_sub(1)?;
        (lv <= self.nodes[i].last()).then_some(i)
    }

    /// The node whose last `Lv` is `lv`: what a version names.
    fn frontier_node(&self, lv: Lv) -> villa::Result<usize> {
        match self.node_of(lv) {
            Some(i) if self.nodes[i].last() == lv => Ok(i),
            _ => Err(villa::Error::invalid(
                "a version names an event the graph does not hold",
            )),
        }
    }

    /// The nodes of a version, sorted.
    pub(crate) fn nodes_of(&self, f: &Frontier) -> villa::Result<Vec<usize>> {
        let mut v =
            f.0.iter()
                .map(|lv| self.frontier_node(*lv))
                .collect::<villa::Result<Vec<_>>>()?;
        v.sort_unstable();
        v.dedup();
        Ok(v)
    }

    /// The version that holds the events with these ids (and their ancestors).
    pub fn version_of(&self, ids: &[(WriterKey, u64)]) -> villa::Result<Frontier> {
        let mut v = Vec::with_capacity(ids.len());
        for id in ids {
            let i = self.by_id.get(id).ok_or_else(|| {
                villa::Error::not_found("an event of the version is not in the graph")
            })?;
            v.push(self.nodes[*i].last());
        }
        v.sort();
        v.dedup();
        Ok(Frontier(v))
    }

    /// The node of an event id.
    pub(crate) fn node_by_id(&self, writer: WriterKey, seq: u64) -> Option<usize> {
        self.by_id.get(&(writer, seq)).copied()
    }

    /// The tie-break key of the char with this `Lv`.
    pub(crate) fn tie(&self, lv: Lv) -> Tie {
        match self.node_of(lv) {
            Some(i) => {
                let n = &self.nodes[i];
                (n.writer, n.seq, lv.0 - n.first.0)
            }
            None => (WriterKey::default(), 0, 0),
        }
    }

    /// Adds one event with these parents and returns the version that holds it (it and its ancestors). A parent is the
    /// last `Lv` of an event the graph holds. An op of 0 chars, a known id, a parent the graph does not hold, and an
    /// op that would go past the local-version limit are errors.
    pub fn add(
        &mut self,
        writer: WriterKey,
        seq: u64,
        parents: &Frontier,
        op: ListOp,
    ) -> villa::Result<Frontier> {
        let (ins, pos, len) = match op {
            ListOp::Ins { pos, len } => (true, pos, len),
            ListOp::Del { pos, len } => (false, pos, len),
        };
        if len == 0 {
            return Err(villa::Error::invalid("an op of 0 chars"));
        }
        let len32 = u32::try_from(len)
            .map_err(|_| villa::Error::invalid("an op of more than 2^32 chars"))?;
        if self.by_id.contains_key(&(writer, seq)) {
            return Err(villa::Error::conflict("the graph holds this event already"));
        }
        let end = self.next_lv + u64::from(len32);
        if end > self.lv_limit {
            return Err(villa::Error::invalid(
                "the graph holds the most ops it can (local versions overflow)",
            ));
        }
        let pidx = self.nodes_of(parents)?;
        let mut plv: Vec<Lv> = pidx.iter().map(|i| self.nodes[*i].last()).collect();
        plv.sort();
        let first = Lv(self.next_lv as u32);
        let node = Node {
            first,
            len: len32,
            writer,
            seq,
            parents: plv,
            pidx,
            ins,
            pos,
        };
        let last = node.last();
        let idx = self.nodes.len();
        let gone: BTreeSet<Lv> = node.parents.iter().copied().collect();
        self.nodes.push(node);
        self.by_id.insert((writer, seq), idx);
        self.next_lv = end;
        self.frontier.0.retain(|lv| !gone.contains(lv));
        self.frontier.0.push(last);
        self.frontier.0.sort();
        Ok(Frontier::one(last))
    }

    /// The walk back from two versions (the paper's section 3.5). It starts with the events of `a` and `b` in a queue
    /// ordered by node (a node's parents always come before it, so the highest node is never an ancestor of another
    /// in the queue), pops the highest, marks it as an ancestor of `a`, of `b` or of both, and pushes its parents. An
    /// event can be pushed more than once (a diamond): the queue holds one entry for each node, and joins their flags.
    /// The first time the queue holds one entry that is an ancestor of both (or the start of time), that entry is `v`,
    /// the most recent version that splits the events of both: all the events popped before are its descendants, and
    /// all the others are its ancestors. `forbid` names nodes that `v` must not be (they must be applied).
    pub(crate) fn window(
        &self,
        a: &[usize],
        b: &[usize],
        forbid: &BTreeSet<usize>,
    ) -> villa::Result<Window> {
        let mut q: BTreeMap<usize, u8> = BTreeMap::new();
        for i in a {
            push(&mut q, i + 1, 1);
        }
        for i in b {
            push(&mut q, i + 1, 2);
        }
        let mut w = Window::default();
        loop {
            if q.len() <= 1 {
                match q.iter().next() {
                    None => break,
                    Some((0, _)) => break,
                    Some((k, 3)) if !forbid.contains(&(k - 1)) => {
                        w.v = vec![k - 1];
                        break;
                    }
                    _ => {}
                }
            }
            let Some((k, f)) = q.pop_last() else { break };
            if k == 0 {
                continue;
            }
            let node = &self.nodes[k - 1];
            match f {
                3 => w.shared.push(k - 1),
                1 => w.only_a.push(k - 1),
                _ => w.only_b.push(k - 1),
            }
            if node.pidx.is_empty() {
                push(&mut q, 0, f);
            }
            for p in &node.pidx {
                push(&mut q, p + 1, f);
            }
        }
        w.shared.reverse();
        w.only_a.reverse();
        w.only_b.reverse();
        Ok(w)
    }

    /// The events of one version that the other lacks, over all ancestors (not over frontiers): `(only a, only b)`,
    /// each newest first.
    pub(crate) fn diff(&self, a: &[usize], b: &[usize]) -> (Vec<usize>, Vec<usize>) {
        let mut q: BTreeMap<usize, u8> = BTreeMap::new();
        // how many entries of the queue are not yet an ancestor of both (flag 3): the walk ends when there is none
        let mut open = 0usize;
        for i in a {
            push_counted(&mut q, i + 1, 1, &mut open);
        }
        for i in b {
            push_counted(&mut q, i + 1, 2, &mut open);
        }
        let (mut only_a, mut only_b) = (Vec::new(), Vec::new());
        while open > 0 {
            let Some((k, f)) = q.pop_last() else { break };
            if f != 3 {
                open -= 1;
            }
            if k == 0 {
                continue;
            }
            match f {
                1 => only_a.push(k - 1),
                2 => only_b.push(k - 1),
                _ => {}
            }
            let node = &self.nodes[k - 1];
            if node.pidx.is_empty() {
                push_counted(&mut q, 0, f, &mut open);
            }
            for p in &node.pidx {
                push_counted(&mut q, p + 1, f, &mut open);
            }
        }
        (only_a, only_b)
    }

    /// The events of `set` (ascending nodes, so parents first) in an order that goes down one branch to its end before
    /// it takes another: among the events that are ready, the child of the event just applied goes first. Applying
    /// them in node order would switch branch at each event when the branches' local versions interleave, and each
    /// switch retreats and advances the whole branch. An event whose parents are outside `set` is ready at once.
    pub(crate) fn branch_order(&self, set: &[usize]) -> Vec<usize> {
        let at = |n: usize| set.binary_search(&n).ok();
        let mut waiting: Vec<usize> = set
            .iter()
            .map(|&n| {
                self.nodes[n]
                    .pidx
                    .iter()
                    .filter(|&&p| at(p).is_some())
                    .count()
            })
            .collect();
        let mut children: Vec<Vec<usize>> = vec![Vec::new(); set.len()];
        for (i, &n) in set.iter().enumerate() {
            for &p in &self.nodes[n].pidx {
                if let Some(pi) = at(p) {
                    children[pi].push(i);
                }
            }
        }
        // a stack: the lowest ready index is on top, and the children of an event go on top of it
        let mut ready: Vec<usize> = (0..set.len()).rev().filter(|&i| waiting[i] == 0).collect();
        let mut out = Vec::with_capacity(set.len());
        while let Some(i) = ready.pop() {
            out.push(set[i]);
            for &c in children[i].iter().rev() {
                waiting[c] -= 1;
                if waiting[c] == 0 {
                    ready.push(c);
                }
            }
        }
        out
    }
}
