//! test-pattern: table (one row per hold finding of the session state review)
//!
//! The holds on a session's queue as one typed set ([`super::super::life::Holds`]): each source lifts its own (F8), and
//! the user's wheel taken during a turn is held once that turn stops running, however it stops (F9).

use super::super::life::{Hold, Source, TurnMark, WheelHold};
use super::{HoldSource, TurnCore, TurnEffect, TurnEvent};
use crate::queue::{Origin, Out, Queued};

fn send(text: &str) -> TurnEvent {
    TurnEvent::Send {
        item: Queued::new(Out::user(text.into()), Origin::User),
        steer_mode: false,
        if_free: false,
    }
}

fn send_from(text: &str, origin: Origin) -> TurnEvent {
    TurnEvent::Send {
        item: Queued::new(Out::user(text.into()), origin),
        steer_mode: false,
        if_free: false,
    }
}

/// The coordinator's decision (2026-11-29): only the user's own prompt lifts the user's holds.  A peer's prompt and a
/// job's result to a session the user stopped, now idle, stay queued; the user's delivery then starts them.
#[test]
fn a_peer_prompt_to_a_user_stopped_idle_session_stays_queued() {
    let mut core = busy();
    core.step(TurnEvent::Stop);
    let turn = core.turn();
    core.step(TurnEvent::PromptDone {
        turn,
        cancelled: true,
        jobs: false,
    });
    let peer = core.step(send_from("from w1", Origin::Peer("w1".into())));
    assert!(!started(&peer), "{peer:?}");
    let job = core.step(send_from("[job x1 done]", Origin::Hub));
    assert!(!started(&job), "{job:?}");
    assert_eq!(core.queue().len(), 2);
    assert!(
        core.holds().contains(&Hold::Held {
            source: Source::Stop
        }),
        "{:?}",
        core.holds()
    );
    let fx = core.step(TurnEvent::QueueEdited(super::QueueEdit::Deliver));
    assert!(started(&fx), "{fx:?}");
}

/// The coordinator's ruling (2026-11-29): the hub's own Stop (a turn that waited on its job past the refusals) holds
/// the queue for the hub, not the user: the user's delivery does not lift it, the job's result (its wake) does and
/// runs.
#[test]
fn the_hubs_own_stop_is_lifted_by_the_jobs_result_only() {
    let mut core = busy();
    core.step(TurnEvent::HubStop);
    let turn = core.turn();
    core.step(TurnEvent::PromptDone {
        turn,
        cancelled: true,
        jobs: true,
    });
    assert!(
        core.holds().contains(&Hold::Held {
            source: Source::Hub
        }),
        "{:?}",
        core.holds()
    );
    let fx = core.step(TurnEvent::QueueEdited(super::QueueEdit::Deliver));
    assert!(
        !started(&fx),
        "the user's delivery lifts no hub hold: {fx:?}"
    );
    let wake = TurnEvent::Send {
        item: Queued::new(Out::user("[job x1 done]".into()), Origin::Hub)
            .keyed(Some("wake:x1".into())),
        steer_mode: false,
        if_free: false,
    };
    let fx = core.step(wake);
    assert!(started(&fx), "the job's result lifts it and runs: {fx:?}");
    assert!(core.holds().is_empty(), "{:?}", core.holds());
}

/// A job's result that lands while the stopped turn ends lifts nothing at that end.
#[test]
fn a_jobs_result_queued_during_a_stopped_turn_lifts_nothing() {
    let mut core = busy();
    core.step(TurnEvent::Stop);
    core.step(send_from("[job x1 done]", Origin::Hub));
    let turn = core.turn();
    let fx = core.step(TurnEvent::PromptDone {
        turn,
        cancelled: true,
        jobs: false,
    });
    assert!(!started(&fx), "{fx:?}");
    assert!(core.paused());
}

/// A budget raise without resume lifts the budget's hold with no continue: the next turn starts only if something
/// is queued.
#[test]
fn a_raise_without_resume_starts_only_what_is_queued() {
    let mut core = busy();
    core.step(TurnEvent::PauseAfterTool {
        source: HoldSource::Budget,
    });
    let turn = core.turn();
    core.step(TurnEvent::PromptDone {
        turn,
        cancelled: false,
        jobs: false,
    });
    let fx = core.step(lift(Source::Budget, Source::Budget));
    assert!(!started(&fx) && !core.paused(), "{fx:?}");
    assert!(core.queue().is_empty());
}

fn started(fx: &[TurnEffect]) -> bool {
    fx.iter().any(|e| matches!(e, TurnEffect::StartTurn { .. }))
}

/// A core with a turn started and its prompt sent.
fn busy() -> TurnCore {
    let mut core = TurnCore::new();
    core.ready();
    assert!(started(&core.step(send("one"))));
    let turn = core.turn();
    core.step(TurnEvent::Sending { turn });
    core.step(TurnEvent::Written { turn });
    core
}

fn lift(source: Source, by: Source) -> TurnEvent {
    TurnEvent::Lift {
        source,
        by,
        first: None,
    }
}

fn end(core: &mut TurnCore, cancelled: bool) -> Vec<TurnEffect> {
    let turn = core.turn();
    core.step(TurnEvent::PromptDone {
        turn,
        cancelled,
        jobs: false,
    })
}

/// F8: the budget's pause holds the queue at the turn's end, and the budget's raise lifts it; another source's stays.
#[test]
fn a_budget_raise_lifts_the_budgets_hold_only() {
    let mut core = busy();
    core.step(TurnEvent::PauseAfterTool {
        source: HoldSource::Budget,
    });
    core.step(send("two"));
    end(&mut core, false);
    assert!(
        core.holds().contains(&Hold::Held {
            source: Source::Budget
        }),
        "the budget holds the queue: {:?}",
        core.holds()
    );
    // dropping the pending pause after the turn ended lifts nothing (the old ClearHold did)
    let fx = core.step(TurnEvent::DropPending {
        source: HoldSource::Budget,
    });
    assert!(fx.is_empty() && core.paused(), "{fx:?}");
    let fx = core.step(lift(Source::Budget, Source::Budget));
    assert!(started(&fx), "the raise lets the queue go on: {fx:?}");
    // the supervisor's pause is not lifted by the budget's raise
    let mut core = busy();
    core.step(TurnEvent::PauseAfterTool {
        source: HoldSource::Supervisor,
    });
    core.step(send("two"));
    end(&mut core, false);
    let fx = core.step(lift(Source::Budget, Source::Budget));
    assert!(!started(&fx), "{fx:?}");
    assert!(
        core.holds().contains(&Hold::Held {
            source: Source::Supervisor
        }),
        "{:?}",
        core.holds()
    );
}

/// F8: a Stop pauses the turn as the user's Stop, typed, and holds the queue at its end; a delivery lifts it.
#[test]
fn a_stop_holds_the_queue_as_the_users() {
    let mut core = busy();
    core.step(send("two"));
    core.step(TurnEvent::Stop);
    assert!(
        core.holds().contains(&Hold::Pausing {
            source: Source::Stop
        }),
        "{:?}",
        core.holds()
    );
    assert_eq!(core.mark(), TurnMark::Cancelling);
    assert!(core.paused(), "the Stop's cancel is under way");
    assert!(!started(&end(&mut core, true)));
    assert!(
        core.holds().contains(&Hold::Held {
            source: Source::Stop
        }),
        "{:?}",
        core.holds()
    );
    let fx = core.step(TurnEvent::QueueEdited(super::QueueEdit::Deliver));
    assert!(started(&fx), "{fx:?}");
}

/// The design review of 2026-11-28: a source pausing a turn is `Pausing` until the turn ends, then `Held`; a delivery
/// between a Stop and its turn's end queues behind the hold and lifts nothing; a budget's `Held` waits for the raise.
#[test]
fn a_delivery_before_the_stopped_turn_ends_lifts_nothing() {
    let mut core = busy();
    core.step(send("two"));
    core.step(TurnEvent::PauseAfterTool {
        source: HoldSource::Budget,
    });
    core.step(TurnEvent::Stop);
    let fx = core.step(TurnEvent::QueueEdited(super::QueueEdit::Deliver));
    assert!(!started(&fx), "{fx:?}");
    assert!(!started(&end(&mut core, true)), "the end holds the queue");
    assert_eq!(
        core.holds(),
        [
            Hold::Held {
                source: Source::Budget
            },
            Hold::Held {
                source: Source::Stop
            },
        ]
        .into_iter()
        .collect(),
    );
    // the user's delivery lifts the Stop's hold, not the budget's; only the budget lifts its own
    assert!(!started(
        &core.step(TurnEvent::QueueEdited(super::QueueEdit::Deliver))
    ));
    assert_eq!(
        core.step(lift(Source::Budget, Source::User)),
        [TurnEffect::NotOwner]
    );
    assert!(started(&core.step(lift(Source::Budget, Source::Budget))));
}

/// The pause's cancel is under way from its tool call's end: the queue is held from then (`paused`), and dropping the
/// pause before the tool call lets the turn run on.
#[test]
fn a_pause_holds_from_its_tool_calls_end() {
    let mut core = busy();
    core.step(TurnEvent::PauseAfterTool {
        source: HoldSource::User,
    });
    assert!(!core.paused(), "the turn runs until its tool call ends");
    let fx = core.step(TurnEvent::ToolCompleted);
    assert!(
        fx.contains(&TurnEffect::CancelTurn) && core.paused(),
        "{fx:?}"
    );
    let mut core = busy();
    core.step(TurnEvent::PauseAfterTool {
        source: HoldSource::Budget,
    });
    core.step(TurnEvent::DropPending {
        source: HoldSource::Budget,
    });
    assert!(core.step(TurnEvent::ToolCompleted).is_empty());
    assert!(core.holds().is_empty(), "{:?}", core.holds());
}

/// F9: a wheel taken while a turn is about to send is held when that turn stops, by a Stop, a detach or an exit.
#[test]
fn a_wheel_taken_is_held_however_the_turn_stops() {
    for (name, stop) in [
        ("stop", TurnEvent::Stop),
        ("detach", TurnEvent::Detach),
        ("exit", TurnEvent::Exited),
    ] {
        let mut core = TurnCore::new();
        core.ready();
        assert!(started(&core.step(send("one"))), "{name}");
        assert_eq!(core.mark(), TurnMark::Unsent, "{name}");
        core.take_wheel().expect("taken");
        assert_eq!(core.wheel(), Some(WheelHold::Taking), "{name}");
        core.step(stop);
        assert!(
            matches!(core.wheel(), Some(WheelHold::Held { .. })),
            "{name}: the wheel is held, not left taking: {:?}",
            core.wheel()
        );
    }
}

/// F9: a wheel taken with no turn running is held at once, and a give lifts it.
#[test]
fn a_wheel_taken_idle_is_held_and_given_back() {
    let mut core = TurnCore::new();
    core.ready();
    core.take_wheel().expect("taken");
    assert!(
        matches!(core.wheel(), Some(WheelHold::Held { .. })),
        "{:?}",
        core.wheel()
    );
    let fx = core
        .give_wheel(
            Queued::new(Out::user("Continue.".into()), Origin::User)
                .keyed(Some("wheel:resumed".into())),
        )
        .expect("given");
    assert!(started(&fx), "{fx:?}");
    assert_eq!(core.wheel(), None);
}

/// The user's Stop of a turn that the hub already cancelled: no second cancel, and the queue is the user's to release, so
/// the job's result does not start a turn.
#[test]
fn a_users_stop_after_the_hubs_own_holds_the_queue_against_the_jobs_result() {
    let mut core = busy();
    core.step(TurnEvent::HubStop);
    let fx = core.step(TurnEvent::Stop);
    assert!(!fx.contains(&TurnEffect::CancelTurn), "{fx:?}");
    let turn = core.turn();
    core.step(TurnEvent::PromptDone {
        turn,
        cancelled: true,
        jobs: true,
    });
    let fx = core.step(TurnEvent::Send {
        item: Queued::new(Out::user("[job x1 done]".into()), Origin::Hub)
            .keyed(Some("wake:x1".into())),
        steer_mode: false,
        if_free: false,
    });
    assert!(!started(&fx), "{fx:?} {:?}", core.holds());
}

/// A new process launches while a turn's prompt has not reached the one before it: the prompt is the queue's again, not
/// gone with the old turn.
#[test]
fn a_launch_keeps_the_prompt_that_reached_no_agent() {
    let mut core = TurnCore::new();
    core.ready();
    assert!(started(&core.step(send("one"))));
    core.launched();
    assert_eq!(core.kept().texts(), ["one"]);
}
