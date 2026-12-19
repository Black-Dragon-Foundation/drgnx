//! An offer that a runner refused with a wait is not sent again until something on that runner can have changed: an
//! attempt that finished there, a core more free in its `ready`, a newer room, or a new link. This holds for every
//! reason it names, not only for the ones that have a hold of their own (the proof run ipf12: one job's `jobs why` held
//! the entry "its runner could not take it now" many times with "waited 0 s": offer, refusal, requeue, offer again, at
//! the speed of the link). test-pattern: [D] pure, the queue fed by hand.

use super::*;

/// The refusals that no other hold of the queue keeps: the runner sends no room (or, for the room ones, not yet) with them.
fn reasons() -> Vec<forseti::WaitReason> {
    vec![
        forseti::WaitReason::DrainWaits,
        forseti::WaitReason::DiskReadOnly,
        forseti::WaitReason::DiskAlloc,
        forseti::WaitReason::HeadProtection(forseti::JobId("x9".into())),
        forseti::WaitReason::LadderStop,
        forseti::WaitReason::NoRoom {
            need_mib: 22528,
            free_mib: 100,
        },
    ]
}

/// Job x1 offered to r1 (whose last room said plenty), which refuses it with REASON and, for now, says nothing else: the
/// next pass offers nothing, with the runner's room frame still to come (a forced order: the refusal is read, the pass
/// runs, and only then the room), and no `ready` after changes that.
fn refused(q: &Queue, reason: &forseti::WaitReason) {
    q.submit_on_owner(job("x1", Priority::P3, 64), 100);
    assert_eq!(placed(q, 100).as_deref(), Some("r1"));
    let r = current(q, "x1");
    frame(
        q,
        "r1",
        Frame::Refuse {
            r,
            why: format!("{reason:?}"),
            reason: Some(reason.clone()),
        },
        101,
    );
    assert_eq!(
        placed(q, 101),
        None,
        "{reason:?}: an offer again before anything changed there"
    );
    for now in 102..106 {
        ready(q, "r1", 8000, &[], &[], now);
        assert_eq!(
            placed(q, now),
            None,
            "{reason:?} at {now}: an offer again with nothing changed there"
        );
    }
}

// [D] pure: a refusal keeps the job off the runner, whatever its reason, until a core is more free there
#[test]
fn a_refused_offer_is_not_sent_again_until_the_runner_reads_a_core_more_free() {
    for reason in reasons() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let dir = tempfile::tempdir().unwrap();
                let (q, _rx) = test_queue(b, dir.path(), None, true);
                add(&q, "r1", 600);
                hello(&q, "r1", true, 100);
                ready(&q, "r1", 8000, &[], &[], 100);
                read_room(&q, "r1", 50_000, false, 100);
                refused(&q, &reason);
                let running = q.core(|st| st.attempts.held("r1"));
                frame(
                    &q,
                    "r1",
                    Frame::Ready {
                        mem_available_mib: 7000,
                        free_cpu: 9.0,
                        psi: Default::default(),
                        running,
                        slots: vec![],
                        images: vec![],
                        on_battery: false,
                        sampled_ms: 0,
                        ours_mib: 0,
                        others_mib: 0,
                        mode: forseti::ceiling::Mode::Away,
                    },
                    107,
                );
                assert_eq!(
                    placed(&q, 107).as_deref(),
                    Some("r1"),
                    "{reason:?}: offered again after a core came free"
                );
            })
        })
        .unwrap();
    }
}

// [D] pure: and a new link ends it too
#[test]
fn a_refused_offer_is_sent_again_on_a_new_link() {
    for reason in reasons() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let dir = tempfile::tempdir().unwrap();
                let (q, _rx) = test_queue(b, dir.path(), None, true);
                add(&q, "r1", 600);
                hello(&q, "r1", true, 100);
                ready(&q, "r1", 8000, &[], &[], 100);
                read_room(&q, "r1", 50_000, false, 100);
                refused(&q, &reason);
                hello(&q, "r1", true, 106);
                ready(&q, "r1", 8000, &[], &[], 106);
                read_room(&q, "r1", 50_000, false, 106);
                assert_eq!(
                    placed(&q, 106).as_deref(),
                    Some("r1"),
                    "{reason:?}: offered again after a new link"
                );
            })
        })
        .unwrap();
    }
}

// [D] pure: the why line of a job a runner sent back names the runner's reason (the proof run ipf12 could not tell which
// reason its loop of refusals had)
#[test]
fn the_why_line_of_a_refused_offer_names_the_runners_reason() {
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
                    why: "the disk is read-only".into(),
                    reason: Some(forseti::WaitReason::DiskReadOnly),
                },
                101,
            );
            assert_eq!(
                q.row_on_owner("x1").unwrap().waiting.as_deref(),
                Some("back in the queue: its runner could not take it now: disk-read-only: it waits there")
            );
        })
    })
    .unwrap();
}

/// A disk report of r1 whose filesystem is READ_ONLY or not (ROUND is the report's number).
fn disk_report(round: u64, read_only: bool) -> Frame {
    Frame::Disk(Box::new(forseti::disk::DiskReport {
        round,
        fs: vec![forseti::disk::FsReading {
            mount: "/".into(),
            read_only,
            ..Default::default()
        }],
        ..Default::default()
    }))
}

// [D] pure: a refusal for a read-only disk ends with its own event, a disk report that says writable, and not with a
// memory rise of the room (nothing there says anything of the disk)
#[test]
fn a_disk_read_only_refusal_ends_when_the_disk_is_writable_and_not_on_a_memory_rise() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 50_000, &[], &[], 100);
            read_room(&q, "r1", 50_000, false, 100);
            refused(&q, &forseti::WaitReason::DiskReadOnly);
            // more memory free there: the room lets more in, and that is no word on the disk
            read_room(&q, "r1", 60_000, false, 106);
            assert_eq!(placed(&q, 106), None, "offered again on a memory rise");
            // a report that still says read-only changes nothing
            frame(&q, "r1", disk_report(1, true), 107);
            assert_eq!(
                placed(&q, 107),
                None,
                "offered again with the disk read-only"
            );
            frame(&q, "r1", disk_report(2, false), 108);
            assert_eq!(
                placed(&q, 108).as_deref(),
                Some("r1"),
                "offered again once the disk is writable"
            );
        })
    })
    .unwrap();
}
