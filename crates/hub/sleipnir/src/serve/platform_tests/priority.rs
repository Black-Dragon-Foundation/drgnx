//! test-pattern: pure (D): `serve` against the fake platform on a manual clock; the memory figures, the swap and the hub's
//! frames are values the test gives. The priority room (docs/specs/drgnx/2026-12-20-priority-room-design.md): an urgent
//! head that waits on a full machine gets room from a running job of a lower priority, slowed, then frozen; the head
//! starts; the frozen job thaws when the head is gone.

use super::act::{on_clock, running_j1, window};
use super::*;
use crate::linux::jobexec::Control;
use forseti::control::RoomHead;
use jord::linux::probe::JobRead;

/// The head that waits: an urgent job of 12 000 MiB.
fn urgent_head() -> Option<RoomHead> {
    Some(RoomHead {
        prio: forseti::Priority::P1,
        need_mib: 12_000,
    })
}

/// [D] (the priority-room design, 8) A full shared machine, away, with swap, runs `j1` (P3, 8000 MiB). The hub says an
/// urgent head of 12 000 MiB waits: one window slows `j1`, the next freezes it for the head (its record and the `froze`
/// frame say so), the room the freeze made lets the head be pulled and start, and when no head waits any more `j1` thaws.
#[test]
fn an_urgent_head_on_a_full_machine_freezes_starts_and_thaws() {
    saman::entry(|b| {
        let clock = on_clock();
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _, dir) = running_j1(b, d.path(), MachineRole::Shared, false, true);
        set_avail(&calls, 10_000);
        {
            let mut c = saman::lock(&calls);
            // the freeze's reclaim truly frees part of `j1`'s memory: the room sees the rise and keeps its freeze
            // (choice A: a freeze that frees nothing thaws one window later)
            c.reclaim_frees_mib = 1000;
            // keyed by the attempt's run id, as the platform reads its slice
            c.job_reads.insert(
                "j1_1".into(),
                JobRead {
                    need_mib: 8000,
                    current_mib: 8000,
                    peak_mib: 8000,
                    ..JobRead::default()
                },
            );
        }
        window(b, (&mut s, &out), &clock, &calls, |_| {});
        s.handle(
            b,
            Frame::JobWaiting {
                yes: true,
                head: urgent_head(),
                disk_mib: None,
            },
        );
        let mut told = out.take();
        told.extend(window(b, (&mut s, &out), &clock, &calls, |_| {}));
        assert!(s.slowed("j1"), "the first window slows the lower job");
        told.extend(window(b, (&mut s, &out), &clock, &calls, |_| {}));
        assert_eq!(saman::lock(&calls).paused, vec!["j1_1".to_string()]);
        let rec = Control::read(b, &dir);
        assert_eq!(rec.for_prio, Some(forseti::Priority::P1), "{rec:?}");
        assert!(
            told.iter().any(|f| matches!(
                f,
                Frame::Froze { r, for_prio: Some(forseti::Priority::P1), .. } if *r == jr()
            )),
            "{told:?}"
        );
        assert!(
            saman::lock(&calls).killed.is_empty(),
            "priority never kills"
        );
        // the rest of `j1`'s memory left: the head fits, and the runner pulls it
        set_avail(&calls, 20_000);
        let told = window(b, (&mut s, &out), &clock, &calls, |_| {});
        assert!(
            told.iter().any(|f| matches!(f, Frame::Pull { .. })),
            "{told:?}"
        );
        let head = JobRef {
            job: "j2".into(),
            attempt: 1,
            nonce: hofr::Nonce([2; 16]),
        };
        s.handle(
            b,
            Frame::Job {
                r: head.clone(),
                spec: Box::new(super::super::tests_spec()),
                priority: forseti::Priority::P1,
                expected: None,
                input_key: String::new(),
                head: None,
                est: forseti::estimate::KeyEstimate {
                    mem_p95_mib: Some(12_000),
                    ..Default::default()
                },
            },
        );
        assert!(
            out.take()
                .iter()
                .any(|f| matches!(f, Frame::Admit { r, .. } if *r == head)),
            "the head starts"
        );
        // no head waits any more: the job frozen for it thaws
        s.handle(
            b,
            Frame::JobWaiting {
                yes: false,
                head: None,
                disk_mib: None,
            },
        );
        window(b, (&mut s, &out), &clock, &calls, |_| {});
        assert_eq!(saman::lock(&calls).unpaused, vec!["j1_1".to_string()]);
    })
    .unwrap();
}
