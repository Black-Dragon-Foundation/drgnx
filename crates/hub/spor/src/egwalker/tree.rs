//! The merge tree: the runs of one merge in document order, a B+ tree in one block of memory. Each run has a fixed
//! handle and a link to its leaf, and each node a link to its parent. So a position is found down from the root, and the
//! place of a known run up from its leaf. The tree lives for one merge, and no run leaves it.
//!
//! test-pattern: property (P). The model is a plain list of the runs in order.

use std::cmp::Ordering;

use super::state::Run;

/// The handle of a run: it stays the same while the tree lives.
pub(crate) type RunId = u32;

#[derive(Default)]
pub(crate) struct RunTree {
    runs: Vec<Run>,
}

impl RunTree {
    /// The chars of all runs that are in the prepare version, and in the effect version.
    pub(crate) fn total(&self) -> (u64, u64) {
        (0, 0)
    }

    /// Puts `run` after the run `prev` (none: at the start) and gives its handle.
    pub(crate) fn insert_after(&mut self, _prev: Option<RunId>, run: Run) -> RunId {
        self.runs.push(run);
        (self.runs.len() - 1) as RunId
    }

    pub(crate) fn run(&self, id: RunId) -> &Run {
        &self.runs[id as usize]
    }

    /// Changes a run; the sums above it follow.
    pub(crate) fn change(&mut self, _id: RunId, _f: impl FnOnce(&mut Run)) {}

    pub(crate) fn first(&self) -> Option<RunId> {
        None
    }

    pub(crate) fn next(&self, _id: RunId) -> Option<RunId> {
        None
    }

    /// The run that holds char `p` of the prepare version, and the char's offset in it.
    pub(crate) fn at_prep(&self, _p: u64) -> Option<(RunId, u64)> {
        None
    }

    /// The prepare chars and the effect chars before a run.
    pub(crate) fn before(&self, _id: RunId) -> (u64, u64) {
        (0, 0)
    }

    /// The order of two runs in the document.
    pub(crate) fn cmp(&self, _a: RunId, _b: RunId) -> Ordering {
        Ordering::Equal
    }

    /// The broken rule of the tree, if one: the sums, the links and the one depth of the leaves.
    #[cfg(test)]
    pub(crate) fn audit(&self) -> Result<(), String> {
        Ok(())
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
            key: 0,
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
            at = tree.next(id);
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
            prop_assert_eq!(tree.cmp(id, other), i.cmp(&j));
        }
        prop_assert_eq!(tree.at_prep(prep), None);
        Ok(())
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
                        let id = tree.insert_after(prev, run(next, *len));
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
