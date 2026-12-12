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
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add_unproven(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            q.tick(100);
            let canary = canary_of(&q, "r1").expect("the check's canary is offered");
            let kind = q.job_on_owner(&canary).map(|j| j.spec.kind);
            assert_eq!(kind, Some(forseti::Kind::Canary));
        })
    })
    .unwrap();
}

// [D] pure: a user's job of kind canary is refused at submit, with the typed reason, and never enters; the hub's own
// health check still makes and offers its canary
#[test]
fn a_user_job_of_kind_canary_is_refused_and_the_hubs_canary_still_runs() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let mut s = job("u1", Priority::P3, 64);
            s.spec.kind = forseti::Kind::Canary;
            let why = match q.submit_owned(s).await {
                Ok(Err(why)) => why,
                Ok(Ok(_)) => "entered".to_string(),
                Err(e) => e.message().to_string(),
            };
            assert!(why.contains(CANARY_IS_THE_HUBS), "{why}");
            assert!(q.job_on_owner("u1").is_none(), "the refused job entered");
            add_unproven(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            q.tick(100);
            let canary = canary_of(&q, "r1").expect("the hub's own canary is offered");
            let kind = q.job_on_owner(&canary).map(|j| j.spec.kind);
            assert_eq!(kind, Some(forseti::Kind::Canary));
        })
    })
    .unwrap();
}

// [D] pure (fault 1): a new link put in place of a live one (`runner upgrade`, a changed profile) ends no `lost`: the
// check started on the old link is dropped, never judged, and a fresh one starts on the new link
#[test]
fn a_new_link_in_place_of_a_live_one_starts_the_health_check_again() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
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
            assert_eq!(
                r1.state,
                runstav::methods::runners::RunnerStatus::Unproven { failed: None },
                "{r1:?}"
            );
        })
    })
    .unwrap();
}

// [D] pure (the stale attempts of 2026-12-08, and proof run 9's flood of `done` frames): an attempt its runner lists at
// `hello-ok` that the hub never gave it is told nothing; the hub's `named` frame lists what it holds (here nothing), and
// the runner holds or closes the rest itself
#[test]
fn a_hello_names_what_the_hub_holds_and_tells_nothing_of_the_rest() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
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
            // no `done` for the old attempt
            let told = super::disk_pins::frames_heard(&q, "r1", &mut heard, 1, "done").await;
            assert!(told.is_empty(), "{told:?}");
        })
    })
    .unwrap();
}

// [D] pure: the hub's `named` frame after a `hello-ok` lists the attempts it holds on that runner, by whole reference
// (here one running attempt, nonce included), and none it merely heard listed
#[test]
fn the_named_frame_lists_the_attempts_the_hub_holds_with_their_nonces() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add_unproven(&q, "r1", 600);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            q.tick(100);
            let canary = canary_of(&q, "r1").expect("the check's canary is offered");
            let r = current(&q, &canary);
            admitted(&q, "r1", &r, 256, 100);
            let stale = JobRef {
                job: "old1".into(),
                attempt: 2,
                nonce: sleipnir::proto::Nonce([7; 16]),
            };
            hello_listing(
                &q,
                "r1",
                vec![
                    AttemptInfo {
                        r: r.clone(),
                        state: AttemptState::Running,
                        log_offset: 0,
                    },
                    AttemptInfo {
                        r: stale,
                        state: AttemptState::Running,
                        log_offset: 0,
                    },
                ],
                101,
            );
            let named = super::disk_pins::frames_heard(&q, "r1", &mut heard, 1, "named").await;
            let last = named.last().expect("a named frame");
            let jobs: Vec<String> = last["attempts"]
                .as_array()
                .expect("a list")
                .iter()
                .map(|a| a["job"].as_str().unwrap_or_default().to_string())
                .collect();
            assert_eq!(jobs, std::slice::from_ref(&r.job), "{named:?}");
            assert_eq!(
                last["attempts"][0]["nonce"],
                serde_json::to_value(r.nonce).unwrap()
            );
        })
    })
    .unwrap();
}

// [D] pure (fault 1, the runner's side in sleipnir's `an_admitted_attempt_is_alive_at_a_second_hello`): a canary its
// runner lists running at a second `hello-ok` on the same link stays the check's canary
#[test]
fn a_canary_listed_running_survives_a_second_hello() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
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
    })
    .unwrap();
}
