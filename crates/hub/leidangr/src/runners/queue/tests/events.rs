//! The queue on events (runners repair batch 5, finding F3): placement runs on a change, not on each frame, and time
//! reaches the owner as one deadline. test-pattern: [D] pure, the queue fed by hand, with the owner's end of a batch
//! ([`Queue::batch_end`]: the pass the batch's messages asked for, none when they asked for none).

use super::*;
use forseti::attempt::Version;

/// When the retention is next due on a queue whose store was never pruned: a day from the epoch (the test clock starts there).
const RETENTION: u64 = 24 * 3600;

/// A runner `r1` with its bundle proven, its hello and its first `ready` taken, and the pass that they asked for made.
fn settled(b: &saman::Blocking, dir: &std::path::Path, busy: bool) -> TestQueue {
    let (q, _rx) = test_queue(b, dir, None, busy);
    add(&q, "r1", 600);
    hello(&q, "r1", true, 100);
    ready(&q, "r1", 8000, &[], &[], 100);
    // the health check that the hello asked for passed: nothing runs and none is due
    q.core(|st| {
        let r = st.runners.get_mut("r1").unwrap();
        r.check = None;
        r.next_check = 0;
    });
    assert!(
        q.batch_end(100).is_some(),
        "the hello and the first ready ask for a pass"
    );
    q
}

/// Runner `r1`'s `state` with its own figures: AVAILABLE_MIB is what a view reads (a state has no read time: SAMPLED_MS
/// says nothing); the slots, the images and the battery are what placement reads.
fn ready_with(
    q: &Queue,
    available_mib: u64,
    _sampled_ms: u64,
    slots: &[&str],
    images: &[&str],
    on_battery: bool,
    now: u64,
) {
    say_state(q, "r1", now, false, None, |s| {
        s.avail_mib = available_mib;
        s.slots = slots.iter().map(|x| x.to_string()).collect();
        s.images = images.iter().map(|x| x.to_string()).collect();
        s.on_battery = on_battery;
    });
}

// [D] pure: while jobs run, a runner's free memory and its pull move with each look. With no job waiting, ten such states
// ask for no plan; with one waiting, a move inside one step asks for none, and a move past it asks for one. A move inside
// one step that reaches what a waiting job needs asks for a plan at once
#[test]
fn free_memory_that_moves_is_no_plan_until_a_step_or_a_waiting_jobs_need() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = settled(b, dir.path(), true);
            q.submit_on_owner(job("runs", Priority::P3, 64), 101);
            q.tick(101);
            assert_eq!(
                q.row_on_owner("runs").unwrap().machine.as_deref(),
                Some("r1")
            );
            let say =
                |free: i64, now: u64| say_state(&q, "r1", now, false, None, |s| s.free_mib = free);
            say(5000, 102);
            q.batch_end(102);
            let plans = (0..10)
                .filter(|i| {
                    say(5000 - i * 90, 103);
                    q.batch_end(103).is_some()
                })
                .count();
            assert_eq!(plans, 0, "nothing waits for the memory");
            q.submit_on_owner(job("waits", Priority::P3, 90_000), 104);
            q.tick(104);
            say(5100, 105);
            q.batch_end(105);
            say(5000, 106);
            assert!(q.batch_end(106).is_none(), "the same step of memory");
            say(4000, 107);
            assert!(
                q.batch_end(107).is_some(),
                "less memory for the waiting job"
            );
            q.submit_on_owner(job("near", Priority::P2, 6000), 108);
            q.tick(108);
            let need = q.core(|st| {
                let crate::runners::job::Phase::Ready {
                    why: crate::runners::job::Why::Machines(each),
                    ..
                } = st.job("near").unwrap().phase.clone()
                else {
                    panic!("it waits");
                };
                each.iter()
                    .find_map(|r| match r.reason {
                        forseti::WaitReason::NoRoom { need_mib, .. } => Some(need_mib as i64),
                        _ => None,
                    })
                    .expect("it waits for memory")
            });
            say(need - 1, 109);
            q.batch_end(109);
            say(need, 110);
            assert!(q.batch_end(110).is_some(), "one MiB more reaches the need");
        })
    })
    .unwrap();
}

// [D] pure: a `ready` that changes only what a view reads (the memory figure, the time of its sample) asks for no pass; one
// that changes a slot, an image or the battery asks for one
#[test]
fn a_ready_frame_that_changes_no_placement_input_causes_no_pass() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = settled(b, dir.path(), true);
            ready_with(&q, 7000, 0, &[], &[], false, 101);
            q.batch_end(101);
            ready_with(&q, 6100, 101_000, &[], &[], false, 102);
            assert!(
                q.batch_end(102).is_none(),
                "a new memory figure and sample time change nothing that placement reads"
            );
            ready_with(&q, 5900, 102_000, &[], &[], false, 103);
            assert!(q.batch_end(103).is_none(), "and again");
            ready_with(&q, 5900, 102_000, &["slot-a"], &[], false, 104);
            assert!(q.batch_end(104).is_some(), "a new slot is warm there now");
            ready_with(&q, 5900, 102_000, &["slot-a"], &[IMG], false, 105);
            assert!(q.batch_end(105).is_some(), "a new image is warm there now");
            ready_with(&q, 5900, 102_000, &["slot-a"], &[IMG], true, 106);
            assert!(q.batch_end(106).is_some(), "the battery changed");
        })
    })
    .unwrap();
}

// [D] pure: a `room` that is older, or newer with the same content, asks for no pass; one that changes what a waiting job
// may take asks for one, and with no job that waits more room asks for none
#[test]
fn a_room_frame_that_changes_nothing_causes_no_pass() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = settled(b, dir.path(), true);
            // a newer state with the same content, and the pull that follows it, change nothing
            say_state(&q, "r1", 101, true, None, |_| {});
            assert!(
                q.batch_end(101).is_none(),
                "a newer state with the same content changes nothing"
            );
            let old = state_frame_at(Version::default(), &Said::default(), vec![]);
            frame(&q, "r1", old, 102);
            assert!(q.batch_end(102).is_none(), "an older state is not taken");
            say_state(&q, "r1", 103, false, None, |s| s.free_mib += 500);
            assert!(q.batch_end(103).is_none(), "nothing waits for room");
            q.submit_on_owner(job("waits", Priority::P3, 90_000), 104);
            q.tick(104);
            say_state(&q, "r1", 105, false, None, |s| s.free_mib += 1000);
            assert!(q.batch_end(105).is_some(), "more room may place a job");
        })
    })
    .unwrap();
}

// [D] pure: a test row, a sign of life and a log position say nothing that a pass reads
#[test]
fn a_sign_of_life_or_a_log_position_causes_no_pass() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = settled(b, dir.path(), true);
            let r = JobRef {
                job: "x9".into(),
                attempt: 1,
                nonce: Nonce([3; 16]),
            };
            frame(
                &q,
                "r1",
                Frame::Active {
                    r: r.clone(),
                    cpu: true,
                },
                101,
            );
            assert!(q.batch_end(101).is_none(), "an `active` frame");
            q.on_link(
                LinkEvent::Logged {
                    runner: "r1".into(),
                    r,
                    upto: 10,
                },
                102,
            );
            assert!(q.batch_end(102).is_none(), "a log position");
        })
    })
    .unwrap();
}

// [D] pure: a frame of a job's life (its end) asks for a pass; a read of the queue does not change the fingerprint of what
// placement reads, a submit does
#[test]
fn a_read_leaves_the_wake_key_and_a_submit_moves_it() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = settled(b, dir.path(), true);
            let before = q.core(|st| st.wake_key());
            assert!(q.row_on_owner("nothing").is_none());
            assert_eq!(q.core(|st| st.wake_key()), before, "a read changes nothing");
            q.submit_on_owner(job("x1", Priority::P3, 64), 101);
            assert_ne!(
                q.core(|st| st.wake_key()),
                before,
                "a job entered the store"
            );
            assert!(
                q.batch_end(101).is_some(),
                "and the submit asked for a pass"
            );
            let placed = q.row_on_owner("x1").unwrap().machine;
            assert_eq!(placed.as_deref(), Some("r1"), "that placed it");
            finished_on(&q, "r1", "x1", "Pass", 102);
            assert!(
                q.batch_end(102).is_some(),
                "an attempt's end asks for a pass"
            );
        })
    })
    .unwrap();
}

// [D] pure (F3: the tick copied each live job's body four times, 0.5 to 0.9 MB each): a pass reads the jobs as the store
// holds them and copies no body
#[test]
fn a_pass_copies_no_job_body() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = settled(b, dir.path(), true);
            q.submit_on_owner(job("x1", Priority::P3, 64), 101);
            q.submit_on_owner(job("x2", Priority::P3, 99_000_000), 101);
            q.batch_end(101);
            let before = q.core(|st| st.store.copies());
            q.tick(102);
            let copies = q.core(|st| st.store.copies()) - before;
            assert_eq!(copies, 0, "a pass over two queued jobs copied bodies");
        })
    })
    .unwrap();
}

// [D] pure: a healthy runner and no job leave the queue with one deadline, the day's retention, and none of 2 s
#[test]
fn an_idle_queue_with_a_proven_runner_waits_for_the_days_retention_only() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = settled(b, dir.path(), false);
            assert_eq!(
                q.next_due_on_owner(100),
                Some(RETENTION),
                "only the day's retention waits (the store was never pruned)"
            );
            assert_eq!(q.next_due_on_owner(100), q.next_due_on_owner(100));
        })
    })
    .unwrap();
}

// [D] pure: each time the state waits for is a deadline, and the least is the one
#[test]
fn the_deadline_is_the_least_of_what_the_state_waits_for() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = settled(b, dir.path(), false);
            q.core(|st| st.runners.get_mut("r1").unwrap().next_check = 900);
            assert_eq!(q.next_due_on_owner(100), Some(900), "a health check due");
            q.core(|st| st.runners.get_mut("r1").unwrap().next_check = 0);
            assert_eq!(q.next_due_on_owner(100), Some(RETENTION));
        })
    })
    .unwrap();
}

// [D] pure: a deadline that no pass would act on is none (a pass at that time would leave it, and the clock would spin):
// a runner whose link is lost is not asked for a check
#[test]
fn a_check_due_on_a_runner_that_is_down_is_no_deadline() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = settled(b, dir.path(), false);
            lost(&q, "r1", 101);
            q.batch_end(101);
            q.core(|st| st.runners.get_mut("r1").unwrap().next_check = 500);
            assert_eq!(
                q.next_due_on_owner(101),
                Some(RETENTION),
                "no check is made over a lost link"
            );
        })
    })
    .unwrap();
}

// [D] pure: a status listing is one owner message that shares the store's bodies: the ended jobs of the store (each 0.5 to
// 0.9 MB in a real store) are never copied, and with LIVE_ONLY they are not in the answer at all (runners repair H1: the
// owner copied every job, ended ones too, for each `jobs` call)
#[test]
fn a_listing_of_the_live_jobs_copies_no_ended_body() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = settled(b, dir.path(), true);
            for n in 0..5 {
                let id = format!("e{n}");
                q.submit_on_owner(job(&id, Priority::P3, 64), 101);
                q.stop_on_owner(&id, "test", 102).unwrap();
            }
            q.submit_on_owner(job("x1", Priority::P3, 99_000_000), 103);
            let before = q.core(|st| st.store.copies());
            let live = q.hand(|_, q, st| q.listed_in(st, true, 104));
            let all = q.hand(|_, q, st| q.listed_in(st, false, 104));
            let copies = q.core(|st| st.store.copies()) - before;
            assert_eq!(copies, 0, "a listing copied job bodies");
            let ids = |l: &JobList| {
                let mut v: Vec<_> = l.jobs.iter().map(|j| j.id.clone()).collect();
                v.extend(l.ended.iter().map(|k| k.id.clone()));
                v.sort();
                v
            };
            assert_eq!(
                ids(&live),
                vec!["x1".to_string(), "xbusy".to_string()],
                "only the live jobs (xbusy is the fixture's)"
            );
            assert_eq!(
                ids(&all).len(),
                7,
                "every job when ended ones are asked for"
            );
            assert_eq!(live.rows.len(), 2, "a row for each live job only");
            assert!(
                live.rows["x1"].0.is_some(),
                "its queue row comes with the listing"
            );
        })
    })
    .unwrap();
}

// [D] pure (F16): a job that a runner holds is counted on its machine line after the queue reads the store again (a hub
// update or a rebuild): its room is what its placing kept, so `running` and `need` stay true and the queue never
// places a second job into room that the first one holds
#[test]
fn a_job_on_a_runner_still_counts_on_its_machine_after_a_restart() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = settled(b, dir.path(), true);
            q.submit_on_owner(job("x1", Priority::P3, 2048), 101);
            assert_eq!(placed(&q, 102).as_deref(), Some("r1"), "placed on r1");
            let line = |q: &TestQueue| {
                q.machine_block_on_owner(103)
                    .into_iter()
                    .find(|l| l.name == "r1")
                    .expect("the line of r1")
            };
            let before = line(&q);
            assert_eq!(before.running, 1, "the job is placed on r1");
            assert!(before.need_mib > 0, "and holds room there");
            // the queue's memory of what is on each machine is lost, as in a new hub process
            q.core(|st| st.on.clear());
            assert_eq!(line(&q).running, 0, "no memory: no job counted");
            q.restart_on_owner(["x1".to_string()].into(), 104);
            let after = line(&q);
            assert_eq!(
                (after.running, after.need_mib),
                (1, before.need_mib),
                "the restart counts the job again, with the room it holds"
            );
        })
    })
    .unwrap();
}

// [D] pure (gate cand26, 12 reds of the cross-path row): a hand-fed link event is applied in a batch of its own, and the
// test settles after that batch ended (the order the owner's wake-up makes on a loaded machine). What the event made for
// the job layer is still told: the end of a job on a runner is not lost with its batch.
#[test]
fn the_end_a_link_event_made_is_told_when_the_settle_comes_in_a_later_batch() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = settled(b, dir.path(), true);
            q.submit_on_owner(job("x1", Priority::P3, 64), 101);
            assert!(q.batch_end(101).is_some());
            let r = current(&q, "x1");
            admitted(&q, "r1", &r, 256, 102);
            started(&q, "r1", &r, 102);
            let link = link_of(&q, "r1");
            q.mail.tell(Msg::Link(Box::new(LinkEvent::Frame {
                runner: "r1".into(),
                link,
                frame: Frame::Finished {
                    r,
                    result: json!({ "verdict": "Pass" }),
                },
            })));
            // an ask is a message of a later batch than the event's, or of its own: the event's batch has ended when it
            // answers, and no settle was in it
            q.core(|_| ());
            let told = q.settle_owner(false).outcomes;
            assert!(
                told.iter()
                    .any(|o| matches!(o, Outcome::Done { id, .. } if id == "x1")),
                "the job layer was told the end of x1: {} outcomes",
                told.len()
            );
        })
    })
    .unwrap();
}
