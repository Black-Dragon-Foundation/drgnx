//! The recording of what each attempt did on its machine's disk (`rq_disk`): it decides nothing, and an attempt whose
//! result never comes leaves a row that says so. test-pattern: [D] pure, the queue fed by hand.

use super::busy_hold::{of_project, offered_beside};
use super::*;
use forseti::disk_learn::{self, Rule, Run, Would};

/// The recorded runs on r1.
async fn runs(q: &Queue) -> Vec<Run> {
    q.disk_runs(0)
        .await
        .unwrap()
        .remove("r1")
        .unwrap_or_default()
}

/// The attempt of job ID on r1 is admitted and starts at NOW.
fn starts(q: &Queue, id: &str, now: u64) {
    let r = current(q, id);
    admitted(q, "r1", &r, 256, now);
    started(q, "r1", &r, now);
}

/// TEST with a queue that has runner r1 and job x1 offered to it, beside a running job for each of HOLDERS.
fn with_x1<F: Future<Output = ()>>(
    holders: &'static [(&'static str, &'static str)],
    test: impl FnOnce(TestQueue) -> F,
) {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            offered_beside(&q, holders, true);
            test(q).await;
        })
    })
    .unwrap();
}

// [D] the rule says "wait" for a fourth disk job, and the job runs all the same: the shadow has no way to the start
#[test]
fn a_job_starts_when_the_shadow_says_wait() {
    with_x1(
        &[("x2", "p2"), ("x3", "p3"), ("x4", "p4")],
        |q| async move {
            starts(&q, "x1", 102);
            let runs = runs(&q).await;
            let rule = Rule::default();
            let shadows = disk_learn::shadows(&runs, &disk_learn::looks(&runs, &rule), &rule);
            let x1 = shadows.iter().find(|s| s.job == "x1").unwrap();
            assert_eq!(
                x1.would,
                Would::Full {
                    running: 3,
                    limit: 3
                }
            );
            let phase = q.core(|st| st.store.phase("x1"));
            assert!(matches!(phase, Some(Phase::Running { .. })), "{phase:?}");
        },
    );
}

// [D] the runner's minutes and its read and written MiB are in the row, and its end is the command's
#[test]
fn a_result_gives_the_row_its_facts() {
    with_x1(&[], |q| async move {
        starts(&q, "x1", 102);
        let r = current(&q, "x1");
        let result = json!({
            "verdict": "Pass", "wall_s": 20.0, "io_mib": 1500, "written_mib": 400,
            "disk_minutes": [[120, 18_000, 9_000, 1100, 400, 1600, 0, 0]],
        });
        finished(&q, &r, result);
        let runs = runs(&q).await;
        assert_eq!(runs.len(), 1);
        assert_eq!((runs[0].started, runs[0].ended), (102, Some(122)));
        assert_eq!(runs[0].io_mib, Some((1100, 400)));
        let minutes = runs[0].minutes.as_ref().unwrap();
        assert_eq!((minutes[0].wait_ms, minutes[0].machine_mib), (9_000, 1600));
        assert!(runs[0].has_facts() && !runs[0].by_hand);
    });
}

// [D] a runner of an older version sends no minutes: the row has its times and says that the facts are missing
#[test]
fn a_result_of_an_older_runner_leaves_the_facts_missing() {
    with_x1(&[], |q| async move {
        starts(&q, "x1", 102);
        let r = current(&q, "x1");
        finished(
            &q,
            &r,
            json!({"verdict": "Pass", "wall_s": 20.0, "io_mib": 1500}),
        );
        let runs = runs(&q).await;
        assert_eq!(runs[0].ended, Some(122));
        assert_eq!((&runs[0].io_mib, &runs[0].minutes), (&None, &None));
        assert!(!runs[0].has_facts());
    });
}

// [D] an attempt that is lost with its runner has a row with its times, never a gap
#[test]
fn a_lost_attempt_leaves_a_row_with_facts_missing() {
    with_x1(&[], |q| async move {
        starts(&q, "x1", 102);
        lost(&q, "r1", 110);
        assert_eq!(runs(&q).await[0].ended, None, "its grace runs");
        q.tick(800);
        let runs = runs(&q).await;
        assert_eq!((runs[0].started, runs[0].ended), (102, Some(800)));
        assert!(!runs[0].has_facts());
    });
}

// [D] an offer that the runner never started has no row
#[test]
fn an_offer_that_never_started_has_no_row() {
    with_x1(&[], |q| async move {
        lost(&q, "r1", 110);
        q.tick(800);
        assert!(runs(&q).await.is_empty());
    });
}

// [D] a job that the user paused while it waited is marked: its time in the queue was not the disk's
#[test]
fn a_pause_while_the_job_waited_marks_its_row() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            q.submit_on_owner(of_project("x1", "p1"), 90);
            q.pause_on_owner("x1", "you", 91).unwrap();
            q.resume_on_owner("x1", 95).unwrap();
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"));
            starts(&q, "x1", 102);
            let r = current(&q, "x1");
            finished(&q, &r, json!({"verdict": "Pass", "disk_minutes": []}));
            assert!(runs(&q).await[0].by_hand);
        })
    })
    .unwrap();
}
