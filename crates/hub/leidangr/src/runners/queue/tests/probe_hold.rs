//! A runner that refuses a job for its full probe slots is not offered that job again at every tick (the job-sizing
//! design, §5.4). test-pattern: [D] pure, the queue fed by hand.

use super::*;

/// Job x1 offered to r1, which refuses it for its full probe slots; the offer is not made again at the ticks after.
fn probe_refused(q: &Queue) {
    q.submit_on_owner(job("x1", Priority::P3, 64), 100);
    assert_eq!(placed(q, 100).as_deref(), Some("r1"));
    let r = current(q, "x1");
    frame(
        q,
        "r1",
        Frame::Refuse {
            r,
            why: "Probe { key: k }".into(),
            reason: Some(forseti::WaitReason::Probe { key: "k".into() }),
        },
        101,
    );
    for now in 101..106 {
        ready(q, "r1", 8000, &[], &[], now);
        assert_eq!(
            placed(q, now),
            None,
            "{now}: no offer while its probes are full"
        );
    }
}

// [D] pure: a runner that refuses a job for its full probe slots (`Probe { key }`) is not offered that job at every
// tick: the job waits for the runner's probe count to change; a new link (`hello-ok`) may change it, so it is offered
// again then
#[test]
fn a_probe_refusal_holds_the_job_off_the_runner_until_its_link_is_new() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            probe_refused(&q);
            hello(&q, "r1", true, 106);
            ready(&q, "r1", 8000, &[], &[], 106);
            assert_eq!(
                placed(&q, 106).as_deref(),
                Some("r1"),
                "offered again after a new link"
            );
        })
    })
    .unwrap();
}

// [D] pure: the same wait ends when an attempt finishes on that runner (a probe may have ended there), and not before
#[test]
fn a_probe_refusal_holds_the_job_off_the_runner_until_an_attempt_there_finishes() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.submit_on_owner(job("x2", Priority::P3, 64), 99);
            q.tick(99);
            probe_refused(&q);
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

// [D] pure: a job the runner held off for its probes still shows the reason it waits
#[test]
fn a_held_probe_job_says_why_it_waits() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            probe_refused(&q);
            let why = q.row_on_owner("x1").unwrap().waiting.unwrap_or_default();
            assert!(why.contains("no measured cold run"), "{why}");
        })
    })
    .unwrap();
}
