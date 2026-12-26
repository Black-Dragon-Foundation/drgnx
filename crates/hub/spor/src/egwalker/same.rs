//! The merge state on the merge tree against the state on the old tree: the same random inserts, deletes, changes of
//! the prepare version and lookups give the same results.
//!
//! test-pattern: property (P). The model is the old state.

use proptest::prelude::*;
use vefr::WriterKey;

use super::graph::Tie;
use super::old_state;
use super::state::{BASE_SPAN, Cid, Prep, State};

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
        let mut new = State::new(base);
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
            prop_assert_eq!(new.locate(c), old.locate(c), "where char {} is", c);
        }
        // a key step of 2^20 does not use up a gap in so few inserts
        prop_assert!(old.respreads <= ops.len() as u64);
    }
}
