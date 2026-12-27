//! Task 8: merges, conflicts as events, resolutions.

use super::common::{Author, bus, open, take, text_of, writer};
use proptest::prelude::*;
use skra::{DocId, Event, Op, StreamId, TaskId, Version};
use spor::{Keep, MergeMode, Step, Store};

const TEN: &str = "l0\nl1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\n";

/// A trunk with the ten-line file, a fork of it, and two authors who both have seen the file.
struct Pair {
    st: Store,
    trunk: StreamId,
    fork: StreamId,
    doc: DocId,
    a: Author,
    b: Author,
    _dir: tempfile::TempDir,
}

fn pair(b2: &saman::Blocking) -> Pair {
    let dir = tempfile::tempdir().expect("a folder");
    let mut st = open(b2, dir.path(), &bus());
    let trunk = st.trunk("main").expect("a trunk");
    let (wa, wb) = (writer(&mut st, "a"), writer(&mut st, "b"));
    let mut a = Author::new(wa);
    let (doc, evs) = a.create("f.txt", TEN);
    take(b2, &mut st, trunk, &evs);
    let fork = st.fork(b2, trunk, TaskId(1)).expect("a fork");
    let mut b = Author::new(wb);
    b.see(&evs);
    Pair {
        st,
        trunk,
        fork,
        doc,
        a,
        b,
        _dir: dir,
    }
}

#[test]
fn non_overlapping_edits_merge_silently() {
    saman::entry(|b| {
        let mut p = pair(b);
        let e = p.a.insert(p.doc, 3, "A");
        take(b, &mut p.st, p.trunk, &[e]);
        let e = p.b.insert(p.doc, 3 * 8, "B");
        take(b, &mut p.st, p.fork, &[e]);
        let r = p.st.merge(b, p.trunk, p.fork).expect("a merge");
        assert!(r.conflicts.is_empty(), "lines 1 and 8 do not conflict");
        let want = TEN.replacen("l1", "Al1", 1).replacen("l8", "Bl8", 1);
        assert_eq!(text_of(b, &mut p.st, p.trunk, "f.txt"), want);
        assert!(p.st.conflicts(b, p.trunk).expect("conflicts").is_empty());
        assert!(
            matches!(
                p.st.stream(p.fork).expect("a stream").state,
                spor::StreamState::Merged { into, .. } if into == p.trunk
            ),
            "the fork is merged"
        );
    })
    .unwrap();
}

#[test]
fn adjacent_lines_conflict() {
    saman::entry(|b| {
        // lines 4 and 5 are adjacent: a conflict; lines 4 and 6 have one line between: none
        for (other, conflicts) in [(5usize, 1usize), (6, 0)] {
            let mut p = pair(b);
            let e = p.a.insert(p.doc, 3 * 4, "A");
            take(b, &mut p.st, p.trunk, &[e]);
            let e = p.b.insert(p.doc, 3 * other, "B");
            take(b, &mut p.st, p.fork, &[e]);
            let r = p.st.merge(b, p.trunk, p.fork).expect("a merge");
            assert_eq!(r.conflicts.len(), conflicts, "lines 4 and {other}");
            assert_eq!(
                p.st.conflicts(b, p.trunk).expect("conflicts").len(),
                conflicts
            );
        }
    })
    .unwrap();
}

#[test]
fn agent_fork_and_trunk_edit_conflict_is_stored() {
    saman::entry(|b| {
        let mut p = pair(b);
        let e = p.a.insert(p.doc, 3 * 4, "human ");
        take(b, &mut p.st, p.trunk, &[e]);
        let e = p.b.insert(p.doc, 3 * 4, "agent ");
        take(b, &mut p.st, p.fork, &[e]);
        let r = p.st.merge(b, p.trunk, p.fork).expect("a merge");
        assert_eq!(r.conflicts.len(), 1);
        assert!(matches!(
            r.modes.as_slice(),
            [(d, MergeMode::Chars)] if *d == p.doc
        ));
        // the conflict is an event in the log: after a restart it is still there, with both sides' text
        let id = r.conflicts[0];
        drop(p.st);
        let mut st = open(b, p._dir.path(), &bus());
        let cs = st.conflicts(b, p.trunk).expect("conflicts");
        assert_eq!(cs.len(), 1);
        assert_eq!(cs[0].id, id);
        assert_eq!(cs[0].doc, p.doc);
        assert_eq!(cs[0].lines, 4..5);
        let writers = [p.a.w, p.b.w];
        assert!(
            writers.iter().all(|w| cs[0].writers.contains(w)),
            "{:?}",
            cs[0].writers
        );
        let all = cs[0].texts.concat();
        assert!(
            all.contains("human ") && all.contains("agent "),
            "both sides are kept: {all:?}"
        );
        let evs = st
            .events(b, p.trunk, None, &Version::default())
            .expect("events");
        assert!(
            evs.iter()
                .any(|e| matches!(e.op, Op::Conflict { .. }) && e.id == id),
            "an Op::Conflict event"
        );
    })
    .unwrap();
}

#[test]
fn a_resolution_is_an_event_and_clears_the_conflict() {
    saman::entry(|b| {
        let mut p = pair(b);
        let ea = p.a.insert(p.doc, 3 * 4, "human ");
        take(b, &mut p.st, p.trunk, std::slice::from_ref(&ea));
        let eb = p.b.insert(p.doc, 3 * 4, "agent ");
        take(b, &mut p.st, p.fork, std::slice::from_ref(&eb));
        let r = p.st.merge(b, p.trunk, p.fork).expect("a merge");
        let c = r.conflicts[0];
        let hub = writer(&mut p.st, "resolver");
        // keep the human's side only
        let ev =
            p.st.resolve(b, p.trunk, c, vec![ea.id], hub)
                .expect("resolved");
        assert!(matches!(ev.op, Op::Resolve { conflict, .. } if conflict == c));
        assert!(p.st.conflicts(b, p.trunk).expect("conflicts").is_empty());
        let text = text_of(b, &mut p.st, p.trunk, "f.txt");
        assert!(text.contains("human l4"), "{text:?}");
        assert!(
            !text.contains("agent"),
            "the other side is taken back: {text:?}"
        );
        let evs =
            p.st.events(b, p.trunk, None, &Version::default())
                .expect("events");
        assert!(
            evs.iter().any(|e| e.id == ev.id),
            "the resolution is in the log"
        );
    })
    .unwrap();
}

#[test]
fn thirty_file_refactor_is_one_version() {
    saman::entry(|b2| {
        let dir = tempfile::tempdir().expect("a folder");
        let mut st = open(b2, dir.path(), &bus());
        let trunk = st.trunk("main").expect("a trunk");
        let (wa, wb) = (writer(&mut st, "a"), writer(&mut st, "agent"));
        let mut a = Author::new(wa);
        let mut docs = Vec::new();
        let mut base = Vec::new();
        for i in 0..30 {
            let (doc, evs) = a.create(&format!("src/m{i}.rs"), &format!("fn m{i}() {{}}\n"));
            docs.push(doc);
            base.extend(evs);
        }
        take(b2, &mut st, trunk, &base);
        let fork = st.fork(b2, trunk, TaskId(1)).expect("a fork");
        let mut b = Author::new(wb);
        b.see(&base);
        let refactor: Vec<Event> = docs.iter().map(|d| b.insert(*d, 0, "// moved\n")).collect();
        take(b2, &mut st, fork, &refactor);
        let before = st.version().expect("a version");
        let r = st.merge(b2, trunk, fork).expect("a merge");
        assert!(r.conflicts.is_empty());
        assert_eq!(
            st.version().expect("a version"),
            before + 1,
            "30 files, one commit, one change"
        );
        for i in 0..30 {
            assert_eq!(
                text_of(b2, &mut st, trunk, &format!("src/m{i}.rs")),
                format!("// moved\nfn m{i}() {{}}\n")
            );
        }
    })
    .unwrap();
}

#[test]
fn merging_a_stream_that_is_not_open_is_refused() {
    saman::entry(|b| {
        let mut p = pair(b);
        p.st.merge(b, p.trunk, p.fork).expect("an empty merge");
        assert!(
            p.st.merge(b, p.trunk, p.fork).is_err(),
            "a merged stream is merged once"
        );
        assert!(
            p.st.merge(b, p.trunk, p.trunk).is_err(),
            "never into itself"
        );
    })
    .unwrap();
}

fn shuffled_causal(evs: &[Event], seed: u64) -> Vec<Event> {
    // a random order of the events that keeps every event after its parents
    let mut rng = super::common::Rng::new(seed);
    let mut left: Vec<Event> = evs.to_vec();
    let mut out: Vec<Event> = Vec::new();
    while !left.is_empty() {
        let ready: Vec<usize> = (0..left.len())
            .filter(|&i| {
                left[i]
                    .parents
                    .0
                    .iter()
                    .all(|p| out.iter().any(|o| o.id == *p))
            })
            .collect();
        let pick = ready[rng.below(ready.len() as u64) as usize];
        out.push(left.remove(pick));
    }
    out
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 16, ..ProptestConfig::default() })]

    /// A log of concurrent writers gives the same text when it is replayed in the log's own order and in any shuffled
    /// order that keeps each event after its parents. Ties between concurrent events break by the events' own numbers,
    /// never by the order they arrived.
    #[test]
    fn a_log_with_concurrent_writers_replays_the_same_in_log_order_and_in_shuffled_causal_order(
        seed in 0u64..1_000,
        steps in proptest::collection::vec((0usize..3, 0usize..40, 0u8..3), 4..40),
    ) {
        // the case runs with the test thread's blocking token B
        saman::entry(|b| -> Result<(), TestCaseError> {
        let dir = tempfile::tempdir().expect("a folder");
        let mut st = open(b, dir.path(), &bus());
        let ws = [writer(&mut st, "a"), writer(&mut st, "b"), writer(&mut st, "c")];
        let mut au: Vec<Author> = ws.iter().map(|w| Author::new(*w)).collect();
        let (doc, base) = au[0].create("p.txt", "0123456789");
        au[1].see(&base);
        au[2].see(&base);
        let mut evs = base.clone();
        let mut lens = [10usize; 3];
        for (who, at, kind) in steps {
            // only writer 0 deletes, and never below 5 chars, so the text is never empty
            let ev = if kind == 0 && who == 0 && lens[who] > 5 {
                let pos = at % (lens[who] - 1);
                lens[who] -= 1;
                au[who].delete(doc, pos, 1, "?")
            } else {
                let pos = at % (lens[who] + 1);
                lens[who] += 1;
                au[who].insert(doc, pos, "z")
            };
            evs.push(ev);
        }
        let s1 = st.trunk("one").expect("a trunk");
        let s2 = st.trunk("two").expect("a trunk");
        take(b, &mut st, s1, &evs);
        let mut order = shuffled_causal(&evs, seed);
        // the creating events come first in any causal order
        order.sort_by_key(|e| !matches!(e.op, Op::Create { .. }));
        take(b, &mut st, s2, &order);
        let (t1, t2) = (text_of(b, &mut st, s1, "p.txt"), text_of(b, &mut st, s2, "p.txt"));
        prop_assert!(t1.len() >= 5, "the base is mostly left, the text is the replayed one: {t1:?}");
        prop_assert_eq!(t1, t2);
        Ok(())
        })
        .expect("the test thread takes the token")?;
    }
}

/// Two streams that an older drgnx wrote can have two events under one id: the merge says so and changes nothing.
#[test]
fn two_events_under_one_id_are_not_merged() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let trunk = st.trunk("main").expect("a trunk");
        let fork = st.fork(b, trunk, TaskId(1)).expect("a fork");
        let w = writer(&mut st, "a");
        take(
            b,
            &mut st,
            trunk,
            &Author::new(w).create("t.txt", "trunk").1,
        );
        take(b, &mut st, fork, &Author::new(w).create("f.txt", "fork").1);
        let version = st.version().expect("a version");
        let err = st
            .merge(b, trunk, fork)
            .expect_err("two events under one id")
            .to_string();
        assert!(
            err.contains(&format!("streams {} and {}", trunk.0, fork.0)),
            "names both streams: {err}"
        );
        assert!(err.contains("number 0"), "names the number: {err}");
        assert_eq!(st.version().expect("a version"), version, "nothing changed");
        assert_eq!(text_of(b, &mut st, trunk, "t.txt"), "trunk");
        assert_eq!(text_of(b, &mut st, fork, "f.txt"), "fork");
    })
    .unwrap();
}

#[derive(Clone, Copy, Debug)]
enum Act {
    Edit(usize),
    Fork,
    Compact(usize),
    Merge(usize),
}

fn act() -> impl Strategy<Value = Act> {
    prop_oneof![
        4 => (0usize..4).prop_map(Act::Edit),
        1 => Just(Act::Fork),
        1 => (0usize..4).prop_map(Act::Compact),
        1 => (1usize..4).prop_map(Act::Merge),
    ]
}

fn compact(b: &saman::Blocking, st: &mut Store, s: StreamId) {
    let head = st.stream_version(b, s).expect("a version");
    let keep = Keep {
        versions: vec![head],
    };
    while let Step::More { .. } = spor::compact_step(b, st, s, &keep, 4).expect("a step") {}
}

/// Every edit of one writer, in the trunk (slot 0) and in its forks, with compactions and merges in any order: after all
/// forks are merged each edit is in the trunk one time, or the merge of its fork was refused and it is still in the fork.
fn each_edit_lands_once_or_is_refused(b: &saman::Blocking, acts: &[Act]) {
    let d = tempfile::tempdir().expect("a folder");
    let mut st = open(b, d.path(), &bus());
    st.set_segment_events(2);
    let w = writer(&mut st, "a");
    // (stream, still open, its edits)
    let mut slots = vec![(st.trunk("main").expect("a trunk"), true, Vec::new())];
    let mut merged: Vec<usize> = Vec::new();
    let mut edits = 0usize;
    let ends = (1..4).map(Act::Merge);
    for act in acts.iter().copied().chain(ends) {
        match act {
            Act::Edit(i) => {
                let Some(slot) = slots.get_mut(i).filter(|s| s.1) else {
                    continue;
                };
                let mut au = Author::new(w);
                au.number_from(st.next_seq(w).expect("a number"));
                let (_, evs) = au.create(&format!("e{edits}.txt"), &format!("t{edits}"));
                take(b, &mut st, slot.0, &evs);
                slot.2.push(edits);
                edits += 1;
            }
            Act::Fork if slots.len() < 4 => {
                let task = TaskId(slots.len() as u64);
                let fork = st.fork(b, slots[0].0, task).expect("a fork");
                slots.push((fork, true, Vec::new()));
            }
            Act::Fork => {}
            Act::Compact(i) => {
                if let Some(slot) = slots.get(i) {
                    compact(b, &mut st, slot.0);
                }
            }
            Act::Merge(i) => {
                let trunk = slots[0].0;
                let Some(slot) = slots.get_mut(i).filter(|s| s.1) else {
                    continue;
                };
                match st.merge(b, trunk, slot.0) {
                    Ok(_) => {
                        slot.1 = false;
                        merged.push(i);
                    }
                    Err(e) => assert!(
                        e.to_string().contains("a compaction has folded"),
                        "no other reason to refuse: {e}"
                    ),
                }
            }
        }
    }
    let trunk = slots[0].0;
    let list = st
        .events(b, trunk, None, &Version::default())
        .expect("events");
    for (i, (s, _, own)) in slots.iter().enumerate() {
        let at = if i == 0 || merged.contains(&i) {
            trunk
        } else {
            *s
        };
        for n in own {
            let text = format!("t{n}");
            assert_eq!(
                text_of(b, &mut st, at, &format!("e{n}.txt")),
                text,
                "{acts:?}"
            );
            let times = list
                .iter()
                .filter(|e| matches!(&e.op, Op::Insert { text: t, .. } if *t == text))
                .count();
            assert!(times <= 1, "edit {n} is there {times} times: {acts:?}");
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 32, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn each_edit_is_merged_once_or_refused(acts in proptest::collection::vec(act(), 1..30)) {
        saman::entry(|b| each_edit_lands_once_or_is_refused(b, &acts)).expect("an entry");
    }
}
