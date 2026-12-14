//! A runner that has no room for a job (`NoRoom`) is not offered that job again in a loop (the proof run 10i of
//! 2026-12-13: 90 offers of one artifact in a minute, up to 10 a second, each taking an attempt number): the job waits
//! for memory to be freed there, and an offer that a runner refused with a wait is no start. test-pattern: [D] pure, the
//! queue fed by hand.

use super::*;

/// Job x1 offered to r1, which has no room for it at step 1; the ticks after offer nothing. The attempt it was offered as.
fn no_room_refused(q: &Queue) -> u32 {
    refused_for(
        q,
        forseti::WaitReason::NoRoom {
            need_mib: 22528,
            free_mib: 22468,
        },
    )
}

/// Job x1 offered to r1, which refuses it for REASON at step 1; the ticks after offer nothing.
fn refused_for(q: &Queue, reason: forseti::WaitReason) -> u32 {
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
            reason: Some(reason),
        },
        101,
    );
    for now in 101..106 {
        ready(q, "r1", 8000, &[], &[], now);
        assert_eq!(
            placed(q, now),
            None,
            "{now}: no offer while the runner refuses it"
        );
    }
    attempt
}

// [D] pure (proof run 10j2: a runner whose ladder stopped admissions was offered every job many times a second) A
// refusal for the memory ladder's stop holds the job off the runner, takes no attempt number, and ends with the
// runner's `room` frame, which it sends when the stop is over.
#[test]
fn a_ladder_stop_refusal_holds_the_job_off_the_runner_until_its_room_frame() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let first = refused_for(&q, forseti::WaitReason::LadderStop);
            frame(&q, "r1", Frame::Room { free_mib: 8000 }, 106);
            ready(&q, "r1", 8000, &[], &[], 107);
            assert_eq!(
                placed(&q, 107).as_deref(),
                Some("r1"),
                "offered again after its `room`"
            );
            assert_eq!(
                current(&q, "x1").attempt,
                first,
                "the stop's refusal was no attempt"
            );
        })
    })
    .unwrap();
}

// [D] pure: a `NoRoom` refusal holds the job off the runner until an attempt there finishes (its memory is freed)
#[test]
fn a_no_room_refusal_holds_the_job_off_the_runner_until_an_attempt_there_finishes() {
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
            assert_eq!(
                placed(&q, 107).as_deref(),
                Some("r1"),
                "offered again after a finish there"
            );
        })
    })
    .unwrap();
}

// [D] pure: a runner short only because of other processes sends no `finished`; its `room` frame (its headroom reached
// what the refused offer needed) ends the hold
#[test]
fn a_room_frame_ends_the_hold_of_a_runner_with_no_job_of_ours() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            no_room_refused(&q);
            frame(&q, "r1", Frame::Room { free_mib: 22_528 }, 106);
            ready(&q, "r1", 8000, &[], &[], 107);
            assert_eq!(
                placed(&q, 107).as_deref(),
                Some("r1"),
                "offered again after its `room`"
            );
        })
    })
    .unwrap();
}

// [D] pure: a new link ends the hold too
#[test]
fn a_no_room_refusal_ends_its_hold_at_a_new_link() {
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
            assert_eq!(placed(&q, 106).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure: an offer refused with a wait was no start: the job is offered again as the same attempt number
#[test]
fn an_offer_refused_with_a_wait_takes_no_attempt_number() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let first = no_room_refused(&q);
            hello(&q, "r1", true, 106);
            ready(&q, "r1", 8000, &[], &[], 106);
            assert_eq!(placed(&q, 106).as_deref(), Some("r1"));
            assert_eq!(
                current(&q, "x1").attempt,
                first,
                "the refused offer was no attempt"
            );
        })
    })
    .unwrap();
}

/// A `ready` of runner R1 at NOW whose CPU pressure reads CPU percent.
fn ready_cpu(q: &Queue, cpu: f64, now: u64) {
    let running = q.core(|st| st.attempts.held("r1"));
    let f = Frame::Ready {
        free_mib: 8000,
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
        frozen: vec![],
    };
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
