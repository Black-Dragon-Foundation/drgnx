//! Task 7b: a stream's life as one state type and one writer, and its change on the bus after the commit.

use std::collections::BTreeMap;

use super::common::{Author, bus, fresh_writer, on, open, take, writer};
use proptest::prelude::*;
use skra::{StreamId, TaskId, Version};
use spor::{CloseWhy, Store, StreamEvent, StreamState, transition};
use straumr::{Cursor, Delivery, Delta, StoreId};

fn drain(sub: &mut straumr::Subscription) -> Vec<Delivery> {
    std::iter::from_fn(|| sub.try_next()).collect()
}

fn versions(d: &[Delivery]) -> Vec<u64> {
    d.iter()
        .filter_map(|d| match d {
            Delivery::Change(c) => Some(c.version),
            Delivery::Resync(_) => None,
        })
        .collect()
}

fn streams_store() -> StoreId {
    StoreId::from("streams")
}

#[test]
fn a_duplicate_command_returns_its_first_outcome() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        drop(open(b, d.path(), &bus()));
        let mut conn = urdr::open_fixture(&d.path().join("streams.db")).expect("the file");
        let tx = conn.transaction().expect("a transaction");
        let s = StreamId(5);
        let (first, _) = transition(
            &tx,
            s,
            &StreamEvent::Trunk {
                branch: "main".into(),
            },
            "agent-1",
            "req-1",
        )
        .expect("the first command");
        assert!(matches!(first, StreamState::Open { .. }));
        let v = urdr::version::current(&tx, "streams").expect("the version");
        assert_eq!(v, 1, "the command was one commit");
        let (again, effects) = transition(
            &tx,
            s,
            &StreamEvent::Close(CloseWhy::User),
            "agent-1",
            "req-1",
        )
        .expect("the duplicate");
        assert_eq!(again, first, "the first outcome, not a close");
        assert!(effects.is_empty(), "nothing is done twice");
        assert_eq!(
            urdr::version::current(&tx, "streams").expect("the version"),
            v,
            "the duplicate changed nothing"
        );
        let (closed, _) = transition(
            &tx,
            s,
            &StreamEvent::Close(CloseWhy::User),
            "agent-1",
            "req-2",
        )
        .expect("another request");
        assert_eq!(
            closed,
            StreamState::Closed {
                why: CloseWhy::User
            }
        );
    })
    .unwrap();
}

#[test]
fn an_unacked_push_ends_lost_after_a_restart() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().expect("a folder");
        let b = bus();
        let mut st = open(b2, d.path(), &b);
        let trunk = st.trunk(&on("main")).expect("a trunk");
        let fork = st.fork(b2, trunk, TaskId(1)).expect("a fork");
        let w = writer(&mut st, "a");
        let mut au = Author::new(w);
        let (_, evs) = au.create("a.txt", "hi");
        take(b2, &mut st, fork, &evs);
        st.merge(b2, trunk, fork).expect("a merge");
        let pushes = |st: &Store| {
            st.effects()
                .expect("effects")
                .into_iter()
                .filter(|e| e.kind == "push_mirror")
                .count()
        };
        assert_eq!(pushes(&st), 1, "the merge into a trunk asks for a push");
        drop(st);
        let st = open(b2, d.path(), &b);
        assert_eq!(
            pushes(&st),
            0,
            "an at-most-once effect is never handed out again"
        );
        let notices: Vec<_> = st
            .effects()
            .expect("effects")
            .into_iter()
            .filter(|e| e.kind == "notice" && e.payload.contains("push-lost"))
            .collect();
        assert_eq!(notices.len(), 1, "the user is told, once");
        drop(st);
        let st = open(b2, d.path(), &b);
        let again: Vec<_> = st
            .effects()
            .expect("effects")
            .into_iter()
            .filter(|e| e.kind == "notice" && e.payload.contains("push-lost"))
            .collect();
        assert_eq!(again.len(), 1, "a second restart adds no second notice");
    })
    .unwrap();
}

/// Review Focus 6: a restart after a commit republishes nothing and loses no effect.
#[test]
fn a_restart_after_the_commit_republishes_nothing_twice_and_loses_nothing() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().expect("a folder");
        let b = bus();
        let mut st = open(b2, d.path(), &b);
        let s = st.trunk(&on("main")).expect("a trunk");
        let head = b.head(&streams_store()).expect("registered");
        let mut sub = b.subscribe([Cursor {
            store: streams_store(),
            instance_id: head.instance_id.clone(),
            version: head.version,
        }]);
        let w = writer(&mut st, "a");
        let mut au = Author::new(w);
        let (doc, mut evs) = au.create("a.txt", "one");
        let taken = take(b2, &mut st, s, &evs);
        assert_eq!(taken.version, head.version + 1);
        let got = drain(&mut sub);
        assert_eq!(
            versions(&got),
            vec![taken.version],
            "one change for the commit"
        );
        let Delivery::Change(c) = &got[0] else {
            panic!("a change");
        };
        assert!(
            matches!(&c.delta, Delta::Streams { streams, docs }
            if streams.contains(&s.0.to_string()) && docs.contains(&doc.0.to_string())),
            "the delta names the stream and the document: {:?}",
            c.delta
        );
        let before = st.effects().expect("effects");
        assert!(
            before.iter().any(|e| e.kind == "materialise"),
            "the take asks for its files"
        );
        drop(st);
        // the hub restarts with its bus: the store registers what its file holds
        let mut st = open(b2, d.path(), &b);
        assert!(
            drain(&mut sub).is_empty(),
            "nothing is published again at the restart"
        );
        assert_eq!(
            st.effects().expect("effects"),
            before,
            "the unacknowledged at-least-once effects come back"
        );
        evs = vec![au.insert(doc, 3, "!")];
        let next = take(b2, &mut st, s, &evs);
        assert_eq!(next.version, taken.version + 1);
        assert_eq!(
            versions(&drain(&mut sub)),
            vec![next.version],
            "the next commit is the next version, once"
        );
    })
    .unwrap();
}

/// The case that the property test shrank to (`proptest-regressions/lifecycle.txt`): a stream merges another stream's
/// events, and a new author (a new writer) then writes to it. A writer is its registered name, so the new author must
/// have a name of its own: under a name that a merged event already carries, its first events repeat that event's ids
/// and the take adds none of them.
#[test]
fn a_new_author_on_a_stream_that_merged_older_events_has_all_its_events_taken() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().expect("a folder");
        let b = bus();
        let mut st = open(b2, d.path(), &b);
        let trunk = st.trunk(&on("main")).expect("a trunk");
        let fork = st.fork(b2, trunk, TaskId(1)).expect("a fork");
        let mut named = 0u64;
        let first = fresh_writer(&mut st, &mut named);
        let (_, evs) = Author::new(first).create("a.txt", "x");
        let t = take(b2, &mut st, trunk, &evs);
        assert_eq!(
            t.added as usize,
            evs.len(),
            "the first author's events are new"
        );
        st.merge(b2, fork, trunk)
            .expect("the fork takes the trunk's events");
        assert!(
            matches!(
                st.stream(trunk).expect("a stream").state,
                StreamState::Merged { .. }
            ),
            "the trunk is merged and takes no edit"
        );
        let second = fresh_writer(&mut st, &mut named);
        assert_ne!(first, second, "a new author is a new writer");
        let (_, evs) = Author::new(second).create("b.txt", "y");
        let t = take(b2, &mut st, fork, &evs);
        assert_eq!(
            t.added as usize,
            evs.len(),
            "all of the new author's events are taken"
        );
        assert_eq!(t.duplicates, 0, "none of them was in the stream already");
    })
    .unwrap();
}

#[derive(Clone, Debug)]
enum Cmd {
    Fork(usize),
    Take(usize),
    Merge(usize, usize),
    Close(usize),
    Reopen,
    Crash(usize),
}

fn cmd() -> impl Strategy<Value = Cmd> {
    prop_oneof![
        (0..8usize).prop_map(Cmd::Fork),
        (0..8usize).prop_map(Cmd::Take),
        (0..8usize, 0..8usize).prop_map(|(a, b)| Cmd::Merge(a, b)),
        (0..8usize).prop_map(Cmd::Close),
        Just(Cmd::Reopen),
        (0..8usize).prop_map(Cmd::Crash),
    ]
}

fn open_of(st: &Store, s: StreamId) -> bool {
    matches!(
        st.stream(s).expect("a stream").state,
        StreamState::Open { .. }
    )
}

fn states(st: &Store, ids: &[StreamId]) -> Vec<StreamState> {
    ids.iter()
        .map(|s| st.stream(*s).expect("a stream").state)
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 24, ..ProptestConfig::default() })]

    /// Random forks, takes, merges, closes, crashes before a commit and restarts: every stream is open, merged into
    /// another stream, or closed with its reason; a merged or closed stream takes no edit; a restart twice is a restart
    /// once; every commit publishes exactly one change, one version after the one before.
    #[test]
    fn stream_lifecycle_props(cmds in proptest::collection::vec(cmd(), 1..24)) {
        // the case runs with the test thread's blocking token B2
        saman::entry(|b2| -> Result<(), TestCaseError> {
        let d = tempfile::tempdir().expect("a folder");
        let b = bus();
        let mut st = open(b2, d.path(), &b);
        let mut ids = vec![st.trunk(&on("main")).expect("a trunk")];
        let head = b.head(&streams_store()).expect("registered");
        let mut sub = b.subscribe([Cursor {
            store: streams_store(),
            instance_id: head.instance_id,
            version: head.version,
        }]);
        let mut version = st.version().expect("a version");
        // one author and one document for each stream: no two streams write the same document, so no merge conflicts
        let mut authors: BTreeMap<StreamId, (Author, Option<skra::DocId>)> = BTreeMap::new();
        // a writer is its name: an author that starts again after a refused take needs a name no other author had
        let mut named = 0u64;
        for cmd in cmds {
            let committed = match cmd {
                Cmd::Fork(i) => {
                    let p = ids[i % ids.len()];
                    match st.fork(b2, p, TaskId(ids.len() as u64)) {
                        Ok(s) => {
                            prop_assert!(open_of(&st, p));
                            ids.push(s);
                            true
                        }
                        Err(_) => {
                            prop_assert!(!open_of(&st, p), "only a stream that is not open refuses a fork");
                            false
                        }
                    }
                }
                Cmd::Take(i) => {
                    let s = ids[i % ids.len()];
                    let n = authors.len();
                    let (au, doc) = authors.entry(s).or_insert_with(|| {
                        (Author::new(fresh_writer(&mut st, &mut named)), None)
                    });
                    let evs = match *doc {
                        None => {
                            let (d, evs) = au.create(&format!("f{n}.txt"), "x");
                            *doc = Some(d);
                            evs
                        }
                        Some(d) => vec![au.insert(d, 0, "y")],
                    };
                    match st.take(b2, s, &evs, &spor::Cause::default(), spor::TakeFrom::Tool) {
                        Ok(t) => {
                            prop_assert!(open_of(&st, s));
                            prop_assert_eq!(t.added as usize, evs.len());
                            true
                        }
                        Err(_) => {
                            prop_assert!(!open_of(&st, s), "only a stream that is not open refuses an edit");
                            // the author's numbers moved on; start again with the next batch
                            authors.remove(&s);
                            false
                        }
                    }
                }
                Cmd::Merge(i, j) => {
                    let (into, from) = (ids[i % ids.len()], ids[j % ids.len()]);
                    let ok = into != from && open_of(&st, into) && open_of(&st, from);
                    match st.merge(b2, into, from) {
                        Ok(_) => {
                            prop_assert!(ok, "a merge of streams that are not both open must be refused");
                            let merged = matches!(
                                st.stream(from).expect("a stream").state,
                                StreamState::Merged { into: x, .. } if x == into
                            );
                            prop_assert!(merged, "the source is merged into the target");
                            true
                        }
                        Err(_) => {
                            prop_assert!(!ok, "a merge of two open streams must succeed");
                            false
                        }
                    }
                }
                Cmd::Close(i) => {
                    let s = ids[i % ids.len()];
                    let was_open = open_of(&st, s);
                    match st.close(s, CloseWhy::TaskDone) {
                        Ok(()) => {
                            prop_assert!(was_open);
                            prop_assert_eq!(
                                st.stream(s).expect("a stream").state,
                                StreamState::Closed { why: CloseWhy::TaskDone }
                            );
                            true
                        }
                        Err(_) => {
                            prop_assert!(!was_open);
                            false
                        }
                    }
                }
                Cmd::Reopen => {
                    let before = states(&st, &ids);
                    // an effect of at-most-once delivery that was never acknowledged ends lost in one commit
                    let pushes = st
                        .effects()
                        .expect("effects")
                        .iter()
                        .filter(|e| e.kind == "push_mirror")
                        .count();
                    drop(st);
                    st = open(b2, d.path(), &b);
                    let once = states(&st, &ids);
                    prop_assert_eq!(&before, &once, "a restart keeps every state");
                    let after_once = st.version().expect("a version");
                    drop(st);
                    st = open(b2, d.path(), &b);
                    prop_assert_eq!(&once, &states(&st, &ids), "a restart twice is a restart once");
                    prop_assert_eq!(
                        st.version().expect("a version"),
                        after_once,
                        "the second restart commits nothing"
                    );
                    // the change of the first restart is delivered once, below
                    if pushes > 0 {
                        prop_assert_eq!(after_once, version + 1);
                    }
                    pushes > 0
                }
                Cmd::Crash(i) => {
                    let s = ids[i % ids.len()];
                    if open_of(&st, s) {
                        let w = writer(&mut st, "crasher");
                        let mut au = Author::new(w);
                        let (_, evs) = au.create("crash.txt", "lost");
                        let staged = st.stage(b2, s, &evs, &spor::Cause::default(), spor::TakeFrom::Tool);
                        prop_assert!(staged.is_ok());
                        drop(staged);
                        // the restart ends an at-most-once effect nobody acknowledged: that is one commit, as in `Reopen`
                        let pushes = st
                            .effects()
                            .expect("effects")
                            .iter()
                            .filter(|e| e.kind == "push_mirror")
                            .count();
                        drop(st);
                        st = open(b2, d.path(), &b);
                        let all = st.events(b2, s, None, &Version::default()).expect("events");
                        prop_assert!(
                            all.iter().all(|e| e.id.writer != w),
                            "a batch that was staged and not committed is gone"
                        );
                        pushes > 0
                    } else {
                        false
                    }
                }
            };
            let got = versions(&drain(&mut sub));
            if committed {
                version += 1;
                prop_assert_eq!(got, vec![version], "one change, one version after the last");
            } else {
                prop_assert!(got.is_empty(), "nothing committed, nothing published: {got:?}");
            }
            prop_assert_eq!(st.version().expect("a version"), version);
        }
        Ok(())
        })
        .expect("the test thread takes the token")?;
    }
}
