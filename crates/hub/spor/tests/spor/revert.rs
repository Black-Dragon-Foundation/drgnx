//! Batch 7: what "revert to here", the hunk reverts and the branches read and write: the dry run of an undo, an undo with
//! the caller's cause (and its redo), the hunks of a take, a fork at a place in the list, and a revert's own state.

use std::path::Path;

use super::common::{Author, bus, on, open, text_of, writer};
use proptest::prelude::*;
use skra::{DocId, Event, EventId, StreamId, TaskId};
use spor::{Cause, RevertEvent, RevertState, Store, TakeFrom, revert_next};

fn who(session: &str, step: &str) -> Cause {
    Cause {
        session: Some(session.into()),
        step: Some(step.into()),
        ..Cause::default()
    }
}

/// A trunk with `a.txt` = "one\ntwo\n" written by ada, then bot's insert of "three\n" at the end (a take of its own).
struct Scene {
    st: Store,
    s: StreamId,
    doc: DocId,
    ada: Author,
    bot_events: Vec<Event>,
    _dir: tempfile::TempDir,
}

fn scene(b: &saman::Blocking) -> Scene {
    let dir = tempfile::tempdir().expect("a folder");
    let mut st = open(b, dir.path(), &bus());
    let s = st.trunk(&on("main")).expect("a trunk");
    let (wa, wb) = (writer(&mut st, "ada"), writer(&mut st, "bot"));
    let (mut ada, mut bot) = (Author::new(wa), Author::new(wb));
    let (doc, evs) = ada.create("a.txt", "one\ntwo\n");
    st.take(b, s, &evs, &Cause::default(), TakeFrom::Tool)
        .expect("a take");
    bot.see(&evs);
    let ins = bot.insert(doc, 8, "three\n");
    st.take(
        b,
        s,
        std::slice::from_ref(&ins),
        &who("a1", "4"),
        TakeFrom::Tool,
    )
    .expect("a take");
    Scene {
        st,
        s,
        doc,
        ada,
        bot_events: vec![ins],
        _dir: dir,
    }
}

fn ids(evs: &[Event]) -> Vec<EventId> {
    evs.iter().map(|e| e.id).collect()
}

#[test]
fn undo_preview_shows_the_text_after_and_the_overlap() {
    saman::entry(|b| {
        let mut sc = scene(b);
        let ada = sc.ada.w;
        let group = ids(&sc.bot_events);
        let files = sc.st.undo_preview(b, sc.s, ada, &group).expect("a preview");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, Path::new("a.txt"));
        assert_eq!(files[0].now, "one\ntwo\nthree\n");
        assert_eq!(files[0].after, "one\ntwo\n");
        assert!(!files[0].overlap, "nobody touched bot's text");
        assert_eq!(
            text_of(b, &mut sc.st, sc.s, "a.txt"),
            "one\ntwo\nthree\n",
            "a preview writes nothing"
        );
        // ada deletes "hr" from bot's line: some of bot's chars cannot be taken back, and the card says the edits meet
        sc.ada.see(&sc.bot_events);
        let del = sc.ada.delete(sc.doc, 9, 2, "hr");
        sc.st
            .take(b, sc.s, &[del], &Cause::default(), TakeFrom::Tool)
            .expect("a take");
        let files = sc.st.undo_preview(b, sc.s, ada, &group).expect("a preview");
        assert_eq!(files[0].now, "one\ntwo\ntee\n");
        assert_eq!(files[0].after, "one\ntwo\n");
        assert!(files[0].overlap, "ada's deletion is inside bot's text");
    })
    .unwrap();
}

#[test]
fn undo_group_takes_the_given_cause_and_a_redo_puts_it_back() {
    saman::entry(|b| {
        let mut sc = scene(b);
        let ada = sc.ada.w;
        let group = ids(&sc.bot_events);
        let cause = Cause {
            session: Some("a1".into()),
            turn: Some("revert:4".into()),
            ..Cause::default()
        };
        let back = sc
            .st
            .undo_group(b, sc.s, ada, &group, &cause)
            .expect("an undo");
        assert!(!back.is_empty());
        assert_eq!(text_of(b, &mut sc.st, sc.s, "a.txt"), "one\ntwo\n");
        let takes = sc.st.takes(b, sc.s).expect("the takes");
        let last = takes.last().expect("a take");
        assert_eq!(last.cause.session.as_deref(), Some("a1"));
        assert_eq!(last.cause.turn.as_deref(), Some("revert:4"));
        assert_eq!(
            last.cause.step.as_deref(),
            Some("undo"),
            "marked as an undo"
        );
        // the redo is the undo of the inverse events
        let again = sc
            .st
            .undo_group(b, sc.s, ada, &ids(&back), &cause)
            .expect("a redo");
        assert!(!again.is_empty());
        assert_eq!(text_of(b, &mut sc.st, sc.s, "a.txt"), "one\ntwo\nthree\n");
    })
    .unwrap();
}

#[test]
fn take_hunks_list_a_takes_lines_and_how_they_stand() {
    saman::entry(|b| {
        let mut sc = scene(b);
        let ada = sc.ada.w;
        let takes = sc.st.takes(b, sc.s).expect("the takes");
        assert_eq!(takes.len(), 2, "ada's take, then bot's");
        let bot_take = takes[1].index;
        let hunks = sc.st.take_hunks(b, sc.s, bot_take).expect("hunks");
        assert_eq!(hunks.len(), 1);
        let h = &hunks[0];
        assert_eq!(h.path, Path::new("a.txt"));
        assert_eq!((h.start_line, h.end_line), (3, 3));
        assert_eq!(h.text, "three\n");
        assert!(h.live && h.undone_by.is_empty());
        assert_eq!(h.events, ids(&sc.bot_events));
        // taken back: not live any more, and the take that did it is named
        sc.st
            .undo_group(b, sc.s, ada, &h.events, &who("a1", "undo"))
            .expect("an undo");
        let after = sc.st.take_hunks(b, sc.s, bot_take).expect("hunks");
        assert!(!after[0].live);
        let undo_take = sc
            .st
            .takes(b, sc.s)
            .expect("takes")
            .last()
            .expect("one")
            .index;
        assert_eq!(after[0].undone_by, [undo_take]);
    })
    .unwrap();
}

#[test]
fn fork_at_a_prefix_has_only_that_text() {
    saman::entry(|b| {
        let mut sc = scene(b);
        let takes = sc.st.takes(b, sc.s).expect("the takes");
        assert_eq!(takes.len(), 2, "ada's take, then bot's");
        let first = takes[1].index;
        // the list holds ada's create and insert, then bot's insert: a fork at the first two events has ada's text only
        assert_eq!(first, 2);
        let f = sc.st.fork_at(b, sc.s, TaskId(5), first).expect("a fork");
        assert_ne!(f, sc.s, "a stream of its own");
        assert_eq!(text_of(b, &mut sc.st, f, "a.txt"), "one\ntwo\n");
        assert_eq!(
            text_of(b, &mut sc.st, sc.s, "a.txt"),
            "one\ntwo\nthree\n",
            "the parent keeps its text"
        );
        assert_eq!(
            sc.st.stream(f).expect("a stream").parent,
            Some(sc.s),
            "forked from the parent"
        );
    })
    .unwrap();
}

#[test]
fn a_revert_row_walks_its_states_and_holds_patches_across_a_restart() {
    saman::entry(|b2| {
        let dir = tempfile::tempdir().expect("a folder");
        let b = bus();
        let (id, s) = {
            let mut st = open(b2, dir.path(), &b);
            let s = st.trunk(&on("main")).expect("a trunk");
            let row = st
                .revert_plan("a1", s, 4, "{\"files\":[]}")
                .expect("a plan");
            assert_eq!(row.state, RevertState::Planned);
            assert_eq!((row.session.as_str(), row.seq, row.stream), ("a1", 4, s));
            // a patch cannot be held before the revert runs
            assert!(
                st.revert_event(row.id, &RevertEvent::Hold { job: "j1".into() })
                    .is_err()
            );
            let run = st
                .revert_event(
                    row.id,
                    &RevertEvent::Begin {
                        step: "files".into(),
                        saved: "{\"chosen\":true}".into(),
                    },
                )
                .expect("begin");
            assert_eq!(run.plan, "{\"chosen\":true}", "what the user chose is kept");
            assert_eq!(
                run.state,
                RevertState::Running {
                    step: "files".into()
                }
            );
            st.revert_event(row.id, &RevertEvent::Hold { job: "j1".into() })
                .expect("hold");
            st.revert_event(
                row.id,
                &RevertEvent::At {
                    step: "graph".into(),
                },
            )
            .expect("at");
            assert_eq!(
                st.revert_running_of("a1").expect("read").map(|r| r.id),
                Some(row.id)
            );
            assert!(st.revert_running_of("a2").expect("read").is_none());
            (row.id, s)
        };
        // a restart: the running revert is found again at its step, with its held patch
        let mut st = open(b2, dir.path(), &b);
        let running = st.reverts_running().expect("running");
        assert_eq!(running.len(), 1);
        assert_eq!(running[0].id, id);
        assert_eq!(running[0].stream, s);
        assert_eq!(
            running[0].state,
            RevertState::Running {
                step: "graph".into()
            }
        );
        assert_eq!(running[0].held, ["j1"]);
        let done = st.revert_event(id, &RevertEvent::Finish).expect("finish");
        assert_eq!(done.state, RevertState::Done);
        assert_eq!(
            done.held,
            ["j1"],
            "the patches stay on the row for the card"
        );
        assert!(st.reverts_running().expect("running").is_empty());
        assert!(
            st.revert_event(id, &RevertEvent::At { step: "x".into() })
                .is_err(),
            "an ended revert takes nothing"
        );
        assert_eq!(
            st.revert_row(id).expect("read").map(|r| r.state),
            Some(RevertState::Done)
        );
    })
    .unwrap();
}

fn event() -> impl Strategy<Value = RevertEvent> {
    prop_oneof![
        "[a-z]{1,4}".prop_map(|step| RevertEvent::Begin {
            step,
            saved: String::new()
        }),
        "[a-z]{1,4}".prop_map(|step| RevertEvent::At { step }),
        "j[0-9]".prop_map(|job| RevertEvent::Hold { job }),
        Just(RevertEvent::Finish),
        "[a-z]{0,3}".prop_map(|reason| RevertEvent::Fail { reason }),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// Random events and restarts: the stored row is the pure `revert_next`'s answer; a running revert has a step and a
    /// failed one a reason; a stop (`Fail`) ends every revert that has not ended; an ended revert takes nothing; a restart
    /// changes nothing.
    #[test]
    fn revert_lifecycle_props(steps in proptest::collection::vec((event(), any::<bool>()), 1..14)) {
        // the case runs with the test thread's blocking token B2
        saman::entry(|b2| -> Result<(), TestCaseError> {
        let dir = tempfile::tempdir().expect("a folder");
        let b = bus();
        let mut st = open(b2, dir.path(), &b);
        let s = st.trunk(&on("main")).expect("a trunk");
        let id = st.revert_plan("a1", s, 1, "{}").expect("a plan").id;
        let mut model = RevertState::Planned;
        for (ev, restart) in steps {
            let want = revert_next(&model, &ev);
            let got = st.revert_event(id, &ev);
            prop_assert_eq!(want.is_ok(), got.is_ok(), "{:?} on {:?}", ev, model);
            if let Ok(next) = want {
                prop_assert_eq!(&got.expect("a row").state, &next);
                model = next;
            } else {
                prop_assert_eq!(&st.revert_row(id).expect("read").expect("a row").state, &model, "a refused event changes nothing");
            }
            match &model {
                RevertState::Running { step } => prop_assert!(!step.is_empty()),
                RevertState::Failed { reason } => prop_assert!(!reason.is_empty(), "a failure has its reason"),
                _ => {}
            }
            if restart {
                drop(st);
                st = open(b2, dir.path(), &b);
                prop_assert_eq!(&st.revert_row(id).expect("read").expect("a row").state, &model, "a restart changes nothing");
                prop_assert_eq!(st.reverts_running().expect("running").len(), usize::from(matches!(model, RevertState::Running { .. })));
            }
        }
        // a stop ends it from wherever it is
        let stop = revert_next(&model, &RevertEvent::Fail { reason: "stop".into() });
        prop_assert_eq!(stop.is_ok(), !model.terminal());
        if !model.terminal() {
            let row = st.revert_event(id, &RevertEvent::Fail { reason: "stop".into() }).expect("a stop");
            prop_assert!(row.state.terminal());
        }
        Ok(())
        })
        .expect("the test thread takes the token")?;
    }
}

#[test]
fn revert_next_follows_the_table() {
    let planned = RevertState::Planned;
    let run = RevertState::Running { step: "a".into() };
    let ok = |s: &RevertState, e: RevertEvent| revert_next(s, &e).ok();
    assert_eq!(
        ok(
            &planned,
            RevertEvent::Begin {
                step: "a".into(),
                saved: "{}".into()
            }
        ),
        Some(run.clone())
    );
    assert_eq!(ok(&planned, RevertEvent::Finish), None);
    assert_eq!(ok(&planned, RevertEvent::At { step: "b".into() }), None);
    assert_eq!(
        ok(&run, RevertEvent::At { step: "b".into() }),
        Some(RevertState::Running { step: "b".into() })
    );
    assert_eq!(
        ok(&run, RevertEvent::Hold { job: "j".into() }),
        Some(run.clone())
    );
    assert_eq!(
        ok(
            &run,
            RevertEvent::Begin {
                step: "b".into(),
                saved: "{}".into()
            }
        ),
        None
    );
    assert_eq!(ok(&run, RevertEvent::Finish), Some(RevertState::Done));
    let fail = |r: &str| RevertEvent::Fail { reason: r.into() };
    assert_eq!(
        ok(&planned, fail("stop")),
        Some(RevertState::Failed {
            reason: "stop".into()
        })
    );
    assert_eq!(ok(&run, fail("")), None, "a failure needs its reason");
    assert_eq!(ok(&RevertState::Done, fail("x")), None);
}
