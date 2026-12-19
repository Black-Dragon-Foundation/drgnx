//! A runner that refuses a job because its threads, slot family, island, output folder or admission are busy is offered
//! nothing for that job before something there can have changed (the concurrency audit, C3). test-pattern: [D] pure,
//! the queue fed by hand.

use super::*;

/// The refusals whose end is an attempt finishing on the runner: it sends no room with them.
fn busy_reasons() -> Vec<forseti::WaitReason> {
    vec![
        forseti::WaitReason::Threads,
        forseti::WaitReason::IslandBusy,
        forseti::WaitReason::State {
            dir: "/slots/0".into(),
            holder: forseti::JobId("x2".into()),
        },
        forseti::WaitReason::OutputBusy {
            output: "build".into(),
        },
        forseti::WaitReason::Busy,
    ]
}

/// Job x1 offered to r1, which refuses it with REASON and sends nothing else: each tick and `ready` after makes no offer.
fn busy_refused(q: &Queue, reason: &forseti::WaitReason) {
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
    for now in 101..106 {
        ready(q, "r1", 8000, &[], &[], now);
        assert_eq!(
            placed(q, now),
            None,
            "{reason:?} at {now}: an offer again with nothing changed there"
        );
    }
}

// [D] pure: the job is offered to that runner again when an attempt finishes there, and not before
#[test]
fn a_busy_refusal_holds_the_job_off_the_runner_until_an_attempt_there_finishes() {
    for reason in busy_reasons() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let dir = tempfile::tempdir().unwrap();
                let (q, _rx) = test_queue(b, dir.path(), None, true);
                add(&q, "r1", 600);
                hello(&q, "r1", true, 100);
                ready(&q, "r1", 8000, &[], &[], 100);
                q.submit_on_owner(job("x2", Priority::P3, 64), 99);
                q.tick(99);
                busy_refused(&q, &reason);
                finished_on(&q, "r1", "x2", "Pass", 106);
                ready(&q, "r1", 8000, &[], &[], 107);
                assert_eq!(
                    placed(&q, 107).as_deref(),
                    Some("r1"),
                    "{reason:?}: offered again after a finish there"
                );
            })
        })
        .unwrap();
    }
}

// [D] pure: a core more free on the runner (a program that is not ours ended: no attempt of ours finished) ends the hold
#[test]
fn a_busy_refusal_ends_when_the_runner_reads_a_core_more_free() {
    for reason in busy_reasons() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let dir = tempfile::tempdir().unwrap();
                let (q, _rx) = test_queue(b, dir.path(), None, true);
                add(&q, "r1", 600);
                hello(&q, "r1", true, 100);
                ready(&q, "r1", 8000, &[], &[], 100);
                busy_refused(&q, &reason);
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

// [D] pure: a new link ends the hold, as for a probe refusal
#[test]
fn a_busy_refusal_ends_with_a_new_link() {
    for reason in busy_reasons() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let dir = tempfile::tempdir().unwrap();
                let (q, _rx) = test_queue(b, dir.path(), None, true);
                add(&q, "r1", 600);
                hello(&q, "r1", true, 100);
                ready(&q, "r1", 8000, &[], &[], 100);
                busy_refused(&q, &reason);
                hello(&q, "r1", true, 106);
                ready(&q, "r1", 8000, &[], &[], 106);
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
