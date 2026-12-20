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
