//! A review finding's owner: it starts open and ends fixed, ruled or rejected; one property test over random events and
//! restarts.
//!
//! test-pattern: a schema-7 database in memory (`tracker::tests::Fx`), each event in its own committed tx.

use proptest::prelude::*;
use urdr::graph::Tx;

use super::*;
use crate::scope::testkit::guard;
use crate::tracker::tests::Fx;

fn as_<R>(
    fx: &mut Fx,
    caller: &Caller,
    f: impl FnOnce(&mut Tx<'_>) -> Result<R, Refused>,
) -> Result<R, Refused> {
    let mut tx = Tx::for_test(&mut fx.c, caller.tx_meta("test:finding"), guard());
    let r = f(&mut tx);
    if r.is_ok() {
        tx.commit_for_test().unwrap();
    }
    r
}

fn new_finding(task: &str, at: &str) -> New {
    New {
        task: task.into(),
        severity: Severity::Important,
        at: at.into(),
        verdict: Verdict::Confirmed,
        evidence: "run:rec-1 shows it".into(),
        text: format!("the cap is off by one at {at}"),
    }
}

fn add_as(fx: &mut Fx, caller: &Caller, task: &str, at: &str) -> String {
    as_(fx, caller, |tx| add(tx, new_finding(task, at), caller)).unwrap()
}

fn send(fx: &mut Fx, caller: &Caller, id: &str, ev: Event, now: f64) -> Result<State, Refused> {
    as_(fx, caller, |tx| transition(tx, id, ev, caller, now))
}

#[test]
fn a_finding_ends_fixed_ruled_or_rejected() {
    let mut fx = Fx::new();
    let user = fx.user(fx.a);
    let agent = fx.agent("rev");
    let hub = super::super::hub();
    let task = fx.task(&user, "a task");
    let a = add_as(&mut fx, &agent, &task, "src/a.rs:10");
    assert_eq!(read(&fx.c, &a).unwrap(), State::Open);
    // the same finding twice is one record
    assert_eq!(add_as(&mut fx, &agent, &task, "src/a.rs:10"), a);
    let b = add_as(&mut fx, &agent, &task, "src/b.rs:3");
    let c = add_as(&mut fx, &agent, &task, "src/c.rs:7");
    assert_eq!(
        open_for(&fx.c, &task).unwrap(),
        [a.clone(), b.clone(), c.clone()]
    );
    // a fix is shown by a green run: the hub's word, not an agent's
    let got = send(
        &mut fx,
        &agent,
        &a,
        Event::Fix {
            round: 1,
            run: "run:rec-9".into(),
        },
        2.0,
    );
    assert!(matches!(got, Err(Refused::NotOwner { .. })), "{got:?}");
    assert_eq!(
        send(
            &mut fx,
            &hub,
            &a,
            Event::Fix {
                round: 1,
                run: "run:rec-9".into()
            },
            3.0
        ),
        Ok(State::Fixed {
            round: 1,
            run: "run:rec-9".into()
        })
    );
    assert_eq!(
        send(&mut fx, &agent, &b, Event::Rule("ruling:1".into()), 4.0),
        Ok(State::Ruled {
            ruling: "ruling:1".into()
        })
    );
    assert_eq!(
        send(&mut fx, &agent, &c, Event::Reject, 5.0),
        Ok(State::Rejected)
    );
    assert!(open_for(&fx.c, &task).unwrap().is_empty());
    // an end is final
    let got = send(&mut fx, &agent, &a, Event::Reject, 6.0);
    assert!(matches!(got, Err(Refused::NoExit { .. })), "{got:?}");
    assert_eq!(
        read(&fx.c, &a).unwrap(),
        State::Fixed {
            round: 1,
            run: "run:rec-9".into()
        }
    );
}

#[derive(Clone, Debug)]
enum Step {
    Fix,
    Rule,
    Reject,
    Restart,
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        Just(Step::Fix),
        Just(Step::Rule),
        Just(Step::Reject),
        Just(Step::Restart),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 48, failure_persistence: None, ..ProptestConfig::default() })]

    /// Random events and restarts: every state reads back as the writer answered it, an end never moves, an open
    /// finding can always be ended, and a restart changes nothing.
    #[test]
    fn finding_property_reasons_ends_stop_and_restart(steps in prop::collection::vec(step(), 1..12)) {
        let mut fx = Fx::new();
        let user = fx.user(fx.a);
        let agent = fx.agent("rev");
        let hub = super::super::hub();
        let task = fx.task(&user, "a task");
        let id = add_as(&mut fx, &agent, &task, "src/a.rs:1");
        let mut now = 10.0;
        for st in steps {
            now += 1.0;
            let before = read(&fx.c, &id).unwrap();
            let (caller, ev) = match st {
                Step::Fix => (hub.clone(), Event::Fix { round: 2, run: "run:rec-p".into() }),
                Step::Rule => (agent.clone(), Event::Rule("ruling:p".into())),
                Step::Reject => (agent.clone(), Event::Reject),
                Step::Restart => {
                    let a = as_(&mut fx, &hub, |tx| on_start(tx, now)).unwrap();
                    let b = as_(&mut fx, &hub, |tx| on_start(tx, now)).unwrap();
                    prop_assert_eq!((a, b), (0, 0));
                    prop_assert_eq!(read(&fx.c, &id).unwrap(), before);
                    continue;
                }
            };
            let got = send(&mut fx, &caller, &id, ev, now);
            let stored = read(&fx.c, &id).unwrap();
            if let Ok(to) = got {
                prop_assert_eq!(to, stored.clone());
            }
            if !before.is_open() {
                prop_assert_eq!(stored, before, "an end never moves");
            }
        }
        // stop: an open finding can be rejected, whatever came before
        if read(&fx.c, &id).unwrap().is_open() {
            prop_assert_eq!(send(&mut fx, &agent, &id, Event::Reject, 999.0), Ok(State::Rejected));
        }
    }
}
