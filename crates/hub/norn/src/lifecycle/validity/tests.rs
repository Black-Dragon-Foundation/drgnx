//! The validity owner's tests: one property test over random events and restarts, and the rows of its rules.
//!
//! test-pattern: a schema-7 database in memory (`tracker::tests::Fx`), each event in its own committed tx.

use proptest::prelude::*;
use serde_json::json;
use urdr::graph::Tx;
use urdr::graph::entity::Home;
use urdr::graph::entity::{EntityNew, Origin};

use super::*;
use crate::scope::testkit::guard;
use crate::tracker::tests::Fx;

fn reason(t: &str) -> Reason {
    Reason::new(t).unwrap()
}

fn as_<R>(
    fx: &mut Fx,
    caller: &Caller,
    f: impl FnOnce(&mut Tx<'_>) -> Result<R, Refused>,
) -> Result<R, Refused> {
    let mut tx = Tx::for_test(&mut fx.c, caller.tx_meta("test:validity"), guard());
    let r = f(&mut tx);
    if r.is_ok() {
        tx.commit_for_test().unwrap();
    }
    r
}

fn new_record(id: &str, kind: &str, authority: Option<&str>) -> EntityNew {
    EntityNew {
        id: id.into(),
        kind: kind.into(),
        home: Home::found(None, "a fixture"),
        title: Some(id.into()),
        status: None,
        body: Some("a body".into()),
        priority: None,
        assignee: None,
        data: json!({ "authority": authority }),
        origin: Origin::Recorded,
        source: None,
    }
}

fn active() -> State {
    State::Active {
        valid_from: 1.0,
        confirmed_at: None,
    }
}

fn born(fx: &mut Fx, id: &str, kind: &str, authority: Option<&str>, state: State) {
    let hub = super::super::hub();
    as_(fx, &hub, |tx| {
        create(tx, new_record(id, kind, authority), state).map(|_| ())
    })
    .unwrap();
}

/// A forgotten record keeps its row, its body and a typed reason; it is not recalled as active.
#[test]
fn memory_forget_keeps_history_and_a_reason() {
    let mut fx = Fx::new();
    born(&mut fx, "memory:a", "memory", Some("fact"), active());
    let user = fx.user(fx.a);
    let to = as_(&mut fx, &user, |tx| {
        transition(
            tx,
            "memory:a",
            Event::Forget(reason("it was wrong")),
            &user,
            5.0,
        )
    })
    .unwrap();
    assert_eq!(
        to,
        State::Invalid {
            at: 5.0,
            reason: InvalidWhy::Forgotten(reason("it was wrong"))
        }
    );
    let e = entity::by_id(&fx.c, "memory:a").unwrap().unwrap();
    assert!(e.retired_tx.is_none(), "the row stays");
    assert_eq!(e.body.as_deref(), Some("a body"));
    assert_eq!(e.status.as_deref(), Some("invalid"));
    assert!(!read(&fx.c, "memory:a").unwrap().is_active());
    // forgetting again changes nothing, and keeps the first reason
    let again = as_(&mut fx, &user, |tx| {
        transition(tx, "memory:a", Event::Forget(reason("other")), &user, 9.0)
    })
    .unwrap();
    assert_eq!(again, to);
}

/// An agent may not forget or replace a rule: only the user or the hub.
#[test]
fn an_agent_may_not_forget_a_rule() {
    let mut fx = Fx::new();
    born(&mut fx, "memory:r", "memory", Some("rule"), active());
    let agent = fx.agent("a");
    let got = as_(&mut fx, &agent, |tx| {
        transition(tx, "memory:r", Event::Forget(reason("no")), &agent, 2.0)
    });
    assert_eq!(got, Err(Refused::UserOnly { event: "forget" }));
    assert!(read(&fx.c, "memory:r").unwrap().is_active());
}

/// A candidate is confirmed into an active record (`valid_from` and `confirmed_at` set), or dropped with a reason.
#[test]
fn a_candidate_is_confirmed_or_dropped() {
    let mut fx = Fx::new();
    let cand = State::Candidate {
        proposed_by: "agent:s".into(),
        why: CandidateWhy::FixRounds(2),
    };
    born(
        &mut fx,
        "memory:c1",
        "memory",
        Some("observation"),
        cand.clone(),
    );
    born(&mut fx, "memory:c2", "memory", Some("observation"), cand);
    let user = fx.user(fx.a);
    let to = as_(&mut fx, &user, |tx| {
        transition(tx, "memory:c1", Event::Confirm, &user, 7.0)
    })
    .unwrap();
    assert_eq!(
        to,
        State::Active {
            valid_from: 7.0,
            confirmed_at: Some(7.0)
        }
    );
    let to = as_(&mut fx, &user, |tx| {
        transition(tx, "memory:c2", Event::Drop(reason("not true")), &user, 8.0)
    })
    .unwrap();
    assert!(matches!(to, State::Invalid { .. }));
    // an active record cannot be dropped
    let got = as_(&mut fx, &user, |tx| {
        transition(tx, "memory:c1", Event::Drop(reason("x")), &user, 9.0)
    });
    assert!(matches!(got, Err(Refused::NoExit { .. })), "{got:?}");
}

/// A row that holds no typed state is corrupt, never a guess.
#[test]
fn a_row_without_typed_data_is_corrupt() {
    let mut fx = Fx::new();
    let hub = super::super::hub();
    as_(&mut fx, &hub, |tx| {
        let mut n = new_record("memory:x", "memory", None);
        n.status = Some("active".into());
        entity::create(tx, n)?;
        Ok(())
    })
    .unwrap();
    assert!(matches!(read(&fx.c, "memory:x"), Err(Refused::Corrupt(_))));
}

/// A change of the anchor makes an active record stale, not gone: recall still answers with it, the first change is the
/// one it keeps, and a confirm makes it active again.
#[test]
fn a_changed_anchor_makes_an_active_record_stale_not_gone() {
    let mut fx = Fx::new();
    born(&mut fx, "memory:s", "memory", Some("fact"), active());
    let hub = super::super::hub();
    let send = |fx: &mut Fx, event: Event| {
        as_(fx, &hub, |tx| transition(tx, "memory:s", event, &hub, 20.0)).unwrap()
    };
    let stale = send(&mut fx, Event::AnchorChanged("file:a.rs".into()));
    assert_eq!(stale.word(), "stale");
    assert!(stale.is_active() && stale.is("active") && stale.is("stale"));
    assert_eq!(
        send(&mut fx, Event::AnchorChanged("file:b.rs".into())),
        stale
    );
    assert_eq!(send(&mut fx, Event::Confirm).word(), "active");
}

#[derive(Clone, Debug)]
enum Step {
    Propose,
    Confirm,
    Drop,
    Supersede,
    Forget,
    Flag,
    AnchorChanged,
    Restart,
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        Just(Step::Propose),
        Just(Step::Confirm),
        Just(Step::Drop),
        Just(Step::Supersede),
        Just(Step::Forget),
        Just(Step::Flag),
        Just(Step::AnchorChanged),
        Just(Step::Restart),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 48, failure_persistence: None, ..ProptestConfig::default() })]

    /// Random events and restarts: every state carries its typed data (the row reads back as the state the writer
    /// answered), forget works from every state, and `on_start` twice equals once.
    #[test]
    fn validity_property_reasons_ends_stop_and_restart(
        steps in prop::collection::vec(step(), 1..14),
        start_candidate in any::<bool>(),
    ) {
        let mut fx = Fx::new();
        let start = if start_candidate {
            State::Candidate { proposed_by: "agent:s".into(), why: CandidateWhy::UserCorrection }
        } else {
            active()
        };
        born(&mut fx, "memory:p", "memory", Some("fact"), start);
        let user = fx.user(fx.a);
        let mut now = 10.0;
        for st in steps {
            now += 1.0;
            let ev = match st {
                Step::Propose => Event::Propose(CandidateWhy::Adopted),
                Step::Confirm => Event::Confirm,
                Step::Drop => Event::Drop(reason("drop")),
                Step::Supersede => Event::Supersede("memory:new".into()),
                Step::Forget => Event::Forget(reason("forget")),
                Step::Flag => Event::Flag(InvalidWhy::AnchorGone("a.rs".into())),
                Step::AnchorChanged => Event::AnchorChanged("file:a.rs".into()),
                Step::Restart => {
                    let hub = super::super::hub();
                    let before = read(&fx.c, "memory:p").unwrap();
                    let a = as_(&mut fx, &hub, |tx| on_start(tx, now)).unwrap();
                    let b = as_(&mut fx, &hub, |tx| on_start(tx, now)).unwrap();
                    prop_assert_eq!((a, b), (0, 0));
                    prop_assert_eq!(read(&fx.c, "memory:p").unwrap(), before);
                    continue;
                }
            };
            let got = as_(&mut fx, &user, |tx| transition(tx, "memory:p", ev, &user, now));
            // an event with no exit is refused and changes nothing; an accepted one reads back as answered
            let stored = read(&fx.c, "memory:p").unwrap();
            if let Ok(to) = got {
                prop_assert_eq!(to, stored);
            }
        }
        // stop: forget works from wherever it is
        let stored = read(&fx.c, "memory:p").unwrap();
        let to = as_(&mut fx, &user, |tx| {
            transition(tx, "memory:p", Event::Forget(reason("end")), &user, 999.0)
        });
        prop_assert!(to.is_ok(), "{stored:?}: {to:?}");
        let last = read(&fx.c, "memory:p").unwrap();
        prop_assert_eq!(last.word(), "invalid");
    }
}
