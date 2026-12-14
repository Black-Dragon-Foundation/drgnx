//! test-pattern: pure (D): links fed by hand; the runners' frames are the test's. Job-sizing design §5.5, "Other programs'
//! load": a runner's `ready` carries what its ladder read, and a job it froze for another program's load moves to a
//! runner that reports room.

use super::*;

/// Runner RUNNER's `ready` as a ladder that froze FROZEN sends it: our jobs use 3000 MiB there, the rest of the machine
/// 20000.
fn ready_frozen(q: &Queue, runner: &str, free_mib: i64, frozen: Vec<JobRef>, now: u64) {
    let name = runner.to_string();
    let running = q.core(move |st| st.attempts.held(&name));
    let f = Frame::Ready {
        free_mib,
        mem_available_mib: 7000,
        free_cpu: 8.0,
        psi: Default::default(),
        running,
        slots: vec![],
        images: vec![],
        on_battery: false,
        sampled_ms: 0,
        ours_mib: 3000,
        others_mib: 20_000,
        frozen,
    };
    frame(q, runner, f, now);
}

/// Job `x1` placed on runner `r1`, admitted with 3000 MiB and started there; the local slot is busy, so `r1` takes it.
fn x1_on_r1(q: &Arc<Queue>) -> JobRef {
    add(q, "r1", 600);
    hello(q, "r1", true, 100);
    ready(q, "r1", 8000, &[], &[], 100);
    q.submit_on_owner(job("x1", Priority::P3, 64), 100);
    q.tick(100);
    assert_eq!(q.row_on_owner("x1").unwrap().machine.as_deref(), Some("r1"));
    let r = current(q, "x1");
    admitted(q, "r1", &r, 3000, 101);
    started(q, "r1", &r, 101);
    r
}

// [D] pure: the load and the frozen jobs a runner's `ready` carries are the queue's, for the runner list
#[test]
fn a_ready_carries_the_load_and_the_frozen_jobs_to_the_queue() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = x1_on_r1(&q);
            assert_eq!(q.load("r1").await.unwrap(), Some((0, 0, vec![])));
            ready_frozen(&q, "r1", 100, vec![r], 105);
            assert_eq!(
                q.load("r1").await.unwrap(),
                Some((3000, 20_000, vec!["x1".to_string()]))
            );
        })
    })
    .unwrap();
}

// [D] pure: a job frozen on r1 for another program's load goes to r2 when r2 reports room: it is stopped on r1 and placed
// on r2
#[test]
fn a_frozen_job_moves_when_another_runner_reports_room() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let r = x1_on_r1(&q);
            ready_frozen(&q, "r1", 100, vec![r], 105);
            // r2 joins with room, then says so
            add(&q, "r2", 600);
            hello(&q, "r2", true, 110);
            ready(&q, "r2", 8000, &[], &[], 110);
            frame(&q, "r2", Frame::Room { free_mib: 8000 }, 111);
            q.tick(111);
            let row = q.row_on_owner("x1").unwrap();
            assert_eq!(row.machine.as_deref(), Some("r2"), "{row:?}");
            assert_eq!(
                q.core(|st| st.attempts.held("r1")),
                vec![],
                "r1 holds nothing of it any more"
            );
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
            ready_frozen(&q, "r1", 100, vec![r], 105);
            add(&q, "r2", 600);
            hello(&q, "r2", true, 110);
            // r2's room (1000 MiB) is under the job's reservation (3000)
            ready(&q, "r2", 1000, &[], &[], 110);
            frame(&q, "r2", Frame::Room { free_mib: 1000 }, 111);
            q.tick(111);
            assert_eq!(q.row_on_owner("x1").unwrap().machine.as_deref(), Some("r1"));
        })
    })
    .unwrap();
}
