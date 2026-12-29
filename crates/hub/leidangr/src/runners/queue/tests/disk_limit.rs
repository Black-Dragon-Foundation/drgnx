//! The learned limit of a machine's disk jobs on the hub's offers: a disk job waits while the number runs, a light job
//! passes, the setting switches it off, and the number comes from `jobs.db`. No test depends on the value of the lowest
//! number: each one reads it ([`floor`]). test-pattern: [D] pure, the queue fed by hand.

use super::busy_hold::{ends, of_project, offered};
use super::disk_runs::change;
use super::*;
use forseti::disk_learn::Rule;
use serde_json::json;

/// The lowest number of the disk jobs, which a machine with no facts has too.
fn floor() -> u32 {
    let rule = Rule::default();
    rule.start.max(rule.floor)
}

/// TEST with a queue that has runner r1.
fn with_r1<F: Future<Output = ()>>(test: impl FnOnce(TestQueue) -> F) {
    with_r1_at(100, test);
}

/// [`with_r1`] whose runner comes at NOW.
fn with_r1_at<F: Future<Output = ()>>(now: u64, test: impl FnOnce(TestQueue) -> F) {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, now);
            ready(&q, "r1", 8000, &[], &[], now);
            test(q).await;
        })
    })
    .unwrap();
}

/// Job ID of a project of its own, of priority OWN.
fn at_priority(id: &str, own: Priority) -> Submit {
    let mut s = of_project(id, &format!("p-{id}"));
    s.own = own;
    s
}

/// [`at_priority`] P3 or OWN with the history key of `make KEY`, needing MEM_MIB. A key is of one project.
fn of_key(id: &str, key: &str, own: Priority, mem_mib: u64) -> Submit {
    let mut s = of_project(id, &format!("p-{key}"));
    s.own = own;
    s.spec.command = vec!["make".into(), key.into()];
    s.spec.mem_mib = Range {
        min: mem_mib,
        max: mem_mib.max(4096),
    };
    s
}

/// r1 admits and starts SUBMITted job at NOW.
fn runs_on_r1(q: &Queue, submit: Submit, now: u64) {
    let id = submit.id.clone();
    q.submit_on_owner(submit, now);
    tick_pulling(q, "r1", now, 1);
    takes(q, &id, now);
}

/// r1 admits and starts the attempt of job ID, which it was offered.
fn takes(q: &Queue, id: &str, now: u64) {
    let r = current(q, id);
    admitted(q, "r1", &r, 256, now);
    started(q, "r1", &r, now);
}

/// The key KEY has a run that took WALL_S and moved little: its jobs are light.
fn light_key(q: &Queue, key: &str, wall_s: f64) {
    light_key_at(q, key, wall_s, 100);
}

/// [`light_key`] with the run at NOW.
fn light_key_at(q: &Queue, key: &str, wall_s: f64, now: u64) {
    let id = format!("seed-{key}");
    runs_on_r1(q, of_key(&id, key, Priority::P3, 64), now);
    let r = current(q, &id);
    let result = json!({"verdict": "Pass", "wall_s": wall_s, "io_mib": 10});
    frame(q, "r1", Frame::Finished { r, result }, now + 1);
}

/// As many jobs of new keys, which count as disk jobs, as the lowest number run on r1, of priority OWN: `d0`, `d1`, ...
fn fill(q: &Queue, own: Priority) {
    fill_at(q, own, 100);
}

/// [`fill`] at NOW.
fn fill_at(q: &Queue, own: Priority, now: u64) {
    for i in 0..floor() {
        runs_on_r1(q, at_priority(&format!("d{i}"), own), now);
    }
}

/// Where job ID is after r1 asked for a job at NOW.
fn asked(q: &Queue, id: &str, now: u64) -> Option<String> {
    pull_now(q, "r1", now);
    q.tick(now);
    q.row_on_owner(id).unwrap().machine
}
/// r1 says that with no job of ours it has 40000 MiB free for jobs.
fn roomy_when_empty(q: &Queue) {
    say_state(q, "r1", 101, false, None, |s| {
        s.when_empty = Some(forseti::control::WhenEmpty {
            free_mib: 40_000,
            settled: false,
        });
    });
}

/// Why job ID waits on r1.
fn waits(q: &Queue, id: &'static str) -> Vec<forseti::WaitReason> {
    q.core(move |st| match st.store.phase(id) {
        Some(Phase::Ready {
            why: Why::Machines(each),
            ..
        }) => {
            let on_r1 = each.into_iter().filter(|r| r.machine == "r1");
            on_r1.map(|r| r.reason).collect()
        }
        _ => vec![],
    })
}

/// Job ID waits for the disk limit, behind RUNS disk jobs.
fn full(q: &Queue, id: &'static str, runs: u32) {
    let why = waits(q, id);
    let behind = |r: &forseti::WaitReason| matches!(r, forseti::WaitReason::DiskLimit { running, limit, .. } if *running == runs && *limit == floor());
    assert!(why.len() == 1 && behind(&why[0]), "{runs}: {why:?}");
}

// [D] one disk job over the number waits, its reason and the machine's line say the number, and one end lets it start
#[test]
fn a_disk_job_over_the_number_waits_for_the_limit() {
    with_r1(|q| async move {
        fill(&q, Priority::P3);
        q.submit_on_owner(of_project("x1", "p1"), 101);
        assert_eq!(offered(&q, 101), None);
        full(&q, "x1", floor());
        let text = wait_text(&waits(&q, "x1")[0]);
        let n = floor();
        assert!(
            text.contains(&format!("{n} disk jobs")) && text.contains(&format!("takes {n}")),
            "{text}"
        );
        let lines = q.machine_block_on_owner(101);
        let r1 = lines.iter().find(|l| l.name == "r1").unwrap();
        let note = format!("disk limit: {n} disk jobs at one time; 1 jobs wait for it");
        assert!(r1.notes.contains(&note), "{:?}", r1.notes);

        ends(&q, "d0", 103);
        assert_eq!(offered(&q, 103).as_deref(), Some("r1"));
    });
}

// [D] a more urgent disk job does not wait for the end of a lower one: only the disk jobs of its priority or higher
// count. A lower one that comes after counts them all
#[test]
fn a_more_urgent_disk_job_does_not_wait_for_a_lower_one() {
    with_r1(|q| async move {
        fill(&q, Priority::P3);
        q.submit_on_owner(at_priority("x1", Priority::P2), 101);
        assert_eq!(offered(&q, 101).as_deref(), Some("r1"));
        takes(&q, "x1", 101);
        q.submit_on_owner(at_priority("x5", Priority::P3), 102);
        assert_eq!(asked(&q, "x5", 102), None);
        full(&q, "x5", floor() + 1);
    });
}

// [D] the place and the memory of a disk job that waits for the limit are kept from a lower job: one that fits beside
// the kept memory passes, one that ends soon passes, a long one that would take it waits
#[test]
fn the_memory_of_a_disk_job_that_waits_for_the_limit_is_kept() {
    with_r1(|q| async move {
        light_key(&q, "long", 600.0);
        light_key(&q, "short", 5.0);
        fill(&q, Priority::P2);
        ready(&q, "r1", 16000, &[], &[], 101);
        q.submit_on_owner(of_key("w1", "w1", Priority::P2, 12000), 101);
        assert_eq!(asked(&q, "w1", 102), None);
        full(&q, "w1", floor());
        q.submit_on_owner(of_key("big", "long", Priority::P3, 8000), 103);
        assert_eq!(asked(&q, "big", 103), None, "it would take w1's memory");
        let text = wait_text(&waits(&q, "big")[0]);
        assert!(text.contains("kept"), "{text}");
        q.submit_on_owner(of_key("small", "long", Priority::P3, 2000), 104);
        assert_eq!(asked(&q, "small", 104).as_deref(), Some("r1"), "beside");
        takes(&q, "small", 104);
        q.submit_on_owner(of_key("soon", "short", Priority::P3, 8000), 105);
        assert_eq!(asked(&q, "soon", 105).as_deref(), Some("r1"), "soon");
    });
}

// [D] the reviewer's order: a disk job of the list ends while the memory is short, and a lower disk job does not take
// the place of the one that waited for it. With no disk job beside it, the lower one is not held: an idle disk is used
#[test]
fn a_lower_disk_job_does_not_take_the_place_of_one_that_waits_for_memory() {
    with_r1(|q| async move {
        fill(&q, Priority::P2);
        // the empty runner holds both jobs: the disk limit alone holds `low`, not the room that w1 keeps
        roomy_when_empty(&q);
        ready(&q, "r1", 16000, &[], &[], 101);
        q.submit_on_owner(of_key("w1", "w1", Priority::P2, 12000), 101);
        assert_eq!(asked(&q, "w1", 102), None);
        ready(&q, "r1", 6000, &[], &[], 103);
        q.submit_on_owner(of_key("low", "low", Priority::P3, 4000), 103);
        ends(&q, "d0", 104);
        assert_eq!(asked(&q, "low", 104), None, "w1's place");
        // one place for the two that run less one, one for w1
        full(&q, "low", floor());
        assert!(
            matches!(waits(&q, "w1")[..], [forseti::WaitReason::NoRoom { .. }]),
            "{:?}",
            waits(&q, "w1")
        );
        ends(&q, "d1", 105);
        assert_eq!(asked(&q, "low", 105).as_deref(), Some("r1"), "not idle");
    });
}

/// SUBMITted job that may wait for a day: a test that lets hours pass keeps it in the queue.
fn patient(q: &Queue, mut submit: Submit) -> Submit {
    q.read_wait_limit(Arc::new(|| 86_400));
    submit.spec.timeout_s = 86_400;
    submit
}

// [D] the order's age counts for the limit too: a P4 disk job that waited 3 h goes as P2, so no place is kept from it
// for the P2 jobs that wait beside it, and the next place is its own
#[test]
fn a_disk_job_that_waited_long_is_not_held_for_newer_jobs_of_its_rank() {
    with_r1_at(11_000, |q| async move {
        fill_at(&q, Priority::P2, 11_000);
        q.submit_on_owner(at_priority("w1", Priority::P2), 11_000);
        q.submit_on_owner(at_priority("w2", Priority::P2), 11_000);
        assert_eq!(asked(&q, "w1", 11_001), None);
        q.submit_on_owner(patient(&q, at_priority("old", Priority::P4)), 200);
        assert_eq!(asked(&q, "old", 11_001), None);
        full(&q, "old", floor());
        ends(&q, "d0", 11_002);
        assert_eq!(asked(&q, "old", 11_002).as_deref(), Some("r1"));
    });
}

// [D] nor is memory kept from it: a light job that waited 3 h does not wait for a newer P2 disk job's memory
#[test]
fn a_light_job_that_waited_long_is_not_held_by_the_kept_memory() {
    with_r1_at(11_000, |q| async move {
        light_key_at(&q, "long", 600.0, 11_000);
        fill_at(&q, Priority::P2, 11_000);
        ready(&q, "r1", 16000, &[], &[], 11_001);
        q.submit_on_owner(of_key("w1", "w1", Priority::P2, 12000), 11_001);
        assert_eq!(asked(&q, "w1", 11_002), None);
        full(&q, "w1", floor());
        let old = of_key("old", "long", Priority::P4, 8000);
        q.submit_on_owner(patient(&q, old), 200);
        assert_eq!(asked(&q, "old", 11_003).as_deref(), Some("r1"));
    });
}

// [D] a disk job that the machine's ceiling stops waits for room too: its place is kept from a lower job
#[test]
fn the_place_of_a_disk_job_over_the_ceiling_is_kept() {
    with_r1(|q| async move {
        fill(&q, Priority::P2);
        // the empty runner holds both jobs: the disk limit alone holds `low`, not the room that w1 keeps
        roomy_when_empty(&q);
        ready(&q, "r1", 16000, &[], &[], 101);
        // 5000 MiB are used under a ceiling of 15000: w1 is under the ceiling by its minimum, and over it beside the rest
        say_state(&q, "r1", 101, false, None, |s| {
            s.ceiling_mib = 15_000;
            s.need_mib = 5_000;
        });
        q.submit_on_owner(of_key("w1", "w1", Priority::P2, 12000), 102);
        assert_eq!(asked(&q, "w1", 102), None);
        ends(&q, "d0", 103);
        q.submit_on_owner(of_key("low", "low", Priority::P3, 64), 104);
        assert_eq!(asked(&q, "low", 104), None, "w1's place");
        full(&q, "low", floor());
        assert!(
            matches!(
                waits(&q, "w1")[..],
                [forseti::WaitReason::OverCeiling { .. }]
            ),
            "{:?}",
            waits(&q, "w1")
        );
    });
}

// [D] a job whose recorded runs moved little passes the disk jobs that hold the machine
#[test]
fn a_light_job_passes_a_full_disk_limit() {
    with_r1(|q| async move {
        light_key(&q, "l1", 5.0);
        fill(&q, Priority::P3);
        q.submit_on_owner(of_key("l2", "l1", Priority::P3, 64), 102);
        q.submit_on_owner(of_project("x1", "p1"), 102);
        assert_eq!(asked(&q, "l2", 102).as_deref(), Some("r1"));
        assert_eq!(placed(&q, 102), None);
    });
}

// [D] a frozen job does no disk work: its place is free while it stands. When it goes on, more run than the number, and
// a new job waits until fewer do; nothing that runs waits, so nothing jams
#[test]
fn a_frozen_job_holds_no_place() {
    with_r1(|q| async move {
        fill(&q, Priority::P3);
        q.submit_on_owner(of_project("x1", "p1"), 101);
        assert_eq!(offered(&q, 101), None);
        let r = current(&q, "d0");
        super::frozen_move::froze(&q, &r, 102);
        assert_eq!(offered(&q, 102).as_deref(), Some("r1"));
        takes(&q, "x1", 103);
        let thaw = Frame::Thawed { r, frozen_ms: 1000 };
        frame(&q, "r1", thaw, 104);
        q.submit_on_owner(of_project("x5", "p5"), 104);
        assert_eq!(asked(&q, "x5", 104), None);
        full(&q, "x5", floor() + 1);
        ends(&q, "d1", 105);
        assert_eq!(asked(&q, "x5", 105), None);
        full(&q, "x5", floor());
        ends(&q, "d2", 106);
        assert_eq!(asked(&q, "x5", 106).as_deref(), Some("r1"));
    });
}

// [D] the setting of the machine's kind switches the limit off, and the job starts
#[test]
fn the_setting_switches_the_limit_off() {
    with_r1(|q| async move {
        let off = json!({"disk-limit": false});
        let table = json!({"control": {"dedicated": off, "away": off, "present": off}});
        q.read_sizing(Arc::new(move || table.clone()));
        fill(&q, Priority::P3);
        q.submit_on_owner(of_project("x1", "p1"), 101);
        assert_eq!(offered(&q, 101).as_deref(), Some("r1"));
    });
}

/// As many disk runs on r1 as the lowest number, in which the disk was not full and one job waited for a place: the
/// number goes up by one.
fn runs_that_waited() -> &'static str {
    let ids: Vec<String> = (0..floor()).map(|i| format!("('r{i}')")).collect();
    let minutes: Vec<String> = (2..=6)
        .map(|m| {
            format!(
                "[{},60000,{},50,50,{},0,0,0]",
                m * 60,
                9000 / floor(),
                100 * floor()
            )
        })
        .collect();
    format!(
        "insert into rq_disk(job, attempt, machine, priority, started, ended, disk_job, by_hand, late, facts, read_mib, \
         written_mib, minutes) select id.column1, 1, 'r1', 3, 0, 360, 1, 0, 0, 1, 250, 250, '[{}]' \
         from (values {}) id; \
         insert or replace into meta(key, value) values ('disk_waited', '{{\"r1\":[[90,350]]}}')",
        minutes.join(","),
        ids.join(","),
    )
    .leak()
}

// [D] a number that the store's writer just computed asks for a placement by itself: the writer's ack is the event. A
// computation that changes no number asks for none
#[test]
fn a_number_that_moved_asks_for_a_placement() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            // the owner computes with its writer held and every wake dropped: the writer's ack is the one event after
            let asks = async |q: &Queue| {
                q.settle_owner(true);
                let hold = q.pause_writer(b);
                q.mail.tell(Msg::Ask(Box::new(|_, _, st| {
                    st.disk_limit.due = Some(2000);
                    st.wake = crate::runners::queue::wake::Wake::NONE;
                })));
                q.job_on_owner("none");
                hold.release();
                // the batch is on the file after the flush; the writer may still be on its way to say so, so the message
                // is sent here too: the first of the two takes the move
                q.flush().await;
                q.mail.tell(Msg::Acked);
                q.settle_owner(false);
                q.core(|st| st.wake.any())
            };
            assert!(!asks(&q).await, "no run, no number moved");
            change(&q, runs_that_waited()).await;
            assert!(asks(&q).await, "the writer's ack asks for a pass");
        })
    })
    .unwrap();
}

// [D] the number is computed from the runs and the times of waiting that jobs.db has: a restart reads the same
#[test]
fn the_number_comes_from_the_file() {
    with_r1(|q| async move {
        change(&q, runs_that_waited()).await;
        let number = |q: &Queue| q.core(|st| st.disk_limit.number("r1"));
        assert_eq!(number(&q), floor(), "not computed yet");
        q.core(|st| Queue::publish_disk_limits(st, 2000));
        q.flush().await;
        assert_eq!(number(&q), floor() + 1);
        fill(&q, Priority::P3);
        q.submit_on_owner(of_project("x1", "p1"), 101);
        assert_eq!(offered(&q, 101).as_deref(), Some("r1"), "one more fits now");
    });
}
