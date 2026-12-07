//! The timing bar of the merge engine (real time is what it measures). It is marked `K-perf` and runs on the perf island.
//!
//! test-pattern: timing (real time on purpose; no files).

use spor::egwalker::{Frontier, Graph, ListOp};
use vefr::WriterKey;

const EACH: usize = 36_000;

/// A text of 1,000 chars, then two writers who each type 36,000 chars, one event for each char, at their own place:
/// the shape of "offline for an hour, two writers".
fn two_writers() -> (Graph, Frontier, Frontier, Frontier) {
    let mut g = Graph::new();
    let base = g
        .add(
            WriterKey([9; 16]),
            1,
            &Frontier::root(),
            ListOp::Ins { pos: 0, len: 1_000 },
        )
        .expect("base");
    let mut a = base.clone();
    let mut b = base.clone();
    for i in 0..EACH {
        a = g
            .add(
                WriterKey([1; 16]),
                i as u64 + 1,
                &a,
                ListOp::Ins {
                    pos: 100 + i,
                    len: 1,
                },
            )
            .expect("a");
        b = g
            .add(
                WriterKey([2; 16]),
                i as u64 + 1,
                &b,
                ListOp::Ins {
                    pos: 900 + i,
                    len: 1,
                },
            )
            .expect("b");
    }
    (g, base, a, b)
}

#[test]
#[ignore = "K-perf: a timing bar"]
fn merge_two_writers_of_36k_events_each_under_one_second() {
    let (g, _, a, b) = two_writers();
    let t = stund::real::Instant::now();
    let ops = g.transform(&a, &b, 1_000 + EACH).expect("merge");
    let took = t.elapsed();
    assert_eq!(ops.len(), EACH);
    assert!(took.as_secs_f64() < 1.0, "the merge took {took:?}");
}

/// The whole of both branches in one merge, from their common base: the local versions of the two branches interleave
/// (a, b, a, b, ...), and a merge that applied them in that order would switch branch at every event.
#[test]
#[ignore = "K-perf: a timing bar"]
fn merge_of_both_36k_branches_from_the_base_under_two_seconds() {
    let (g, base, a, b) = two_writers();
    let t = stund::real::Instant::now();
    let ops = g.transform(&base, &a.union(&b), 1_000).expect("merge");
    let took = t.elapsed();
    assert_eq!(ops.len(), 2 * EACH);
    assert!(took.as_secs_f64() < 2.0, "the merge took {took:?}");
}
