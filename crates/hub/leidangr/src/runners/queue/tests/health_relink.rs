//! A runner's health check across a new link (the health-check faults of 2026-12-08: after an install, `runner upgrade`
//! put a new link in place of the one the check had started on, and the check failed "the probe didn't answer; the
//! canary ended infra: runner lost"), and the hub's own canary.
//!
//! test-pattern: [D] pure: a queue fed by hand (`test_queue`), frames as a runner would send them.

use super::*;
use sleipnir::proto::{AttemptInfo, AttemptState};

/// Runner NAME's `hello-ok` at NOW, listing ATTEMPTS.
fn hello_listing(q: &Queue, name: &str, attempts: Vec<AttemptInfo>, now: u64) {
    let f = Frame::HelloOk {
        version: PROTO_VERSION,
        bundle: String::new(),
        hub_id: "h".into(),
        runner_id: String::new(),
        boot_id: String::new(),
        linger: true,
        attempts,
        missing: vec![],
    };
    frame(q, name, f, now);
}

// [D] pure: a health check's canary is the hub's own kind of job, never a user's
#[test]
fn the_health_canary_is_of_kind_canary() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(dir.path(), None, true);
        add_unproven(&q, "r1", 600);
        hello(&q, "r1", true, 100);
        q.tick(100);
        let canary = canary_of(&q, "r1").expect("the check's canary is offered");
        let kind = q.job_on_owner(&canary).map(|j| j.spec.kind);
        assert_eq!(kind, Some(forseti::Kind::Canary));
    })
}

// [D] pure (fault 1): a new link put in place of a live one (`runner upgrade`, a changed profile) ends no `lost`: the
// check started on the old link is dropped, never judged, and a fresh one starts on the new link
#[test]
fn a_new_link_in_place_of_a_live_one_starts_the_health_check_again() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(dir.path(), None, true);
        add_unproven(&q, "r1", 600);
        hello(&q, "r1", true, 100);
        q.tick(100);
        let first = canary_of(&q, "r1").expect("the check's canary is offered");
        assert!(q.set_session_on_owner(
            "r1",
            Session::start("r1", idle(), q.route(), q.link_events())
        ));
        hello(&q, "r1", true, 101);
        q.tick(101);
        let second = canary_of(&q, "r1");
        assert!(
            second.as_ref().is_some_and(|c| *c != first),
            "a fresh check on the new link: {second:?} after {first}"
        );
        q.tick(101 + health::CHECK_WAIT_S - 1);
        let r1 = q.runner_on_owner("r1").unwrap();
        assert_eq!(r1.state, "unproven: its health check runs", "{r1:?}");
    })
}

// [D] pure (the stale attempts of 2026-12-08): a finished attempt its runner lists at `hello-ok` that the hub never gave
// it is told `done` on the link, so the runner's folder goes
#[test]
fn a_runner_hears_done_for_a_listed_attempt_the_hub_never_gave() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(dir.path(), None, true);
        let (mut heard, _answer) = add_heard(&q, "r1");
        hello(&q, "r1", true, 100);
        let stale = JobRef {
            job: "old1".into(),
            attempt: 2,
            nonce: sleipnir::proto::Nonce([7; 16]),
        };
        hello_listing(
            &q,
            "r1",
            vec![AttemptInfo {
                r: stale.clone(),
                state: AttemptState::Finished,
                log_offset: 0,
            }],
            101,
        );
        let done = super::disk_pins::frames_heard(&q, "r1", &mut heard, 1, "done").await;
        assert!(
            done.iter()
                .any(|f| f["r"]["job"] == "old1" && f["r"]["attempt"] == 2),
            "{done:?}"
        );
    })
}

// [D] pure (fault 1, the runner's side in sleipnir's `an_admitted_attempt_is_alive_at_a_second_hello`): a canary its
// runner lists running at a second `hello-ok` on the same link stays the check's canary
#[test]
fn a_canary_listed_running_survives_a_second_hello() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(dir.path(), None, true);
        add_unproven(&q, "r1", 600);
        hello(&q, "r1", true, 100);
        q.tick(100);
        let canary = canary_of(&q, "r1").expect("the check's canary is offered");
        let r = current(&q, &canary);
        admitted(&q, "r1", &r, 256, 100);
        hello_listing(
            &q,
            "r1",
            vec![AttemptInfo {
                r,
                state: AttemptState::Running,
                log_offset: 0,
            }],
            101,
        );
        q.tick(101);
        assert_eq!(canary_of(&q, "r1"), Some(canary.clone()));
        let open = q.core(move |st| {
            st.attempts
                .current(&canary)
                .is_some_and(|(_, a)| a.state.open())
        });
        assert!(open, "the canary's attempt is still open");
    })
}
