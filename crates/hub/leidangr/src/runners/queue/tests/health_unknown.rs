//! A health check that could not tell (the false bench of the desktop, 2026-12-09: a `podman info` that came after its
//! 30 s bound and a probe with no disk reading were read as "podman took longer than 30s; 0 GB of disk free", and two
//! such checks benched the runner). No answer is no fact: no strike and no bench; three checks in a row without one hold
//! the runner with the true reason, and the first check that answers ends it.
//!
//! test-pattern: [D] pure: a queue fed by hand (`test_queue`), frames as a runner would send them.

use super::*;
use sleipnir::proto::Missing;

/// A probe answer whose `podman info` came late: the contract failed as a whole (no facts, so no disk reading), and the
/// one item it lists is marked late.
fn late_probe() -> Frame {
    Frame::ProbeResult {
        facts: None,
        missing: vec![Missing {
            what: "rootless podman 5 or newer (podman took longer than 30s)".into(),
            fix: "install podman 5 or newer and check that `podman info` works as this user".into(),
            late: true,
        }],
        limits: None,
        features: vec![],
        mem_available_mib: 8192,
    }
}

/// Runner `r1`'s check started at NOW (its canary offered), answered with a late probe and a passing canary, and judged.
fn late_check(q: &Queue, now: u64) {
    // the event that makes a check due: the user's `check now` (a passed check leaves none due)
    q.check_now_on_owner("r1");
    q.tick(now);
    check_answered_with(q, "r1", late_probe(), "Pass", now);
}

/// A proven runner `r1`, linked and ready, whose check (due at its link) passed at 100: none is due until an event, or
/// until the retry after a check that did not pass.
fn proven_runner(b: &saman::Blocking) -> (tempfile::TempDir, TestQueue) {
    let dir = tempfile::tempdir().unwrap();
    let (q, _rx) = test_queue(b, dir.path(), None, true);
    add(&q, "r1", 600);
    hello(&q, "r1", true, 100);
    ready(&q, "r1", 8000, &[], &[], 100);
    q.tick(100);
    check_answered(&q, "r1", "Pass", 100);
    (dir, q)
}

fn state_of(q: &Queue) -> runstav::methods::runners::RunnerStatus {
    q.runner_on_owner("r1").unwrap().state
}

// [D] pure: a late `podman info` and a probe with no disk reading are no failure: two such checks in a row (two strikes
// would have benched the runner) leave it ready, with no strike
#[test]
fn a_late_podman_info_and_no_disk_reading_never_bench_a_proven_runner() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (_dir, q) = proven_runner(b);
            late_check(&q, 400);
            late_check(&q, 700);
            let row = q.runner_on_owner("r1").unwrap();
            assert_eq!(
                row.state,
                runstav::methods::runners::RunnerStatus::Ready,
                "{row:?}"
            );
            assert_eq!(row.strikes, 0, "{row:?}");
        })
    })
    .unwrap();
}

// [D] pure: the third check in a row that could not tell holds the runner, naming what did not answer (never a false
// failure), and no job is placed there; the first check that answers clears it and the job goes
#[test]
fn three_unanswered_checks_hold_the_runner_with_the_true_reason_and_an_answer_clears_it() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (_dir, q) = proven_runner(b);
            late_check(&q, 400);
            late_check(&q, 700);
            late_check(&q, 1000);
            let row = q.runner_on_owner("r1").unwrap();
            match &row.state {
                runstav::methods::runners::RunnerStatus::Unanswered { since, why } => {
                    assert_eq!(*since, 400, "since the first of the three");
                    assert!(why.contains("took longer than 30s"), "{why}");
                    assert!(!why.contains("0 GB"), "{why}");
                }
                other => panic!("held for no answer: {other:?}"),
            }
            assert_eq!(row.strikes, 0, "never a strike: {row:?}");
            // no job goes there, and the job's wait says why
            ready(&q, "r1", 8000, &[], &[], 1001);
            let mut s = job("x1", Priority::P3, 64);
            s.place.machine = Machine::Runner("r1".into());
            q.submit_on_owner(s, 1001);
            assert_eq!(placed(&q, 1001), None, "held, so not placed");
            let waiting = q.row_on_owner("x1").unwrap().waiting.unwrap_or_default();
            assert!(
                waiting.contains("health checks got no answer")
                    && waiting.contains("took longer than 30s"),
                "{waiting}"
            );
            // the next check answers in full: the runner is ready again and the job goes
            q.tick(1300);
            check_answered(&q, "r1", "Pass", 1300);
            assert_eq!(state_of(&q), runstav::methods::runners::RunnerStatus::Ready);
            ready(&q, "r1", 8000, &[], &[], 1301);
            assert_eq!(placed(&q, 1301).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

/// Runner `r1` says at NOW whether a pressure is OVER its target.
fn pressure(q: &Queue, over: bool, now: u64) {
    say_state(q, "r1", now, false, None, |s| s.over = over);
}

/// A check of `r1` at 400 whose canary passes its time limit, the runner saying a pressure OVER its target or not.
fn timed_out_check(q: &Queue, over: bool) {
    pressure(q, over, 399);
    q.check_now_on_owner("r1");
    q.tick(400);
    check_answered(q, "r1", "Timeout", 400);
    assert_eq!(canary_of(q, "r1"), None, "the check has ended");
}

// [D] pure (desktop, 2026-12-22: the canary `true` passed its 60 s on a disk at 73 % io pressure, the check counted as a
// failure, and the benched runner stood idle for the next 300 s): a canary past its time limit while the runner says a
// pressure over its target is no strike, and the runner's word that the pressure is under it makes the next check due
#[test]
fn a_canary_that_times_out_under_pressure_is_no_strike_and_the_calm_state_checks_again() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (_dir, q) = proven_runner(b);
            timed_out_check(&q, true);
            assert_eq!(q.runner_on_owner("r1").unwrap().strikes, 0);
            q.tick(450);
            assert_eq!(canary_of(&q, "r1"), None, "the pressure is still over");
            pressure(&q, false, 460);
            q.tick(460);
            assert!(canary_of(&q, "r1").is_some(), "checked at the calm state");
        })
    })
    .unwrap();
}

// [D] pure: a pressure that never ends still gets its next check, at `RETRY_S`; a canary that times out with no pressure
// said is a failure, and no state of the runner brings its next check nearer than that
#[test]
fn the_retry_is_the_latest_time_and_a_time_out_without_pressure_stays_a_failure() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            for (over, strikes) in [(true, 0), (false, 1)] {
                let (_dir, q) = proven_runner(b);
                timed_out_check(&q, over);
                assert_eq!(q.runner_on_owner("r1").unwrap().strikes, strikes, "{over}");
                if !over {
                    pressure(&q, true, 410);
                    pressure(&q, false, 420);
                }
                q.tick(400 + health::RETRY_S - 1);
                assert_eq!(canary_of(&q, "r1"), None, "{over}: before the retry");
                q.tick(400 + health::RETRY_S);
                assert!(canary_of(&q, "r1").is_some(), "{over}: at the retry");
            }
        })
    })
    .unwrap();
}

// [D] pure: the checks in a row that hold a runner for no answer are the setting `unknown-checks` (three by default):
// with 2 the second holds it, with 4 the third does not and the fourth does
#[test]
fn a_changed_unknown_checks_changes_how_many_unanswered_checks_hold_a_runner() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            for (table, held_at) in [
                (json!({"unknown-checks": 2}), 2),
                (json!({"unknown-checks": 4}), 4),
                (
                    json!({"unknown-checks": 4, "machine": {"r1": {"unknown-checks": 1}}}),
                    1,
                ),
            ] {
                let (_dir, q) = proven_runner(b);
                q.read_sizing(Arc::new(move || table.clone()));
                let mut held = 0;
                for n in 1..=5u64 {
                    late_check(&q, 300 * n + 100);
                    if matches!(
                        state_of(&q),
                        runstav::methods::runners::RunnerStatus::Unanswered { .. }
                    ) {
                        held = n;
                        break;
                    }
                }
                assert_eq!(held, held_at);
            }
        })
    })
    .unwrap();
}
