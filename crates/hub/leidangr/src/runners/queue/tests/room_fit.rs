//! A refusal for room (no room for the memory, the disk need, the disk's stop floor) ends only on a state that fits it:
//! a rise of free memory or disk that stays below what the held job needs offers nothing again (the NoRoom loop,
//! 2026-12-20: free 670 → 1029 → 1208 MiB gave back jobs that need 11264 MiB, each refused again, about once a second).
//! test-pattern: [D] pure, the queue fed by hand.

use super::refused_hold::refused;
use super::says::set_disk;
use super::*;

/// Runner r1, linked with plenty of memory and DISK (free, stop), refused x1 with REASON.
fn held(q: &std::sync::Arc<Queue>, disk: (u64, u64), reason: &forseti::WaitReason) {
    set_disk("r1", disk.0, disk.1);
    add(q, "r1", 600);
    hello(q, "r1", true, 100);
    ready(q, "r1", 8000, &[], &[], 100);
    read_room(q, "r1", 50_000, false, 100);
    refused(q, reason);
}

// [D] pure: free memory that rises but stays below the need keeps the hold; free memory that covers it ends the hold
#[test]
fn a_no_room_hold_ends_only_when_the_free_memory_covers_the_need() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let reason = forseti::WaitReason::NoRoom {
                need_mib: 22528,
                free_mib: 8000,
            };
            held(&q, (500_000, 1000), &reason);
            for (now, free) in [(106, 9000), (107, 12_000), (108, 22_000)] {
                read_room(&q, "r1", free, false, now);
                assert_eq!(
                    placed(&q, now),
                    None,
                    "offered again at {free} MiB free, below the need of 22528"
                );
            }
            read_room(&q, "r1", 22528, false, 109);
            assert_eq!(
                placed(&q, 109).as_deref(),
                Some("r1"),
                "offered again once the free memory covers the need"
            );
        })
    })
    .unwrap();
}

// [D] pure (the desktop, 2026-12-27): a job that needs more than the empty machine has free is held while another job
// holds memory there, and is offered again when no job does: no rise of the free memory ever covers its whole need
#[test]
fn a_no_room_hold_over_the_empty_machine_ends_when_no_job_holds_memory_there() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let reason = forseti::WaitReason::NoRoom {
                need_mib: 30_415,
                free_mib: 8000,
            };
            held(&q, (500_000, 1000), &reason);
            let say = |free: i64, used: u64, now: u64| {
                say_state(&q, "r1", now, false, None, |s| {
                    s.free_mib = free;
                    s.need_mib = used;
                    s.ceiling_mib = 29_169;
                });
                placed(&q, now)
            };
            assert_eq!(say(20_000, 8000, 106), None, "a job holds 8000 MiB");
            assert_eq!(say(28_000, 200, 107), None, "a job holds 200 MiB");
            assert_eq!(
                say(28_250, 0, 108).as_deref(),
                Some("r1"),
                "offered again: no job holds memory there"
            );
        })
    })
    .unwrap();
}

// [D] pure: a refusal by the machine's ceiling for jobs ends only when the ceiling leaves the job's need: the free memory,
// which covers the need all the time, ends nothing
#[test]
fn an_over_ceiling_hold_ends_only_when_the_ceiling_leaves_the_need() {
    let reason = forseti::WaitReason::OverCeiling {
        need_mib: 3000,
        used_mib: 8000,
        ceiling_mib: 10_000,
    };
    // the jobs there give memory back, or the machine's ceiling rises
    for by_ceiling in [false, true] {
        let reason = reason.clone();
        saman::entry(|b| {
            saman::block_on_current(async move {
                let dir = tempfile::tempdir().unwrap();
                let (q, _rx) = test_queue(b, dir.path(), None, true);
                held(&q, (500_000, 1000), &reason);
                // the free memory covers the need all the time, and never changes
                let say = |used: u64, now: u64| {
                    say_state(&q, "r1", now, false, None, |s| {
                        s.free_mib = 9000;
                        s.need_mib = used;
                        s.ceiling_mib = 10_000;
                    });
                    placed(&q, now)
                };
                let raise = |mib: u64, now: u64| {
                    frame(&q, "r1", Frame::Ceiling { mib }, now);
                    placed(&q, now)
                };
                assert_eq!(say(8000, 106), None, "2000 MiB are left");
                let (short, enough) = if by_ceiling {
                    (raise(10_500, 107), raise(11_000, 108))
                } else {
                    (say(7500, 107), say(7000, 108))
                };
                assert_eq!(
                    short, None,
                    "2500 MiB are left, by the ceiling: {by_ceiling}"
                );
                assert_eq!(
                    enough.as_deref(),
                    Some("r1"),
                    "3000 MiB are left, by the ceiling: {by_ceiling}"
                );
            })
        })
        .unwrap();
    }
}

// [D] pure: the disk need ends only when the disk's free space covers the need and the reserve above the stop floor
#[test]
fn a_disk_need_hold_ends_only_when_the_disk_covers_the_need_above_the_floor() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let reason = forseti::WaitReason::DiskNeed {
                free_mib: 10_000,
                need_mib: 8000,
                reserved_mib: 1000,
                stop_mib: 5000,
            };
            held(&q, (10_000, 5000), &reason);
            set_disk("r1", 13_000, 5000);
            read_room(&q, "r1", 8000, false, 106);
            assert_eq!(
                placed(&q, 106),
                None,
                "offered again with 13000 MiB free, below need, reserve and floor (14000)"
            );
            set_disk("r1", 14_000, 5000);
            read_room(&q, "r1", 8000, false, 107);
            assert_eq!(
                placed(&q, 107).as_deref(),
                Some("r1"),
                "offered again once the disk covers need, reserve and floor"
            );
        })
    })
    .unwrap();
}
