//! The hub's side of the runner's disk policy (runner disk spec §6.2): it sends the resolved policy when a runner's
//! report names another one, and the user's `reclaim` is planned by the runner, never here.
//!
//! test-pattern: [D] pure: a queue fed by hand (`test_queue`), a runner whose control channel the test reads
//! (`add_heard`), frames as a runner would send them.

use super::disk_pins::frames_heard;
use super::*;
use forseti::disk::DiskReport;
use forseti::disk::policy::DiskPolicy;
use std::sync::atomic::{AtomicU64, Ordering};

const GB: u64 = 1 << 30;

/// The hub's source: a policy whose stop floor is `gen` GiB and whose hash says so.
fn source(generation: Arc<AtomicU64>) -> crate::runners::disk::PolicyFn {
    Arc::new(move |_machine, total, _profile| {
        let n = generation.load(Ordering::SeqCst);
        DiskPolicy {
            stop_floor: n * GB,
            total,
            hash: format!("h{n}"),
            ..Default::default()
        }
    })
}

/// A report of `r1`'s disk of 1000 GiB, which keeps the policy of hash HASH.
fn report(round: u64, hash: &str) -> DiskReport {
    DiskReport {
        free: 500 * GB,
        total: 1000 * GB,
        round,
        policy_hash: hash.into(),
        profile: Some(forseti::Profile::Dedicated),
        ..Default::default()
    }
}

/// [D] pure (links fed by hand; spec §6.2): a runner whose report names no policy hears the hub's, and again when the
/// hub's changes; one that keeps the hub's current policy hears nothing
#[test]
fn the_policy_is_sent_at_hello_and_on_change() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let generation = Arc::new(AtomicU64::new(1));
            q.set_disk_policy_on_owner(source(generation.clone()));
            // the first report of the runner (at hello): it keeps no policy yet
            frame(&q, "r1", Frame::Disk(Box::new(report(1, ""))), 101);
            let first = frames_heard(&q, "r1", &mut heard, 1, "disk-policy").await;
            assert_eq!(first.len(), 1, "{first:?}");
            assert_eq!(first[0]["hash"], "h1");
            assert_eq!(first[0]["policy"]["total"], 1000 * GB);
            assert_eq!(first[0]["policy"]["stop_floor"], GB);
            // it keeps it now: nothing more is sent
            frame(&q, "r1", Frame::Disk(Box::new(report(2, "h1"))), 102);
            let none = frames_heard(&q, "r1", &mut heard, 2, "disk-policy").await;
            assert!(none.is_empty(), "{none:?}");
            // the settings changed: the next report names the old hash and hears the new policy
            generation.store(2, Ordering::SeqCst);
            frame(&q, "r1", Frame::Disk(Box::new(report(3, "h1"))), 103);
            let changed = frames_heard(&q, "r1", &mut heard, 3, "disk-policy").await;
            assert_eq!(changed.len(), 1, "{changed:?}");
            assert_eq!(changed[0]["hash"], "h2");
        })
    })
    .unwrap();
}

/// [D] pure (spec §6.2): a `reclaim` is asked of the runner (`reclaim` frame, no `evict` of the hub's), and the plan the
/// runner answers (`reclaimed`) is what the call gets
#[test]
fn reclaim_is_planned_by_the_runner() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            frame(&q, "r1", Frame::Disk(Box::new(report(1, ""))), 101);
            let rx = q.disk_reclaim_on_owner("r1", true).unwrap();
            let asked = frames_heard(&q, "r1", &mut heard, 1, "reclaim").await;
            assert_eq!(asked.len(), 1, "{asked:?}");
            assert_eq!(asked[0]["dry_run"], true);
            let evicts = frames_heard(&q, "r1", &mut heard, 2, "evict").await;
            assert!(evicts.is_empty(), "the hub ordered a removal: {evicts:?}");
            let plan = vec![forseti::disk::plan::Evict {
                id: "build:old".into(),
                step: 6,
                why: forseti::disk::plan::Why::Age,
                score: None,
                rule: "disk.kinds.build-dir.max-age".into(),
            }];
            frame(
                &q,
                "r1",
                Frame::Reclaimed {
                    order: asked[0]["order"].as_u64().unwrap(),
                    plan: plan.clone(),
                },
                102,
            );
            let got = crate::clock::timeout(Duration::from_secs(5), rx).await;
            assert_eq!(got.ok().and_then(Result::ok), Some(plan));
        })
    })
    .unwrap();
}

/// [D] pure (no clock decides a result): a runner that has not answered a `reclaim` when the wait ends is only waited for
/// no longer: the answer is the timeout kind, not "unavailable" (that is for a link that ended), and a plan that comes
/// before the end is the answer
#[test]
fn a_reclaim_wait_that_runs_out_is_a_timeout_not_a_verdict_on_the_runner() {
    use super::super::asks::reclaim_answer;
    // a wait of no length ends at its first look: no clock decides how long the runner had
    let none = Duration::ZERO;
    let some = Duration::from_secs(30);
    saman::block_on_current(async move {
        // the sender stays: the runner is still there, and has not answered
        let (tx, rx) = tokio::sync::oneshot::channel();
        let late = reclaim_answer("r1", rx, none).await.unwrap_err();
        assert_eq!(late.kind(), villa::Kind::Timeout, "{late:?}");
        drop(tx);
        // a link that ended before the answer is the runner's absence
        let (tx, rx) = tokio::sync::oneshot::channel::<Vec<forseti::disk::plan::Evict>>();
        drop(tx);
        let gone = reclaim_answer("r1", rx, some).await.unwrap_err();
        assert_eq!(gone.kind(), villa::Kind::Unavailable, "{gone:?}");
        // a plan that is there is the answer, even when the wait is of no length
        let (tx, rx) = tokio::sync::oneshot::channel();
        tx.send(Vec::new()).unwrap();
        let plan = reclaim_answer("r1", rx, none).await.unwrap();
        assert!(plan.is_empty());
    });
}

/// [D] pure (spec §5.5): a job that waits for disk space says which step of the pass is freeing it and how much; before
/// a pass runs, it says only that the disk is below its floor
#[test]
fn the_wait_text_names_the_step() {
    use crate::runners::queue::wait_text;
    use forseti::WaitReason;
    let idle = wait_text(&WaitReason::DiskLow {
        step: 0,
        freeing: 0,
        quota_holder: None,
    });
    assert_eq!(idle, "the disk is below its floor");
    let busy = wait_text(&WaitReason::DiskLow {
        step: 1,
        freeing: 12_500_000_000,
        quota_holder: None,
    });
    assert!(busy.contains("below its floor"), "{busy}");
    assert!(busy.contains("step 1"), "{busy}");
    assert!(busy.contains("12.5 GB"), "{busy}");
    // a quota that nothing may be removed for names its biggest holder (the proof run 10g: 109 GB of a dead key)
    let held = wait_text(&WaitReason::DiskLow {
        step: 0,
        freeing: 0,
        quota_holder: Some(forseti::disk::plan::Holder {
            id: "output:pool/p/private/author/x/target/o1".into(),
            bytes: 109_000_000_000,
            by: forseti::disk::plan::HeldBy::NewestOfStage,
        }),
    });
    assert!(held.contains("quota is not met"), "{held}");
    // the true reason, not a guess between a job and a pin
    assert!(held.contains("newest folder of its stage"), "{held}");
    assert!(!held.contains("held by a job or a pin"), "{held}");
    assert!(
        held.contains("output:pool/p/private/author/x/target/o1"),
        "{held}"
    );
    assert!(held.contains("109.0 GB"), "{held}");
}
