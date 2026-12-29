//! The recording's state machine: property test 1 (docs/plans/drgnx/2026-12-17-recorded-keys-phase1.md, Task 9).

use super::super::*;
use forseti::recorded::{Loss, LossReason, NoTraceReason, Outcome};
use proptest::prelude::*;

fn loss(reason: LossReason) -> Loss {
    Loss { reason, path: None }
}

fn run(start: Recording, events: &[RecEvent]) -> Recording {
    events.iter().cloned().fold(start, transition)
}

fn event() -> impl Strategy<Value = RecEvent> {
    prop_oneof![
        Just(RecEvent::FdTaken),
        Just(RecEvent::NoHandoff),
        Just(RecEvent::ScopeChanged(Scope::Build)),
        Just(RecEvent::ScopeChanged(Scope::Run)),
        Just(RecEvent::Loss(loss(LossReason::CrossUnit))),
        Just(RecEvent::Loss(loss(LossReason::Overflow))),
        Just(RecEvent::ListenerHup),
        Just(RecEvent::Stop),
        Just(RecEvent::WriterError),
        Just(RecEvent::HelperGone),
    ]
}

proptest! {
    /// Every run of events, then a stop, ends; the end is final; an end that is not complete says why.
    #[test]
    fn every_run_reaches_an_end_that_stays(events in proptest::collection::vec(event(), 0..24)) {
        let r = run(waiting(9), &events);
        let ended = transition(r, RecEvent::Stop);
        let Some(outcome) = outcome(&ended) else {
            return Err(TestCaseError::fail(format!("not ended: {ended:?}")));
        };
        match outcome {
            Outcome::Incomplete(l) => prop_assert!(!l.is_empty(), "an incomplete end without a reason"),
            Outcome::Complete | Outcome::Untraced(_) => {}
        }
        for e in &events {
            prop_assert_eq!(transition(ended.clone(), e.clone()), ended.clone());
        }
    }

    /// A recording is complete only when nothing was lost: any loss, writer error or early stop makes it incomplete.
    #[test]
    fn complete_means_no_loss_at_all(events in proptest::collection::vec(event(), 0..24)) {
        let r = run(waiting(9), &events);
        let r = transition(r, RecEvent::ListenerHup);
        // the events that count while recording: after the fd was taken and before the end
        let (mut taken, mut spoiled, mut ended_early) = (false, false, false);
        for e in &events {
            match e {
                RecEvent::FdTaken if !taken => taken = true,
                RecEvent::NoHandoff | RecEvent::HelperGone | RecEvent::Stop if !taken => {
                    ended_early = true;
                    break;
                }
                RecEvent::Loss(_) | RecEvent::WriterError | RecEvent::HelperGone | RecEvent::Stop
                    if taken =>
                {
                    spoiled = true;
                    break;
                }
                RecEvent::ListenerHup if taken => break,
                _ => {}
            }
        }
        if outcome(&r) == Some(&Outcome::Complete) {
            prop_assert!(!spoiled && !ended_early && taken, "complete after a loss: {events:?}");
        }
        if taken && !spoiled && !ended_early {
            prop_assert_eq!(outcome(&r), Some(&Outcome::Complete));
        }
    }
}

/// A recording that was served to the end of the tasks, with nothing lost, is complete.
#[test]
fn a_served_recording_with_no_loss_is_complete() {
    let r = run(
        waiting(1),
        &[
            RecEvent::FdTaken,
            RecEvent::ScopeChanged(Scope::Build),
            RecEvent::ListenerHup,
        ],
    );
    assert_eq!(outcome(&r), Some(&Outcome::Complete));
}

/// `Stop` from `Recording` gives `Incomplete` with the losses so far and `Stopped`; from `Waiting` nobody came.
#[test]
fn stop_works_from_each_state() {
    let r = run(
        waiting(1),
        &[
            RecEvent::FdTaken,
            RecEvent::Loss(loss(LossReason::CrossUnit)),
            RecEvent::Stop,
        ],
    );
    assert_eq!(
        outcome(&r),
        Some(&Outcome::Incomplete(vec![
            loss(LossReason::CrossUnit),
            loss(LossReason::Stopped)
        ]))
    );
    assert_eq!(
        outcome(&transition(waiting(1), RecEvent::Stop)),
        Some(&Outcome::Untraced(NoTraceReason::NoHandoff))
    );
    assert_eq!(
        outcome(&transition(waiting(1), RecEvent::NoHandoff)),
        Some(&Outcome::Untraced(NoTraceReason::NoHandoff))
    );
}

/// A helper that goes away gives `RecorderGone`; a failed writer gives `Writer`.
#[test]
fn a_gone_helper_and_a_failed_writer_have_their_reasons() {
    for start in [waiting(1), run(waiting(1), &[RecEvent::FdTaken])] {
        assert_eq!(
            outcome(&transition(start, RecEvent::HelperGone)),
            Some(&Outcome::Incomplete(vec![loss(LossReason::RecorderGone)]))
        );
    }
    let r = run(waiting(1), &[RecEvent::FdTaken, RecEvent::WriterError]);
    assert_eq!(
        outcome(&r),
        Some(&Outcome::Incomplete(vec![loss(LossReason::Writer)]))
    );
}
