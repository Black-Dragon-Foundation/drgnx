//! Task 8: the offline hour (two writers, no sync), at a size a normal run holds, and at the full size for the perf island.

use super::common::{bus, offline_hour, open, text_of};
use skra::Version;

fn run(each: usize) -> (usize, bool) {
    let dir = tempfile::tempdir().expect("a folder");
    let b = bus();
    let mut st = open(dir.path(), &b);
    let o = offline_hour(&mut st, each, 7);
    let r = st.merge(o.trunk, o.fork).expect("the merge");
    let text = text_of(&mut st, o.trunk, "src/big.rs");
    let same = text == o.reference;
    let evs = st
        .events(o.trunk, None, &Version::default())
        .expect("events");
    assert!(
        evs.len() > 2 * each,
        "both writers' events are in the trunk"
    );
    (r.conflicts.len(), same)
}

#[test]
fn offline_hour_at_a_tenth_merges_to_the_reference_with_planted_conflicts() {
    let (conflicts, same) = run(3_600);
    assert_eq!(conflicts, 3, "exactly the three planted pairs");
    assert!(same, "the merged text is the line-by-line reference");
}

#[test]
#[ignore = "K-perf: a timing bar (2 x 36k events)"]
fn offline_hour_merges_under_1s_with_planted_conflicts() {
    let dir = tempfile::tempdir().expect("a folder");
    let b = bus();
    let mut st = open(dir.path(), &b);
    let o = offline_hour(&mut st, 36_000, 7);
    let t = stund::real::Instant::now();
    let r = st.merge(o.trunk, o.fork).expect("the merge");
    let took = t.elapsed();
    assert_eq!(r.conflicts.len(), 3);
    assert_eq!(text_of(&mut st, o.trunk, "src/big.rs"), o.reference);
    assert!(took.as_secs_f64() < 1.0, "the merge took {took:?}");
}
