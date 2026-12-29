//! test-pattern: pure (D): links fed by hand; the runners' frames are the test's. Allocator design, 5.3.5: a runner's
//! `froze` is a fact the job store records as the phase `Frozen` (its one writer), the runner's `thawed` runs it again
//! with its box grown by the frozen time, and the hub never thaws a controller's freeze.

use super::disk_pins::frames_heard;
use super::*;
use crate::runners::attempts::{ASK_WAIT_S, AttemptState, Effect};
use crate::runners::job::phase::FrozenWhy;

/// What a runner's load says when its last `state` named no person at the machine (the tests' `state` frames do not). The
/// hub has no figure for other programs' memory yet (the state frame has none): it says 0.
fn loaded(ours_mib: u64, frozen: Vec<String>) -> RunnerLoad {
    RunnerLoad {
        ours_mib,
        others_mib: 0,
        frozen,
        mode: forseti::ceiling::Mode::Away,
    }
}

/// Runner RUNNER's `state` with AVAIL MiB available and FREE_MIB free for jobs: our jobs need 3000 MiB there.
fn ready_avail(q: &Queue, runner: &str, free_mib: i64, avail: u64, now: u64) {
    say_state(q, runner, now, false, None, |s| {
        s.free_mib = free_mib;
        s.avail_mib = avail;
        s.need_mib = 3000;
    });
}

/// Runner `r1`'s controller froze attempt R for the memory of the system, its time box having 3000 s left.
pub(super) fn froze(q: &Queue, r: &JobRef, now: u64) {
    let f = Frame::Froze {
        r: r.clone(),
        need_mib: 3000,
        signal: Some(forseti::control::Signal::MemSomeSystem),
        pct: 12,
        since_ms: now * 1000,
        box_left_s: 3000,
        by: None,
        for_prio: None,
        disk_mbs: None,
    };
    frame(q, "r1", f, now);
}

/// Job `x1` placed on runner `r1`, admitted with 3000 MiB and started there; the local slot is busy, so `r1` takes it.
fn x1_on_r1(q: &Arc<Queue>) -> JobRef {
    add(q, "r1", 600);
    hello(q, "r1", true, 100);
    ready(q, "r1", 8000, &[], &[], 100);
    started_x1(q)
}

/// The job and its start, on a queue whose `r1` is there already.
fn started_x1(q: &Arc<Queue>) -> JobRef {
    q.submit_on_owner(job("x1", Priority::P3, 64), 100);
    q.tick(100);
    assert_eq!(q.row_on_owner("x1").unwrap().machine.as_deref(), Some("r1"));
    let r = current(q, "x1");
    admitted(q, "r1", &r, 3000, 101);
    started(q, "r1", &r, 101);
    r
}

fn phase(q: &Queue, id: &str) -> Phase {
    q.job_on_owner(id).unwrap().phase
}

// [D] pure: the load a runner's `ready` carries is the queue's, for the runner list; what is frozen there is the store's
#[test]
fn a_ready_carries_the_load_to_the_queue() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let _r = x1_on_r1(&q);
            assert_eq!(q.load("r1").await.unwrap(), Some(loaded(0, vec![])));
            ready_avail(&q, "r1", 100, 7000, 105);
            assert_eq!(q.load("r1").await.unwrap(), Some(loaded(3000, vec![])));
        })
    })
    .unwrap();
}

// [D] pure: a runner's `froze` for a running attempt is a fact: the job's phase is `Frozen` with the reason and the
// deadline (the hub's clock plus the box the runner has left), and the runner list shows it frozen
#[test]
fn a_froze_frame_makes_the_job_frozen_in_the_store() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = x1_on_r1(&q);
            ready_avail(&q, "r1", 100, 1500, 104);
            froze(&q, &r, 105);
            assert_eq!(
                phase(&q, "x1"),
                Phase::Frozen {
                    site: Site::Runner("r1".into()),
                    attempt: 1,
                    since: 105,
                    // the box left and `freeze-max`: the hub's backstop
                    deadline: 105 + 3000 + forseti::SizingSettings::default().freeze_max_s,
                    why: FrozenWhy::Control {
                        need_mib: 3000,
                        signal: Some(forseti::control::Signal::MemSomeSystem),
                        pct: 12,
                        disk_mbs: None,
                    }
                }
            );
            assert_eq!(
                q.load("r1").await.unwrap(),
                Some(loaded(3000, vec!["x1".to_string()]))
            );
        })
    })
    .unwrap();
}

// [D] pure: the disk work that a runner says with a freeze for the disk is in the job's reason, from its `froze` and from
// its list after a lost link
#[test]
fn a_freeze_for_the_disk_keeps_the_jobs_disk_work() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = x1_on_r1(&q);
            let signal = Some(forseti::control::Signal::IoFullSystem);
            let f = Frame::Froze {
                r: r.clone(),
                need_mib: 3000,
                signal,
                pct: 91,
                since_ms: 105_000,
                box_left_s: 3000,
                by: None,
                for_prio: None,
                disk_mbs: Some(180),
            };
            frame(&q, "r1", f, 105);
            let why = |mbs| FrozenWhy::Control {
                need_mib: 3000,
                signal,
                pct: 91,
                disk_mbs: Some(mbs),
            };
            let frozen_for = |q: &Queue| match phase(q, "x1") {
                Phase::Frozen { why, .. } => why,
                p => panic!("it is frozen: {p:?}"),
            };
            assert_eq!(frozen_for(&q), why(180));
            lost(&q, "r1", 106);
            let listed = hofr::FrozenInfo {
                need_mib: 3000,
                signal,
                pct: 91,
                box_left_s: 2900,
                disk_mbs: Some(90),
                ..Default::default()
            };
            super::live_update::hello_listing(&q, "r1", &r, Some(listed), 107);
            assert_eq!(frozen_for(&q), why(90));
        })
    })
    .unwrap();
}

// [D] pure: a `froze` for an attempt the hub does not hold as running (another attempt number, a job it does not know)
// changes nothing
#[test]
fn a_froze_frame_for_another_attempt_changes_nothing() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let mut r = x1_on_r1(&q);
            let was = phase(&q, "x1");
            r.attempt = 9;
            froze(&q, &r, 105);
            assert_eq!(phase(&q, "x1"), was);
            let mut other = r.clone();
            other.job = "nobody".into();
            froze(&q, &other, 106);
            assert_eq!(phase(&q, "x1"), was);
        })
    })
    .unwrap();
}

// [D] pure: a job frozen on r1 stays while no other runner has room for its reservation
#[test]
fn a_frozen_job_stays_while_no_runner_has_room() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = x1_on_r1(&q);
            froze(&q, &r, 105);
            add(&q, "r2", 600);
            // r2's room (10 MiB) is under what the hub holds for the job (its need, 64: the runner's grant is the runner's)
            hello_free(&q, "r2", true, 10, 110);
            q.tick(111);
            assert_eq!(q.row_on_owner("x1").unwrap().machine.as_deref(), Some("r1"));
            assert!(matches!(phase(&q, "x1"), Phase::Frozen { .. }));
        })
    })
    .unwrap();
}

// [D] pure (allocator design, 5.3.5): the hub never thaws a controller's freeze: a calm `state` leaves the job frozen and
// sends no `thaw`. The runner's `thawed` runs the job again, and the hub's time box of the attempt grows by the frozen time
// (frozen time is not run time)
#[test]
fn a_thawed_frame_runs_the_job_again_and_grows_its_box() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.core(|st| st.runners.get_mut("r1").unwrap().next_check = 0);
            let r = started_x1(&q);
            let box_s = |q: &Queue, r: &JobRef| {
                let (job, n) = (r.job.clone(), r.attempt);
                q.core(move |st| st.attempts.attempt(&job, n).map_or(0, |a| a.box_s))
            };
            let before = box_s(&q, &r);
            froze(&q, &r, 105);
            ready_avail(&q, "r1", 100, 20_000, 2000);
            q.settle(b);
            assert!(
                matches!(phase(&q, "x1"), Phase::Frozen { .. }),
                "the hub thaws nothing"
            );
            frame(
                &q,
                "r1",
                Frame::Thawed {
                    r: r.clone(),
                    frozen_ms: 120_000,
                },
                2100,
            );
            q.settle(b);
            assert_eq!(
                phase(&q, "x1"),
                Phase::Running {
                    site: Site::Runner("r1".into()),
                    attempt: 1
                }
            );
            assert!(before > 0, "the offer kept its box");
            assert_eq!(
                box_s(&q, &r),
                before + 120,
                "the box grows by the frozen time"
            );
            let told = frames_heard(&q, "r1", &mut heard, 7, "thaw").await;
            assert!(told.is_empty(), "no thaw frame: {told:?}");
        })
    })
    .unwrap();
}

// [D] pure: a job that its user paused says nothing for longer than its time box. The hub asks its runner once, and the
// runner's `active` with no CPU use is the word that keeps the attempt; with no word the hub ends it
#[test]
fn a_paused_job_that_its_runner_answers_for_is_kept() {
    for answered in [true, false] {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let dir = tempfile::tempdir().unwrap();
                let (q, _rx) = test_queue(b, dir.path(), None, true);
                let r = x1_on_r1(&q);
                let f = Frame::Froze {
                    r: r.clone(),
                    need_mib: 0,
                    signal: None,
                    pct: 0,
                    since_ms: 0,
                    box_left_s: 3000,
                    by: Some("you".into()),
                    for_prio: None,
                    disk_mbs: None,
                };
                frame(&q, "r1", f, 105);
                let box_s = q.core(|st| st.attempts.attempt("x1", 1).map_or(0, |a| a.box_s));
                assert!(box_s > 0, "the offer kept its box");
                let ask = 105 + box_s + 1;
                let told = q.core(move |st| st.attempts.step(ask, AEvent::Tick));
                assert!(
                    told.iter()
                        .any(|e| matches!(e, Effect::ResumeLog { job, .. } if job == "x1")),
                    "{told:?}"
                );
                if answered {
                    frame(&q, "r1", Frame::Active { r, cpu: false }, ask + 1);
                }
                q.core(move |st| st.attempts.step(ask + ASK_WAIT_S, AEvent::Tick));
                let state = q.core(|st| st.attempts.attempt("x1", 1).map(|a| a.state));
                let runs = state == Some(AttemptState::Running);
                assert_eq!(runs, answered, "{state:?}");
            })
        })
        .unwrap();
    }
}
