//! Each attempt that goes back to the queue keeps its log as `log.N`, whatever sent it back, and the next attempt's log
//! starts empty: no attempt's bytes are read as another's.
//! test-pattern: [D] pure, the queue fed by hand, real files in a temp folder.

use super::late_cancel::{rows_job, runs_on, up_heard};
use super::*;

/// Attempt R on RUNNER sends TEXT as the start of its log.
pub(super) fn logs(b: &saman::Blocking, q: &Arc<Queue>, runner: &str, r: &JobRef, text: &str) {
    let wrote = q.route().write_log(b, runner, r, 0, 1, text.as_bytes());
    assert!(matches!(wrote, Some(Ok(_))), "the log's chunk: {wrote:?}");
}

/// Attempt R on RUNNER ends with VERDICT at NOW, and the file work of it is done.
fn ends(
    b: &saman::Blocking,
    q: &Queue,
    runner: &str,
    r: &JobRef,
    verdict: &Value,
    now: u64,
) -> Vec<Outcome> {
    let f = Frame::Finished {
        r: r.clone(),
        result: json!({ "verdict": verdict }),
    };
    let out = frame(q, runner, f, now);
    q.settle(b);
    out
}

// [D] the ends that send a job back, each with its own reason in the job's record: the attempt's log and its times are
// kept under its number, and no `log` is left for the next attempt to go on in
#[test]
fn each_end_that_sends_a_job_back_keeps_its_attempts_log() {
    use forseti::classify::infra;
    let cases = [
        json!("Shed"),
        json!({ "Infra": infra::SETUP }),
        json!({ "Infra": infra::DISK }),
    ];
    let mut wrong = vec![];
    for verdict in cases {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let (q, _rx) = test_queue(b, dir.path(), None, true);
                add(&q, "r1", 600);
                hello(&q, "r1", true, 100);
                ready(&q, "r1", 8000, &[], &[], 100);
                let mut s = job("x1", Priority::P3, 64);
                s.spec.restartable = true;
                q.submit_on_owner(s, 100);
                let r = runs_on(&q, "r1", 100);
                logs(b, &q, "r1", &r, "first\n");
                ends(b, &q, "r1", &r, &verdict, 105);
                assert!(
                    q.job_on_owner("x1")
                        .is_some_and(|j| j.phase.ended().is_none()),
                    "{verdict}: the job goes back to the queue"
                );
                let at = dir.path().join("x1");
                let kept = eitri::fs::read_to_string(b, at.join("log.1")).ok();
                let left = ["log", "log.at"].map(|f| eitri::fs::present(b, at.join(f)));
                let times = eitri::fs::present(b, at.join("log.1.at"));
                if (kept.as_deref(), left, times) != (Some("first\n"), [false, false], true) {
                    wrong.push(format!(
                        "{verdict}: log.1 {kept:?}, [log, log.at] left {left:?}, log.1.at {times}"
                    ));
                }
            })
        })
        .unwrap();
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// [D] attempt 1 is shed, attempt 2 fails t1 and its runner comes back without it: the rows are read from attempt 2's bytes
// alone. The copy keeps only the bytes that it lacks, so attempt 2's behind attempt 1's would read as a pass of t1
#[test]
fn a_row_that_failed_in_a_lost_attempt_is_never_a_pass_of_the_attempt_before() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (_h1, _a1) = up_heard(&q, "r1", &[], 100);
            let mut s = rows_job();
            s.spec.restartable = true;
            q.submit_on_owner(s, 100);
            let first = runs_on(&q, "r1", 100);
            logs(b, &q, "r1", &first, "ok 1 - t1\n");
            ends(b, &q, "r1", &first, &json!("Shed"), 105);
            settle_room(&q, "r1", 8000, 110);
            let second = runs_on(&q, "r1", 110);
            assert_eq!(second.attempt, first.attempt + 1);
            logs(b, &q, "r1", &second, "not ok 1 - t1\nok 2 - t2\n");
            lost(&q, "r1", 115);
            let (_h2, _a2) = up_heard(&q, "r1", &[], 120);
            q.settle(b);
            let rows: Vec<_> = q
                .core(|st| st.rows.get("x1").map(|r| r.union()).unwrap_or_default())
                .into_iter()
                .map(|(row, r)| (row, r.verdict, r.attempt))
                .collect();
            let phase = q.core(|st| st.job("x1").map(|j| (j.attempt, j.phase)));
            assert_eq!(
                rows,
                [
                    ("t1".to_string(), "fail".to_string(), second.attempt),
                    ("t2".to_string(), "pass".to_string(), second.attempt),
                ],
                "{phase:?}"
            );
            let third = runs_on(&q, "r1", 121);
            logs(b, &q, "r1", &third, "ok 1 - t3\n");
            let out = ends(b, &q, "r1", &third, &json!("Pass"), 130);
            let [Outcome::Done { result, .. }] = &out[..] else {
                panic!("the job did not end: {out:?}");
            };
            assert_eq!(result["verdict"], "Red", "{result}");
        })
    })
    .unwrap();
}

// [D] a runner that is lost past its grace: the rows that its attempt finished are kept, so the next attempt runs the rest only
#[test]
fn the_rows_of_a_lost_attempt_are_kept_at_the_end_of_its_grace() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (_h1, _a1) = up_heard(&q, "r1", &[], 100);
            let mut s = rows_job();
            s.spec.restartable = true;
            q.submit_on_owner(s, 100);
            let first = runs_on(&q, "r1", 100);
            logs(b, &q, "r1", &first, "ok 1 - t1\n");
            lost(&q, "r1", 110);
            q.tick(711);
            q.settle(b);
            let phase = q.core(|st| st.job("x1").map(|j| j.phase));
            assert!(phase.as_ref().is_some_and(Phase::queued), "{phase:?}");
            let rows: Vec<String> = q
                .core(|st| st.rows.get("x1").map(|r| r.union()).unwrap_or_default())
                .into_keys()
                .collect();
            assert_eq!(rows, ["t1"]);
        })
    })
    .unwrap();
}
