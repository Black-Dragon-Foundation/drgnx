//! The merge tree: the runs of one merge in document order, a B+ tree in one block of memory. Each run has a fixed
//! handle and a link to its leaf, and each node a link to its parent. So a position is found down from the root, and the
//! place of a known run up from its leaf. The tree lives for one merge, and no run leaves it.
//!
//! test-pattern: property (P). The model is a plain list of the runs in order.

use std::cmp::Ordering;

use super::state::{Prep, Run, broken};

/// The handle of a run: it stays the same while the tree lives.
pub(crate) type RunId = u32;

/// The most children of a node.
const FAN: usize = 16;
/// The parent of the root.
const NONE: u32 = u32::MAX;

/// The prepare chars and the effect chars of a part of the document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Sum {
    prep: u64,
    eff: u64,
}

impl Sum {
    fn of(run: &Run) -> Sum {
        Sum {
            prep: if run.prep == Prep::Ins { run.len } else { 0 },
            eff: if run.eff { run.len } else { 0 },
        }
    }

    fn add(&mut self, o: Sum) {
        self.prep += o.prep;
        self.eff += o.eff;
    }

    fn take(&mut self, o: Sum) {
        self.prep -= o.prep;
        self.eff -= o.eff;
    }
}

/// The chars of a run that the prepare version has, deleted ones too (none for a `NotYet` run).
fn made_of(run: &Run) -> u64 {
    if run.prep == Prep::NotYet { 0 } else { run.len }
}

/// A node: the handles of its runs (a leaf) or of its nodes, and the sums of all below it.
struct Node {
    parent: u32,
    leaf: bool,
    sum: Sum,
    /// `made_of` all below; only the search for the first made run reads it
    made: u64,
    kids: Vec<u32>,
}

pub(crate) struct RunTree {
    nodes: Vec<Node>,
    /// each run, with its leaf
    runs: Vec<(Run, u32)>,
    root: u32,
    /// the calls of `next`: a test counts them, not the time
    #[cfg(test)]
    visited: std::cell::Cell<u64>,
}

impl Default for RunTree {
    fn default() -> RunTree {
        RunTree {
            nodes: vec![Node {
                parent: NONE,
                leaf: true,
                sum: Sum::default(),
                made: 0,
                kids: Vec::new(),
            }],
            runs: Vec::new(),
            root: 0,
            #[cfg(test)]
            visited: std::cell::Cell::new(0),
        }
    }
}

impl RunTree {
    fn node(&self, n: u32) -> &Node {
        &self.nodes[n as usize]
    }

    fn node_mut(&mut self, n: u32) -> &mut Node {
        &mut self.nodes[n as usize]
    }

    fn kid_sum(&self, leaf: bool, kid: u32) -> Sum {
        if leaf {
            Sum::of(self.run(kid))
        } else {
            self.node(kid).sum
        }
    }

    fn kid_made(&self, leaf: bool, kid: u32) -> u64 {
        if leaf {
            made_of(self.run(kid))
        } else {
            self.node(kid).made
        }
    }

    /// Where the child `kid` stands in the node `n`.
    fn index(&self, n: u32, kid: u32) -> villa::Result<usize> {
        let at = self.node(n).kids.iter().position(|&k| k == kid);
        at.ok_or_else(|| broken("a child is not in its node"))
    }

    fn leftmost_leaf(&self, mut n: u32) -> u32 {
        while !self.node(n).leaf {
            n = self.node(n).kids[0];
        }
        n
    }

    /// The chars of all runs that are in the prepare version, and in the effect version.
    pub(crate) fn total(&self) -> (u64, u64) {
        let sum = self.node(self.root).sum;
        (sum.prep, sum.eff)
    }

    /// Puts `run` after the run `prev` (none: at the start) and gives its handle.
    pub(crate) fn insert_after(&mut self, prev: Option<RunId>, run: Run) -> villa::Result<RunId> {
        let id = self.runs.len() as RunId;
        let (leaf, at) = match prev {
            Some(p) => {
                let leaf = self.runs[p as usize].1;
                (leaf, self.index(leaf, p)? + 1)
            }
            None => (self.leftmost_leaf(self.root), 0),
        };
        let (sum, made) = (Sum::of(&run), made_of(&run));
        self.runs.push((run, leaf));
        self.node_mut(leaf).kids.insert(at, id);
        let mut n = leaf;
        while n != NONE {
            let node = self.node_mut(n);
            node.sum.add(sum);
            node.made += made;
            n = node.parent;
        }
        self.split(leaf)?;
        Ok(id)
    }

    /// Cuts `n` and the nodes above it while they have too many children.
    fn split(&mut self, mut n: u32) -> villa::Result<()> {
        while self.node(n).kids.len() > FAN {
            let half = self.node(n).kids.len() / 2;
            let kids = self.node_mut(n).kids.split_off(half);
            let (leaf, parent) = (self.node(n).leaf, self.node(n).parent);
            let right = self.nodes.len() as u32;
            let mut sum = Sum::default();
            let mut made = 0;
            for &k in &kids {
                sum.add(self.kid_sum(leaf, k));
                made += self.kid_made(leaf, k);
                if leaf {
                    self.runs[k as usize].1 = right;
                } else {
                    self.node_mut(k).parent = right;
                }
            }
            self.node_mut(n).sum.take(sum);
            self.node_mut(n).made -= made;
            self.nodes.push(Node {
                parent,
                leaf,
                sum,
                made,
                kids,
            });
            if parent == NONE {
                let root = self.nodes.len() as u32;
                let mut total = self.node(n).sum;
                total.add(sum);
                self.nodes.push(Node {
                    parent: NONE,
                    leaf: false,
                    sum: total,
                    made: self.node(n).made + made,
                    kids: vec![n, right],
                });
                self.node_mut(n).parent = root;
                self.node_mut(right).parent = root;
                self.root = root;
                return Ok(());
            }
            let at = self.index(parent, n)? + 1;
            self.node_mut(parent).kids.insert(at, right);
            n = parent;
        }
        Ok(())
    }

    pub(crate) fn run(&self, id: RunId) -> &Run {
        &self.runs[id as usize].0
    }

    /// Changes a run; the sums above it follow.
    pub(crate) fn change(&mut self, id: RunId, f: impl FnOnce(&mut Run)) {
        let (run, leaf) = &mut self.runs[id as usize];
        let (old, old_made) = (Sum::of(run), made_of(run));
        f(run);
        let (new, new_made) = (Sum::of(run), made_of(run));
        let mut n = *leaf;
        while n != NONE {
            let node = self.node_mut(n);
            node.sum.add(new);
            node.sum.take(old);
            node.made = node.made + new_made - old_made;
            n = node.parent;
        }
    }

    pub(crate) fn first(&self) -> Option<RunId> {
        self.node(self.leftmost_leaf(self.root))
            .kids
            .first()
            .copied()
    }

    pub(crate) fn next(&self, id: RunId) -> villa::Result<Option<RunId>> {
        #[cfg(test)]
        self.visited.set(self.visited.get() + 1);
        let (mut n, mut kid) = (self.runs[id as usize].1, id);
        while n != NONE {
            let node = self.node(n);
            if let Some(&after) = node.kids.get(self.index(n, kid)? + 1) {
                if node.leaf {
                    return Ok(Some(after));
                }
                return Ok(self.node(self.leftmost_leaf(after)).kids.first().copied());
            }
            (n, kid) = (node.parent, n);
        }
        Ok(None)
    }

    /// The run that holds char `p` of the prepare version, and the char's offset in it.
    pub(crate) fn at_prep(&self, p: u64) -> Option<(RunId, u64)> {
        let (mut n, mut left) = (self.root, p);
        loop {
            let node = self.node(n);
            let mut down = None;
            for &k in &node.kids {
                let prep = self.kid_sum(node.leaf, k).prep;
                if left < prep {
                    down = Some(k);
                    break;
                }
                left -= prep;
            }
            let k = down?;
            if node.leaf {
                return Some((k, left));
            }
            n = k;
        }
    }

    /// The prepare chars and the effect chars before a run.
    pub(crate) fn before(&self, id: RunId) -> (u64, u64) {
        let mut sum = Sum::default();
        let (mut n, mut kid) = (self.runs[id as usize].1, id);
        while n != NONE {
            let node = self.node(n);
            for &k in node.kids.iter().take_while(|&&k| k != kid) {
                sum.add(self.kid_sum(node.leaf, k));
            }
            (n, kid) = (node.parent, n);
        }
        (sum.prep, sum.eff)
    }

    /// The first run at or after `id` that is not `NotYet`. It steps over each subtree that has none.
    pub(crate) fn made_from(&self, id: RunId) -> villa::Result<Option<RunId>> {
        if self.run(id).prep != Prep::NotYet {
            return Ok(Some(id));
        }
        let (mut n, mut kid) = (self.runs[id as usize].1, id);
        while n != NONE {
            let node = self.node(n);
            let after = &node.kids[self.index(n, kid)? + 1..];
            let found = after
                .iter()
                .copied()
                .find(|&k| self.kid_made(node.leaf, k) > 0);
            if let Some(k) = found {
                return Ok(Some(if node.leaf { k } else { self.first_made(k)? }));
            }
            (n, kid) = (node.parent, n);
        }
        Ok(None)
    }

    /// The first run below the node `n` that is not `NotYet`; the sum of `n` says that there is one.
    fn first_made(&self, mut n: u32) -> villa::Result<RunId> {
        loop {
            let node = self.node(n);
            let k = node
                .kids
                .iter()
                .copied()
                .find(|&k| self.kid_made(node.leaf, k) > 0)
                .ok_or_else(|| broken("a node lacks a run that its sum counts"))?;
            if node.leaf {
                return Ok(k);
            }
            n = k;
        }
    }
    /// The order of two runs in the document: their order in the first node that holds both.
    pub(crate) fn cmp(&self, a: RunId, b: RunId) -> villa::Result<Ordering> {
        if a == b {
            return Ok(Ordering::Equal);
        }
        let (mut x, mut y) = (a, b);
        let (mut over_x, mut over_y) = (self.runs[a as usize].1, self.runs[b as usize].1);
        // all leaves have one depth, so the two paths meet at one step
        while over_x != over_y {
            (x, y) = (over_x, over_y);
            (over_x, over_y) = (self.node(x).parent, self.node(y).parent);
        }
        Ok(self.index(over_x, x)?.cmp(&self.index(over_y, y)?))
    }

    /// How many times `next` was called.
    #[cfg(test)]
    pub(crate) fn visited(&self) -> u64 {
        self.visited.get()
    }

    /// The broken rule of the tree, if one: the sums, the links and the one depth of the leaves.
    #[cfg(test)]
    pub(crate) fn audit(&self) -> Result<(), String> {
        self.audit_node(self.root, NONE).map(|_| ())
    }

    #[cfg(test)]
    fn audit_node(&self, n: u32, parent: u32) -> Result<usize, String> {
        let node = self.node(n);
        if node.parent != parent {
            return Err(format!("node {n} has a wrong parent"));
        }
        if node.kids.len() > FAN || (node.kids.is_empty() && parent != NONE) {
            return Err(format!("node {n} has {} children", node.kids.len()));
        }
        let mut sum = Sum::default();
        let mut depth = None;
        for &k in &node.kids {
            sum.add(self.kid_sum(node.leaf, k));
            if node.leaf {
                if self.runs[k as usize].1 != n {
                    return Err(format!("run {k} has a wrong leaf"));
                }
            } else {
                let d = self.audit_node(k, n)?;
                if depth.replace(d).is_some_and(|had| had != d) {
                    return Err("leaves at two depths".into());
                }
            }
        }
        if sum != node.sum {
            return Err(format!("node {n} has wrong sums"));
        }
        if node
            .kids
            .iter()
            .map(|&k| self.kid_made(node.leaf, k))
            .sum::<u64>()
            != node.made
        {
            return Err(format!("node {n} has a wrong count of made chars"));
        }
        Ok(depth.unwrap_or(0) + 1)
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::super::state::Prep;
    use super::*;

    fn run(first: u64, len: u64) -> Run {
        Run {
            first,
            len,
            origin_left: None,
            origin_right: None,
            prep: Prep::Ins,
            eff: true,
        }
    }

    #[derive(Clone, Debug)]
    enum Op {
        Insert(f64, u64),
        Change(f64, u8, bool),
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            4 => (0.0f64..=1.0, 1u64..6).prop_map(|(at, len)| Op::Insert(at, len)),
            1 => (0.0f64..1.0, 0u8..3, any::<bool>()).prop_map(|(at, p, eff)| Op::Change(at, p, eff)),
        ]
    }

    /// The sums of the runs: prepare chars and effect chars.
    fn sums(tree: &RunTree, ids: &[RunId]) -> (u64, u64) {
        ids.iter().fold((0, 0), |(p, e), &id| {
            let r = tree.run(id);
            (
                p + if r.prep == Prep::Ins { r.len } else { 0 },
                e + if r.eff { r.len } else { 0 },
            )
        })
    }

    /// The tree says of each run what the list of runs says.
    fn same(tree: &RunTree, model: &[RunId]) -> Result<(), TestCaseError> {
        prop_assert_eq!(tree.audit(), Ok(()));
        prop_assert_eq!(tree.total(), sums(tree, model));
        let mut walked = Vec::new();
        let mut at = tree.first();
        while let Some(id) = at {
            walked.push(id);
            prop_assert!(walked.len() <= model.len(), "the walk does not end");
            at = tree.next(id).expect("the run is in the tree");
        }
        prop_assert_eq!(&walked, model);
        let mut prep = 0;
        for (i, &id) in model.iter().enumerate() {
            prop_assert_eq!(tree.before(id), sums(tree, &model[..i]));
            let r = tree.run(id);
            if r.prep == Prep::Ins {
                prop_assert_eq!(tree.at_prep(prep), Some((id, 0)));
                prop_assert_eq!(tree.at_prep(prep + r.len - 1), Some((id, r.len - 1)));
                prep += r.len;
            }
            let other = model[(i * 7 + 3) % model.len()];
            let j = (i * 7 + 3) % model.len();
            prop_assert_eq!(
                tree.cmp(id, other).expect("both are in the tree"),
                i.cmp(&j)
            );
            let made = model[i..]
                .iter()
                .copied()
                .find(|&id| tree.run(id).prep != Prep::NotYet);
            prop_assert_eq!(tree.made_from(id).expect("the run is in the tree"), made);
        }
        prop_assert_eq!(tree.at_prep(prep), None);
        Ok(())
    }
    #[test]
    fn a_run_that_its_leaf_lacks_is_an_error() {
        let mut tree = RunTree::default();
        let a = tree.insert_after(None, run(0, 1)).expect("an insert");
        let b = tree.insert_after(Some(a), run(1, 1)).expect("an insert");
        let leaf = tree.runs[a as usize].1;
        tree.nodes[leaf as usize].kids.retain(|&k| k != a);
        assert!(tree.next(a).is_err(), "next of a run that is not there");
        assert!(tree.cmp(a, b).is_err(), "cmp of a run that is not there");
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 24, failure_persistence: None, ..ProptestConfig::default() })]

        #[test]
        fn random_runs_keep_the_order_and_the_sums(ops in proptest::collection::vec(op(), 1..700)) {
            let mut tree = RunTree::default();
            let mut model: Vec<RunId> = Vec::new();
            let mut next = 0u64;
            for (n, o) in ops.iter().enumerate() {
                match o {
                    Op::Insert(at, len) => {
                        let at = (at * model.len() as f64) as usize;
                        let prev = at.checked_sub(1).map(|i| model[i]);
                        let id = tree
                            .insert_after(prev, run(next, *len))
                            .expect("an insert");
                        next += len;
                        model.insert(at, id);
                    }
                    Op::Change(at, p, eff) => {
                        if model.is_empty() {
                            continue;
                        }
                        let id = model[(at * model.len() as f64) as usize % model.len()];
                        let prep = [Prep::NotYet, Prep::Ins, Prep::Del(1)][usize::from(*p)];
                        tree.change(id, |r| {
                            r.prep = prep;
                            r.eff = *eff;
                        });
                    }
                }
                if n % 37 == 0 {
                    same(&tree, &model)?;
                }
            }
            same(&tree, &model)?;
        }
    }
}
