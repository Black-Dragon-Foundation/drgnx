//! Task 15: a stream's worktree is one state (a row of `streams.db`), changed only by `transition`.

use std::collections::BTreeSet;
use std::path::PathBuf;

use super::common::{bus, on, open};
use proptest::prelude::*;
use skra::{EventId, TaskId, Version, WriterId};
use spor::{DropWhy, StreamState, WorktreeState, WtEvent};

fn at(n: u8) -> Version {
    Version::of(vec![EventId {
        writer: WriterId([n; 16]),
        seq: u64::from(n),
    }])
}

fn w(n: u8) -> WriterId {
    WriterId([n; 16])
}

#[test]
fn an_idle_worktree_is_dropped_and_rematerialises_identically() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let s = st.trunk(&on("main")).expect("a trunk");
        assert_eq!(
            st.worktree_state(s).expect("a state"),
            WorktreeState::Absent
        );
        let first = st
            .worktree_event(s, &WtEvent::Materialised { at: at(1) })
            .expect("materialised");
        assert_eq!(
            first,
            WorktreeState::Materialised {
                at: at(1),
                writers: BTreeSet::new()
            }
        );
        st.worktree_event(s, &WtEvent::Attach(w(9)))
            .expect("attach");
        assert!(
            st.worktree_event(s, &WtEvent::Drop(DropWhy::Evicted))
                .is_err(),
            "a worktree with a writer attached is not evicted"
        );
        let idle = st
            .worktree_event(s, &WtEvent::Release(w(9)))
            .expect("release");
        assert_eq!(idle, first, "idle again, as it was");
        assert!(idle.evictable(true), "idle and every edit in the log");
        let gone = st
            .worktree_event(s, &WtEvent::Drop(DropWhy::Evicted))
            .expect("drop");
        assert_eq!(
            gone,
            WorktreeState::Dropped {
                why: DropWhy::Evicted
            }
        );
        assert!(!gone.evictable(true), "nothing is left to remove");
        let again = st
            .worktree_event(s, &WtEvent::Materialised { at: at(1) })
            .expect("materialised again");
        assert_eq!(again, first, "the same state as the first time");
        assert_eq!(st.worktree_state(s).expect("a state"), first);
    })
    .unwrap();
}

#[test]
fn a_worktree_with_edits_not_in_the_log_is_never_evictable() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let s = st.trunk(&on("main")).expect("a trunk");
        st.worktree_event(s, &WtEvent::Materialised { at: at(1) })
            .expect("materialised");
        let un = st
            .worktree_event(
                s,
                &WtEvent::SawUnlogged {
                    paths: vec![PathBuf::from("src/a.rs")],
                    since: at(2),
                },
            )
            .expect("unlogged");
        assert!(matches!(un, WorktreeState::Unlogged { .. }));
        assert!(
            !un.evictable(true),
            "never evicted while the stream is open"
        );
        assert!(!un.evictable(false), "nor when the stream ended");
        for why in [DropWhy::Evicted, DropWhy::StreamEnded] {
            assert!(
                st.worktree_event(s, &WtEvent::Drop(why)).is_err(),
                "a drop of {why:?} is refused"
            );
        }
        assert_eq!(
            st.worktree_state(s).expect("a state"),
            un,
            "nothing changed"
        );
        let settled = st.worktree_event(s, &WtEvent::Settled).expect("settled");
        assert!(
            settled.evictable(true),
            "evictable once the log has the edits"
        );
    })
    .unwrap();
}

#[test]
fn a_merged_streams_worktree_is_evictable_at_once() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let trunk = st.trunk(&on("main")).expect("a trunk");
        let fork = st.fork(b, trunk, TaskId(1)).expect("a fork");
        st.worktree_event(fork, &WtEvent::Materialised { at: at(1) })
            .expect("materialised");
        let busy = st
            .worktree_event(fork, &WtEvent::Attach(w(3)))
            .expect("attach");
        assert!(
            !busy.evictable(true),
            "an open stream's busy worktree stays"
        );
        st.merge(b, trunk, fork).expect("a merge");
        assert!(matches!(
            st.stream(fork).expect("a stream").state,
            StreamState::Merged { .. }
        ));
        assert!(
            busy.evictable(false),
            "a merged stream's worktree goes at once"
        );
        let gone = st
            .worktree_event(fork, &WtEvent::Drop(DropWhy::StreamEnded))
            .expect("drop");
        assert_eq!(
            gone,
            WorktreeState::Dropped {
                why: DropWhy::StreamEnded
            }
        );
    })
    .unwrap();
}

#[test]
fn a_restart_detaches_every_writer_and_keeps_the_rest() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().expect("a folder");
        let b = bus();
        let mut st = open(b2, d.path(), &b);
        let a = st.trunk(&on("main")).expect("a trunk");
        let c = st.fork(b2, a, TaskId(2)).expect("a fork");
        for s in [a, c] {
            st.worktree_event(s, &WtEvent::Materialised { at: at(1) })
                .expect("materialised");
        }
        st.worktree_event(a, &WtEvent::Attach(w(1)))
            .expect("attach");
        st.worktree_event(
            c,
            &WtEvent::SawUnlogged {
                paths: vec![PathBuf::from("x")],
                since: at(2),
            },
        )
        .expect("unlogged");
        drop(st);
        let st = open(b2, d.path(), &b);
        assert_eq!(
            st.worktree_state(a).expect("a state"),
            WorktreeState::Materialised {
                at: at(1),
                writers: BTreeSet::new()
            },
            "the sessions attach again"
        );
        assert!(
            matches!(
                st.worktree_state(c).expect("a state"),
                WorktreeState::Unlogged { .. }
            ),
            "an unlogged worktree stays"
        );
        assert_eq!(st.worktrees().expect("worktrees").len(), 2);
    })
    .unwrap();
}

#[derive(Clone, Debug)]
enum Op {
    Materialise(u8),
    Attach(u8),
    Release(u8),
    Unlogged,
    Settled,
    Evict,
    End,
    Restart,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (1..4u8).prop_map(Op::Materialise),
        (1..4u8).prop_map(Op::Attach),
        (1..4u8).prop_map(Op::Release),
        Just(Op::Unlogged),
        Just(Op::Settled),
        Just(Op::Evict),
        Just(Op::End),
        Just(Op::Restart),
    ]
}

/// What the state rule says each event does to each state (the test's own table).
fn model(s: &WorktreeState, ev: &WtEvent) -> Option<WorktreeState> {
    use WorktreeState::{Absent, Dropped, Materialised, Unlogged};
    match (s, ev) {
        (Absent | Dropped { .. }, WtEvent::Materialised { at }) => Some(Materialised {
            at: at.clone(),
            writers: BTreeSet::new(),
        }),
        (Materialised { at, writers }, WtEvent::Attach(x)) => {
            let mut writers = writers.clone();
            writers.insert(*x);
            Some(Materialised {
                at: at.clone(),
                writers,
            })
        }
        (Materialised { at, writers }, WtEvent::Release(x)) => {
            let mut writers = writers.clone();
            writers.remove(x);
            Some(Materialised {
                at: at.clone(),
                writers,
            })
        }
        (Materialised { .. }, WtEvent::SawUnlogged { paths, since }) => Some(Unlogged {
            paths: paths.clone(),
            since: since.clone(),
        }),
        (Unlogged { since, .. }, WtEvent::Settled) => Some(Materialised {
            at: since.clone(),
            writers: BTreeSet::new(),
        }),
        (Materialised { writers, .. }, WtEvent::Drop(DropWhy::Evicted)) if writers.is_empty() => {
            Some(Dropped {
                why: DropWhy::Evicted,
            })
        }
        (Materialised { .. }, WtEvent::Drop(DropWhy::StreamEnded)) => Some(Dropped {
            why: DropWhy::StreamEnded,
        }),
        (Materialised { at, .. }, WtEvent::Restart) => Some(Materialised {
            at: at.clone(),
            writers: BTreeSet::new(),
        }),
        (other, WtEvent::Restart) => Some(other.clone()),
        _ => None,
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 24, ..ProptestConfig::default() })]

    /// Random attaches, releases, unlogged edits, drops and restarts: the store agrees with the table of the state rule; a
    /// refused event changes nothing and commits nothing; an unlogged worktree is never dropped; a restart twice is a restart
    /// once; no state is left that nothing can leave (every state has an event that moves it on).
    #[test]
    fn worktree_lifecycle_props(ops in proptest::collection::vec(op(), 1..30)) {
        // the case runs with the test thread's blocking token B2
        saman::entry(|b2| -> Result<(), TestCaseError> {
        let d = tempfile::tempdir().expect("a folder");
        let b = bus();
        let mut st = open(b2, d.path(), &b);
        let s = st.trunk(&on("main")).expect("a trunk");
        let mut expect = WorktreeState::Absent;
        for o in ops {
            let ev = match o {
                Op::Materialise(n) => WtEvent::Materialised { at: at(n) },
                Op::Attach(n) => WtEvent::Attach(w(n)),
                Op::Release(n) => WtEvent::Release(w(n)),
                Op::Unlogged => WtEvent::SawUnlogged { paths: vec![PathBuf::from("p")], since: at(9) },
                Op::Settled => WtEvent::Settled,
                Op::Evict => WtEvent::Drop(DropWhy::Evicted),
                Op::End => WtEvent::Drop(DropWhy::StreamEnded),
                Op::Restart => {
                    drop(st);
                    st = open(b2, d.path(), &b);
                    let once = st.worktree_state(s).expect("a state");
                    let v = st.version().expect("a version");
                    drop(st);
                    st = open(b2, d.path(), &b);
                    prop_assert_eq!(&once, &st.worktree_state(s).expect("a state"), "a restart twice is a restart once");
                    prop_assert_eq!(v, st.version().expect("a version"));
                    expect = model(&expect, &WtEvent::Restart).expect("a restart is always allowed");
                    prop_assert_eq!(&once, &expect);
                    continue;
                }
            };
            let before = st.version().expect("a version");
            match (st.worktree_event(s, &ev), model(&expect, &ev)) {
                (Ok(got), Some(want)) => {
                    prop_assert_eq!(&got, &want);
                    prop_assert_eq!(st.version().expect("a version"), before + 1, "one commit");
                    expect = want;
                }
                (Err(_), None) => {
                    prop_assert_eq!(st.version().expect("a version"), before, "a refusal commits nothing");
                    prop_assert_eq!(&st.worktree_state(s).expect("a state"), &expect);
                }
                (got, want) => prop_assert!(false, "the store gave {got:?}; the rule says {want:?} for {ev:?} on {expect:?}"),
            }
            if let WorktreeState::Unlogged { .. } = expect {
                prop_assert!(!expect.evictable(true) && !expect.evictable(false));
            }
        }
        Ok(())
        })
        .expect("the test thread takes the token")?;
    }
}
