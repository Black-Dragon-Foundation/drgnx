//! A runner that refuses a job for a reason that does not end by itself (its light-only mode: `Class::Never`) is not
//! offered that job again at every tick, and `jobs why` names the real reason. test-pattern: [D] pure, the queue fed by
//! hand.

use super::late_cancel::trusted;
use super::*;

/// Job x1 offered to r1, which refuses it with REASON; the ticks after make no offer.
fn refused(q: &Queue, reason: forseti::WaitReason) {
    q.submit_on_owner(job("x1", Priority::P3, 64), 100);
    assert_eq!(placed(q, 100).as_deref(), Some("r1"));
    let r = current(q, "x1");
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
        assert_eq!(placed(q, now), None, "{now}: no offer after the refusal");
    }
}

// [D] pure: a light-only refusal gives no second offer to that runner until its state changes; a new link is one
#[test]
fn a_light_only_refusal_gives_no_second_offer_until_the_runners_link_is_new() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            refused(&q, forseti::WaitReason::LightOnly);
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

// [D] pure: the job says the real reason, not a send mode
#[test]
fn a_held_light_only_job_says_the_machine_takes_light_jobs_only() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            refused(&q, forseti::WaitReason::LightOnly);
            let why = q.row_on_owner("x1").unwrap().waiting.unwrap_or_default();
            assert!(why.contains("light jobs only"), "{why}");
        })
    })
    .unwrap();
}

// [D] pure: a public project's job whose commit the origin lacks waits by that word, with this machine's slot taken
#[test]
fn a_job_whose_commit_is_not_pushed_says_so_of_a_shared_runner() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            q.adopt_on_owner("xbusy", Priority::P1, 100);
            add(&q, "r1", 600);
            trusted(&q, "r1", Some(RunnerTrust::Shared));
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let mut inputs = frozen("K", 0);
            inputs.visibility = sync::Visibility::Public;
            inputs.not_on_origin = 1;
            inputs.manifest.clear();
            let mut s = job("x1", Priority::P3, 64);
            s.inputs = Some(inputs);
            q.submit_on_owner(s, 100);
            for now in 100..103 {
                q.tick(now);
                let why = q.row_on_owner("x1").unwrap().waiting.unwrap_or_default();
                let said = "r1: 1 commit not on origin; runner r1 is shared";
                assert!(why.contains(said), "{now}: {why}");
            }
        })
    })
    .unwrap();
}

// [D] pure: the text of a pin names the machine it is fixed to
#[test]
fn a_pin_says_the_machine_it_is_fixed_to() {
    let text = wait_text(&forseti::WaitReason::Pinned("local".into()));
    assert!(text.contains("fixed to local"), "{text}");
}
