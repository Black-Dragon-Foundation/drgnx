//! test-pattern: table (one case per call order on a cell that has no process, applied directly)
//!
//! [`super::cell::SessionCell::apply`] on a cell whose row is `Live` and that no process serves yet (a launch has landed
//! and not installed): the turn the core decides for a wake is kept for the install, never dropped.

use super::cell::SessionCell;
use super::life::{Event, Row};
use super::turn_core::TurnEffect;
use crate::host::HubCell;
use crate::queue::{Origin, Queued};
use std::sync::Arc;

fn wake(job: &str) -> Event {
    Event::Wake {
        job: job.into(),
        item: Queued {
            text: format!("[job {job} done]"),
            origin: Origin::Hub,
            steer: false,
            key: Some(format!("wake:{job}")),
        },
    }
}

fn starts(fx: &[TurnEffect]) -> usize {
    fx.iter()
        .filter(|e| matches!(e, TurnEffect::StartTurn { .. }))
        .count()
}

/// A wake between the landing and the install: the core starts a turn for it, and exactly one start waits for the
/// process the install gives the cell.
#[test]
fn a_wake_between_the_landing_and_the_install_keeps_its_turn_for_the_install() {
    saman::block_on_current(async {
        let cell = SessionCell::new("s1", Row::new(), Arc::new(HubCell::default()));
        cell.apply(Event::Launched { epoch: 1 });
        cell.apply(wake("j1"));
        let kept = cell.take_unstarted();
        assert_eq!(starts(&kept), 1, "{kept:?}");
        assert!(
            cell.take_unstarted().is_empty(),
            "the install takes them once"
        );
        // a second wake while the first's turn waits queues behind it: no second start
        cell.apply(wake("j2"));
        assert_eq!(starts(&cell.take_unstarted()), 0);
    });
}
