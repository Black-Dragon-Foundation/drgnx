//! test-pattern: table (one row per hold finding of the session state review)
//!
//! The holds on a session's queue as one typed set ([`super::super::life::Holds`]): each source lifts its own (F8), and
//! the user's wheel taken during a turn is held once that turn stops running, however it stops (F9).

use super::super::life::{Hold, Source, TurnMark, WheelHold};
use super::{HoldSource, TurnCore, TurnEffect, TurnEvent};
use crate::queue::{Origin, Queued};

fn send(text: &str) -> TurnEvent {
    TurnEvent::Send {
        item: Queued {
            text: text.into(),
            origin: Origin::User,
            steer: false,
            key: None,
        },
        steer_mode: false,
        if_free: false,
    }
}

fn started(fx: &[TurnEffect]) -> bool {
    fx.iter().any(|e| matches!(e, TurnEffect::StartTurn { .. }))
}

/// A core with a turn started and its prompt sent.
fn busy() -> TurnCore {
    let mut core = TurnCore::new();
    core.ready(false);
    assert!(started(&core.step(send("one"))));
    let turn = core.turn();
    core.step(TurnEvent::Sending { turn });
    core.step(TurnEvent::Written { turn });
    core
}

/// F8: the budget's pause holds the queue at the turn's end, and the budget's raise lifts it; another source's stays.
#[test]
fn a_budget_raise_lifts_the_budgets_hold_only() {
    let mut core = busy();
    core.step(TurnEvent::PauseAfterTool {
        source: HoldSource::Budget,
    });
    core.step(send("two"));
    let turn = core.turn();
    core.step(TurnEvent::PromptDone {
        turn,
        cancelled: false,
        jobs: false,
    });
    assert!(
        core.holds().contains(&Hold::Pause {
            source: Source::Budget
        }),
        "the budget holds the queue: {:?}",
        core.holds()
    );
    let fx = core.step(TurnEvent::ClearHold {
        source: HoldSource::Budget,
    });
    assert!(started(&fx), "the raise lets the queue go on: {fx:?}");
    // the supervisor's pause is not lifted by the budget's raise
    let mut core = busy();
    core.step(TurnEvent::PauseAfterTool {
        source: HoldSource::Supervisor,
    });
    core.step(send("two"));
    let turn = core.turn();
    core.step(TurnEvent::PromptDone {
        turn,
        cancelled: false,
        jobs: false,
    });
    let fx = core.step(TurnEvent::ClearHold {
        source: HoldSource::Budget,
    });
    assert!(!started(&fx), "{fx:?}");
    assert!(
        core.holds().contains(&Hold::Pause {
            source: Source::Supervisor
        }),
        "{:?}",
        core.holds()
    );
}

/// F8: a Stop holds the queue as the user's Stop, typed; a delivery lifts it.
#[test]
fn a_stop_holds_the_queue_as_the_users() {
    let mut core = busy();
    core.step(TurnEvent::Stop);
    assert!(core.holds().contains(&Hold::UserStop), "{:?}", core.holds());
    assert_eq!(core.mark(), TurnMark::Cancelling);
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
        core.ready(false);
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
    core.ready(false);
    core.take_wheel().expect("taken");
    assert!(
        matches!(core.wheel(), Some(WheelHold::Held { .. })),
        "{:?}",
        core.wheel()
    );
    let fx = core
        .give_wheel(Queued {
            text: "Continue.".into(),
            origin: Origin::User,
            steer: false,
            key: Some("wheel:resumed".into()),
        })
        .expect("given");
    assert!(started(&fx), "{fx:?}");
    assert_eq!(core.wheel(), None);
}
