//! A runner whose disk guard pass is freeing space refuses a job (`DiskLow`); the job is not offered to it again at every
//! tick (the proof run 10g of 2026-12-13: 125 offers, one every 2 s), but when the pass ends, which the runner says with
//! its `disk` frame. test-pattern: [D] pure, the queue fed by hand.

use super::*;

/// Job x1 offered to r1, which refuses it while its guard frees 3 GB at step 3; the ticks after offer nothing.
fn disk_refused(q: &Queue) {
    q.submit_on_owner(job("x1", Priority::P3, 64), 100);
    assert_eq!(placed(q, 100).as_deref(), Some("r1"));
    let r = current(q, "x1");
    frame(
        q,
        "r1",
        Frame::Refuse {
            r,
            why: "the disk guard is freeing space".into(),
            reason: Some(forseti::WaitReason::DiskLow {
                step: 3,
                freeing: 3_000_000_000,
                quota_holder: None,
            }),
        },
        101,
    );
    for now in 101..106 {
        ready(q, "r1", 8000, &[], &[], now);
        assert_eq!(
            placed(q, now),
            None,
            "{now}: no offer while the runner's pass frees space"
        );
    }
}

// [D] pure: the held job is offered again when the pass ends, and not before
#[test]
fn a_disk_refusal_holds_the_job_off_the_runner_until_its_pass_ends() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            disk_refused(&q);
            let gb = 1u64 << 30;
            let rep = forseti::disk::DiskReport {
                free: 100 * gb,
                total: 1000 * gb,
                ours: gb,
                ..Default::default()
            };
            frame(&q, "r1", Frame::Disk(Box::new(rep)), 106);
            ready(&q, "r1", 8000, &[], &[], 107);
            assert_eq!(
                placed(&q, 107).as_deref(),
                Some("r1"),
                "offered again after the pass's `disk` frame"
            );
        })
    })
    .unwrap();
}

// [D] pure: a new link ends the hold too (a runner that restarted runs no pass), and the held job says why it waits
#[test]
fn a_held_disk_job_says_why_and_a_new_link_ends_the_hold() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            disk_refused(&q);
            let why = q.row_on_owner("x1").unwrap().waiting.unwrap_or_default();
            assert!(why.contains("freeing 3.0 GB"), "{why}");
            hello(&q, "r1", true, 106);
            ready(&q, "r1", 8000, &[], &[], 106);
            assert_eq!(placed(&q, 106).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}
