//! The learned limit of a machine's disk jobs on the hub's offers: a disk job waits while the number runs, a light job
//! passes, the setting switches it off, and the number comes from `jobs.db`. test-pattern: [D] pure, the queue fed by hand.

use super::busy_hold::{ends, of_project, offered};
use super::disk_runs::change;
use super::*;
use serde_json::json;

/// TEST with a queue that has runner r1.
fn with_r1<F: Future<Output = ()>>(test: impl FnOnce(TestQueue) -> F) {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            test(q).await;
        })
    })
    .unwrap();
}

/// r1 admits and starts SUBMITted job at NOW.
fn runs_on_r1(q: &Queue, submit: Submit, now: u64) {
    let id = submit.id.clone();
    q.submit_on_owner(submit, now);
    tick_pulling(q, "r1", now, 1);
    let r = current(q, &id);
    admitted(q, "r1", &r, 256, now);
    started(q, "r1", &r, now);
}

/// Three jobs of new keys, which count as disk jobs, run on r1.
fn three_run(q: &Queue) {
    for (id, project) in [("x2", "p2"), ("x3", "p3"), ("x4", "p4")] {
        runs_on_r1(q, of_project(id, project), 100);
    }
}

/// Why job ID waits on r1.
fn waits(q: &Queue, id: &'static str) -> Vec<forseti::WaitReason> {
    q.core(move |st| match st.store.phase(id) {
        Some(Phase::Ready {
            why: Why::Machines(each),
            ..
        }) => each.into_iter().map(|r| r.reason).collect(),
        _ => vec![],
    })
}

// [D] a fourth disk job waits for the limit, its reason and the machine's line say the number, and one end lets it start
#[test]
fn a_fourth_disk_job_waits_for_the_limit() {
    with_r1(|q| async move {
        three_run(&q);
        q.submit_on_owner(of_project("x1", "p1"), 101);
        assert_eq!(offered(&q, 101), None);
        let why = forseti::WaitReason::DiskLimit {
            running: 3,
            limit: 3,
        };
        assert_eq!(waits(&q, "x1"), std::slice::from_ref(&why));
        let text = wait_text(&why);
        assert!(
            text.contains("3 disk jobs run") && text.contains("takes 3"),
            "{text}"
        );
        let lines = q.machine_block_on_owner(101);
        let r1 = lines.iter().find(|l| l.name == "r1").unwrap();
        let note = "disk limit: 3 disk jobs at one time; 1 jobs wait for it";
        assert!(r1.notes.iter().any(|n| n == note), "{:?}", r1.notes);

        ends(&q, "x2", 103);
        assert_eq!(offered(&q, 103).as_deref(), Some("r1"));
    });
}

// [D] a job whose recorded runs moved little passes the disk jobs that hold the machine
#[test]
fn a_light_job_passes_a_full_disk_limit() {
    with_r1(|q| async move {
        runs_on_r1(&q, of_project("l1", "p9"), 100);
        let r = current(&q, "l1");
        let result = json!({"verdict": "Pass", "wall_s": 5.0, "io_mib": 10});
        frame(&q, "r1", Frame::Finished { r, result }, 101);
        three_run(&q);
        let mut light = of_project("l2", "p9");
        light.spec.command = vec!["make".into(), "l1".into()];
        q.submit_on_owner(light, 102);
        q.submit_on_owner(of_project("x1", "p1"), 102);
        pull_now(&q, "r1", 102);
        q.tick(102);
        let at = q.row_on_owner("l2").unwrap().machine;
        assert_eq!(at.as_deref(), Some("r1"), "{:?}", waits(&q, "l2"));
        assert_eq!(placed(&q, 102), None);
    });
}

// [D] a frozen job does no disk work: its place is free while it stands. When it goes on, more run than the number, and
// a new job waits until fewer do; nothing that runs waits, so nothing jams
#[test]
fn a_frozen_job_holds_no_place() {
    with_r1(|q| async move {
        three_run(&q);
        q.submit_on_owner(of_project("x1", "p1"), 101);
        assert_eq!(offered(&q, 101), None);
        let r = current(&q, "x2");
        super::frozen_move::froze(&q, &r, 102);
        assert_eq!(offered(&q, 102).as_deref(), Some("r1"));
        let x1 = current(&q, "x1");
        admitted(&q, "r1", &x1, 256, 103);
        started(&q, "r1", &x1, 103);
        let thaw = Frame::Thawed { r, frozen_ms: 1000 };
        frame(&q, "r1", thaw, 104);
        q.submit_on_owner(of_project("x5", "p5"), 104);
        let at = |now| {
            pull_now(&q, "r1", now);
            q.tick(now);
            q.row_on_owner("x5").unwrap().machine
        };
        assert_eq!(at(104), None);
        let full = |running| forseti::WaitReason::DiskLimit { running, limit: 3 };
        assert_eq!(waits(&q, "x5"), [full(4)]);
        ends(&q, "x3", 105);
        assert_eq!(at(105), None);
        assert_eq!(waits(&q, "x5"), [full(3)]);
        ends(&q, "x4", 106);
        assert_eq!(at(106).as_deref(), Some("r1"));
    });
}

// [D] the setting of the machine's kind switches the limit off, and the job starts
#[test]
fn the_setting_switches_the_limit_off() {
    with_r1(|q| async move {
        let off = json!({"disk-limit": false});
        let table = json!({"control": {"dedicated": off, "away": off, "present": off}});
        q.read_sizing(Arc::new(move || table.clone()));
        three_run(&q);
        q.submit_on_owner(of_project("x1", "p1"), 101);
        assert_eq!(offered(&q, 101).as_deref(), Some("r1"));
    });
}

/// Three disk runs on r1 in which the disk was not full and one job waited for a place: the number goes up to 4.
const THREE_RUNS_THAT_WAITED: &str = "insert into rq_disk(job, attempt, machine, priority, started, ended, disk_job, \
     by_hand, late, facts, read_mib, written_mib, minutes) select id.column1, 1, 'r1', 3, 0, 360, 1, 0, 0, 1, 250, 250, \
     '[[120,60000,3000,50,50,300,0,0,0],[180,60000,3000,50,50,300,0,0,0],[240,60000,3000,50,50,300,0,0,0],\
     [300,60000,3000,50,50,300,0,0,0],[360,60000,3000,50,50,300,0,0,0]]' from (values ('a'), ('b'), ('c')) id; \
     insert or replace into meta(key, value) values ('disk_waited', '{\"r1\":[[90,350]]}')";

// [D] a number that the store's writer just computed asks for a placement by itself: the writer's ack is the event
#[test]
fn a_number_that_moved_asks_for_a_placement() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            change(&q, THREE_RUNS_THAT_WAITED).await;
            q.settle_owner(true);
            let hold = q.pause_writer(b);
            q.core(|st| Queue::publish_disk_limits(st, 2000));
            // the pass for what the call itself wrote is made while the writer is held
            q.settle_owner(true);
            assert!(!q.core(|st| st.wake.any()), "nothing asks for a pass");
            hold.release();
            q.flush().await;
            assert!(q.core(|st| st.wake.any()), "the writer's ack asks for one");
        })
    })
    .unwrap();
}

// [D] the number is computed from the runs and the times of waiting that jobs.db has: a restart reads the same
#[test]
fn the_number_comes_from_the_file() {
    with_r1(|q| async move {
        change(&q, THREE_RUNS_THAT_WAITED).await;
        assert_eq!(
            q.core(|st| st.disk_limit.number("r1")),
            3,
            "not computed yet"
        );
        q.core(|st| Queue::publish_disk_limits(st, 2000));
        q.flush().await;
        assert_eq!(q.core(|st| st.disk_limit.number("r1")), 4);
        three_run(&q);
        q.submit_on_owner(of_project("x1", "p1"), 101);
        assert_eq!(
            offered(&q, 101).as_deref(),
            Some("r1"),
            "the fourth fits now"
        );
    });
}
