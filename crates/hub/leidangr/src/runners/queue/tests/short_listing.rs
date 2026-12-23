//! A pass needs evidence (`docs/develop/testing.md`, "Pass records for job packs"): what the hub does with a report that
//! its listing does not cover, with a listing that failed, with a filter that no test matched, and what it keeps of a skip.
//!
//! test-pattern: [D] pure: a queue fed by hand (`test_queue`), frames as a runner would send them.

use super::*;
use crate::runners::job::check::said_in;

type Heard = tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>;

const UNITS: &str = "u1 u1\nu2 u2\n";

/// r1 is up on Q: what it is sent, and its end of the link.
fn up(q: &Arc<Queue>) -> (Heard, tokio::io::DuplexStream) {
    let link = add_heard(q, "r1");
    hello(q, "r1", true, 100);
    ready(q, "r1", 8000, &[], &[], 100);
    link
}

/// The lines that `jobs check` prints for the stage `nextest` of JOB, which the check asked for with FILTER.
fn said(q: &Queue, job: &str, filter: Option<&str>) -> Vec<String> {
    let (job, filter) = (job.to_string(), filter.map(String::from));
    q.core(move |st| {
        st.store
            .read_sync(move |c| said_in(c, &job, "nextest", filter.as_deref()))
    })
}

fn why(q: &Queue, job: &str) -> Vec<String> {
    let job = job.to_string();
    q.core(move |st| st.store.output_why(&job))
}

/// Attempt R ended with VERDICT, and with what MORE adds to its result.
fn ended(q: &Queue, r: &JobRef, verdict: &str, more: Value) {
    let mut result = json!({"verdict": verdict, "wall_s": 1.0, "rows": []});
    for (k, v) in more.as_object().into_iter().flatten() {
        result[k] = v.clone();
    }
    let f = Frame::Finished {
        r: r.clone(),
        result,
    };
    frame(q, "r1", f, 110);
}

// [D] a red run of a stage that does not claim to run every test after a failure records nothing: a unit with passed rows
// may have tests that never started. With `keep-going` it records the unit that passed, and never the one with no row.
#[test]
fn a_red_run_records_a_unit_only_when_its_stage_keeps_going() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            for (keep_going, rows, want) in [
                (false, json!([{"name": "u1::t", "verdict": "pass"}, {"name": "u2::t", "verdict": "fail"}]), 0),
                (true, json!([{"name": "u1::t", "verdict": "pass"}, {"name": "u2::t", "verdict": "fail"}]), 1),
                (true, json!([{"name": "u2::t", "verdict": "fail"}]), 0),
            ] {
                let dir = tempfile::tempdir().unwrap();
                let (q, _rx) = test_queue(b, dir.path(), None, true);
                let (mut heard, _link) = up(&q);
                let mut s = unit_job_as("x1", forseti::Role::Author);
                let pack = s.place.pack.as_mut().unwrap();
                pack.units.as_mut().unwrap().keep_going = keep_going;
                let (r, _) = listed_plan_of(b, &q, &mut heard, s, UNITS, None, 1).await;
                ended(&q, &r, "Red", json!({ "rows": rows }));
                let kept = q.core(|st| st.store.pass_count());
                assert_eq!(kept, want, "keep-going {keep_going}: {rows}");
            }
        })
    })
    .unwrap();
}

// [D] a report with the tests of a unit that the listing does not name records nothing, and the check and `jobs why` say
// which unit; the next run of the same tree finds no record and is whole again, and its verdict was its own
#[test]
fn a_report_with_an_unlisted_unit_records_nothing_and_says_so() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _link) = up(&q);
            let (r, _) = listed_plan(b, &q, &mut heard, "x1", UNITS, None, 1).await;
            passed(&q, &r, &["u1::t", "u2::t", "n::t"]);
            assert_eq!(q.core(|st| st.store.pass_count()), 0, "nothing is recorded");
            let words = "the report has tests of n, which the listing does not name";
            let lines = said(&q, "x1", None);
            assert!(
                matches!(lines.as_slice(), [l] if l.starts_with("warning: nextest:") && l.contains(words)),
                "{lines:?}"
            );
            let lines = why(&q, "x1");
            assert!(lines.iter().any(|l| l.contains(words)), "{lines:?}");
            let (_, plan) = listed_plan(b, &q, &mut heard, "x2", UNITS, None, 2).await;
            assert_eq!(
                (&plan["skip"], &plan["argv"]),
                (&json!(false), &json!(["run"])),
                "{plan}"
            );
        })
    })
    .unwrap();
}

// [D] a listing of one unit is keyed as the project (`forseti::passkey::PROJECT`), and no row has that name: a red run,
// also one of a stage that keeps going, never records it, whatever the suite of the red row is called, so the next check
// of the same tree runs again. A green run records it, and the next check runs nothing
#[test]
fn a_listing_of_one_unit_has_a_record_only_from_a_green_run() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            for (verdict, foreign, kept) in [("Red", "fail", 0), ("Pass", "pass", 1)] {
                let dir = tempfile::tempdir().unwrap();
                let (q, _rx) = test_queue(b, dir.path(), None, true);
                let (mut heard, _link) = up(&q);
                let job = |id: &str| {
                    let mut s = unit_job_as(id, forseti::Role::Author);
                    let pack = s.place.pack.as_mut().unwrap();
                    pack.units.as_mut().unwrap().keep_going = true;
                    s
                };
                let one = "u1 u1\n";
                let (r, _) = listed_plan_of(b, &q, &mut heard, job("x1"), one, None, 1).await;
                let rows = json!([{"name": "u1::t", "verdict": "pass"}, {"name": "n::x", "verdict": foreign}]);
                ended(&q, &r, verdict, json!({ "rows": rows }));
                let records = q.core(|st| st.store.pass_count());
                let (_, plan) = listed_plan_of(b, &q, &mut heard, job("x2"), one, None, 2).await;
                assert_eq!(
                    (records, &plan["skip"]),
                    (kept, &json!(kept == 1)),
                    "{verdict}: {plan}"
                );
            }
        })
    })
    .unwrap();
}

// [D] a stage whose listing failed is red with the words "listing failed", so that nobody looks for a failed test; a red
// with a step of its own says nothing here
#[test]
fn a_failed_listing_is_named_as_one() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _link) = up(&q);
            for (id, first, want) in [
                (
                    "x1",
                    "listing failed: exit 101",
                    Some("nextest: listing failed: exit 101: error: no Cargo.toml"),
                ),
                ("x2", "error[E0425]", None),
            ] {
                let (r, _) = listed_plan(b, &q, &mut heard, id, UNITS, None, 1).await;
                let step = json!({"index": 1, "of": 1, "exit": 101, "signal": null, "tail": [first, "error: no Cargo.toml"]});
                ended(&q, &r, "Red", json!({ "step": step }));
                let lines = said(&q, id, None);
                assert_eq!(lines.first().map(String::as_str), want, "{id}: {lines:?}");
            }
        })
    })
    .unwrap();
}

// [D] a filter that no test matched is red with the filter in the message; a red filtered run that ran a test, and one
// with no filter, say nothing of a filter
#[test]
fn a_filter_that_no_test_matched_is_in_the_message() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _link) = up(&q);
            let none = json!({"counts": {"ran": 0, "passed": 0, "failed": 0, "skipped": 0, "crashed": 0}});
            let some = json!({"counts": {"ran": 1, "passed": 0, "failed": 1, "skipped": 0, "crashed": 0}, "failing": ["u1::t"],
                "rows": [{"name": "u1::t", "verdict": "fail"}]});
            for (id, filter, more, want) in [
                (
                    "x1",
                    Some("test(typo)"),
                    &none,
                    Some("nextest: no test ran with the filter `test(typo)`"),
                ),
                ("x2", Some("test(t)"), &some, None),
                ("x3", None, &none, None),
            ] {
                let mut s = unit_job_as(id, forseti::Role::Author);
                s.spec.expect.min_ran = Some(1);
                let (r, _) = listed_plan_of(b, &q, &mut heard, s, UNITS, None, 1).await;
                ended(&q, &r, "Red", more.clone());
                let lines = said(&q, id, filter);
                assert_eq!(lines.first().map(String::as_str), want, "{id}: {lines:?}");
            }
        })
    })
    .unwrap();
}

// [D] a job that ran nothing says which job's record each unit had
#[test]
fn a_skip_names_the_job_of_each_record() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _link) = up(&q);
            let (r, _) = listed_plan(b, &q, &mut heard, "x1", UNITS, None, 1).await;
            passed(&q, &r, &["u1::t", "u2::t"]);
            let (_, plan) = listed_plan(b, &q, &mut heard, "x2", UNITS, None, 2).await;
            assert_eq!(plan["skip"], true, "{plan}");
            assert_eq!(
                why(&q, "x2"),
                ["nothing ran: each of the 2 units has a pass record (job x1: u1, u2)"]
            );
        })
    })
    .unwrap();
}
