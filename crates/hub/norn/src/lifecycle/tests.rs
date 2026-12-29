//! The lifecycles' tests: one property test per kind over random events and restarts (every non-terminal state has
//! a reason, everything ends or waits on the user once its bounds pass, stop works from every open state, restart is
//! idempotent, no move leaves the exit table), and one row per finding of the state review.
//!
//! test-pattern: a schema-7 database in memory (`tracker::tests::Fx`), each event in its own committed tx.

use proptest::prelude::*;
use serde_json::json;
use urdr::graph::entity::Home;
use urdr::graph::entity::{self, EntityNew, Origin};
use urdr::graph::{Class, Tx, TxMeta};

use super::*;
use crate::grants::{self, Access, What, Who};
use crate::scope::Caller;
use crate::scope::testkit::guard;
use crate::tracker::tests::{Fx, ok};
use crate::tracker::{TaskAnswer, TaskOp};

/// Far past every bound.
const LATE: f64 = 1.0e12;

fn hub() -> Caller {
    Caller {
        class: Class::System,
        actor: "hub".into(),
        ..Caller::user()
    }
}

fn reason(t: &str) -> Reason {
    Reason::new(t).unwrap()
}

fn cases() -> ProptestConfig {
    ProptestConfig {
        cases: 48,
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

/// F as CALLER in a tx of its own, committed when it answered `Ok`.
fn as_<R>(
    fx: &mut Fx,
    caller: &Caller,
    f: impl FnOnce(&mut Tx<'_>) -> Result<R, Refused>,
) -> Result<R, Refused> {
    let mut tx = Tx::for_test(&mut fx.c, caller.tx_meta("test:lifecycle"), guard());
    let r = f(&mut tx);
    if r.is_ok() {
        tx.commit_for_test().unwrap();
    }
    r
}

/// The time of a new tx (the store's clock).
fn now(fx: &mut Fx) -> f64 {
    let tx = Tx::for_test(
        &mut fx.c,
        TxMeta::new("hub", Class::System, "test"),
        guard(),
    );
    tx.at()
}

/// A plan head in project alpha (lanes need one).
fn plan(fx: &mut Fx, id: &str) {
    let p = fx.a;
    fx.write(TxMeta::new("user", Class::User, "test"), |tx| {
        entity::create(
            tx,
            EntityNew {
                id: id.into(),
                kind: "plan".into(),
                home: Home::project(p),
                title: Some("P".into()),
                status: None,
                body: None,
                priority: None,
                assignee: None,
                data: json!({}),
                origin: Origin::Recorded,
                source: None,
            },
        )
        .map(|_| ())
    });
}

/// An open card about nothing: its id.
fn card(fx: &mut Fx, kind: &str) -> i64 {
    fx.write(TxMeta::new("hub", Class::System, "test"), |tx| {
        crate::write::cards::card_create(
            tx,
            crate::write::cards::NewCard {
                kind: Some(kind.into()),
                title: Some("q".into()),
                ..Default::default()
            },
            1.0,
        )
        .map_err(|e| urdr::graph::WriteError::Refused(e.to_string()))
    })
}

fn pair(repo: &str, branch: &str) -> merge::Pair {
    merge::Pair {
        repo: repo.into(),
        branch: branch.into(),
        target: "rel".into(),
    }
}

const WATCHED: &[&str] = &["rel", "main"];

fn watched() -> Vec<String> {
    WATCHED.iter().map(|s| s.to_string()).collect()
}

/// A green run entity on COMMIT: its id.
fn green_run(fx: &mut Fx, id: &str, commit: &str) -> String {
    fx.write(TxMeta::new("hub", Class::System, "test"), |tx| {
        entity::create(
            tx,
            EntityNew {
                id: id.into(),
                kind: "run".into(),
                home: Home::found(None, "a fixture"),
                title: None,
                status: None,
                body: None,
                priority: None,
                assignee: None,
                data: json!({"verdict": "pass", "commit": commit}),
                origin: Origin::Recorded,
                source: None,
            },
        )
        .map(|_| ())
    });
    id.into()
}

// ---- tasks

#[derive(Clone, Debug)]
enum TaskStep {
    /// Event E by caller WHO (0 the holder agent, 1 another agent, 2 the user, 3 the hub).
    Ev(u8, u8),
    Restart,
    Late,
}

fn task_steps() -> impl Strategy<Value = Vec<TaskStep>> {
    prop::collection::vec(
        prop_oneof![
            6 => (0u8..4, 0u8..15).prop_map(|(w, e)| TaskStep::Ev(w, e)),
            1 => Just(TaskStep::Restart),
            1 => Just(TaskStep::Late),
        ],
        1..24,
    )
}

fn task_event(e: u8, card: i64, at: f64) -> task::Event {
    use task::{Close, Event, WaitOn};
    match e {
        0 => Event::Claim,
        1 => Event::Heartbeat,
        2 => Event::Start,
        3 => Event::Release {
            note: reason("back"),
        },
        4 => Event::Handoff {
            to: None,
            note: reason("yours"),
        },
        5 => Event::Reassign {
            to: None,
            note: reason("moved"),
        },
        6 => Event::Complete,
        7 => Event::Close { as_: Close::Done },
        8 => Event::Close {
            as_: Close::Dropped(reason("not needed")),
        },
        9 => Event::Ask { card },
        10 => Event::Answered { card },
        11 => Event::Wait {
            on: WaitOn::Job {
                job: "job:x".into(),
            },
            until: at + 600.0,
        },
        12 => Event::WaitCleared,
        13 => Event::Reopen,
        _ => Event::Expire,
    }
}

/// States a task may rest in once every bound passed: closed, open, or waiting on the user.
const TASK_RESTS: &[&str] = &[
    "open",
    "in-review",
    "needs-input",
    "done",
    "accepted",
    "dropped",
    "parked",
    "superseded",
];

proptest! {
    #![proptest_config(cases())]

    #[test]
    fn a_tasks_lifecycle_holds_under_random_events(steps in task_steps()) {
        let mut fx = Fx::new();
        let callers = [fx.agent("a"), fx.agent("b"), fx.user(fx.a), hub()];
        let id = fx.task(&callers[2], "t");
        let q = card(&mut fx, "ask");
        let mut state = task::read(&fx.c, &id);
        prop_assert_eq!(state.clone(), Ok(task::State::Open), "a new task reads as open");
        for s in steps {
            match s {
                TaskStep::Ev(w, e) => {
                    let at = now(&mut fx);
                    let ev = task_event(e, q, at);
                    let word = ev.word();
                    let from = state.clone().unwrap();
                    let got = as_(&mut fx, &callers[w as usize], |tx| {
                        task::transition(tx, &id, ev, &callers[w as usize])
                    });
                    if let Ok(to) = &got {
                        prop_assert!(
                            exits(task::EXITS, from.word(), word).contains(&to.word()),
                            "{} --{}--> {} is not in the table", from.word(), word, to.word()
                        );
                    }
                    state = task::read(&fx.c, &id);
                    prop_assert!(state.is_ok(), "the row reads after {word}: {state:?}");
                    if let Ok(to) = got {
                        prop_assert_eq!(state.clone(), Ok(to));
                    }
                }
                TaskStep::Restart => {
                    let at = now(&mut fx);
                    as_(&mut fx, &hub(), |tx| task::on_start(tx, at)).unwrap();
                    let once = task::read(&fx.c, &id);
                    as_(&mut fx, &hub(), |tx| task::on_start(tx, at)).unwrap();
                    prop_assert_eq!(task::read(&fx.c, &id), once.clone(), "restart is idempotent");
                    state = once;
                }
                TaskStep::Late => {
                    as_(&mut fx, &hub(), |tx| task::on_start(tx, LATE)).unwrap();
                    state = task::read(&fx.c, &id);
                    let w = state.clone().unwrap().word();
                    prop_assert!(TASK_RESTS.contains(&w), "{w} outlived its bound");
                }
            }
        }
        let last = state.unwrap();
        if !last.closed() {
            let user = callers[2].clone();
            let stopped = as_(&mut fx, &user, |tx| {
                task::transition(tx, &id, task::Event::Stop { why: reason("enough") }, &user)
            });
            prop_assert!(
                matches!(stopped, Ok(task::State::Dropped { .. })),
                "stop from {}: {stopped:?}", last.word()
            );
        }
    }
}

// ---- merges

proptest! {
    #![proptest_config(cases())]

    #[test]
    fn a_merges_lifecycle_holds_under_random_events(steps in prop::collection::vec(0u8..8, 1..20)) {
        let mut fx = Fx::new();
        let h = hub();
        let run = green_run(&mut fx, "run:g", "h1");
        let id = as_(&mut fx, &h, |tx| merge::queue(tx, &pair("r", "task/x"), "h1", &[], &watched(), &h))
            .unwrap();
        let mut state = merge::read(&fx.c, &id);
        prop_assert!(matches!(state, Ok(merge::State::Queued { .. })), "{state:?}");
        for e in steps {
            let ev = match e {
                0 => merge::Event::HeadMoved { head: "h1".into() },
                1 => merge::Event::Gate { run: run.clone() },
                2 => merge::Event::Green { run: run.clone() },
                3 => merge::Event::Land { sha: "s".into(), at: 1.0 },
                4 => merge::Event::Refuse { why: merge::RefuseWhy::Manual(reason("no")) },
                5 => merge::Event::Expire,
                6 => {
                    let at = now(&mut fx);
                    as_(&mut fx, &h, |tx| merge::on_start(tx, at, 3600.0)).unwrap();
                    let once = merge::read(&fx.c, &id);
                    as_(&mut fx, &h, |tx| merge::on_start(tx, at, 3600.0)).unwrap();
                    prop_assert_eq!(merge::read(&fx.c, &id), once.clone(), "restart is idempotent");
                    state = once;
                    continue;
                }
                _ => {
                    as_(&mut fx, &h, |tx| merge::on_start(tx, LATE, 3600.0)).unwrap();
                    state = merge::read(&fx.c, &id);
                    let s = state.clone().unwrap();
                    prop_assert!(
                        !matches!(s, merge::State::Gating { .. } | merge::State::Ready { .. }),
                        "{} outlived its bound", s.word()
                    );
                    continue;
                }
            };
            let (word, from) = (ev.word(), state.clone().unwrap());
            let got = as_(&mut fx, &h, |tx| merge::transition(tx, &id, ev, &h));
            if let Ok(to) = &got {
                prop_assert!(exits(merge::EXITS, from.word(), word).contains(&to.word()));
            }
            state = merge::read(&fx.c, &id);
            prop_assert!(state.is_ok(), "{state:?}");
        }
        let last = state.unwrap();
        if last.open() {
            let stopped = as_(&mut fx, &h, |tx| {
                merge::transition(tx, &id, merge::Event::Refuse { why: merge::RefuseWhy::Manual(reason("stop")) }, &h)
            });
            prop_assert!(matches!(stopped, Ok(merge::State::Refused { .. })), "{stopped:?}");
        }
    }
}

// ---- lanes

proptest! {
    #![proptest_config(cases())]

    #[test]
    fn a_lanes_lifecycle_holds_under_random_events(steps in prop::collection::vec((0u8..2, 0u8..6), 1..20)) {
        let mut fx = Fx::new();
        plan(&mut fx, "plan:p");
        let owner = fx.agent("a");
        let other = fx.agent("b");
        let id = fx.write(owner.tx_meta("test"), |tx| {
            crate::write::lanes::put(tx, crate::write::lanes::LanePut {
                plan: "plan:p".into(),
                name: "l".into(),
                agent: Some("agent:a".into()),
                branch: Some("task/l".into()),
                worktree: Some("wt".into()),
                base: Some("rel".into()),
                ..Default::default()
            })
        });
        let mut state = lane::read(&fx.c, &id);
        prop_assert!(matches!(state, Ok(lane::State::Working { .. })), "{state:?}");
        for (w, e) in steps {
            let who = if w == 0 { owner.clone() } else { other.clone() };
            let ev = match e {
                0 => lane::Event::Work { task: None },
                1 => lane::Event::Wait { on: reason("the gate") },
                2 => lane::Event::Pause { why: reason("lunch") },
                3 => lane::Event::Resume,
                4 => lane::Event::Idle,
                _ => lane::Event::Close { why: lane::CloseWhy::Merged },
            };
            let (word, from) = (ev.word(), state.clone().unwrap());
            let got = as_(&mut fx, &who, |tx| lane::transition(tx, &id, ev, &who));
            if w == 1 {
                prop_assert!(
                    matches!(got, Err(Refused::NotOwner { .. })),
                    "another agent moved the lane: {got:?}"
                );
            }
            if let Ok(to) = &got {
                prop_assert!(exits(lane::EXITS, from.word(), word).contains(&to.word()));
            }
            state = lane::read(&fx.c, &id);
            prop_assert!(state.is_ok(), "{state:?}");
        }
        let last = state.unwrap();
        if last.word() != "closed" {
            let stopped = as_(&mut fx, &owner, |tx| {
                lane::transition(tx, &id, lane::Event::Close { why: lane::CloseWhy::Abandoned(reason("stop")) }, &owner)
            });
            prop_assert!(matches!(stopped, Ok(lane::State::Closed { .. })), "{stopped:?}");
        }
    }
}

// ---- flakes

proptest! {
    #![proptest_config(cases())]

    #[test]
    fn a_flakes_lifecycle_holds_under_random_events(steps in prop::collection::vec(0u8..8, 1..20)) {
        use flake::{Event, Touch};
        let mut fx = Fx::new();
        let h = hub();
        let test = "norn lifecycle::x";
        let opened = as_(&mut fx, &h, |tx| {
            flake::transition(tx, test, Event::Failed { run: "run:1".into(), touch: Touch::Untouched }, &h)
        });
        prop_assert!(matches!(opened, Ok(Some(flake::State::Open { .. }))), "{opened:?}");
        let mut state = flake::read(&fx.c, test).map(Option::unwrap);
        for e in steps {
            let ev = match e {
                0 => Event::Failed { run: "run:2".into(), touch: Touch::Untouched },
                1 => Event::Own { who: "agent:a".into() },
                2 => Event::Fixed { commit: "c1".into() },
                3 => Event::Passed { run: "run:3".into(), has_fix: Some(true), proof_runs: 2 },
                4 => Event::Passed { run: "run:4".into(), has_fix: Some(false), proof_runs: 2 },
                5 => Event::WontFix { why: reason("upstream") },
                6 => {
                    let at = now(&mut fx);
                    as_(&mut fx, &h, |tx| flake::on_start(tx, at, 86400.0)).unwrap();
                    let once = flake::read(&fx.c, test);
                    as_(&mut fx, &h, |tx| flake::on_start(tx, at, 86400.0)).unwrap();
                    prop_assert_eq!(flake::read(&fx.c, test), once.clone(), "restart is idempotent");
                    state = once.map(Option::unwrap);
                    continue;
                }
                _ => {
                    as_(&mut fx, &h, |tx| flake::on_start(tx, LATE, 86400.0)).unwrap();
                    state = flake::read(&fx.c, test).map(Option::unwrap);
                    let w = state.clone().unwrap().word();
                    prop_assert!(w != "fixed", "fixed outlived its bound");
                    continue;
                }
            };
            let (word, from) = (ev.word(), state.clone().unwrap());
            let got = as_(&mut fx, &h, |tx| flake::transition(tx, test, ev, &h));
            if let Ok(Some(to)) = &got {
                prop_assert!(exits(flake::EXITS, from.word(), word).contains(&to.word()));
            }
            state = flake::read(&fx.c, test).map(Option::unwrap);
            prop_assert!(state.is_ok(), "{state:?}");
            if let Ok(flake::State::Proved { commit, .. }) = &state {
                prop_assert_eq!(commit.as_str(), "c1");
            }
        }
        let last = state.unwrap();
        if matches!(last.word(), "open" | "owned" | "fixed") {
            let stopped = as_(&mut fx, &h, |tx| {
                flake::transition(tx, test, Event::WontFix { why: reason("stop") }, &h)
            });
            prop_assert!(matches!(stopped, Ok(Some(flake::State::WontFix { .. }))), "{stopped:?}");
        }
    }
}

// ---- grants and cards

proptest! {
    #![proptest_config(cases())]

    #[test]
    fn a_grants_lifecycle_holds_under_random_events(steps in prop::collection::vec(0u8..5, 1..12)) {
        let mut fx = Fx::new();
        let user = fx.user(fx.a);
        let h = hub();
        let a = fx.a;
        let at = now(&mut fx);
        let g = fx.write(TxMeta::new("user", Class::User, "test"), |tx| {
            grants::create(tx, Who::Session("a".into()), What::Project(a), Access::Read, Some(at + 3600.0))
        });
        let mut state = grant::read(&fx.c, &g.id);
        prop_assert!(matches!(state, Ok(grant::State::Active { .. })), "{state:?}");
        for e in steps {
            let (who, ev) = match e {
                0 => (h.clone(), grant::Event::Spend { card: 1 }),
                1 => (user.clone(), grant::Event::Revoke),
                2 => (h.clone(), grant::Event::Revoke),
                3 => {
                    as_(&mut fx, &h, |tx| grant::on_start(tx, LATE)).unwrap();
                    let once = grant::read(&fx.c, &g.id);
                    as_(&mut fx, &h, |tx| grant::on_start(tx, LATE)).unwrap();
                    prop_assert_eq!(grant::read(&fx.c, &g.id), once.clone(), "restart is idempotent");
                    let w = once.clone().unwrap().word();
                    prop_assert!(w != "active", "an expired grant stays active");
                    state = once;
                    continue;
                }
                _ => (h.clone(), grant::Event::Expire),
            };
            let (word, from) = (ev.word(), state.clone().unwrap());
            let got = as_(&mut fx, &who, |tx| grant::transition(tx, &g.id, ev, &who));
            if e == 2 {
                prop_assert!(matches!(got, Err(Refused::UserOnly { .. })), "{got:?}");
            }
            if let Ok(to) = &got {
                prop_assert!(exits(grant::EXITS, from.word(), word).contains(&to.word()));
            }
            state = grant::read(&fx.c, &g.id);
            prop_assert!(state.is_ok(), "{state:?}");
        }
        if state.clone().unwrap().word() == "active" {
            let stopped = as_(&mut fx, &user, |tx| grant::transition(tx, &g.id, grant::Event::Revoke, &user));
            prop_assert!(matches!(stopped, Ok(grant::State::Revoked { .. })), "{stopped:?}");
        }
    }

    #[test]
    fn a_cards_lifecycle_holds_under_random_events(
        settings in any::<bool>(),
        steps in prop::collection::vec(0u8..5, 1..10),
    ) {
        use card::{Event, FollowUpResult};
        let mut fx = Fx::new();
        let user = fx.user(fx.a);
        let h = hub();
        // a settings card's (kind `access`) follow-up runs outside the settle's tx, so its settle says so; an ask has none
        let id = card(&mut fx, if settings { "access" } else { "ask" });
        let mut state = card::read(&fx.c, id);
        prop_assert_eq!(state.clone(), Ok(card::State::Open));
        for e in steps {
            let (who, ev) = match e {
                0 => (user.clone(), Event::Settle { choice: "yes".into(), pending: settings }),
                1 => (h.clone(), Event::Settle { choice: "yes".into(), pending: settings }),
                2 => (h.clone(), Event::FollowUp(FollowUpResult::Done)),
                3 => (h.clone(), Event::FollowUp(FollowUpResult::Failed(reason("the file is read-only")))),
                _ => (h.clone(), Event::Withdraw { why: card::WithdrawWhy::AskerGone }),
            };
            let (word, from) = (ev.word(), state.clone().unwrap());
            let got = as_(&mut fx, &who, |tx| card::transition(tx, id, ev, &who));
            if e == 1 {
                prop_assert!(got.is_err(), "the hub settled the user's card: {got:?}");
            }
            if let Ok(to) = &got {
                prop_assert!(
                    exits(card::EXITS, from.exit_word(), word).contains(&to.exit_word()),
                    "{} --{}--> {}", from.exit_word(), word, to.exit_word()
                );
                if e == 0 && from == card::State::Open {
                    let want = if settings { "settled:pending" } else { "settled:done" };
                    prop_assert_eq!(to.exit_word(), want);
                }
            }
            state = card::read(&fx.c, id);
            prop_assert!(state.is_ok(), "{state:?}");
        }
        // every card ends settled-done or withdrawn, or waits on the user, named
        let last = state.unwrap();
        prop_assert!(
            card::waits_on_the_user(&last)
                || matches!(last.exit_word(), "settled:done" | "withdrawn" | "settled:pending"),
            "{last:?}"
        );
        if matches!(last.exit_word(), "settled:pending") {
            let ended = as_(&mut fx, &h, |tx| card::transition(tx, id, Event::FollowUp(FollowUpResult::Done), &h));
            prop_assert!(matches!(ended.as_ref().map(card::State::exit_word), Ok("settled:done")), "{ended:?}");
        }
        if card::waits_on_the_user(&card::read(&fx.c, id).unwrap()) {
            let stopped = as_(&mut fx, &h, |tx| {
                card::transition(tx, id, card::Event::Withdraw { why: card::WithdrawWhy::AskerGone }, &h)
            });
            prop_assert!(matches!(stopped, Ok(card::State::Withdrawn { .. })), "{stopped:?}");
        }
    }
}

// ---- the review's rows

/// C1: queuing a pair again after it landed is a new generation; the landed one stays landed.
#[test]
fn a_requeued_merge_keeps_the_landed_one() {
    let mut fx = Fx::new();
    let h = hub();
    let p = pair("r", "rel");
    let first = as_(&mut fx, &h, |tx| {
        merge::queue(tx, &p, "h1", &[], &watched(), &h)
    })
    .unwrap();
    let ev = merge::Event::Land {
        sha: "s1".into(),
        at: 1.0,
    };
    as_(&mut fx, &h, |tx| merge::transition(tx, &first, ev, &h)).unwrap();
    let second = as_(&mut fx, &h, |tx| {
        merge::queue(tx, &p, "h2", &[], &watched(), &h)
    })
    .unwrap();
    assert_ne!(first, second, "a re-queue is a new merge");
    assert!(
        matches!(merge::read(&fx.c, &first), Ok(merge::State::Landed { .. })),
        "{:?}",
        merge::read(&fx.c, &first)
    );
    assert!(matches!(
        merge::read(&fx.c, &second),
        Ok(merge::State::Queued { .. })
    ));
}

/// C2: the same branch in two repositories is two merges; landing one leaves the other.
#[test]
fn two_repos_with_one_branch_name_are_two_merges() {
    let mut fx = Fx::new();
    let h = hub();
    let a = as_(&mut fx, &h, |tx| {
        merge::queue(tx, &pair("ra", "task/x"), "h", &[], &watched(), &h)
    })
    .unwrap();
    let b = as_(&mut fx, &h, |tx| {
        merge::queue(tx, &pair("rb", "task/x"), "h", &[], &watched(), &h)
    })
    .unwrap();
    assert_ne!(a, b);
    let ev = merge::Event::Land {
        sha: "s".into(),
        at: 1.0,
    };
    as_(&mut fx, &h, |tx| merge::transition(tx, &a, ev, &h)).unwrap();
    assert!(matches!(
        merge::read(&fx.c, &b),
        Ok(merge::State::Queued { .. })
    ));
}

/// C3: another agent's lane is refused.
#[test]
fn another_agents_lane_is_refused() {
    let mut fx = Fx::new();
    plan(&mut fx, "plan:p");
    let owner = fx.agent("a");
    let id = fx.write(owner.tx_meta("test"), |tx| {
        crate::write::lanes::put(
            tx,
            crate::write::lanes::LanePut {
                plan: "plan:p".into(),
                name: "l".into(),
                agent: Some("agent:a".into()),
                branch: Some("task/l".into()),
                worktree: Some("wt".into()),
                base: Some("rel".into()),
                ..Default::default()
            },
        )
    });
    let other = fx.agent("b");
    let got = as_(&mut fx, &other, |tx| {
        lane::transition(tx, &id, lane::Event::Idle, &other)
    });
    assert!(matches!(got, Err(Refused::NotOwner { .. })), "{got:?}");
    let mine = as_(&mut fx, &owner, |tx| {
        lane::transition(tx, &id, lane::Event::Idle, &owner)
    });
    assert_eq!(mine, Ok(lane::State::Idle));
}

/// C4: green runs without the fix commit prove nothing; runs with it prove the flake.
#[test]
fn a_green_run_without_the_fix_proves_nothing() {
    use flake::{Event, Touch};
    let mut fx = Fx::new();
    let h = hub();
    let t = "norn x::y";
    let go = |fx: &mut Fx, e: Event| as_(fx, &h, |tx| flake::transition(tx, t, e, &h));
    go(
        &mut fx,
        Event::Failed {
            run: "run:1".into(),
            touch: Touch::Untouched,
        },
    )
    .unwrap();
    go(
        &mut fx,
        Event::Fixed {
            commit: "c1".into(),
        },
    )
    .unwrap();
    for r in ["run:2", "run:3", "run:4"] {
        go(
            &mut fx,
            Event::Passed {
                run: r.into(),
                has_fix: Some(false),
                proof_runs: 2,
            },
        )
        .unwrap();
    }
    assert!(
        matches!(flake::read(&fx.c, t), Ok(Some(flake::State::Fixed { .. }))),
        "{:?}",
        flake::read(&fx.c, t)
    );
    for r in ["run:5", "run:6"] {
        go(
            &mut fx,
            Event::Passed {
                run: r.into(),
                has_fix: Some(true),
                proof_runs: 2,
            },
        )
        .unwrap();
    }
    assert!(matches!(
        flake::read(&fx.c, t),
        Ok(Some(flake::State::Proved { .. }))
    ));
}

/// C5 (w4 item 3): a failure whose touch set git could not read opens no flake.
#[test]
fn a_failure_with_an_unknown_touch_opens_no_flake() {
    let mut fx = Fx::new();
    let h = hub();
    let got = as_(&mut fx, &h, |tx| {
        flake::transition(
            tx,
            "norn x::z",
            flake::Event::Failed {
                run: "run:1".into(),
                touch: flake::Touch::Unknown {
                    why: "worktree gone".into(),
                },
            },
            &h,
        )
    });
    assert_eq!(got, Ok(None));
    assert_eq!(flake::read(&fx.c, "norn x::z"), Ok(None));
}

/// C6: a claim of a task whose lease ran out runs the one readiness check.
#[test]
fn a_claim_after_expiry_runs_readiness() {
    let mut fx = Fx::new();
    let (a, b) = (fx.agent("a"), fx.agent("b"));
    let t = fx.task(&a, "t");
    let u = fx.task(&a, "blocker");
    fx.claim(&a, &t);
    fx.link(&a, &u, "blocks", &t);
    as_(&mut fx, &hub(), |tx| task::on_start(tx, LATE)).unwrap();
    let got = fx.run(&b, TaskOp::Claim { id: t.clone() });
    assert!(got.is_err(), "a blocked task was claimed: {got:?}");
    // the one writer itself runs it too (the tracker's op is not the only door)
    let direct = as_(&mut fx, &b, |tx| {
        task::transition(tx, &t, task::Event::Claim, &b)
    });
    assert_eq!(direct.map(|_| ()), Err(Refused::NotReady { id: t.clone() }));
}

/// C6: a status change ends the lease: an in-review task is never claimed after the lease's time.
#[test]
fn an_in_review_task_is_not_claimed_when_its_lease_ends() {
    let mut fx = Fx::new();
    let (a, b) = (fx.agent("a"), fx.agent("b"));
    let t = fx.task(&a, "t");
    let lease = fx.claim(&a, &t);
    ok(fx.run(
        &a,
        TaskOp::Complete {
            id: t.clone(),
            lease,
            note: None,
        },
    ));
    assert_eq!(fx.ent(&t).lease.holder, None, "complete ends the lease");
    let got = fx.run(&b, TaskOp::Claim { id: t.clone() });
    assert!(got.is_err(), "{got:?}");
}

/// A piece of a record file that was imported but not adopted is read-only: a claim is refused with the typed
/// refusal, whose text names `records adopt`; once the file is adopted (`data.records.mirror`) that refusal is gone.
#[test]
fn an_imported_unadopted_piece_is_read_only() {
    let mut fx = Fx::new();
    let a = fx.agent("a");
    let t = fx.task(&a, "t");
    let n = fx.ent(&t).n;
    let mark = |fx: &mut Fx, mirror: bool| {
        fx.write(TxMeta::new("user", Class::User, "test"), |tx| {
            entity::update(
                tx,
                n,
                None,
                entity::Changes {
                    data_patch: Some(
                        json!({"records": {"file": "docs/plans/p.md", "mirror": mirror}}),
                    ),
                    ..entity::Changes::default()
                },
            )
            .map(|_| ())
        })
    };
    mark(&mut fx, false);
    let got = fx.run(&a, TaskOp::Claim { id: t.clone() });
    let text = format!("{got:?}");
    assert!(
        got.is_err() && text.contains("records adopt docs/plans/p.md"),
        "{text}"
    );
    let e = fx.ent(&t);
    assert_eq!(
        task::imported_not_adopted(&e),
        Some(Refused::ImportedNotAdopted {
            file: "docs/plans/p.md".into()
        })
    );
    // the one writer refuses it too, whichever door calls it
    let direct = as_(&mut fx, &a, |tx| {
        task::transition(tx, &t, task::Event::Claim, &a)
    });
    assert_eq!(
        direct.map(|_| ()),
        Err(Refused::ImportedNotAdopted {
            file: "docs/plans/p.md".into()
        })
    );
    // adopted, it is a mirror's piece: the read-only refusal is gone (the tracker's own rules for a file's pieces stay)
    mark(&mut fx, true);
    let e = fx.ent(&t);
    assert_eq!(task::imported_not_adopted(&e), None);
    let got = format!("{:?}", fx.run(&a, TaskOp::Claim { id: t.clone() }));
    assert!(!got.contains("records adopt"), "{got}");
}

/// C7: reassign never reopens a closed task.
#[test]
fn reassign_of_a_done_task_is_refused() {
    let mut fx = Fx::new();
    let b = fx.agent("b");
    let t = fx.task(&fx.user(fx.a), "t");
    let user = fx.user(fx.a);
    let ev = task::Event::Close {
        as_: task::Close::Done,
    };
    as_(&mut fx, &user, |tx| task::transition(tx, &t, ev, &user)).unwrap();
    let ver = fx.ver(&t);
    let got = fx.run(
        &b,
        TaskOp::Reassign {
            id: t.clone(),
            ver,
            to: Some("agent:a".into()),
            note: "mine now".into(),
        },
    );
    assert!(got.is_err(), "{got:?}");
    assert_eq!(fx.ent(&t).status.as_deref(), Some("done"));
}

/// C7: a closed task opens again only by the user's reopen.
#[test]
fn only_the_user_reopens_a_closed_task() {
    let mut fx = Fx::new();
    let a = fx.agent("a");
    let user = fx.user(fx.a);
    let t = fx.task(&a, "t");
    let ev = task::Event::Close {
        as_: task::Close::Dropped(reason("no")),
    };
    as_(&mut fx, &user, |tx| task::transition(tx, &t, ev, &user)).unwrap();
    let by_agent = as_(&mut fx, &a, |tx| {
        task::transition(tx, &t, task::Event::Reopen, &a)
    });
    assert!(
        matches!(by_agent, Err(Refused::UserOnly { .. })),
        "{by_agent:?}"
    );
    let by_user = as_(&mut fx, &user, |tx| {
        task::transition(tx, &t, task::Event::Reopen, &user)
    });
    assert_eq!(by_user, Ok(task::State::Open));
}

/// C8: refusing a merge tells the task waiting on it, and a gating merge past its bound is refused.
#[test]
fn a_refused_merge_frees_its_waiter_and_a_stale_gate_times_out() {
    let mut fx = Fx::new();
    let h = hub();
    let a = fx.agent("a");
    let t = fx.task(&a, "waits");
    let m = as_(&mut fx, &h, |tx| {
        merge::queue(tx, &pair("r", "task/w"), "h", &[], &watched(), &h)
    })
    .unwrap();
    let at = now(&mut fx);
    let ev = task::Event::Wait {
        on: task::WaitOn::Landed { merge: m.clone() },
        until: at + 3600.0,
    };
    as_(&mut fx, &a, |tx| task::transition(tx, &t, ev, &a)).unwrap();
    let why = merge::RefuseWhy::Manual(reason("not this one"));
    as_(&mut fx, &h, |tx| {
        merge::transition(tx, &m, merge::Event::Refuse { why }, &h)
    })
    .unwrap();
    assert_eq!(task::read(&fx.c, &t), Ok(task::State::Open));
    let g = as_(&mut fx, &h, |tx| {
        merge::queue(tx, &pair("r", "task/g"), "h", &[], &watched(), &h)
    })
    .unwrap();
    let run = green_run(&mut fx, "run:g", "h");
    as_(&mut fx, &h, |tx| {
        merge::transition(tx, &g, merge::Event::Gate { run }, &h)
    })
    .unwrap();
    as_(&mut fx, &h, |tx| merge::on_start(tx, LATE, 3600.0)).unwrap();
    assert_eq!(
        merge::read(&fx.c, &g),
        Ok(merge::State::Refused {
            why: merge::RefuseWhy::Timeout
        })
    );
}

/// C8: a merge into a branch that is not watched is refused at once: it could never land.
#[test]
fn a_merge_into_an_unwatched_target_is_refused_at_queue() {
    let mut fx = Fx::new();
    let h = hub();
    let p = merge::Pair {
        repo: "r".into(),
        branch: "task/x".into(),
        target: "elsewhere".into(),
    };
    let id = as_(&mut fx, &h, |tx| {
        merge::queue(tx, &p, "h", &[], &watched(), &h)
    })
    .unwrap();
    assert_eq!(
        merge::read(&fx.c, &id),
        Ok(merge::State::Refused {
            why: merge::RefuseWhy::TargetNotWatched
        })
    );
}

/// C9: a row with a word the kind does not know is corrupt, and a known one reads.
#[test]
fn an_unknown_word_is_corrupt_and_a_known_one_reads() {
    assert_eq!(
        task::of("t", "open", &json!({})),
        Ok(task::State::Open),
        "a known word reads"
    );
    assert!(task::of("t", "queued-ish", &json!({})).is_err());
    let landed = json!({"state": {"sha": "s", "at": 1.0}});
    assert_eq!(
        merge::of("m", "landed", &landed),
        Ok(merge::State::Landed {
            sha: "s".into(),
            at: 1.0
        })
    );
    assert!(merge::of("m", "gone", &json!({})).is_err());
    assert!(lane::of("l", "sideways", &json!({})).is_err());
    assert!(flake::of("f", "maybe", &json!({})).is_err());
}

/// C10: with no source for "only the user closes", an agent's done on the user's task is a proposal, never a close.
#[test]
fn an_unset_only_user_closes_proposes_the_close() {
    let mut fx = Fx::new();
    // no hub source: the rule's own default
    fx.closes = crate::tracker::CloseRule::default();
    let a = fx.agent("a");
    let t = fx.task(&fx.user(fx.a), "the user's");
    let n = fx.n(&t);
    fx.write(TxMeta::new("user", Class::User, "test"), |tx| {
        grants::create(
            tx,
            Who::Session("a".into()),
            What::Task(n),
            Access::EditUserTasks,
            None,
        )
    });
    let lease = fx.claim(&a, &t);
    let got = fx.run(
        &a,
        TaskOp::Complete {
            id: t.clone(),
            lease,
            note: None,
        },
    );
    assert!(
        matches!(got, Ok(TaskAnswer::Proposed { .. })),
        "unset closed the user's task: {got:?}"
    );
    assert_ne!(fx.ent(&t).status.as_deref(), Some("done"));
}

/// C13: a grant past its time is stored expired, then retired.
#[test]
fn an_expired_grant_is_stored_expired_and_retired() {
    let mut fx = Fx::new();
    let a = fx.a;
    let at = now(&mut fx);
    let g = fx.write(TxMeta::new("user", Class::User, "test"), |tx| {
        grants::create(
            tx,
            Who::Session("a".into()),
            What::Project(a),
            Access::Read,
            Some(at + 60.0),
        )
    });
    as_(&mut fx, &hub(), |tx| grant::on_start(tx, LATE)).unwrap();
    assert_eq!(grant::read(&fx.c, &g.id), Ok(grant::State::Expired));
    assert!(
        fx.ent(&g.id).retired_tx.is_some(),
        "an expired grant retires"
    );
}

/// C13: a card's state moves only through its transition; settling an ask is the user's.
#[test]
fn a_settle_goes_through_the_card_transition() {
    let mut fx = Fx::new();
    let user = fx.user(fx.a);
    let id = card(&mut fx, "ask");
    let got = as_(&mut fx, &user, |tx| {
        card::transition(
            tx,
            id,
            card::Event::Settle {
                choice: "yes".into(),
                pending: false,
            },
            &user,
        )
    });
    let done = card::State::Settled {
        choice: "yes".into(),
        follow_up: card::FollowUp::Done,
    };
    assert_eq!(got, Ok(done.clone()));
    assert_eq!(card::read(&fx.c, id), Ok(done));
}

/// The views boundary: `**Status:** blocked — REASON` maps to a wait on a task, a question to the user, or a typed
/// refusal; never silently dropped.
#[test]
fn a_blocked_status_maps_to_a_wait_a_question_or_a_refusal() {
    let mut fx = Fx::new();
    let a = fx.agent("a");
    let t = fx.task(&a, "t");
    let u = fx.task(&a, "u");
    let n = fx.n(&t);
    let on_task = task::blocked_on(&fx.c, n, &format!("waits on {u}"));
    assert!(
        matches!(&on_task, Ok(task::Event::Wait { on: task::WaitOn::Status { task, .. }, .. }) if *task == u),
        "{on_task:?}"
    );
    let on_user = task::blocked_on(&fx.c, n, "needs the user's call on the API");
    assert!(
        matches!(on_user, Ok(task::Event::Ask { .. })),
        "{on_user:?}"
    );
    let nothing = task::blocked_on(&fx.c, n, "it is complicated");
    assert!(
        matches!(nothing, Err(Refused::BlockedOnNothing { .. })),
        "{nothing:?}"
    );
    let user = fx.user(fx.a);
    let ev = task::Event::Blocked {
        reason: "the user decides".into(),
    };
    let got = as_(&mut fx, &user, |tx| task::transition(tx, &t, ev, &user));
    assert!(matches!(got, Ok(task::State::NeedsInput { .. })), "{got:?}");
}
