//! A runner that has no room for a job (`NoRoom`) is not offered that job again in a loop (the proof run 10i of
//! 2026-12-13: 90 offers of one artifact in a minute, up to 10 a second, each taking an attempt number): the runner is the
//! one admitter, and its `room` frame (with a version that only grows, and the need it sized the job at) says when the job
//! may be offered again. An offer that a runner refused with a wait is no start. test-pattern: [D] pure, the queue fed by
//! hand.

use super::*;

/// Job x1 (minimum 64 MiB) offered to r1, which sizes it at 22,528 MiB, has 22,468 free, and refuses it at step 1; the
/// room it says follows the refusal; the ticks after offer nothing. The attempt it was offered as.
fn no_room_refused(q: &Queue) -> u32 {
    q.submit_on_owner(job("x1", Priority::P3, 64), 100);
    assert_eq!(placed(q, 100).as_deref(), Some("r1"));
    let r = current(q, "x1");
    let attempt = r.attempt;
    frame(
        q,
        "r1",
        Frame::Refuse {
            r,
            why: "refused".into(),
            reason: Some(forseti::WaitReason::NoRoom {
                need_mib: 22528,
                free_mib: 22468,
            }),
        },
        101,
    );
    refuse_room(q, "r1", "x1", 22528, 22468, 101);
    for now in 101..106 {
        ready(q, "r1", 8000, &[], &[], now);
        assert_eq!(
            placed(q, now),
            None,
            "{now}: no offer while the runner's room is under the need it said"
        );
    }
    attempt
}

// [D] pure (proof run 10j2: a runner whose ladder stopped admissions was offered every job many times a second) The room
// that says the runner is stopped keeps every job off it, takes no attempt number, and the room that says it admits
// again lets them on.
#[test]
fn a_stopped_room_keeps_the_jobs_off_the_runner_until_a_room_that_admits() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            read_room(&q, "r1", 8000, true, 101);
            q.submit_on_owner(job("x1", Priority::P3, 64), 102);
            assert_eq!(placed(&q, 102), None, "not offered to a stopped runner");
            read_room(&q, "r1", 8000, false, 106);
            assert_eq!(
                placed(&q, 106).as_deref(),
                Some("r1"),
                "offered when the runner admits again"
            );
            assert_eq!(current(&q, "x1").attempt, 1, "the stop was no attempt");
        })
    })
    .unwrap();
}

// [D] pure: a `NoRoom` refusal keeps the job off the runner until a room has room for the need the runner said, however
// many `ready` frames come, and the next offer is the same attempt number
#[test]
fn a_no_room_refusal_keeps_the_job_off_until_a_room_covers_its_need() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let first = no_room_refused(&q);
            // a room that grows, but not to the need: still none
            settle_room(&q, "r1", 22_500, 106);
            assert_eq!(placed(&q, 106), None);
            // one that covers it: offered again, as the same attempt
            settle_room(&q, "r1", 22_600, 107);
            assert_eq!(
                placed(&q, 107).as_deref(),
                Some("r1"),
                "offered again by a room that covers the need"
            );
            assert_eq!(
                current(&q, "x1").attempt,
                first,
                "the refused offer was no attempt"
            );
        })
    })
    .unwrap();
}

// [D] pure: a finish there frees no job by itself; the room the runner says after it does (the runner is the one that
// counts)
#[test]
fn a_finish_does_not_offer_the_job_again_the_room_does() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.submit_on_owner(job("x2", Priority::P3, 64), 99);
            q.tick(99);
            no_room_refused(&q);
            finished_on(&q, "r1", "x2", "Pass", 106);
            ready(&q, "r1", 8000, &[], &[], 107);
            assert_eq!(placed(&q, 107), None, "a finish alone says nothing of room");
            settle_room(&q, "r1", 30_000, 108);
            assert_eq!(
                placed(&q, 108).as_deref(),
                Some("r1"),
                "offered again by the room after the finish"
            );
        })
    })
    .unwrap();
}

// [D] pure: an older room (one from before a restart or a `hello`) is not taken: it does not undo a newer one, and a
// restarted runner's first room is newer than any of its last life
#[test]
fn an_older_room_is_not_taken_and_a_restarted_runners_room_is() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            no_room_refused(&q);
            // a late frame of an older room that had room for everything
            let old = forseti::attempt::Version {
                epoch: 1,
                counter: 1,
            };
            frame(
                &q,
                "r1",
                Frame::Room {
                    version: old,
                    free_mib: 50_000,
                    stopped: false,
                    held: vec![],
                    waits: vec![],
                    disk: None,
                    disk_waits: vec![],
                    wanted: vec![],
                },
                106,
            );
            assert_eq!(placed(&q, 106), None, "an older room changes nothing");
            // the runner restarted: a later epoch, whatever its counter
            frame(
                &q,
                "r1",
                Frame::Room {
                    version: forseti::attempt::Version {
                        epoch: 2,
                        counter: 1,
                    },
                    free_mib: 50_000,
                    stopped: false,
                    held: vec![],
                    waits: vec![],
                    disk: None,
                    disk_waits: vec![],
                    wanted: vec![],
                },
                107,
            );
            assert_eq!(placed(&q, 107).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure: a new link does not offer the job again by itself: the room the runner says is what does
#[test]
fn a_new_link_does_not_offer_a_refused_job_again() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            no_room_refused(&q);
            hello(&q, "r1", true, 106);
            ready(&q, "r1", 8000, &[], &[], 106);
            assert_eq!(
                placed(&q, 106),
                None,
                "the room under the need still stands"
            );
        })
    })
    .unwrap();
}

// [D] pure (hub restart): the runner holds memory for a job the hub does not know; the hub has it from the runner's
// `held` list (backfill counts it, `place::unknown_held`), where it had no record of it before
#[test]
fn a_restarted_hub_reads_what_the_runner_holds_from_its_room() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            frame(
                &q,
                "r1",
                Frame::Room {
                    version: forseti::attempt::Version {
                        epoch: 5,
                        counter: 1,
                    },
                    free_mib: 8000,
                    stopped: false,
                    held: vec![forseti::attempt::HeldRow {
                        job: "ghost".into(),
                        reserve_mib: 6000,
                    }],
                    waits: vec![],
                    disk: None,
                    disk_waits: vec![],
                    wanted: vec![],
                },
                101,
            );
            let held = q.core(|st| {
                st.runners
                    .get("r1")
                    .and_then(|r| r.room.as_ref())
                    .and_then(|v| v.held_by("ghost"))
            });
            assert_eq!(held, Some(6000));
        })
    })
    .unwrap();
}

// [D] pure (proof run 10i, with many jobs): twenty jobs wait, r1 refuses each once for room and says its room after each
// refusal; two hundred ticks with a `ready` each offer none of them again, and a room that covers them offers them again
#[test]
fn many_refused_jobs_are_offered_once_each_until_a_newer_room_covers_them() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let ids: Vec<String> = (0..20).map(|n| format!("xm{n}")).collect();
            for id in &ids {
                q.submit_on_owner(job(id, Priority::P3, 64), 100);
            }
            q.tick(100);
            let mut offers = 0;
            for id in &ids {
                // each that was offered is refused once for room
                if q.row_on_owner(id).unwrap().machine.is_none() {
                    continue;
                }
                let r = current(&q, id);
                offers += 1;
                frame(
                    &q,
                    "r1",
                    Frame::Refuse {
                        r,
                        why: "refused".into(),
                        reason: Some(forseti::WaitReason::NoRoom {
                            need_mib: 22528,
                            free_mib: 22468,
                        }),
                    },
                    101,
                );
                refuse_room(&q, "r1", id, 22528, 22468, 101);
            }
            assert!(offers >= 1, "at least one was offered");
            let offered = |q: &Queue| {
                ids.iter()
                    .filter(|id| q.row_on_owner(id).unwrap().machine.is_some())
                    .count()
            };
            for now in 102..302 {
                ready(&q, "r1", 8000, &[], &[], now);
                q.tick(now);
                assert_eq!(
                    offered(&q),
                    0,
                    "{now}: offered again by a room under its need"
                );
            }
            settle_room(&q, "r1", 30_000, 303);
            q.tick(303);
            assert!(
                offered(&q) >= 1,
                "a room that covers the need offers them again"
            );
        })
    })
    .unwrap();
}

/// A `ready` of runner R1 at NOW whose CPU pressure reads CPU percent.
pub(super) fn ready_cpu(q: &Queue, cpu: f64, now: u64) {
    let running = q.core(|st| st.attempts.held("r1"));
    let f = Frame::Ready {
        mem_available_mib: 7000,
        free_cpu: 8.0,
        psi: forseti::Psi {
            cpu_some10: cpu,
            ..Default::default()
        },
        running,
        slots: vec![],
        images: vec![],
        on_battery: false,
        sampled_ms: 0,
        ours_mib: 0,
        others_mib: 0,
        mode: forseti::ceiling::Mode::Away,
    };
    settle_room(q, "r1", 8000, now);
    frame(q, "r1", f, now);
}

// [D] pure (install proof of 2026-12-15: 501 offers of one artifact in 3 minutes, each refused for CPU pressure 54 over
// 40) A refusal for pressure holds the job off the runner while its `ready` frames still read the pressure over the
// limit, takes no attempt number, and ends when a `ready` reads it under the limit.
#[test]
fn a_pressure_refusal_holds_the_job_off_the_runner_until_a_ready_reads_it_under_the_limit() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"));
            let r = current(&q, "x1");
            let first = r.attempt;
            frame(
                &q,
                "r1",
                Frame::Refuse {
                    r,
                    why: "pressure".into(),
                    reason: Some(forseti::WaitReason::Pressure {
                        what: "cpu",
                        value: 54.29,
                        limit: 40.0,
                    }),
                },
                101,
            );
            for now in 101..106 {
                ready_cpu(&q, 54.0, now);
                assert_eq!(
                    placed(&q, now),
                    None,
                    "{now}: no offer while the pressure is over the limit"
                );
            }
            ready_cpu(&q, 12.0, 106);
            assert_eq!(
                placed(&q, 106).as_deref(),
                Some("r1"),
                "offered again once a `ready` reads the pressure under its limit"
            );
            assert_eq!(
                current(&q, "x1").attempt,
                first,
                "the refusal was no attempt"
            );
        })
    })
    .unwrap();
}

// [D] pure (C15 of the concurrency audit) A refusal for a figure that the runner's `ready` does not give (the app-memory
// pressure of a machine that reads none) ends at that `ready`: the runner stopped reading for it on the same rule, so the
// hub does not hold the job off for a reading that never comes.
#[test]
fn a_pressure_refusal_for_a_figure_the_runner_does_not_give_ends_at_its_ready() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"));
            let r = current(&q, "x1");
            frame(
                &q,
                "r1",
                Frame::Refuse {
                    r,
                    why: "pressure".into(),
                    reason: Some(forseti::WaitReason::Pressure {
                        what: "app memory",
                        value: 55.0,
                        limit: 40.0,
                    }),
                },
                101,
            );
            ready_cpu(&q, 0.0, 102);
            assert_eq!(
                placed(&q, 102).as_deref(),
                Some("r1"),
                "no reading of the figure: the hold ends"
            );
        })
    })
    .unwrap();
}

/// What r1's last room says it refused (the hub's view of the runner's wait rows), by job.
fn waits_of(q: &Queue, runner: &str) -> Vec<String> {
    let runner = runner.to_string();
    q.core(move |st| {
        st.runners
            .get(&runner)
            .and_then(|r| r.room.as_ref())
            .map(|room| room.waits.iter().map(|w| w.job.clone()).collect())
            .unwrap_or_default()
    })
}

// [D] pure (the one-owner rule: a wait row must not outlive its job; proof run ipf8b): a job that a runner refused for room
// is stopped by the user, so the runner's wait row for it goes with the hub's word: the hub sends the runner a `cancel` of
// the job (no attempt of it is there) and takes the row out of its own view of the room
#[test]
fn a_stopped_job_leaves_no_wait_row_on_the_runner_that_refused_it() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            no_room_refused(&q);
            assert_eq!(waits_of(&q, "r1"), ["x1"], "the runner says it refused x1");
            q.stop_on_owner("x1", "the user", 106).unwrap();
            q.tick(106);
            assert!(
                waits_of(&q, "r1").is_empty(),
                "the stopped job's wait row is gone: {:?}",
                waits_of(&q, "r1")
            );
        })
    })
    .unwrap();
}

/// The jobs runner RUNNER says it still wants room for (`wanted`: refused, not admitted), by the hub's view of its room.
fn wanted_of(q: &Queue, runner: &str) -> Vec<String> {
    let name = runner.to_string();
    q.core(move |st| {
        st.runners
            .get(&name)
            .and_then(|r| r.room.as_ref())
            .map(|room| room.wanted.iter().map(|w| w.job.clone()).collect())
            .unwrap_or_default()
    })
}

// [D] pure (ipf12: the runner keeps a job it refused as `wanted` until it is admitted or withdrawn, and the room drops the
// wait row as soon as the job's need fits): a job stopped after that has no wait row, yet the runner still holds it as
// wanted and would keep memory back for it for ever. The hub withdraws it all the same: a `cancel` of the job, and its
// own view of the row goes.
#[test]
fn a_stopped_job_leaves_no_wanted_row_on_the_runner_even_after_its_wait_row_went() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            no_room_refused(&q);
            assert_eq!(wanted_of(&q, "r1"), ["x1"], "the runner wants room for x1");
            // the room grows: the wait row goes, the wanted row stays
            settle_room(&q, "r1", 30_000, 105);
            assert!(waits_of(&q, "r1").is_empty(), "the need fits: no wait row");
            assert_eq!(wanted_of(&q, "r1"), ["x1"]);
            q.stop_on_owner("x1", "the user", 106).unwrap();
            q.tick(106);
            assert!(
                wanted_of(&q, "r1").is_empty(),
                "the stopped job is no wanted row: {:?}",
                wanted_of(&q, "r1")
            );
        })
    })
    .unwrap();
}

// [D] pure: the same when the user moves the job to another runner: the first runner's row for it goes, and the job is
// offered to the other
#[test]
fn a_moved_job_leaves_no_wait_row_on_the_runner_that_refused_it() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            no_room_refused(&q);
            assert_eq!(waits_of(&q, "r1"), ["x1"], "the runner says it refused x1");
            add(&q, "r2", 600);
            hello(&q, "r2", true, 105);
            ready(&q, "r2", 30_000, &[], &[], 105);
            q.move_job_on_owner("x1", Machine::Runner("r2".into()), "the user")
                .unwrap();
            q.tick(106);
            assert!(
                waits_of(&q, "r1").is_empty(),
                "the moved job's wait row is gone: {:?}",
                waits_of(&q, "r1")
            );
        })
    })
    .unwrap();
}
