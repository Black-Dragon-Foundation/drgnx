//! `free for jobs` is one formula (the allocator design, 5.6, F9): the machine line and `jobs why` show the figure of
//! the runner's last `state` frame exactly, never a figure of their own; a wait for a pressure names the signal, its
//! value and the target of the mode. test-pattern: [D] pure, the queue fed by hand on the virtual clock.

use super::*;

// [D] pure (F9): the runner says 4321 MiB free for jobs with 20 000 MiB available: its machine line shows 4321, and a job
// that needs more waits with the same 4321 in `jobs why`
#[test]
fn free_for_jobs_is_one_formula() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            say_state(&q, "r1", 100, false, None, |s| {
                s.free_mib = 4321;
                s.avail_mib = 20_000;
            });
            let block = q.machine_block_on_owner(100);
            let line = block.iter().find(|l| l.name == "r1").expect("r1's line");
            assert_eq!(line.free_mib, 4321, "{line:?}");
            q.submit_on_owner(job("x1", Priority::P3, 9000), 100);
            q.tick(100);
            let waiting = q.row_on_owner("x1").unwrap().waiting.unwrap_or_default();
            assert!(waiting.contains("4321 MiB is free for jobs"), "{waiting}");
        })
    })
    .unwrap();
}

// [D] pure (c45 item c): a job that fits the runner's last state while no pull stands (the first job used it up) waits
// for the pull in `jobs why`, never for memory ("needs 512 MiB; 18969 MiB is free")
#[test]
fn jobs_why_names_the_missing_pull_not_memory() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            say_state(&q, "r1", 100, false, None, |s| {
                s.free_mib = 18_969;
                s.avail_mib = 30_000;
            });
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            q.tick(100);
            q.submit_on_owner(job("x2", Priority::P3, 512), 100);
            q.tick(100);
            let waiting = q.row_on_owner("x2").unwrap().waiting.unwrap_or_default();
            assert!(waiting.contains("has not asked for a job"), "{waiting}");
            assert!(!waiting.contains("MiB is free"), "{waiting}");
        })
    })
    .unwrap();
}

// [D] pure (the freeze hang of 2026-12-21: every job waited "its runner is answering other offers" while a priority room
// held the runner) A priority room's hold is worded as the room kept for the waiting job, never as a busy runner
#[test]
fn a_priority_rooms_hold_names_the_room_not_a_busy_runner() {
    let text = super::super::words::wait_text(&forseti::WaitReason::PriorityRoom { prio: 1 });
    assert!(text.contains("priority 1"), "{text}");
    assert!(!text.contains("answering other offers"), "{text}");
}

// [D] pure: a job that only the machine's ceiling for jobs refuses says so, with the figures of the ceiling (it said "needs
// 2091 MiB; 5806 MiB is free", which names no cause)
#[test]
fn a_job_that_the_ceiling_refuses_names_the_ceiling_not_the_free_memory() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            say_state(&q, "r1", 100, false, None, |s| {
                s.free_mib = 9000;
                s.need_mib = 9500;
                s.ceiling_mib = 10_000;
            });
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            q.tick(100);
            let waiting = q.row_on_owner("x1").unwrap().waiting.unwrap_or_default();
            assert!(
                waiting.contains("the jobs there take 9500 MiB")
                    && waiting.contains("ceiling for jobs is 10000 MiB"),
                "{waiting}"
            );
            assert!(!waiting.contains("free for jobs"), "{waiting}");
        })
    })
    .unwrap();
}

// [D] pure (5.6): a runner whose controller holds for memory pressure over the away target says why in the target's
// words: the signal, its value and the target of the mode
#[test]
fn jobs_why_names_the_signal_and_target() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            // the test runner's hold: memory some of the system at 2 %, over the target 1 %, on a dedicated machine (away)
            say_state(&q, "r1", 100, false, None, |s| s.over = true);
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            q.tick(100);
            let waiting = q.row_on_owner("x1").unwrap().waiting.unwrap_or_default();
            assert!(
                waiting.contains("memory pressure 2.0 % is over the away target 1 %"),
                "{waiting}"
            );
        })
    })
    .unwrap();
}
