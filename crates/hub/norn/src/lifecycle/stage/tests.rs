//! The stage owner's tests: the kinds' tables, the gates, the user's override of a lighter kind, a question that makes
//! a task wait, and one property test over random events and restarts.
//!
//! test-pattern: a schema-7 database in memory (`tracker::tests::Fx`), each event in its own committed tx.

use proptest::prelude::*;
use urdr::graph::Tx;

use super::*;
use crate::scope::testkit::guard;
use crate::tracker::tests::Fx;

pub(crate) fn as_<R>(
    fx: &mut Fx,
    caller: &Caller,
    f: impl FnOnce(&mut Tx<'_>) -> Result<R, Refused>,
) -> Result<R, Refused> {
    let mut tx = Tx::for_test(&mut fx.c, caller.tx_meta("test:stage"), guard());
    let r = f(&mut tx);
    if r.is_ok() {
        tx.commit_for_test().unwrap();
    }
    r
}

/// A task whose process started in the first stage of KIND's table.
fn task_of(fx: &mut Fx, kind: WorkKind) -> String {
    let user = fx.user(fx.a);
    let id = fx.task(&user, "a task");
    let hub = super::super::hub();
    as_(fx, &hub, |tx| start(tx, &id, kind, &hub)).unwrap();
    id
}

fn send(fx: &mut Fx, caller: &Caller, id: &str, ev: Event, now: f64) -> Result<Stage, Refused> {
    as_(fx, caller, |tx| transition(tx, id, ev, caller, now))
}

fn met(fx: &mut Fx, id: &str, gate: GateName) {
    let hub = super::super::hub();
    send(
        fx,
        &hub,
        id,
        Event::GateMet(gate, format!("evidence:{}", gate.word())),
        5.0,
    )
    .unwrap();
}

/// A trivial task is a build, then a finish, and the finish needs one green run: the hub's record, never an agent's.
#[test]
fn a_trivial_task_finishes_with_one_green_run() {
    let mut fx = Fx::new();
    let id = task_of(&mut fx, WorkKind::Trivial);
    assert_eq!(read(&fx.c, &id).unwrap(), Stage::Build);
    let user = fx.user(fx.a);
    assert_eq!(
        send(&mut fx, &user, &id, Event::Advance, 6.0),
        Err(Refused::Gate(GateName::Green))
    );
    // an agent cannot say the gate is met
    let agent = fx.agent("a");
    let got = send(
        &mut fx,
        &agent,
        &id,
        Event::GateMet(GateName::Green, "evidence:x".into()),
        7.0,
    );
    assert!(matches!(got, Err(Refused::NotOwner { .. })), "{got:?}");
    assert_eq!(
        send(&mut fx, &user, &id, Event::Advance, 8.0),
        Err(Refused::Gate(GateName::Green))
    );
    met(&mut fx, &id, GateName::Green);
    assert_eq!(read(&fx.c, &id).unwrap(), Stage::Build);
    assert_eq!(
        send(&mut fx, &user, &id, Event::Advance, 9.0),
        Ok(Stage::Finish)
    );
    assert_eq!(read(&fx.c, &id).unwrap(), Stage::Finish);
    assert_eq!(
        gates_met(&fx.c, &id).unwrap(),
        [(GateName::Green, "evidence:green".to_owned())]
    );
}

/// The kinds' tables: a design needs a brainstorm, a spec the user approved and a plan before it builds.
#[test]
fn each_kind_walks_its_own_stages() {
    let mut fx = Fx::new();
    let user = fx.user(fx.a);
    let design = task_of(&mut fx, WorkKind::Design);
    assert_eq!(read(&fx.c, &design).unwrap(), Stage::Brainstorm);
    assert_eq!(
        send(&mut fx, &user, &design, Event::Advance, 1.0),
        Ok(Stage::Spec)
    );
    assert_eq!(
        send(&mut fx, &user, &design, Event::Advance, 2.0),
        Err(Refused::Gate(GateName::SpecApproved))
    );
    met(&mut fx, &design, GateName::SpecApproved);
    assert_eq!(
        send(&mut fx, &user, &design, Event::Advance, 3.0),
        Ok(Stage::Plan)
    );
    met(&mut fx, &design, GateName::PlanApproved);
    assert_eq!(
        send(&mut fx, &user, &design, Event::Advance, 4.0),
        Ok(Stage::Build)
    );
    // a build leaves for its review with the red, the green and the mutations
    for g in [GateName::Red, GateName::Green] {
        met(&mut fx, &design, g);
    }
    assert_eq!(
        send(&mut fx, &user, &design, Event::Advance, 5.0),
        Err(Refused::Gate(GateName::Mutations))
    );
    met(&mut fx, &design, GateName::Mutations);
    assert_eq!(
        send(&mut fx, &user, &design, Event::Advance, 6.0),
        Ok(Stage::Review { round: 1 })
    );
    // a bugfix starts at the bug's red
    let bug = task_of(&mut fx, WorkKind::Bugfix);
    assert_eq!(read(&fx.c, &bug).unwrap(), Stage::Debug);
    assert_eq!(
        send(&mut fx, &user, &bug, Event::Advance, 1.0),
        Err(Refused::Gate(GateName::Red))
    );
    met(&mut fx, &bug, GateName::Red);
    assert_eq!(
        send(&mut fx, &user, &bug, Event::Advance, 2.0),
        Ok(Stage::Build)
    );
}

/// A lighter kind is the user's call, kept as an override; a heavier kind is the agent's to ask for.
#[test]
fn changing_a_feature_to_trivial_needs_the_user() {
    let mut fx = Fx::new();
    let id = task_of(&mut fx, WorkKind::Feature);
    let agent = fx.agent("a");
    let got = as_(&mut fx, &agent, |tx| {
        set_kind(tx, &id, WorkKind::Trivial, &agent)
    });
    assert_eq!(got, Err(Refused::UserOnly { event: "set_kind" }));
    assert_eq!(current(&fx.c, &id).unwrap().1, WorkKind::Feature);
    let user = fx.user(fx.a);
    assert_eq!(
        as_(&mut fx, &user, |tx| set_kind(
            tx,
            &id,
            WorkKind::Trivial,
            &user
        )),
        Ok(WorkKind::Trivial)
    );
    assert_eq!(current(&fx.c, &id).unwrap().1, WorkKind::Trivial);
    let e = entity::by_id(&fx.c, &id).unwrap().unwrap();
    assert_eq!(e.data["kind_override"]["by"], "user");
    assert_eq!(e.data["kind_override"]["from"], "feature");
    assert_eq!(e.data["kind_override"]["to"], "trivial");
    // up again: an agent may
    assert_eq!(
        as_(&mut fx, &agent, |tx| set_kind(
            tx,
            &id,
            WorkKind::Design,
            &agent
        )),
        Ok(WorkKind::Design)
    );
}

/// An open question about a task is a wait on the user, not a failure: the stage keeps where it was.
#[test]
fn an_open_question_makes_a_task_wait_not_fail() {
    let mut fx = Fx::new();
    let id = task_of(&mut fx, WorkKind::Feature);
    let agent = fx.agent("a");
    let waiting = Stage::Waiting {
        on: StageWait::Question("ask:1".into()),
        back_to: Box::new(Stage::Plan),
    };
    assert_eq!(
        send(&mut fx, &agent, &id, Event::Asked("ask:1".into()), 2.0),
        Ok(waiting.clone())
    );
    assert_eq!(read(&fx.c, &id).unwrap(), waiting);
    // a waiting task does not advance, and a second question changes nothing
    let user = fx.user(fx.a);
    let got = send(&mut fx, &user, &id, Event::Advance, 3.0);
    assert!(matches!(got, Err(Refused::NoExit { .. })), "{got:?}");
    let got = send(&mut fx, &agent, &id, Event::Asked("ask:2".into()), 3.5);
    assert!(matches!(got, Err(Refused::NoExit { .. })), "{got:?}");
    assert_eq!(
        send(&mut fx, &user, &id, Event::Answered, 4.0),
        Ok(Stage::Plan)
    );
    assert_eq!(read(&fx.c, &id).unwrap(), Stage::Plan);
}

/// The third fix that fails is not another round: the task waits on an architecture question to the user, an ask card.
#[test]
fn the_third_failed_fix_asks_the_user_an_architecture_question() {
    let mut fx = Fx::new();
    let id = task_of(&mut fx, WorkKind::Feature);
    let user = fx.user(fx.a);
    let hub = super::super::hub();
    met(&mut fx, &id, GateName::PlanApproved);
    send(&mut fx, &user, &id, Event::Advance, 1.0).unwrap();
    for g in [GateName::Red, GateName::Green, GateName::Mutations] {
        met(&mut fx, &id, g);
    }
    assert_eq!(
        send(&mut fx, &user, &id, Event::Advance, 2.0),
        Ok(Stage::Review { round: 1 })
    );
    // a finding opens the fix round
    let agent = fx.agent("rev");
    as_(&mut fx, &agent, |tx| {
        super::super::finding::add(
            tx,
            super::super::finding::New {
                task: id.clone(),
                severity: super::super::finding::Severity::Important,
                at: "src/a.rs:1".into(),
                verdict: super::super::finding::Verdict::Confirmed,
                evidence: "run:rec-1".into(),
                text: "wrong".into(),
            },
            &agent,
        )
    })
    .unwrap();
    assert!(matches!(
        send(&mut fx, &user, &id, Event::Advance, 3.0),
        Ok(Stage::Fix {
            round: 1,
            fresh: false,
            ..
        })
    ));
    // two failed fixes stay in the round; the third asks
    for n in [4.0, 5.0] {
        let got = send(&mut fx, &hub, &id, Event::FixFailed, n).unwrap();
        assert!(matches!(got, Stage::Fix { round: 1, .. }), "{got:?}");
    }
    let got = send(&mut fx, &hub, &id, Event::FixFailed, 6.0).unwrap();
    assert!(
        matches!(
            got,
            Stage::Waiting {
                on: StageWait::Architecture { failed_fixes: 3 },
                ..
            }
        ),
        "{got:?}"
    );
    let cards: i64 =
        fx.c.query_row(
            "select count(*) from card where kind = 'ask' and task = ?1",
            [&id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(cards, 1, "an ask card for the user");
    // the user's answer returns to the fix round
    assert!(matches!(
        send(&mut fx, &user, &id, Event::Answered, 7.0),
        Ok(Stage::Fix { round: 1, .. })
    ));
}

#[derive(Clone, Debug)]
enum Step {
    Advance,
    Gate(usize),
    Asked,
    Answered,
    FixFailed,
    Override(usize),
    Stop,
    Restart,
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        Just(Step::Advance),
        (0usize..8).prop_map(Step::Gate),
        Just(Step::Asked),
        Just(Step::Answered),
        Just(Step::FixFailed),
        (0usize..8).prop_map(Step::Override),
        Just(Step::Stop),
        Just(Step::Restart),
    ]
}

fn kind_strategy() -> impl Strategy<Value = WorkKind> {
    prop_oneof![
        Just(WorkKind::Trivial),
        Just(WorkKind::Bugfix),
        Just(WorkKind::Feature),
        Just(WorkKind::Design),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 48, failure_persistence: None, ..ProptestConfig::default() })]

    /// Random events and restarts: every stored stage reads back as the writer answered it, a waiting stage always
    /// says what it waits on and where it returns, a restart changes nothing and twice equals once, and a stop ends
    /// the process from wherever it is.
    #[test]
    fn stage_property_reasons_ends_stop_and_restart(
        kind in kind_strategy(),
        steps in prop::collection::vec(step(), 1..24),
    ) {
        let mut fx = Fx::new();
        let id = task_of(&mut fx, kind);
        let user = fx.user(fx.a);
        let hub = super::super::hub();
        let mut now = 10.0;
        let mut asks = 0;
        for st in steps {
            now += 1.0;
            let (caller, ev) = match st {
                Step::Advance => (user.clone(), Event::Advance),
                Step::Gate(i) => (hub.clone(), Event::GateMet(GateName::ALL[i], "evidence:p".into())),
                Step::Asked => { asks += 1; (user.clone(), Event::Asked(format!("ask:{asks}"))) }
                Step::Answered => (user.clone(), Event::Answered),
                Step::FixFailed => (user.clone(), Event::FixFailed),
                Step::Override(i) => (user.clone(), Event::Override { by_user: "user".into(), gate: GateName::ALL[i] }),
                Step::Stop => (user.clone(), Event::Stop),
                Step::Restart => {
                    let before = read(&fx.c, &id).unwrap();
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
                prop_assert_eq!(&to, &stored);
            }
            if let Stage::Waiting { back_to, .. } = &stored {
                let nested = matches!(**back_to, Stage::Waiting { .. } | Stage::Finish);
                prop_assert!(!nested);
            }
        }
        // stop ends the process from wherever it is, and again changes nothing
        let to = send(&mut fx, &user, &id, Event::Stop, 999.0);
        prop_assert_eq!(to, Ok(Stage::Finish));
        prop_assert_eq!(send(&mut fx, &user, &id, Event::Stop, 1000.0), Ok(Stage::Finish));
    }
}

fn settled(fx: &mut Fx, id: &str) -> Stage {
    let hub = super::super::hub();
    as_(fx, &hub, |tx| settle(tx, id, &hub)).unwrap()
}

/// [gap 1] The stages that only gates decide move on by themselves once their gates are met, and rest at the first
/// gate that is not: a design rests in brainstorm until the spec is approved, then goes through spec to plan, and on
/// to build once the plan is approved; a bugfix leaves debug at its red; a final review finishes at a green branch.
/// Build, review and fix never move here.
#[test]
fn settle_moves_the_gate_stages_on_and_rests_at_a_missing_gate() {
    let mut fx = Fx::new();
    let user = fx.user(fx.a);
    let design = task_of(&mut fx, WorkKind::Design);
    assert_eq!(settled(&mut fx, &design), Stage::Brainstorm);
    let approve = |gate| Event::Approved {
        by_user: "user".into(),
        gate,
    };
    send(
        &mut fx,
        &user,
        &design,
        approve(GateName::SpecApproved),
        1.0,
    )
    .unwrap();
    assert_eq!(settled(&mut fx, &design), Stage::Plan);
    assert_eq!(read(&fx.c, &design).unwrap(), Stage::Plan);
    send(
        &mut fx,
        &user,
        &design,
        approve(GateName::PlanApproved),
        2.0,
    )
    .unwrap();
    assert_eq!(settled(&mut fx, &design), Stage::Build);
    // build moves by the implementer's report, not by its gates alone
    for g in [GateName::Red, GateName::Green, GateName::Mutations] {
        met(&mut fx, &design, g);
    }
    assert_eq!(settled(&mut fx, &design), Stage::Build);
    // a bugfix leaves debug at its red
    let bug = task_of(&mut fx, WorkKind::Bugfix);
    assert_eq!(settled(&mut fx, &bug), Stage::Debug);
    met(&mut fx, &bug, GateName::Red);
    assert_eq!(settled(&mut fx, &bug), Stage::Build);
    // a final review finishes at a green branch, with no finding open
    let feat = task_of(&mut fx, WorkKind::Feature);
    met(&mut fx, &feat, GateName::PlanApproved);
    assert_eq!(settled(&mut fx, &feat), Stage::Build);
    for g in [
        GateName::Red,
        GateName::Green,
        GateName::Mutations,
        GateName::ReviewClean,
    ] {
        met(&mut fx, &feat, g);
    }
    send(&mut fx, &user, &feat, Event::Advance, 3.0).unwrap();
    send(&mut fx, &user, &feat, Event::Advance, 4.0).unwrap();
    assert_eq!(read(&fx.c, &feat).unwrap(), Stage::FinalReview);
    assert_eq!(settled(&mut fx, &feat), Stage::FinalReview);
    met(&mut fx, &feat, GateName::BranchGreen);
    assert_eq!(settled(&mut fx, &feat), Stage::Finish);
}

/// A plan of the steps STEPS, with one mutation for each step's number.
fn plan_of(fx: &mut Fx, steps: &[&str]) -> String {
    let hub = super::super::hub();
    let plan = "plan:steps".to_owned();
    as_(fx, &hub, |tx| {
        entity::create(
            tx,
            urdr::graph::entity::EntityNew {
                id: plan.clone(),
                kind: "plan".into(),
                home: crate::project::home_of_writer(tx),
                title: Some("a plan".into()),
                status: None,
                body: None,
                priority: None,
                assignee: None,
                data: json!({}),
                origin: urdr::graph::entity::Origin::Recorded,
                source: None,
            },
        )?;
        Ok(())
    })
    .unwrap();
    for id in steps {
        child_of(fx, &plan, id);
    }
    plan
}

fn set_status(fx: &mut Fx, id: &str, status: &str) {
    let hub = super::super::hub();
    let status = status.to_owned();
    as_(fx, &hub, |tx| {
        let e = entity::by_id(tx.sql(), id)?.unwrap();
        entity::update(
            tx,
            e.n,
            None,
            Changes {
                status: Some(Some(status)),
                ..Changes::default()
            },
        )?;
        Ok(())
    })
    .unwrap();
}

fn child_of(fx: &mut Fx, parent: &str, child: &str) {
    let hub = super::super::hub();
    as_(fx, &hub, |tx| {
        let p = entity::by_id(tx.sql(), parent)?.unwrap();
        let c = entity::by_id(tx.sql(), child)?.unwrap();
        crate::recorded::link(
            tx,
            p.n,
            "parent_of",
            c.n,
            urdr::graph::entity::Origin::Recorded,
            None,
        )?;
        Ok(())
    })
    .unwrap();
}

fn retitle(fx: &mut Fx, id: &str, title: &str) {
    let hub = super::super::hub();
    as_(fx, &hub, |tx| {
        let e = entity::by_id(tx.sql(), id)?.unwrap();
        entity::update(
            tx,
            e.n,
            None,
            Changes {
                title: Some(Some(title.to_owned())),
                ..Changes::default()
            },
        )?;
        Ok(())
    })
    .unwrap();
}

/// The user's yes to a plan is the yes to each step it has, in the text it has: a step that is changed or added later
/// needs a new one, and no agent gives it.
#[test]
fn a_plans_approval_covers_its_steps_as_they_were_approved() {
    let mut fx = Fx::new();
    let user = fx.user(fx.a);
    let agent = fx.agent("a");
    let hub = super::super::hub();
    let step = task_of(&mut fx, WorkKind::Trivial);
    let one = task_of(&mut fx, WorkKind::Feature);
    let two = task_of(&mut fx, WorkKind::Feature);
    let plan = plan_of(&mut fx, &[&one, &two]);
    for who in [&agent, &hub] {
        let got = as_(&mut fx, who, |tx| approve_plan(tx, &plan, "user", who));
        assert!(matches!(got, Err(Refused::UserOnly { .. })), "{got:?}");
    }
    assert!(gates_met(&fx.c, &one).unwrap().is_empty());
    let got = as_(&mut fx, &user, |tx| approve_plan(tx, &plan, "user", &user));
    assert_eq!(got, Ok(Stage::Build));
    assert_eq!(read(&fx.c, &two).unwrap(), Stage::Build);
    // a step added later has no yes
    child_of(&mut fx, &plan, &step);
    assert!(gates_met(&fx.c, &step).unwrap().is_empty());
    // a changed step does not leave its build until the user says yes again
    for g in [GateName::Red, GateName::Green, GateName::Mutations] {
        met(&mut fx, &one, g);
    }
    retitle(&mut fx, &one, "another thing");
    assert_eq!(
        send(&mut fx, &user, &one, Event::Advance, 9.0),
        Err(Refused::Gate(GateName::PlanApproved))
    );
    as_(&mut fx, &user, |tx| approve_plan(tx, &plan, "user", &user)).unwrap();
    assert_eq!(
        send(&mut fx, &user, &one, Event::Advance, 10.0),
        Ok(Stage::Review { round: 1 })
    );
}

/// A task with steps and no test of its own ends when its steps have, and not before.
#[test]
fn a_parent_with_no_test_of_its_own_ends_with_its_steps() {
    let mut fx = Fx::new();
    let user = fx.user(fx.a);
    let parent = task_of(&mut fx, WorkKind::Feature);
    let step = task_of(&mut fx, WorkKind::Trivial);
    child_of(&mut fx, &parent, &step);
    met(&mut fx, &parent, GateName::PlanApproved);
    assert_eq!(settled(&mut fx, &parent), Stage::Build);
    assert!(ends_by_steps(&fx.c, &parent).unwrap());
    assert_eq!(
        send(&mut fx, &user, &parent, Event::Advance, 9.0),
        Err(Refused::Process(ProcessWhy::OpenSteps { open: 1 }))
    );
    // an agent's complete is a review, not an end
    set_status(&mut fx, &step, "in-review");
    assert_eq!(
        send(&mut fx, &user, &parent, Event::Advance, 10.0),
        Err(Refused::Process(ProcessWhy::OpenSteps { open: 1 }))
    );
    // a step that was only dropped did nothing
    set_status(&mut fx, &step, "dropped");
    assert_eq!(
        send(&mut fx, &user, &parent, Event::Advance, 11.0),
        Err(Refused::Process(ProcessWhy::OpenSteps { open: 0 }))
    );
    set_status(&mut fx, &step, "done");
    assert_eq!(
        send(&mut fx, &user, &parent, Event::Advance, 12.0),
        Ok(Stage::Finish)
    );
}

/// [gap 1] Only the user approves, and only a spec or a plan: the hub, an agent, and an approval of a run's gate are
/// refused, and nothing is recorded.
#[test]
fn only_the_user_approves_a_spec_or_a_plan() {
    let mut fx = Fx::new();
    let user = fx.user(fx.a);
    let agent = fx.agent("a");
    let hub = super::super::hub();
    let design = task_of(&mut fx, WorkKind::Design);
    let approve = |gate| Event::Approved {
        by_user: "user".into(),
        gate,
    };
    for who in [&agent, &hub] {
        let got = send(&mut fx, who, &design, approve(GateName::SpecApproved), 1.0);
        assert!(matches!(got, Err(Refused::UserOnly { .. })), "{got:?}");
    }
    let got = send(&mut fx, &user, &design, approve(GateName::Green), 2.0);
    assert!(got.is_err(), "{got:?}");
    assert!(gates_met(&fx.c, &design).unwrap().is_empty());
    send(
        &mut fx,
        &user,
        &design,
        approve(GateName::SpecApproved),
        3.0,
    )
    .unwrap();
    assert_eq!(
        gates_met(&fx.c, &design).unwrap(),
        [(GateName::SpecApproved, "approved by user".to_owned())]
    );
}
