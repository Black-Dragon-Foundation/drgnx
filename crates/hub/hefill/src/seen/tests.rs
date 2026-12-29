//! The seen ledger's tables, its state and its one writer, on a real `runtime.db`-shaped file.
//!
//! test-pattern: property (proptest over random event sequences, restarts included; the plain tests are one case each)

use super::*;
use crate::ledger::{Kind, judge, lines};
use proptest::prelude::*;

/// A scratch file with the ledger's tables.
fn db() -> (tempfile::TempDir, urdr::Connection) {
    let dir = tempfile::tempdir().expect("a folder");
    let c = urdr::open_fixture(&dir.path().join("seen.db")).expect("a scratch store");
    urdr::run_script(&c, CREATE).expect("the tables");
    (dir, c)
}

/// A range START to END of PATH holding TEXT.
fn put(path: &str, start: u32, end: u32, text: &str) -> Put {
    Put {
        handle: Handle::of(path, None, text, start, end),
        text: text.to_owned(),
    }
}

fn sent(entries: Vec<Put>) -> SeenEvent {
    SeenEvent::Sent { entries, keep: 40 }
}

#[test]
fn a_sent_range_is_in_the_ledger_with_its_call_and_its_text() {
    let (_dir, c) = db();
    let a = put("a.rs", 1, 2, "x\ny\n");
    let state = transition(&c, "k", sent(vec![a.clone()])).unwrap();
    assert_eq!(state, SeenState::Open { calls: 1 });
    let ledger = ledger_of(&c, "k").unwrap();
    assert_eq!(
        ledger,
        vec![Sent {
            handle: a.handle.clone(),
            call: 1,
            text: Some("x\ny\n".to_owned())
        }]
    );
    // the second call has the next number; the first entry stays
    let b = put("b.rs", 4, 4, "z\n");
    assert_eq!(
        transition(&c, "k", sent(vec![b.clone()])).unwrap(),
        SeenState::Open { calls: 2 }
    );
    let mut calls: Vec<u64> = ledger_of(&c, "k").unwrap().iter().map(|s| s.call).collect();
    calls.sort_unstable();
    assert_eq!(calls, [1, 2]);
    // another key has its own ledger
    assert!(ledger_of(&c, "other").unwrap().is_empty());
    assert_eq!(state_of(&c, "other").unwrap(), None);
}

#[test]
fn a_range_sent_again_replaces_the_entry_of_that_range() {
    let (_dir, c) = db();
    transition(&c, "k", sent(vec![put("a.rs", 1, 2, "old\n")])).unwrap();
    let newer = put("a.rs", 1, 2, "new\n");
    transition(&c, "k", sent(vec![newer.clone()])).unwrap();
    let ledger = ledger_of(&c, "k").unwrap();
    assert_eq!(ledger.len(), 1);
    assert_eq!(ledger[0].handle, newer.handle);
    assert_eq!(ledger[0].call, 2);
    // the old text has no row and no blob
    let blobs: i64 = c
        .query_row("select count(*) from seen_blob", [], |r| r.get(0))
        .unwrap();
    assert_eq!(blobs, 1);
}

/// A memory line goes to a key once, and again after its ledger is emptied.
#[test]
fn a_line_is_shown_once_until_the_ledger_is_reset() {
    let (_dir, c) = db();
    let lines = || vec!["memory memory:1: a fact".to_owned()];
    assert_eq!(unshown(&c, "k", lines(), 40).unwrap(), lines());
    assert!(unshown(&c, "k", lines(), 40).unwrap().is_empty());
    assert_eq!(unshown(&c, "other", lines(), 40).unwrap(), lines());
    transition(&c, "k", SeenEvent::Reset(ResetWhy::Compact)).unwrap();
    assert_eq!(unshown(&c, "k", lines(), 40).unwrap(), lines());
}

#[test]
fn a_compaction_resets_the_ledger() {
    let (_dir, c) = db();
    transition(&c, "k", sent(vec![put("a.rs", 1, 2, "x\ny\n")])).unwrap();
    let state = transition(&c, "k", SeenEvent::Reset(ResetWhy::Compact)).unwrap();
    assert_eq!(
        state,
        SeenState::Reset {
            why: ResetWhy::Compact,
            calls: 1
        }
    );
    assert!(ledger_of(&c, "k").unwrap().is_empty());
    // judge on the emptied ledger: everything is new
    let parts = judge(&ledger_of(&c, "k").unwrap(), "a.rs", 1, 2, "x\ny\n", 2, 40);
    assert_eq!(parts[0].kind, Kind::New);
}

#[test]
fn a_clear_empties_one_ledger_and_the_next_send_opens_it_again() {
    let (_dir, c) = db();
    transition(&c, "k", sent(vec![put("a.rs", 1, 1, "x\n")])).unwrap();
    transition(&c, "m", sent(vec![put("a.rs", 1, 1, "x\n")])).unwrap();
    transition(&c, "k", SeenEvent::Reset(ResetWhy::Clear)).unwrap();
    assert!(ledger_of(&c, "k").unwrap().is_empty());
    // the other agent's ledger stays
    assert_eq!(ledger_of(&c, "m").unwrap().len(), 1);
    // the call numbers go on
    let state = transition(&c, "k", sent(vec![put("a.rs", 1, 1, "x\n")])).unwrap();
    assert_eq!(state, SeenState::Open { calls: 2 });
}

#[test]
fn the_end_of_the_session_deletes_its_rows_and_no_event_changes_it_after() {
    let (_dir, c) = db();
    transition(&c, "k", sent(vec![put("a.rs", 1, 1, "x\n")])).unwrap();
    transition(&c, "m", sent(vec![put("a.rs", 1, 1, "x\n")])).unwrap();
    let end = transition(&c, "k", SeenEvent::Reset(ResetWhy::SessionGone)).unwrap();
    assert_eq!(
        end,
        SeenState::Reset {
            why: ResetWhy::SessionGone,
            calls: 1
        }
    );
    assert!(ledger_of(&c, "k").unwrap().is_empty());
    for ev in [
        sent(vec![put("a.rs", 1, 1, "late\n")]),
        SeenEvent::Wrote {
            entries: vec![put("a.rs", 1, 1, "late\n")],
            keep: 40,
        },
        SeenEvent::Reset(ResetWhy::Clear),
        SeenEvent::Restart,
    ] {
        assert_eq!(transition(&c, "k", ev).unwrap(), end);
        assert!(ledger_of(&c, "k").unwrap().is_empty());
    }
    // the blob of "m" stays: its text is the same as the ended session's
    assert_eq!(ledger_of(&c, "m").unwrap()[0].text.as_deref(), Some("x\n"));
}

#[test]
fn a_sessions_own_edit_is_seen() {
    let (_dir, c) = db();
    let text = "fn alpha() { new }\n";
    transition(&c, "k", sent(vec![put("a.rs", 9, 9, "other\n")])).unwrap();
    let edit = put("a.rs", 1, 1, text);
    transition(
        &c,
        "k",
        SeenEvent::Wrote {
            entries: vec![edit.clone()],
            keep: 40,
        },
    )
    .unwrap();
    let ledger = ledger_of(&c, "k").unwrap();
    // the edit is no new call: it counts at the last one
    assert_eq!(
        state_of(&c, "k").unwrap(),
        Some(SeenState::Open { calls: 1 })
    );
    let file = format!("{text}\n\n\n\n\n\n\n\nother\n");
    let parts = judge(&ledger, "a.rs", 1, 1, &file, 2, 40);
    assert!(
        matches!(
            parts[..],
            [crate::ledger::Part {
                kind: Kind::Unchanged { .. },
                ..
            }]
        ),
        "{parts:?}"
    );
    assert_eq!(lines(&file, 1, 1), text);
}

#[test]
fn an_entry_sent_the_bound_of_calls_ago_goes_at_the_next_send() {
    let (_dir, c) = db();
    transition(
        &c,
        "k",
        SeenEvent::Sent {
            entries: vec![put("a.rs", 1, 1, "old\n")],
            keep: 2,
        },
    )
    .unwrap();
    for (i, expect) in [(2, 1usize), (3, 1)] {
        transition(
            &c,
            "k",
            SeenEvent::Sent {
                entries: vec![put("b.rs", i, i, "x\n")],
                keep: 2,
            },
        )
        .unwrap();
        // call 1's entry is held until 2 calls have passed since it
        assert_eq!(
            ledger_of(&c, "k")
                .unwrap()
                .iter()
                .filter(|s| s.handle.path == "a.rs")
                .count(),
            expect,
            "after call {i}"
        );
    }
    transition(
        &c,
        "k",
        SeenEvent::Sent {
            entries: vec![put("b.rs", 4, 4, "x\n")],
            keep: 2,
        },
    )
    .unwrap();
    assert!(
        ledger_of(&c, "k")
            .unwrap()
            .iter()
            .all(|s| s.handle.path != "a.rs")
    );
}

#[test]
fn a_fresh_read_drops_every_entry_sent_at_or_before_that_call() {
    let (_dir, c) = db();
    for (i, path) in ["a.rs", "b.rs", "c.rs"].into_iter().enumerate() {
        transition(&c, "k", sent(vec![put(path, 1, 1, "x\n")])).unwrap();
        assert_eq!(
            state_of(&c, "k").unwrap(),
            Some(SeenState::Open {
                calls: i as u64 + 1
            })
        );
    }
    // the client lost what call 2 sent: calls 1 and 2 go, call 3 stays
    let state = transition(&c, "k", SeenEvent::Lost { call: 2 }).unwrap();
    assert_eq!(state, SeenState::Open { calls: 3 });
    let paths: Vec<String> = ledger_of(&c, "k")
        .unwrap()
        .into_iter()
        .map(|s| s.handle.path)
        .collect();
    assert_eq!(paths, ["c.rs"]);
    // when nothing is left the state says why
    let state = transition(&c, "k", SeenEvent::Lost { call: 3 }).unwrap();
    assert_eq!(
        state,
        SeenState::Reset {
            why: ResetWhy::LostByClient,
            calls: 3
        }
    );
}

#[test]
fn the_text_of_a_range_goes_with_its_last_row_and_is_shared_while_a_row_holds_it() {
    let (_dir, c) = db();
    transition(
        &c,
        "k",
        sent(vec![
            put("a.rs", 1, 1, "same\n"),
            put("b.rs", 1, 1, "same\n"),
        ]),
    )
    .unwrap();
    let blobs = |c: &urdr::Connection| -> i64 {
        c.query_row("select count(*) from seen_blob", [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(blobs(&c), 1);
    transition(&c, "k", sent(vec![put("a.rs", 1, 1, "other\n")])).unwrap();
    // b.rs still holds "same", a.rs now holds "other"
    assert_eq!(blobs(&c), 2);
    transition(&c, "k", SeenEvent::Reset(ResetWhy::Clear)).unwrap();
    assert_eq!(blobs(&c), 0);
}

#[test]
fn the_rows_survive_a_restart_and_a_lost_last_row_sends_the_text_again() {
    let dir = tempfile::tempdir().expect("a folder");
    let path = dir.path().join("seen.db");
    let a = put("a.rs", 1, 1, "x\n");
    let b = put("b.rs", 1, 1, "y\n");
    {
        let c = urdr::open_fixture(&path).unwrap();
        urdr::run_script(&c, CREATE).unwrap();
        transition(&c, "k", sent(vec![a.clone()])).unwrap();
        transition(&c, "k", sent(vec![b.clone()])).unwrap();
    }
    // the hub starts again: the state and the rows are read from the file
    let c = urdr::open_fixture(&path).unwrap();
    assert_eq!(
        transition(&c, "k", SeenEvent::Restart).unwrap(),
        SeenState::Open { calls: 2 }
    );
    assert_eq!(ledger_of(&c, "k").unwrap().len(), 2);
    // a power loss took the last row (synchronous=NORMAL): the lost entry is new, the other still known
    c.execute("delete from seen where path = 'b.rs'", [])
        .unwrap();
    let ledger = ledger_of(&c, "k").unwrap();
    let judged = |path: &str, text: &str| judge(&ledger, path, 1, 1, text, 3, 40)[0].kind.clone();
    assert_eq!(judged("b.rs", "y\n"), Kind::New);
    assert!(matches!(judged("a.rs", "x\n"), Kind::Unchanged { .. }));
}

/// A random event of a key's ledger.
fn event() -> impl Strategy<Value = SeenEvent> {
    let entry = (
        prop::sample::select(vec!["a.rs", "b.rs"]),
        1u32..6,
        prop::sample::select(vec!["x\n", "y\n", "z\n"]),
    )
        .prop_map(|(path, start, text)| put(path, start, start, text));
    let entries = prop::collection::vec(entry, 1..3);
    prop_oneof![
        4 => (entries.clone(), 1u64..5).prop_map(|(entries, keep)| SeenEvent::Sent { entries, keep }),
        2 => (entries, 1u64..5).prop_map(|(entries, keep)| SeenEvent::Wrote { entries, keep }),
        1 => Just(SeenEvent::Reset(ResetWhy::Clear)),
        1 => Just(SeenEvent::Reset(ResetWhy::Compact)),
        1 => Just(SeenEvent::Reset(ResetWhy::ToolResultsCleared)),
        1 => Just(SeenEvent::Reset(ResetWhy::SessionGone)),
        2 => (0u64..6).prop_map(|call| SeenEvent::Lost { call }),
        2 => Just(SeenEvent::Restart),
    ]
}

proptest! {
    /// Over any events, restarts included: a state with a reason holds no rows; the call number never goes back; the end
    /// of the session is final; a restart changes nothing; every row has its text; and a stop reaches the end from any state.
    #[test]
    fn seen_property_reasons_ends_stop_and_restart(events in prop::collection::vec(event(), 0..24)) {
        let (_dir, c) = db();
        let mut calls = 0u64;
        let mut ended = false;
        for ev in events {
            let before = ledger_of(&c, "k").unwrap();
            let was = state_of(&c, "k").unwrap();
            let state = transition(&c, "k", ev.clone()).unwrap();
            let rows = ledger_of(&c, "k").unwrap();
            let now_calls = match state {
                SeenState::Open { calls } | SeenState::Reset { calls, .. } => calls,
            };
            prop_assert!(now_calls >= calls);
            calls = now_calls;
            if matches!(state, SeenState::Reset { .. }) {
                prop_assert!(rows.is_empty(), "{state:?} holds {rows:?}");
            }
            if ended {
                prop_assert_eq!(&state, was.as_ref().unwrap());
                prop_assert!(rows.is_empty());
            }
            if matches!(state, SeenState::Reset { why: ResetWhy::SessionGone, .. }) {
                ended = true;
            }
            if ev == SeenEvent::Restart {
                prop_assert_eq!(&rows, &before);
                prop_assert_eq!(Some(state), was.or(Some(state)));
                // idempotent
                prop_assert_eq!(transition(&c, "k", SeenEvent::Restart).unwrap(), state);
                prop_assert_eq!(ledger_of(&c, "k").unwrap(), rows.clone());
            }
            for r in &rows {
                prop_assert!(r.text.is_some());
                prop_assert!(r.call <= calls && r.call >= 1);
            }
        }
        // stop works from every state
        let end = transition(&c, "k", SeenEvent::Reset(ResetWhy::SessionGone)).unwrap();
        let stopped = matches!(end, SeenState::Reset { why: ResetWhy::SessionGone, .. });
        prop_assert!(stopped);
        prop_assert!(ledger_of(&c, "k").unwrap().is_empty());
    }
}
