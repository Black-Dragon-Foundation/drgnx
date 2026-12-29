//! test-pattern: table (one case per call order on a cell that has no process, applied directly)
//!
//! [`super::cell::SessionCell::apply`] on a cell that no process serves, and the rule of its process slot
//! ([`super::cell::slot_after`]).

use super::cell::{SessionCell, SlotMove, slot_after};
use super::life::{CloseWhy, Event, Life, Row};
use crate::host::HubCell;
use crate::queue::{Origin, Out, Queued};
use std::sync::Arc;

/// The slot holds the process of launch E exactly while the row is `Live{E}`.
#[test]
fn the_slot_follows_the_row() {
    // (the row's running epoch, the slot's, the epoch that lands, what the slot does)
    for (running, held, arriving, want) in [
        (Some(1), None, Some(1), SlotMove::Put),
        (Some(2), Some(1), Some(2), SlotMove::Put),
        (Some(1), Some(1), None, SlotMove::Keep),
        (None, Some(1), None, SlotMove::Take),
        (Some(2), Some(1), None, SlotMove::Take),
        (None, None, None, SlotMove::Keep),
        // a launch that the row does not take never enters
        (None, None, Some(1), SlotMove::Keep),
        (Some(2), Some(2), Some(1), SlotMove::Keep),
    ] {
        assert_eq!(
            slot_after(running, held, arriving),
            want,
            "{running:?} {held:?} {arriving:?}"
        );
    }
}

/// A job's end that waits in the queue of a closed session with no process (a restart after a swap leaves one so) and is
/// delivered again launches the session, and is not queued twice.
#[test]
fn a_queued_wake_delivered_again_launches_a_closed_session() {
    saman::block_on_current(async {
        let mut row = Row::new();
        row.life = Life::Closed {
            why: CloseWhy::Detached,
        };
        let text = Out::user("[job j1 done]".into());
        let key = Some("wake:j1".to_string());
        row.queue
            .push_keyed(text.clone(), Origin::Hub, false, key.clone());
        let item = Queued::new(text, Origin::Hub).keyed(key);
        let cell = SessionCell::new("s1", row, Arc::new(HubCell::default()));
        cell.apply(Event::Wake {
            job: "j1".into(),
            item,
        });
        assert!(
            matches!(cell.life(), Life::Resuming { .. }),
            "{:?}",
            cell.life()
        );
        assert_eq!(cell.row().queue.texts(), ["[job j1 done]"]);
    });
}

/// A hub that holds one live cell with no process (a launch landed, no install), its record read back.
fn hub_with_cell() -> (crate::Hub, Arc<SessionCell>) {
    let hub = crate::Hub::default();
    let cell = SessionCell::new("s1", Row::new(), Arc::new(HubCell::default()));
    cell.record((
        "s1".into(),
        "n".into(),
        "mock".into(),
        "worker".into(),
        "/w".into(),
        None,
        None,
        "acp1".into(),
        None,
        0.0,
    ));
    hub.insert_cell(cell.clone());
    cell.apply(Event::Launched { epoch: 1 });
    (hub, cell)
}

/// A cell in the hub's table whose process slot is empty answers `agents/get` with its own state, never `no session`:
/// after the agent exited, in the window of a stop or a kill before the cell leaves the table, and while closed.
#[test]
fn a_cell_with_no_process_answers_get_with_its_state() {
    use super::life::{AgentExit, CloseWhy};
    use runstav::methods::agents::{Closed, EndedReason};
    saman::block_on_current(async {
        let (hub, cell) = hub_with_cell();
        let exit = AgentExit {
            code: None,
            signal: Some(9),
            stderr_tail: "boom".into(),
            stop_due: false,
        };
        cell.apply(Event::Exited(exit));
        let got = hub.get("s1");
        assert!(
            got.is_ok(),
            "an exited session is readable: {:?}",
            got.err()
        );
        let t = got.unwrap();
        assert_eq!(t.session.exit, Some(137), "{:?}", t.session);
        assert!(t.entries.is_empty() && t.seq == 0, "no process, no entries");

        let (hub, cell) = hub_with_cell();
        cell.apply(Event::Close(CloseWhy::IdleOnJob));
        let t = hub.get("s1");
        assert!(
            t.is_ok(),
            "a closed session is readable: {:?}",
            t.as_ref().err()
        );
        assert_eq!(t.unwrap().session.closed, Some(Closed::IdleOnJob));

        // the window of a stop or a kill: the row has ended, the cell is in the table until its list is run
        let (hub, cell) = hub_with_cell();
        cell.apply(Event::Kill);
        let t = hub.get("s1");
        assert!(
            t.is_ok(),
            "an ended session is readable until it leaves the table: {:?}",
            t.as_ref().err()
        );
        let ended = t.unwrap().session.ended.expect("the end is named");
        assert_eq!(ended.reason, EndedReason::UserKill);

        // a session the hub does not hold is still no session
        assert!(hub.get("other").is_err());
    });
}

/// A restarted session whose row holds the user's wheel is held in the first answer of its cell, before any process
/// serves it: a client that reads it then must not find it free (`held_by`, `paused`, and the queue kept).
#[test]
fn a_cell_whose_row_holds_the_wheel_answers_held_before_its_process_is_up() {
    use super::life::{Hold, WheelHold};
    saman::block_on_current(async {
        let hub = crate::Hub::default();
        let mut row = Row::new();
        row.holds.insert(Hold::Wheel {
            wheel: WheelHold::Held { base: None },
        });
        row.queue
            .push(Out::user("kept while held".into()), Origin::User, false);
        let cell = SessionCell::new("s1", row, Arc::new(HubCell::default()));
        cell.record((
            "s1".into(),
            "n".into(),
            "mock".into(),
            "worker".into(),
            "/w".into(),
            None,
            None,
            "acp1".into(),
            None,
            0.0,
        ));
        hub.insert_cell(cell);
        let s = hub.get("s1").expect("the cell answers").session;
        assert_eq!(s.held_by.as_deref(), Some("user"), "{s:?}");
        assert_eq!(s.paused, Some(true), "{s:?}");
        assert_eq!(s.queue, ["kept while held"], "{s:?}");
    });
}

/// A session whose process is not up yet (a restart's resume under way) is waited for by whoever needs the process:
/// the wait ends with an error when the session ends first, never with a missing answer.
#[test]
fn waiting_for_the_process_of_a_session_that_ends_first_is_an_error() {
    saman::block_on_current(async {
        let cell = SessionCell::new("s1", Row::new(), Arc::new(HubCell::default()));
        let waiting = cell.serving();
        tokio::pin!(waiting);
        // a launch under way: the wait is still open, it does not answer at once
        let open = std::future::poll_fn(|cx| {
            std::task::Poll::Ready(std::future::Future::poll(waiting.as_mut(), cx).is_pending())
        })
        .await;
        assert!(open, "a launch is under way: the wait stays open");
        cell.apply(Event::Kill);
        let e = waiting
            .await
            .err()
            .expect("an ended session has no process to wait for");
        assert!(e.message.contains("s1"), "{e:?}");
    });
}
