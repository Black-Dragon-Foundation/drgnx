//! The hub offers a job only where the runner's last `room` says its disk covers the job (runners repair batch 4, F5): the
//! free space the runner measured less the job's need stays at or above its stop floor. A disk pass that runs there is
//! no reason to hold a job (the runner says nothing of it), and a runner whose disk is at the floor is offered nothing at
//! each tick (the proof run 10g of 2026-12-13: 125 offers, one every 2 s): it is offered the job when a newer room says the
//! disk has room. test-pattern: [D] pure, the queue fed by hand.

use super::*;

// [D] pure: a disk at its floor holds the job off the runner, with the numbers, and a newer room with more free space
// lets it on, and only that
#[test]
fn a_runner_whose_disk_is_at_its_floor_is_offered_nothing_until_a_room_says_it_has_room() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            // 10 GiB free under a floor of 20 GiB
            set_disk("r1", 10 * 1024, 20 * 1024);
            read_room(&q, "r1", 8001, false, 100);
            ready(&q, "r1", 8001, &[], &[], 100);
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            for now in 101..106 {
                ready(&q, "r1", 8001, &[], &[], now);
                assert_eq!(
                    placed(&q, now),
                    None,
                    "{now}: no offer while the disk is at the floor"
                );
            }
            let why = q.row_on_owner("x1").unwrap().waiting.unwrap_or_default();
            assert!(why.contains("floor of 20.0 GB"), "{why}");
            assert!(why.contains("10.0 GB free"), "{why}");
            // the disk frees up: the next room says so, and the job goes
            set_disk("r1", 100 * 1024, 20 * 1024);
            read_room(&q, "r1", 8001, false, 106);
            ready(&q, "r1", 8001, &[], &[], 106);
            assert_eq!(placed(&q, 106).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure: a job that its runner stopped for a full disk goes again when what it had written fits over the floor, not at
// the first free byte, and its wait says the numbers; the runner gets no strike
#[test]
fn a_job_stopped_for_a_full_disk_goes_again_when_its_need_fits() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            set_disk("r1", 60 * 1024, 20 * 1024);
            ready(&q, "r1", 8001, &[], &[], 100);
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"));
            let r = current(&q, "x1");
            admitted(&q, "r1", &r, 256, 101);
            started(&q, "r1", &r, 101);
            let disk_full = forseti::disk::hold::Full {
                free_mib: 19 * 1024,
                stop_mib: 20 * 1024,
                wrote_mib: 12 * 1024,
            };
            let result = json!({ "verdict": { "Infra": "disk" }, "disk_full": disk_full });
            set_disk("r1", 25 * 1024, 20 * 1024);
            frame(&q, "r1", Frame::Finished { r, result }, 102);
            for now in 103..106 {
                ready(&q, "r1", 8001, &[], &[], now);
                assert_eq!(placed(&q, now), None, "{now}: 5 GB over the floor");
            }
            let why = q.row_on_owner("x1").unwrap().waiting.unwrap_or_default();
            assert!(why.contains("25.0 GB free"), "{why}");
            assert!(
                why.contains("needs 12.0 GB over the floor of 20.0 GB"),
                "{why}"
            );
            assert_eq!(q.runner_on_owner("r1").unwrap().strikes, 0);
            set_disk("r1", 32 * 1024, 20 * 1024);
            ready(&q, "r1", 8001, &[], &[], 106);
            assert_eq!(placed(&q, 106).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure: a job that the runner refused for disk (its need with what admitted jobs reserve) is not offered again until a
// room says the disk covers that need, though the hub's own count of the job's need fits
#[test]
fn a_disk_refusal_keeps_the_job_off_until_a_room_covers_what_the_runner_said() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            set_disk("r1", 60 * 1024, 20 * 1024);
            read_room(&q, "r1", 8001, false, 100);
            ready(&q, "r1", 8001, &[], &[], 100);
            q.submit_on_owner(job("x1", Priority::P3, 64), 100);
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"));
            let r = current(&q, "x1");
            // the runner: 60 GiB free, but the jobs it admitted reserve 30 GiB of it and this job needs 15 GiB more
            frame(
                &q,
                "r1",
                Frame::Refuse {
                    r,
                    why: "disk".into(),
                    reason: Some(forseti::WaitReason::DiskNeed {
                        free_mib: 60 * 1024,
                        need_mib: 15 * 1024,
                        reserved_mib: 30 * 1024,
                        stop_mib: 20 * 1024,
                    }),
                },
                101,
            );
            for now in 101..106 {
                ready(&q, "r1", 8001, &[], &[], now);
                assert_eq!(
                    placed(&q, now),
                    None,
                    "{now}: no offer while the need is not covered"
                );
            }
            let why = q.row_on_owner("x1").unwrap().waiting.unwrap_or_default();
            assert!(why.contains("reserved by jobs admitted before it"), "{why}");
            // a newer state: 90 GiB free covers 45 GiB above the 20 GiB floor
            set_disk("r1", 90 * 1024, 20 * 1024);
            ready(&q, "r1", 8001, &[], &[], 106);
            assert_eq!(placed(&q, 106).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}
