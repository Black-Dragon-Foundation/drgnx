//! test-pattern: table (one row per finding of the session state review, on the pure transition)
//!
//! [`super::life::transition`] and [`super::life::restart`] row by row: one case per finding of the 2026-11-28 session
//! state review that the pure step decides (a single-flight resume, the two cleanup lists, the agent's exit under each
//! `agents.after-exit`, bounded resumes, a send to a closed session, the restart of each state).

use super::life::{
    AfterExit, AgentExit, CloseWhy, Effect, EndReason, ErrorKind, Event, Hold, How, LaunchFail,
    Life, Policy, Refusal, ResumeCause, Row, Source, Stamp, SwapKind, Timer, TurnMark, UserWait,
    WaitsOn, WheelHold, core_of, publication, restart, status_of, transition, waiting_on,
};
use super::turn_core::{HoldSource, TurnCore, TurnEffect, TurnEvent};
use crate::queue::{Origin, Out, Queued};

const NOW: Stamp = 1_000_000;

/// The notice of a conversation that could not be restored.
fn restarted() -> stjorn::cleared::Draft {
    stjorn::cleared::Draft::new(Default::default(), "[restarted]".into(), None)
}

fn user(text: &str) -> Queued {
    Queued::new(Out::user(text.into()), Origin::User)
}

/// The user's prompt TEXT, through the door.
fn said(text: &str) -> Event {
    Event::Prompt {
        item: user(text),
        if_free: false,
    }
}

fn row(life: Life) -> Row {
    Row { life, ..Row::new() }
}

fn live() -> (Row, TurnCore) {
    let mut r = Row::new();
    let mut core = core_of(&r);
    transition(
        &mut r,
        &mut core,
        Event::Launched { epoch: 1 },
        NOW,
        &Policy::default(),
    );
    (r, core)
}

fn crash() -> AgentExit {
    AgentExit {
        code: None,
        signal: Some(9),
        stderr_tail: "mock crashed: boom".into(),
        stop_due: false,
    }
}

fn step(r: &mut Row, core: &mut TurnCore, ev: Event, p: &Policy) -> Vec<Effect> {
    transition(r, core, ev, NOW, p)
}

fn launches(fx: &[Effect]) -> usize {
    fx.iter()
        .filter(|e| matches!(e, Effect::Launch { .. }))
        .count()
}

fn count(fx: &[Effect], f: impl Fn(&Effect) -> bool) -> usize {
    fx.iter().filter(|e| f(e)).count()
}

#[test]
fn a_launch_that_lands_makes_the_session_live_and_installs_it() {
    let (r, _core) = live();
    assert_eq!(r.life, Life::Live { epoch: 1 });
    let mut r = Row::new();
    let mut core = core_of(&r);
    let fx = step(
        &mut r,
        &mut core,
        Event::Launched { epoch: 1 },
        &Policy::default(),
    );
    assert!(fx.contains(&Effect::Install { epoch: 1 }), "{fx:?}");
    assert!(r.rev > 0, "the transition moves the row's version");
}

/// The first message of a start that no process took is in the row with its reason, also when the session ended before
/// it; a session that has it, or whose agent was told, keeps nothing more.
#[test]
fn a_first_message_that_was_not_sent_stays_in_the_row() {
    let p = Policy::default();
    let not_taken = || Event::NotTaken {
        item: user("hello").requested_as(Some("start:r".into())),
    };
    let mut r = Row::new();
    let mut core = core_of(&r);
    step(&mut r, &mut core, Event::Kill, &p);
    assert!(matches!(r.life, Life::Ended { .. }) && !r.told);
    let rev = r.rev;
    step(&mut r, &mut core, not_taken(), &p);
    assert_eq!(r.queue.texts(), ["hello"]);
    assert!(
        r.holds.contains(&Hold::Error {
            kind: ErrorKind::NotSent
        }),
        "{:?}",
        r.holds
    );
    assert_eq!(r.rev, rev + 1, "the store takes it");
    // the start asked again: it is there already, over a restart too
    let mut core = core_of(&r);
    step(&mut r, &mut core, not_taken(), &p);
    assert_eq!((r.queue.len(), r.rev), (1, rev + 1));

    let mut told = row(Life::Ended {
        reason: EndReason::UserKill,
        at: 1,
    });
    told.told = true;
    let mut core = core_of(&told);
    step(&mut told, &mut core, not_taken(), &p);
    assert_eq!(told.queue.len(), 0, "its agent heard it before");
}

/// F1: two wakes and a send for a closed session launch one agent; the second resume joins the first.
#[test]
fn a_second_resume_while_resuming_launches_nothing() {
    let p = Policy::default();
    let mut r = row(Life::Closed {
        why: CloseWhy::IdleOnJob,
    });
    let mut core = core_of(&r);
    let wake = |job: &str| Event::Wake {
        job: job.into(),
        item: Queued::new(Out::user(format!("[job {job} done]")), Origin::Hub)
            .keyed(Some(format!("wake:{job}"))),
    };
    let first = step(&mut r, &mut core, wake("x1"), &p);
    assert_eq!(launches(&first), 1, "{first:?}");
    let Life::Resuming { epoch, .. } = r.life.clone() else {
        panic!("resuming: {:?}", r.life)
    };
    let second = step(&mut r, &mut core, wake("x2"), &p);
    let third = step(&mut r, &mut core, said("hi"), &p);
    assert_eq!(
        launches(&second) + launches(&third),
        0,
        "{second:?} {third:?}"
    );
    assert!(second.contains(&Effect::Join { epoch }), "{second:?}");
    assert_eq!(
        r.queue.len(),
        3,
        "both wakes and the send wait in the row's queue"
    );
    let fx = step(&mut r, &mut core, Event::Launched { epoch }, &p);
    assert_eq!(
        count(&fx, |e| matches!(e, Effect::Install { .. })),
        1,
        "{fx:?}"
    );
    // a launch of an older epoch that lands late is not installed
    let late = step(&mut r, &mut core, Event::Launched { epoch: epoch - 1 }, &p);
    assert!(
        !late.iter().any(|e| matches!(e, Effect::Install { .. })),
        "{late:?}"
    );
}

/// F2: every way into `Ended` runs the process's list (when it had one) and the session's list, once each.
#[test]
fn every_end_runs_both_cleanup_lists_once() {
    let p = Policy::default();
    let ends: Vec<(&str, Event)> = vec![
        ("stop", Event::Stop),
        ("kill", Event::Kill),
        ("lock", Event::LockBroken("bypassPermissions".into())),
    ];
    for (name, ev) in ends {
        let (mut r, mut core) = live();
        let fx = step(&mut r, &mut core, ev, &p);
        assert!(matches!(r.life, Life::Ended { .. }), "{name}: {:?}", r.life);
        assert_eq!(
            count(&fx, |e| *e == Effect::ProcessGone),
            1,
            "{name}: {fx:?}"
        );
        assert_eq!(
            count(&fx, |e| matches!(e, Effect::SessionEnd(_))),
            1,
            "{name}: {fx:?}"
        );
        // nothing more after the end
        let again = step(&mut r, &mut core, Event::Kill, &p);
        assert!(
            again.iter().all(|e| matches!(e, Effect::Refused(_))),
            "{name}: {again:?}"
        );
    }
    // an exited session has no process left: its end runs the session's list only
    let (mut r, mut core) = live();
    step(&mut r, &mut core, Event::Exited(crash()), &p);
    let fx = step(&mut r, &mut core, Event::Stop, &p);
    assert_eq!(count(&fx, |e| *e == Effect::ProcessGone), 0, "{fx:?}");
    assert_eq!(
        count(&fx, |e| matches!(e, Effect::SessionEnd(_))),
        1,
        "{fx:?}"
    );
    assert!(
        matches!(&r.life, Life::Ended { reason: EndReason::AgentExit { exit }, .. } if exit.signal == Some(9)),
        "{:?}",
        r.life
    );
    // a first start whose profile is gone ends the session at once
    let mut r = Row::new();
    let mut core = core_of(&r);
    let fx = step(
        &mut r,
        &mut core,
        Event::LaunchFailed {
            epoch: 1,
            why: LaunchFail::ProfileGone {
                name: "gone".into(),
            },
        },
        &p,
    );
    assert!(
        matches!(&r.life, Life::Ended { reason: EndReason::ProfileGone { name }, .. } if name == "gone"),
        "{:?}",
        r.life
    );
    assert_eq!(
        count(&fx, |e| matches!(e, Effect::SessionEnd(_))),
        1,
        "{fx:?}"
    );
}

/// One launch path: a resume whose conversation cannot be restored is a `LaunchFailed` step, and the next attempt is a
/// new launch under a new epoch, as a fresh conversation told the notice; of a launch that was not a plain resume it
/// is a refusal, retried as it was.  A retry keeps its `how`.
#[test]
fn an_unrestorable_resume_is_a_step_and_its_next_attempt_a_fresh_launch() {
    let p = Policy::default();
    let mut r = row(Life::Resuming {
        epoch: 2,
        cause: ResumeCause::UserSend,
        how: How::Resume,
        tries: 0,
        retry_at: None,
    });
    let mut core = core_of(&r);
    let unrestorable = |epoch| Event::LaunchFailed {
        epoch,
        why: LaunchFail::Unrestorable {
            why: "no such conversation".into(),
            notice: Some(Box::new(restarted())),
        },
    };
    // a late failure of an older epoch changes nothing
    let late = step(&mut r, &mut core, unrestorable(1), &p);
    assert!(late.is_empty(), "{late:?}");
    let fx = step(&mut r, &mut core, unrestorable(2), &p);
    assert_eq!(launches(&fx), 1, "{fx:?}");
    assert!(
        fx.contains(&Effect::Launch {
            epoch: 3,
            cause: ResumeCause::UserSend
        }),
        "{fx:?}"
    );
    assert!(
        matches!(&r.life, Life::Resuming { epoch: 3, how: How::Fresh(n), tries: 0, retry_at: None, .. } if **n == restarted()),
        "{:?}",
        r.life
    );
    // the fresh launch failing for the same reason is a refusal: retried at its backoff, still fresh
    let fx = step(&mut r, &mut core, unrestorable(3), &p);
    assert_eq!(launches(&fx), 0, "{fx:?}");
    assert!(
        matches!(
            &r.life,
            Life::Resuming {
                epoch: 3,
                how: How::Fresh(_),
                tries: 1,
                retry_at: Some(_),
                ..
            }
        ),
        "{:?}",
        r.life
    );
    let fx = step(&mut r, &mut core, Event::Due(Timer::Retry), &p);
    assert!(
        fx.contains(&Effect::Launch {
            epoch: 4,
            cause: ResumeCause::UserSend
        }),
        "{fx:?}"
    );
    assert!(
        matches!(&r.life, Life::Resuming { epoch: 4, how: How::Fresh(n), .. } if **n == restarted()),
        "a retry keeps its how: {:?}",
        r.life
    );
    // a restart resumes the recorded conversation
    let (again, _) = restart(&r, NOW);
    assert!(
        matches!(
            &again.life,
            Life::Resuming {
                how: How::Resume,
                ..
            }
        ),
        "{:?}",
        again.life
    );
}

/// The coordinator's ruling (2026-11-29): a resume whose profile is gone keeps the session, `LaunchFailed`, waiting on
/// the user with its queue; the user's send launches it again, a peer's is refused, and a stop ends it.
#[test]
fn a_resume_whose_profile_is_gone_keeps_the_session_for_the_user() {
    let p = Policy::default();
    let mut r = row(Life::Resuming {
        epoch: 2,
        cause: ResumeCause::Restart,
        how: How::Resume,
        tries: 0,
        retry_at: None,
    });
    let mut core = core_of(&r);
    let fx = step(
        &mut r,
        &mut core,
        Event::LaunchFailed {
            epoch: 2,
            why: LaunchFail::ProfileGone {
                name: "gone".into(),
            },
        },
        &p,
    );
    assert!(
        matches!(&r.life, Life::LaunchFailed { why: LaunchFail::ProfileGone { name }, .. } if name == "gone"),
        "{:?}",
        r.life
    );
    assert_eq!(
        count(&fx, |e| matches!(e, Effect::SessionEnd(_))),
        0,
        "{fx:?}"
    );
    assert_eq!(
        waiting_on(&r, &core, false),
        Some(WaitsOn::User(UserWait::LaunchFailed))
    );
    let peer = Event::Prompt {
        item: {
            let mut peers = user("from w1");
            peers.origin = Origin::Peer("w1".into());
            peers
        },
        if_free: false,
    };
    let fx = step(&mut r, &mut core, peer, &p);
    assert!(
        fx.contains(&Effect::Refused(Refusal::Exited)),
        "a peer's prompt is refused: {fx:?}"
    );
    let fx = step(&mut r, &mut core, said("try again"), &p);
    assert_eq!(launches(&fx), 1, "{fx:?}");
    assert_eq!(r.queue.texts(), ["try again"]);
    // a restart keeps it so, and a stop ends it
    let mut r = row(Life::LaunchFailed {
        why: LaunchFail::Refused { why: "no".into() },
        tries: 4,
        at: NOW,
    });
    let (again, fx) = restart(&r, NOW);
    assert_eq!(again.life, r.life);
    assert!(fx.is_empty(), "{fx:?}");
    let fx = step(&mut r, &mut core, Event::Stop, &p);
    assert!(matches!(r.life, Life::Ended { .. }), "{:?}", r.life);
    assert_eq!(count(&fx, |e| matches!(e, Effect::SessionEnd(_))), 1);
}

/// F3 under `wait`: an agent killed by signal 9 is Exited with its signal and stderr, its process's list run and the
/// session's kept; a restart leaves it so; a send resumes it on the same transcript.
#[test]
fn an_exit_under_wait_is_exited_and_a_send_resumes_it() {
    let p = Policy::default();
    let (mut r, mut core) = live();
    let fx = step(&mut r, &mut core, Event::Exited(crash()), &p);
    assert_eq!(
        r.life,
        Life::Exited {
            exit: crash(),
            at: NOW
        }
    );
    assert_eq!(count(&fx, |e| *e == Effect::ProcessGone), 1, "{fx:?}");
    assert_eq!(
        count(&fx, |e| matches!(e, Effect::SessionEnd(_))),
        0,
        "{fx:?}"
    );
    assert_eq!(
        waiting_on(&r, &core, false),
        Some(WaitsOn::User(UserWait::Exited)),
        "the user is waited on, with no deadline"
    );
    let (after, again) = restart(&r, NOW + 5);
    assert_eq!(
        after.life, r.life,
        "a restart does not resume an exited session"
    );
    assert_eq!(launches(&again), 0, "{again:?}");
    let fx = step(&mut r, &mut core, said("go on"), &p);
    assert_eq!(launches(&fx), 1, "{fx:?}");
    assert!(
        matches!(
            r.life,
            Life::Resuming {
                cause: ResumeCause::UserSend,
                ..
            }
        ),
        "{:?}",
        r.life
    );
    assert_eq!(r.queue.len(), 1, "the send waits in the row's queue");
}

/// F3 under `end`: an exit ends the session, both lists run.
#[test]
fn an_exit_under_end_ends_the_session() {
    let p = Policy {
        after_exit: AfterExit::End,
        ..Policy::default()
    };
    let (mut r, mut core) = live();
    let fx = step(&mut r, &mut core, Event::Exited(crash()), &p);
    assert!(
        matches!(
            &r.life,
            Life::Ended {
                reason: EndReason::AgentExit { .. },
                ..
            }
        ),
        "{:?}",
        r.life
    );
    assert_eq!(count(&fx, |e| *e == Effect::ProcessGone), 1, "{fx:?}");
    assert_eq!(
        count(&fx, |e| matches!(e, Effect::SessionEnd(_))),
        1,
        "{fx:?}"
    );
}

/// F3 under `relaunch`: a crash loop relaunches up to the limit inside the window, then waits Exited; a stop's kill
/// never relaunches.
#[test]
fn relaunch_stops_at_its_limit_and_waits_exited() {
    let p = Policy {
        after_exit: AfterExit::Relaunch,
        relaunch_limit: 3,
        ..Policy::default()
    };
    let (mut r, mut core) = live();
    for n in 0..3u64 {
        let fx = transition(&mut r, &mut core, Event::Exited(crash()), NOW + n, &p);
        let Some(Effect::Launch { epoch, cause }) = fx
            .iter()
            .find(|e| matches!(e, Effect::Launch { .. }))
            .cloned()
        else {
            panic!("relaunch {n}: {fx:?}")
        };
        assert_eq!(cause, ResumeCause::Exit);
        transition(&mut r, &mut core, Event::Launched { epoch }, NOW + n, &p);
    }
    assert_eq!(r.relaunches.len(), 3, "kept in the row");
    let fx = transition(&mut r, &mut core, Event::Exited(crash()), NOW + 10, &p);
    assert_eq!(launches(&fx), 0, "the fourth is not relaunched: {fx:?}");
    assert!(matches!(r.life, Life::Exited { .. }), "{:?}", r.life);
    // a stop's kill is never relaunched
    let (mut r, mut core) = live();
    let fx = step(
        &mut r,
        &mut core,
        Event::Exited(AgentExit {
            signal: Some(9),
            stop_due: true,
            ..AgentExit::default()
        }),
        &p,
    );
    assert_eq!(launches(&fx), 0, "{fx:?}");
    assert!(matches!(r.life, Life::Exited { .. }), "{:?}", r.life);
}

/// F5: a resume that keeps failing is retried at its backoff, each retry armed, then is `LaunchFailed` (the
/// coordinator's ruling, 2026-11-29: the session kept for the user's resume).
#[test]
fn a_resume_that_keeps_failing_is_launch_failed() {
    let p = Policy::default();
    let mut r = row(Life::Closed {
        why: CloseWhy::IdleOnJob,
    });
    let mut core = core_of(&r);
    step(&mut r, &mut core, Event::Resume, &p);
    for n in 0..3 {
        let Life::Resuming { epoch, .. } = r.life.clone() else {
            panic!("try {n}: {:?}", r.life)
        };
        let fx = step(
            &mut r,
            &mut core,
            Event::LaunchFailed {
                epoch,
                why: LaunchFail::Refused { why: "no".into() },
            },
            &p,
        );
        let Some(Effect::Arm {
            at,
            timer: Timer::Retry,
        }) = fx.iter().find(|e| matches!(e, Effect::Arm { .. })).cloned()
        else {
            panic!("try {n} arms its retry: {fx:?}")
        };
        assert!(at > NOW, "{at}");
        assert_eq!(
            waiting_on(&r, &core, false),
            Some(WaitsOn::Hub { at: Some(at) })
        );
        let fx = step(&mut r, &mut core, Event::Due(Timer::Retry), &p);
        assert_eq!(launches(&fx), 1, "try {n}: {fx:?}");
    }
    let Life::Resuming { epoch, .. } = r.life.clone() else {
        panic!("{:?}", r.life)
    };
    step(
        &mut r,
        &mut core,
        Event::LaunchFailed {
            epoch,
            why: LaunchFail::Refused { why: "no".into() },
        },
        &p,
    );
    assert!(
        matches!(
            r.life,
            Life::LaunchFailed {
                why: LaunchFail::Refused { .. },
                tries: 4,
                ..
            }
        ),
        "{:?}",
        r.life
    );
    let fx = step(&mut r, &mut core, Event::Resume, &p);
    assert_eq!(
        launches(&fx),
        1,
        "the user's resume launches it again: {fx:?}"
    );
}

/// F5: a session waiting on a job is closed at its deadline, and says what it waits on.
#[test]
fn waiting_on_a_job_closes_at_its_deadline() {
    let p = Policy {
        close_idle: Some(5000),
        ..Policy::default()
    };
    let (mut r, mut core) = live();
    step(&mut r, &mut core, said("run the job"), &p);
    let turn = core.turn();
    step(
        &mut r,
        &mut core,
        Event::Turn(TurnEvent::Sending { turn }),
        &p,
    );
    let fx = step(
        &mut r,
        &mut core,
        Event::Turn(TurnEvent::PromptDone {
            turn,
            cancelled: false,
            jobs: true,
        }),
        &p,
    );
    // the row stays `Live`: what it waits on is derived from the running jobs
    assert_eq!(r.life, Life::Live { epoch: 1 });
    let close = Timer::CloseIdle { turn };
    assert!(
        fx.contains(&Effect::Arm {
            at: NOW + 5000,
            timer: close
        }),
        "{fx:?}"
    );
    assert_eq!(waiting_on(&r, &core, true), Some(WaitsOn::Job));
    assert_eq!(
        waiting_on(&r, &core, false),
        Some(WaitsOn::User(UserWait::Message)),
        "no job runs: the next message"
    );
    let fx = step(&mut r, &mut core, Event::Due(close), &p);
    assert!(fx.contains(&Effect::CloseProcess), "{fx:?}");
    assert_eq!(count(&fx, |e| *e == Effect::ProcessGone), 1, "{fx:?}");
    assert_eq!(
        r.life,
        Life::Closed {
            why: CloseWhy::IdleOnJob
        }
    );
}

/// The smaller finding: a prompt to a closed session is queued in the row and the session resumed, never lost.
#[test]
fn a_prompt_to_a_closed_session_queues_and_resumes() {
    let p = Policy::default();
    let mut r = row(Life::Closed {
        why: CloseWhy::IdleOnJob,
    });
    let mut core = core_of(&r);
    let fx = step(&mut r, &mut core, said("are you there"), &p);
    assert_eq!(launches(&fx), 1, "{fx:?}");
    assert_eq!(r.queue.len(), 1);
}

/// The restart of each state, read from the row; a second restart changes nothing.
#[test]
fn a_restart_goes_on_from_each_state() {
    let mut holds = std::collections::BTreeSet::new();
    holds.insert(Hold::Held {
        source: Source::User,
    });
    holds.insert(Hold::Wheel {
        wheel: WheelHold::Taking,
    });
    holds.insert(Hold::Pausing {
        source: Source::Budget,
    });
    holds.insert(Hold::Pausing {
        source: Source::Stop,
    });
    type Case = (Row, fn(&Life) -> bool);
    let cases: Vec<Case> = vec![
        (row(Life::Starting { epoch: 1 }), |l| {
            matches!(
                l,
                Life::Resuming {
                    cause: ResumeCause::Restart,
                    epoch: 2,
                    ..
                }
            )
        }),
        (row(Life::Live { epoch: 3 }), |l| {
            matches!(
                l,
                Life::Resuming {
                    cause: ResumeCause::Restart,
                    epoch: 4,
                    ..
                }
            )
        }),
        (
            row(Life::Closed {
                why: CloseWhy::IdleOnJob,
            }),
            |l| matches!(l, Life::Closed { .. }),
        ),
        (
            row(Life::Detached {
                epoch: 3,
                swap: SwapKind::Rewind,
                deadline: NOW + 9,
            }),
            |l| {
                matches!(
                    l,
                    Life::Closed {
                        why: CloseWhy::Detached
                    }
                )
            },
        ),
        (
            row(Life::Resuming {
                epoch: 3,
                cause: ResumeCause::Wake("x1".into()),
                how: How::Resume,
                tries: 1,
                retry_at: Some(NOW + 9),
            }),
            |l| {
                matches!(
                    l,
                    Life::Resuming {
                        epoch: 4,
                        tries: 1,
                        ..
                    }
                )
            },
        ),
        (
            row(Life::Ended {
                reason: EndReason::UserKill,
                at: NOW,
            }),
            |l| matches!(l, Life::Ended { .. }),
        ),
    ];
    for (r, want) in cases {
        let (after, _) = restart(&r, NOW + 1);
        assert!(
            want(&after.life),
            "{:?} restarted as {:?}",
            r.life,
            after.life
        );
        let (twice, _) = restart(&after, NOW + 2);
        assert_eq!(
            (&twice.life, &twice.holds, &twice.queue, twice.turn),
            (&after.life, &after.holds, &after.queue, after.turn),
            "{:?}: a second restart changes nothing",
            r.life
        );
    }
    // a turn whose prompt never reached the agent goes back to the queue's front; after a sent one the queue goes on
    // (the conformance case agents/resume-after-restart: the prompt queued behind it is the next turn)
    let mut unsent = row(Life::Live { epoch: 1 });
    unsent.turn = TurnMark::Unsent;
    unsent
        .queue
        .push(Out::user("first".into()), Origin::User, false);
    let (after, _) = restart(&unsent, NOW);
    assert_eq!(after.turn, TurnMark::Idle);
    assert_eq!(after.queue.len(), 1);
    let mut sent = row(Life::Live { epoch: 1 });
    sent.turn = TurnMark::Sent;
    sent.queue
        .push(Out::user("next".into()), Origin::User, false);
    let (after, _) = restart(&sent, NOW);
    assert_eq!(
        after.turn,
        TurnMark::Interrupted,
        "the relaunch writes the Interrupted entry"
    );
    assert_eq!(restart(&after, NOW).0.turn, TurnMark::Interrupted, "once");
    assert!(
        after.holds.is_empty(),
        "an interrupted turn holds nothing: {:?}",
        after.holds
    );
    // the held stay; of the sources pausing the turn the restart cut off, the user's Stop holds the queue now and the
    // budget's drops with the turn; a wheel being taken is held
    let mut held = row(Life::Live { epoch: 1 });
    held.holds = holds;
    let (after, _) = restart(&held, NOW);
    assert_eq!(
        after.holds,
        [
            Hold::Held {
                source: Source::User
            },
            Hold::Held {
                source: Source::Stop
            },
            Hold::Wheel {
                wheel: WheelHold::Held { base: None }
            },
        ]
        .into_iter()
        .collect(),
    );
}

/// The norn review's C12: `since` (when the session entered its state) is the row's, set by the transition that
/// changes the state, kept by one that does not, and the same after a restart that keeps the state.
#[test]
fn the_state_and_its_since_survive_a_restart() {
    let p = Policy::default();
    let (mut r, mut core) = live();
    assert_eq!(r.since, NOW, "entering Live");
    transition(&mut r, &mut core, said("hello"), NOW + 5, &p);
    assert_eq!(r.life, Life::Live { epoch: 1 });
    assert_eq!(r.since, NOW, "a turn keeps the state and its since");
    transition(&mut r, &mut core, Event::Exited(crash()), NOW + 10, &p);
    assert!(matches!(r.life, Life::Exited { .. }), "{:?}", r.life);
    assert_eq!(r.since, NOW + 10, "entering Exited");
    let (back, _) = restart(&r, NOW + 99);
    assert_eq!(
        (&back.life, back.since),
        (&r.life, r.since),
        "a restart keeps it"
    );
    let mut closed = row(Life::Closed {
        why: CloseWhy::IdleOnJob,
    });
    closed.since = NOW - 7;
    let (back, _) = restart(&closed, NOW);
    assert_eq!((&back.life, back.since), (&closed.life, closed.since));
}

/// The turn core is rebuilt from the row's queue and holds: a held queue starts nothing.
#[test]
fn the_core_comes_back_from_the_row() {
    let mut r = row(Life::Live { epoch: 1 });
    r.queue
        .push(Out::user("waiting".into()), Origin::User, false);
    r.holds.insert(Hold::Held {
        source: Source::Stop,
    });
    let mut core = core_of(&r);
    assert_eq!(core.queue().len(), 1, "the queue from the row");
    assert!(core.start_next().is_empty(), "held: nothing starts");
    let mut free = row(Life::Live { epoch: 1 });
    free.queue
        .push(Out::user("waiting".into()), Origin::User, false);
    let mut core = core_of(&free);
    core.ready();
    assert!(
        matches!(
            core.start_next().first(),
            Some(TurnEffect::StartTurn { .. })
        ),
        "free: it starts"
    );
}

/// The design's process events: a process's late answer carries its epoch.  The turn a rewind cut off answers
/// `cancelled` after the row is `Detached`: it changes nothing (no `Error` hold), so the new conversation starts the
/// queue.
#[test]
fn a_cut_off_turns_late_answer_holds_nothing_and_the_queue_starts() {
    let p = Policy::default();
    let (mut r, mut core) = live();
    step(&mut r, &mut core, said("one"), &p);
    step(&mut r, &mut core, said("later"), &p);
    step(&mut r, &mut core, Event::Detach(SwapKind::Rewind), &p);
    assert!(
        matches!(r.life, Life::Detached { epoch: 1, .. }),
        "{:?}",
        r.life
    );
    let fx = step(
        &mut r,
        &mut core,
        Event::Proc {
            epoch: 1,
            ev: TurnEvent::PromptDone {
                turn: 1,
                cancelled: true,
                jobs: false,
            },
        },
        &p,
    );
    assert!(fx.is_empty(), "{fx:?}");
    assert!(r.holds.is_empty(), "{:?}", r.holds);
    step(&mut r, &mut core, Event::Reattach, &p);
    let fx = step(&mut r, &mut core, Event::Launched { epoch: 2 }, &p);
    // the cut turn's prompt never reached the agent: it goes first, the message behind it stays queued
    assert!(
        fx.iter().any(|e| matches!(
            e,
            Effect::Turn(TurnEffect::StartTurn { item, .. }) if item.text == "one"
        )),
        "the queue starts in the new conversation: {fx:?}"
    );
    assert_eq!(
        r.queue.texts(),
        vec!["one".to_string(), "later".to_string()],
        "the turn's prompt has not reached the agent yet: it stays at the queue's front"
    );
}

/// A late answer of an older process, with a newer one running, changes nothing.
#[test]
fn an_older_processes_answer_is_dropped() {
    let p = Policy::default();
    let (mut r, mut core) = live();
    step(&mut r, &mut core, said("one"), &p);
    let before = r.clone();
    let fx = step(
        &mut r,
        &mut core,
        Event::Proc {
            epoch: 0,
            ev: TurnEvent::PromptDone {
                turn: 1,
                cancelled: false,
                jobs: false,
            },
        },
        &p,
    );
    assert!(fx.is_empty(), "{fx:?}");
    assert_eq!(r, before);
    assert_eq!(core.status(), runstav::methods::agents::SessionStatus::Busy);
}

/// The design's holds rule: a swap drops the holds bound to the old conversation (a revert's, a move's) and keeps the
/// ones the user set.
#[test]
fn a_swap_drops_the_revert_and_move_holds_and_keeps_the_users() {
    let p = Policy::default();
    let (mut r, mut core) = live();
    for source in [HoldSource::Revert, HoldSource::Move, HoldSource::User] {
        step(
            &mut r,
            &mut core,
            Event::Turn(TurnEvent::PauseAfterTool { source }),
            &p,
        );
    }
    step(&mut r, &mut core, Event::Detach(SwapKind::Rewind), &p);
    step(&mut r, &mut core, Event::Reattach, &p);
    assert_eq!(
        r.holds.iter().cloned().collect::<Vec<_>>(),
        vec![Hold::Held {
            source: Source::User
        }],
        "only the user's hold crosses the swap"
    );
}

/// Fault B, the derived wait: a hold only a job's wake lifts (the hub's own Stop of a turn that waited on it) is not the
/// user's to lift: while a job runs the session waits on the job; any other hold is the user's.
#[test]
fn a_hold_the_wake_lifts_waits_on_the_job_and_any_other_on_the_user() {
    let hub = Hold::Held {
        source: Source::Hub,
    };
    let user = Hold::Held {
        source: Source::User,
    };
    assert!(hub.lifted_by_wake() && !user.lifted_by_wake());
    assert!(
        Hold::Pausing {
            source: Source::Hub
        }
        .lifted_by_wake()
    );
    let live_with = |holds: &[Hold]| {
        let (mut r, _) = live();
        r.holds = holds.iter().cloned().collect();
        let core = core_of(&r);
        (r, core)
    };
    let (r, core) = live_with(std::slice::from_ref(&hub));
    assert_eq!(waiting_on(&r, &core, true), Some(WaitsOn::Job));
    assert_eq!(
        waiting_on(&r, &core, false),
        Some(WaitsOn::User(UserWait::Held)),
        "no job runs: nothing but the user is left to lift it"
    );
    let (r, core) = live_with(&[hub, user]);
    assert_eq!(
        waiting_on(&r, &core, true),
        Some(WaitsOn::User(UserWait::Held)),
        "the user's hold is theirs to lift whatever runs"
    );
}

/// One derivation: the status a snapshot shows for each life, with and without a job running; the same function serves
/// the process's snapshot and the processless cell's.
#[test]
fn the_status_is_derived_one_way_for_every_state() {
    use runstav::methods::agents::SessionStatus as S;
    let (live_row, live_core) = live();
    assert_eq!(status_of(&live_row, &live_core, false), S::Idle);
    assert_eq!(status_of(&live_row, &live_core, true), S::Waiting);
    let mut held = live_row.clone();
    held.holds.insert(Hold::Held {
        source: Source::User,
    });
    // a core rebuilt from the row has no process yet: the launched one is idle
    let ready = |r: &Row| {
        let mut c = core_of(r);
        c.ready();
        c
    };
    assert_eq!(
        status_of(&held, &ready(&held), true),
        S::Idle,
        "the user's hold wins"
    );
    held.holds = [Hold::Held {
        source: Source::Hub,
    }]
    .into_iter()
    .collect();
    assert_eq!(
        status_of(&held, &ready(&held), true),
        S::Waiting,
        "a hold the wake lifts waits on the job"
    );
    let closed = row(Life::Closed {
        why: CloseWhy::IdleOnJob,
    });
    let closed_core = core_of(&closed);
    assert_eq!(status_of(&closed, &closed_core, true), S::Waiting);
    assert_eq!(status_of(&closed, &closed_core, false), S::Idle);
    let exited = row(Life::Exited {
        exit: crash(),
        at: NOW,
    });
    assert_eq!(status_of(&exited, &core_of(&exited), true), S::Exited);
    let resuming = row(Life::Resuming {
        epoch: 2,
        cause: ResumeCause::Restart,
        how: How::Resume,
        tries: 0,
        retry_at: None,
    });
    assert_eq!(status_of(&resuming, &core_of(&resuming), true), S::Starting);
}

/// What a publish tells is derived from the row, the core and the running jobs, and carries the row's version as it is,
/// with a process or without one.
#[test]
fn a_publication_is_the_derivation_and_never_moves_the_version() {
    let (mut r, core) = live();
    let rev = r.rev;
    let p = publication(&r, &core, true);
    assert_eq!(p.rev, rev);
    assert_eq!(p.status, status_of(&r, &core, true));
    assert_eq!(p.waiting, waiting_on(&r, &core, true));
    assert_eq!(r.rev, rev, "a publish is not a transition");
    r.life = Life::Closed {
        why: CloseWhy::IdleOnJob,
    };
    let p = publication(&r, &core, true);
    assert_eq!(p.waiting, Some(WaitsOn::Job));
}
