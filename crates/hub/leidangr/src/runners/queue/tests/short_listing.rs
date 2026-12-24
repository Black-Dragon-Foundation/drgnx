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

/// The pass records of Q's store: each unit with its tests, and whether it is empty.
fn records(q: &Queue) -> Vec<(String, u32, bool)> {
    q.core(|st| {
        st.store.read_sync(|c| {
            c.prepare("select unit, tests, empty from job_unit_pass order by unit, at, key")
                .unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        })
    })
}

/// Unit job ID at a tree where the file of UNIT has the blob BLOB.
fn edited(id: &str, unit: &str, blob: &str) -> Submit {
    use forseti::passkey::TreeFile;
    let mut s = unit_job_as(id, forseti::Role::Author);
    let mut files = unit_files();
    files.retain(|f| f.path != format!("{unit}/f"));
    files.push(TreeFile::new(format!("{unit}/f"), 0o100644, blob));
    let pack = s.place.pack.as_mut().unwrap();
    pack.units.as_mut().unwrap().files = Some(Arc::new(files));
    s
}

/// What the summary of the stage `nextest` of JOB says of its counts (REUSED: the tree of a stage that records answered).
fn counted(q: &Queue, job: &str, reused: Option<&str>) -> Option<String> {
    let (job, reused) = (job.to_string(), reused.map(String::from));
    q.core(move |st| {
        st.store.read_sync(move |c| {
            crate::runners::job::passes::counted_in(c, &job, "nextest", reused.as_deref())
        })
    })
}

// [D] a unit with no test in a run that counted tests has a record of its own kind, "empty"; a run that counted none (a lint)
// has no empty unit; the one unit of a listing of one has the count of the whole report
#[test]
fn a_unit_with_no_tests_is_recorded_as_empty() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let unit = |u: &str, n, empty| (u.to_string(), n, empty);
            for (listing, rows, want) in [
                (
                    UNITS,
                    &["u1::t", "u1::v"][..],
                    vec![unit("u1", 2, false), unit("u2", 0, true)],
                ),
                (UNITS, &[], vec![unit("u1", 0, false), unit("u2", 0, false)]),
                ("u1 u1\n", &["u1::t", "n::x"], vec![unit(".", 2, false)]),
            ] {
                let dir = tempfile::tempdir().unwrap();
                let (q, _rx) = test_queue(b, dir.path(), None, true);
                let (mut heard, _link) = up(&q);
                let (r, _) = listed_plan(b, &q, &mut heard, "x1", listing, None, 1).await;
                passed(&q, &r, rows);
                assert_eq!(records(&q), want, "{listing:?} {rows:?}");
            }
        })
    })
    .unwrap();
}

// [D] an edit of a unit that had no test: its run alone would run no test, and a test tool is then red over good code. The
// unit with the fewest tests runs beside it, and only the edited unit gets a record. An edit of a unit with tests runs
// that unit alone
#[test]
fn a_unit_that_had_no_tests_runs_beside_one_that_has() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _link) = up(&q);
            let (r, _) = listed_plan(b, &q, &mut heard, "x1", UNITS, None, 1).await;
            passed(&q, &r, &["u1::t"]);
            let s = edited("x2", "u2", "b2-new");
            let (r, plan) = listed_plan_of(b, &q, &mut heard, s, UNITS, None, 2).await;
            assert_eq!(
                plan["argv"],
                json!(["run", "--package=u1", "--package=u2"]),
                "{plan}"
            );
            let before = records(&q).len();
            passed(&q, &r, &["u1::t"]);
            assert_eq!(records(&q).len(), before + 1, "only u2 has a new record");
            let s = edited("x3", "u1", "b1-new");
            let (_, plan) = listed_plan_of(b, &q, &mut heard, s, UNITS, None, 3).await;
            assert_eq!(plan["argv"], json!(["run", "--package=u1"]), "{plan}");
        })
    })
    .unwrap();
}

// [D] the summary of a check says how many tests ran, how many the records of the other units hold, and which units have
// none: for a whole run, a part run, a run that skipped all, and a stage that records answered with no job
#[test]
fn a_stage_says_how_many_tests_ran_and_how_many_its_records_hold() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _link) = up(&q);
            let (r, _) = listed_plan(b, &q, &mut heard, "x1", UNITS, None, 1).await;
            passed(&q, &r, &["u1::t", "u1::v"]);
            assert_eq!(
                counted(&q, "x1", None).as_deref(),
                Some("nextest: 2 tests ran; no test in 1 unit: u2")
            );
            let s = edited("x2", "u1", "b1-new");
            let (r, _) = listed_plan_of(b, &q, &mut heard, s, UNITS, None, 2).await;
            passed(&q, &r, &["u1::t"]);
            assert_eq!(
                counted(&q, "x2", None).as_deref(),
                Some("nextest: 1 test ran; no test in 1 unit: u2")
            );
            let s = edited("x3", "u2", "b2-new");
            let (r, _) = listed_plan_of(b, &q, &mut heard, s, UNITS, None, 3).await;
            passed(&q, &r, &["u2::t", "u2::v", "u2::w"]);
            let part = "nextest: 3 tests ran; 2 tests in the records of 1 unit";
            assert_eq!(counted(&q, "x3", None).as_deref(), Some(part));
            let s = edited("x4", "u2", "b2-new");
            let (r, plan) = listed_plan_of(b, &q, &mut heard, s, UNITS, None, 4).await;
            assert_eq!(plan["skip"], true, "{plan}");
            passed(&q, &r, &[]);
            let none = "nextest: no test ran; 5 tests in the records of 2 units";
            assert_eq!(counted(&q, "x4", None).as_deref(), Some(none));
            // the latest listing at the tree gives the keys; `x3` is the job whose record answered
            assert_eq!(counted(&q, "x3", Some("t1")).as_deref(), Some(none));
        })
    })
    .unwrap();
}

// [D] a stage that counts no test (a lint) says nothing of tests
#[test]
fn a_stage_that_counts_no_tests_says_nothing_of_them() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _link) = up(&q);
            let (r, _) = listed_plan(b, &q, &mut heard, "x1", UNITS, None, 1).await;
            passed(&q, &r, &[]);
            assert_eq!(counted(&q, "x1", None), None);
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
