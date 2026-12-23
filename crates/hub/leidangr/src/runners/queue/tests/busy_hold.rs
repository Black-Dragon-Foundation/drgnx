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
    // the runner pulls (a job that ran before it may have used up the pull of its hello)
    pull_now(q, "r1", 100);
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
                // the controller held (a core was short) and fills again: the state goes from hold to fill
                read_room(&q, "r1", 8000, true, 106);
                read_room(&q, "r1", 8000, false, 107);
                assert_eq!(
                    placed(&q, 107).as_deref(),
                    Some("r1"),
                    "{reason:?}: offered again after a core came free: {:?}",
                    q.row_on_owner("x1").unwrap().waiting
                );
            })
        })
        .unwrap();
    }
}

/// The register id of the pool folder oN.
fn pool_folder(n: u32) -> String {
    format!("output:p/private/author/t/target/o{n}")
}

/// The refusal of a job that waits for the merge or the walk of folder o1.
fn waits_for_o1() -> forseti::WaitReason {
    forseti::WaitReason::MergeWaiting {
        output: "target".into(),
        folders: vec![pool_folder(1)],
    }
}

/// The runner says that the folders oNS can be used.
fn outputs_free(q: &Queue, ns: &[u32], now: u64) {
    let folders = ns.iter().map(|n| pool_folder(*n)).collect();
    frame(q, "r1", Frame::OutputsFree { folders }, now);
}

// [D] pure (the settle scheduler, rule 1): the hub's hold of a job for a merge is the demand it tells the runner: per
// folder the hold names, the highest priority of the jobs that wait, the most dependents and how many wait; the settle's
// end gives the jobs back, and the demand is empty again
#[test]
fn a_merge_waiting_hold_is_the_runners_demand() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            busy_refused(&q, &waits_for_o1());
            assert_eq!(
                q.demand_on_owner("r1"),
                vec![forseti::settle::Demand {
                    folder: pool_folder(1),
                    priority: Priority::P3,
                    dependents: 0,
                    waiting: 1,
                }]
            );
            outputs_free(&q, &[1], 106);
            assert!(
                q.demand_on_owner("r1").is_empty(),
                "the settle's end gave the job back"
            );
        })
    })
    .unwrap();
}

// [D] pure (desktop, 2026-12-21: a `nextest` job waits for its share's folder, which settles or merges after build's
// result went, so build's `finished` came before the folder was free): the runner's `outputs-free` that names the folder
// gives the job back to it, with no attempt finished there and no timer
#[test]
fn a_merge_refusal_ends_when_the_runner_says_its_folder_is_free() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            busy_refused(&q, &waits_for_o1());
            // the runner pulls again after its refusal (the `job` answered its pull): the hold stands
            pull_now(&q, "r1", 106);
            assert_eq!(placed(&q, 106), None, "a pull alone ends no hold");
            outputs_free(&q, &[1], 106);
            ready(&q, "r1", 8000, &[], &[], 107);
            assert_eq!(
                placed(&q, 107).as_deref(),
                Some("r1"),
                "offered again after the folder came free"
            );
        })
    })
    .unwrap();
}

// [D] pure (desktop, 2026-12-21 and 22: 1,771 `merge-waiting` refusals for 360 jobs): each offer of a job that waits for a
// folder costs a checkout, so only the event that names its folder gives it back: not the folder of another job, and not an
// attempt that finishes there
#[test]
fn a_merge_refusal_ends_only_with_the_folder_it_names() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.submit_on_owner(job("x2", Priority::P3, 64), 99);
            q.tick(99);
            busy_refused(&q, &waits_for_o1());
            // the runner pulls before each look, so only the hold keeps the job from it
            outputs_free(&q, &[2], 106);
            pull_now(&q, "r1", 107);
            assert_eq!(placed(&q, 107), None, "another folder came free");
            finished_on(&q, "r1", "x2", "Pass", 108);
            pull_now(&q, "r1", 109);
            assert_eq!(placed(&q, 109), None, "an attempt finished there");
            outputs_free(&q, &[2, 1], 110);
            pull_now(&q, "r1", 111);
            assert_eq!(placed(&q, 111).as_deref(), Some("r1"), "its folder is free");
        })
    })
    .unwrap();
}

// [D] pure: a runner that held and fills again has more room, and the folder of a merge refusal is no freer for it: the job
// is not offered again
#[test]
fn a_merge_refusal_stays_when_the_runner_fills_again() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            busy_refused(&q, &waits_for_o1());
            read_room(&q, "r1", 8000, true, 106);
            read_room(&q, "r1", 8000, false, 107);
            assert_eq!(placed(&q, 107), None, "its folder still merges");
            outputs_free(&q, &[1], 108);
            pull_now(&q, "r1", 109);
            assert_eq!(placed(&q, 109).as_deref(), Some("r1"), "its folder is free");
        })
    })
    .unwrap();
}

// [D] pure: a refusal for a pool whose every folder a job holds names no folder: a folder that comes free ends it not, and
// the runner's word that no attempt is left there (`outputs-free` with no folder) does, as an attempt's end does
#[test]
fn an_output_busy_refusal_ends_when_nothing_holds_a_folder_there() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            busy_refused(
                &q,
                &forseti::WaitReason::OutputBusy {
                    output: "target".into(),
                },
            );
            outputs_free(&q, &[2], 106);
            pull_now(&q, "r1", 107);
            assert_eq!(placed(&q, 107), None, "a folder of other jobs came free");
            outputs_free(&q, &[], 108);
            pull_now(&q, "r1", 109);
            assert_eq!(
                placed(&q, 109).as_deref(),
                Some("r1"),
                "nothing holds a folder"
            );
        })
    })
    .unwrap();
}

// [D] pure: a job held for its share's folder stops at once when the user stops it, and the settle's end offers it to no
// runner
#[test]
fn a_job_that_waits_for_a_merge_stops_and_is_not_offered_again() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            busy_refused(&q, &waits_for_o1());
            q.stop_on_owner("x1", "test", 106).unwrap();
            let job = q.job("x1").await.unwrap().expect("the job is in the store");
            assert!(
                matches!(
                    job.phase.ended().map(|e| &e.how),
                    Some(crate::runners::job::How::Cancelled(_))
                ),
                "the stop ends the waiting job: {:?}",
                job.phase
            );
            outputs_free(&q, &[1], 107);
            ready(&q, "r1", 8000, &[], &[], 108);
            q.tick(108);
            assert_eq!(
                q.row_on_owner("x1").and_then(|r| r.machine),
                None,
                "a stopped job is offered to no runner"
            );
        })
    })
    .unwrap();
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

// [D] pure (standard rule 5; manager 2026-12-22: no stale mirror) `jobs why` of a job that waits for a merge says the
// runner's settle decision for the folder it waits for, from the runner's last `settle` frame; a frame replaces the
// copy whole, and the link's loss drops it, so no decision of a gone link is said
#[test]
fn jobs_why_says_the_settle_decision_of_the_folder_a_job_waits_for() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let folder = "output:p/private/author/t/target/o1".to_string();
            busy_refused(
                &q,
                &forseti::WaitReason::MergeWaiting {
                    output: "target".into(),
                    folders: vec![folder.clone()],
                },
            );
            let why = |words: &str| forseti::settle::Why {
                folder: folder.clone(),
                action: "wait".into(),
                reason: "pressure".into(),
                words: words.into(),
            };
            frame(
                &q,
                "r1",
                Frame::Settle {
                    folders: vec![why("first words")],
                },
                106,
            );
            frame(
                &q,
                "r1",
                Frame::Settle {
                    folders: vec![why("IO full 61.0 % reached its target")],
                },
                106,
            );
            let text = |steps: Vec<runstav::methods::runners::WhyStep>| {
                steps
                    .into_iter()
                    .map(|s| s.text)
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            let said = text(q.why("x1").await.unwrap());
            assert!(said.contains("IO full 61.0 % reached its target"), "{said}");
            assert!(
                !said.contains("first words"),
                "the frame replaces the copy whole: {said}"
            );
            lost(&q, "r1", 107);
            let said = text(q.why("x1").await.unwrap());
            assert!(
                !said.contains("IO full"),
                "the link's loss drops the copy: {said}"
            );
        })
    })
    .unwrap();
}
