//! The verdict of a job whose rows come from more than one attempt: made once, from the rows of every attempt, and the
//! same for each reader (the result, the store's end, the unit passes).
//! test-pattern: [D] pure, the queue fed by hand, real files in a temp folder.

use super::late_cancel::{Heard, runs_on, up_heard};
use super::*;
use forseti::Verdict;
use forseti::classify::infra;

/// A suite: how its rows are read, their names, and the log's line of a first row that failed and of one that passed.
struct Rowed {
    parser: &'static str,
    rows: [&'static str; 3],
    red: &'static str,
    green: &'static str,
}

/// A test suite, and one of conformance rows (a line for each row, read by a pattern).
const SUITES: [Rowed; 2] = [
    Rowed {
        parser: "tap",
        rows: ["t1", "t2", "t3"],
        red: "not ok 1 - t1\n",
        green: "ok 1 - t1\n",
    },
    Rowed {
        parser: r"regex:^(?P<verdict>PASS|FAIL|SKIP) (?P<name>[^\s:/]+/[^\s:]+)",
        rows: ["a/t1", "a/t2", "a/t3"],
        red: "FAIL a/t1\n",
        green: "PASS a/t1\n",
    },
];

/// S with the suite of SUITE; SELECTS: an attempt after a lost one runs only the rows with no result, else all of them.
fn with_suite(mut s: Submit, suite: &Rowed, selects: bool) -> Submit {
    s.spec.command = vec!["run".into(), ROWS.into()];
    s.spec.restartable = true;
    s.place.suite = Some(Suite {
        parser: suite.parser.into(),
        dialect: selects.then(|| "args:{name}".to_string()),
        listed: suite.rows.map(String::from).to_vec(),
        classes: Default::default(),
    });
    s
}

/// Runner r1's link on Q is lost at 110, after attempt R wrote TEXT, and r1 is back at 115 without the attempt: the job is
/// in the queue again, with the rows of TEXT.
fn loses(
    b: &saman::Blocking,
    q: &Arc<Queue>,
    r: &JobRef,
    text: &str,
) -> (Heard, tokio::io::DuplexStream) {
    let wrote = q.route().write_log(b, "r1", r, 0, 1, text.as_bytes());
    assert!(matches!(wrote, Some(Ok(_))), "the log's chunk: {wrote:?}");
    lost(q, "r1", 110);
    let link = up_heard(q, "r1", &[], 115);
    q.settle(b);
    link
}

/// Job S runs as attempt 1 on r1, which is lost after the log TEXT, then as the attempt that this returns.
fn second_of(b: &saman::Blocking, q: &Arc<Queue>, s: Submit, text: &str) -> JobRef {
    let (_h1, _a1) = up_heard(q, "r1", &[], 100);
    q.submit_on_owner(s, 100);
    let first = runs_on(q, "r1", 100);
    let (_h2, _a2) = loses(b, q, &first, text);
    let second = runs_on(q, "r1", 116);
    assert_eq!(second.attempt, first.attempt + 1);
    second
}

/// Attempt R on r1 gives each of ROWS a pass, and ends with VERDICT.
fn ends(
    b: &saman::Blocking,
    q: &Queue,
    r: &JobRef,
    rows: &[&str],
    verdict: &Value,
) -> Vec<Outcome> {
    for name in rows {
        let row = Frame::Row {
            r: r.clone(),
            name: (*name).into(),
            verdict: "pass".into(),
        };
        frame(q, "r1", row, 118);
    }
    let f = Frame::Finished {
        r: r.clone(),
        result: json!({ "verdict": verdict }),
    };
    let out = frame(q, "r1", f, 120);
    q.settle(b);
    out
}

/// What the job layer is told in OUT, and what the store of Q says of x1: both verdicts, and the rows that failed.
fn told(q: &Queue, out: &[Outcome]) -> (Value, Option<Verdict>, Value) {
    let [Outcome::Done { result, .. }] = out else {
        panic!("the job did not end: {out:?}");
    };
    let kept = q.core(|st| st.store.verdict("x1"));
    (result["verdict"].clone(), kept, result["failing"].clone())
}

// [D] a row fails, the runner is lost, and the next attempt runs the other rows only, all green: the job is red, for the
// job layer and in the store. With a green first row it passes
#[test]
fn a_red_row_of_a_lost_attempt_makes_the_job_red() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            for suite in &SUITES {
                for (text, want, failing) in [
                    (suite.red, Verdict::Red, vec![suite.rows[0]]),
                    (suite.green, Verdict::Pass, vec![]),
                ] {
                    let dir = tempfile::tempdir().unwrap();
                    let (q, _rx) = test_queue(b, dir.path(), None, true);
                    let s = with_suite(job("x1", Priority::P3, 64), suite, true);
                    let r = second_of(b, &q, s, text);
                    let out = ends(b, &q, &r, &suite.rows[1..], &json!("Pass"));
                    assert_eq!(
                        told(&q, &out),
                        (json!(want), Some(want), json!(failing)),
                        "{}: {text:?}",
                        suite.parser
                    );
                    // the end names the row, so it was judged by the rows, not by the store's last guard, which has the counts
                    let first = q.core(|st| {
                        let phase = st.store.phase("x1")?;
                        match phase.ended()?.failure.clone()? {
                            jb::Failure::Tests { first, .. } => Some(first),
                            _ => None,
                        }
                    });
                    assert_eq!(first.unwrap_or_default(), failing, "{}", suite.parser);
                }
            }
        })
    })
    .unwrap();
}

// [D] a stage that cannot run a part of its rows runs all of them again: the row's latest attempt counts, so a row that
// failed in the lost attempt and passes now is a pass
#[test]
fn a_red_row_that_ran_again_and_passed_is_a_pass() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            for suite in &SUITES {
                let dir = tempfile::tempdir().unwrap();
                let (q, _rx) = test_queue(b, dir.path(), None, true);
                let s = with_suite(job("x1", Priority::P3, 64), suite, false);
                let r = second_of(b, &q, s, suite.red);
                let out = ends(b, &q, &r, &suite.rows, &json!("Pass"));
                assert_eq!(
                    told(&q, &out),
                    (json!("Pass"), Some(Verdict::Pass), json!([])),
                    "{}",
                    suite.parser
                );
            }
        })
    })
    .unwrap();
}

// [D] the attempt after a red row ends `infra`: an end of the job is that infra, which names the red row and is no pass; one
// that goes back to the queue keeps no row, so the next attempt runs all of them, the red one too
#[test]
fn an_infra_end_after_a_red_row_is_no_pass() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            for suite in &SUITES {
                let second = |q: &TestQueue| {
                    let s = with_suite(job("x1", Priority::P3, 64), suite, true);
                    second_of(b, q, s, suite.red)
                };
                let dir = tempfile::tempdir().unwrap();
                let (q, _rx) = test_queue(b, dir.path(), None, true);
                let r = second(&q);
                let killed = Verdict::Infra(infra::KILLED.into());
                let out = ends(b, &q, &r, &suite.rows[1..], &json!(killed));
                assert_eq!(
                    told(&q, &out),
                    (json!(killed), Some(killed), json!([suite.rows[0]])),
                    "{}",
                    suite.parser
                );
                let dir = tempfile::tempdir().unwrap();
                let (q, _rx) = test_queue(b, dir.path(), None, true);
                let r = second(&q);
                let out = ends(b, &q, &r, &[], &json!({ "Infra": infra::SETUP }));
                assert!(out.is_empty(), "{out:?}");
                let (phase, rows) =
                    q.core(|st| (st.job("x1").map(|j| j.phase), st.rows.get("x1").cloned()));
                assert!(phase.as_ref().is_some_and(Phase::queued), "{phase:?}");
                assert_eq!(rows, None, "no row is left out of the next attempt");
            }
        })
    })
    .unwrap();
}

// [D] the pass records of a job's units are of every attempt's rows too: with a red row in the lost attempt the job is red and
// no unit has a record that a later check would skip it by; with a green one each unit has its record
#[test]
fn a_red_row_of_a_lost_attempt_leaves_no_unit_pass() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let suite = Rowed {
                parser: "tap",
                rows: ["u1::a", "u1::b", "u2::a"],
                red: "not ok 1 - u1::a\n",
                green: "ok 1 - u1::a\n",
            };
            for (text, want, recorded) in [
                (suite.red, Verdict::Red, false),
                (suite.green, Verdict::Pass, true),
            ] {
                let dir = tempfile::tempdir().unwrap();
                let (q, _rx) = test_queue(b, dir.path(), None, true);
                let s = with_suite(unit_job_as("x1", forseti::Role::Author), &suite, true);
                let (_h1, _a1) = up_heard(&q, "r1", &[], 100);
                q.submit_on_owner(s, 100);
                let first = runs_on(&q, "r1", 100);
                let (mut heard, _a2) = loses(b, &q, &first, text);
                let r = runs_on(&q, "r1", 116);
                let listing = Frame::units_listed(r.clone(), "u1 u1\nu2 u2\n".into(), None);
                frame(&q, "r1", listing, 117);
                let plans = plans_heard(b, &q, "r1", &mut heard, 1).await;
                assert_eq!(plans.len(), 1, "{plans:?}");
                let out = ends(b, &q, &r, &suite.rows[1..], &json!("Pass"));
                let (said, kept, _) = told(&q, &out);
                assert_eq!((said, kept), (json!(want), Some(want)), "{text:?}");
                let passes = q.core(|st| st.store.pass_count());
                assert_eq!(passes > 0, recorded, "{text:?}: {passes} records");
            }
        })
    })
    .unwrap();
}

// [D] the runner's controller froze the attempt that runs after a red row, and that attempt passes: the job is red, it does not
// run once more for the freeze, and the pass ends its runner's strikes in a row
#[test]
fn a_frozen_attempt_that_passes_is_judged_by_its_own_rows() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let suite = &SUITES[0];
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let s = with_suite(job("x1", Priority::P3, 64), suite, true);
            let r = second_of(b, &q, s, suite.red);
            let in_a_row = |q: &Queue| {
                let fitness = q.core(|st| st.store.fitness("r1"));
                serde_json::to_value(fitness).unwrap()["in_a_row"].clone()
            };
            q.core(|st| {
                let v = Verdict::Infra(infra::SETUP.into());
                Queue::strike_of(st, "r1", &v, 117);
            });
            assert_eq!(in_a_row(&q), json!(1));
            let froze = Frame::Froze {
                r: r.clone(),
                need_mib: 3000,
                signal: Some(forseti::control::Signal::MemSomeSystem),
                pct: 12,
                since_ms: 117_000,
                box_left_s: 3000,
                by: None,
                for_prio: None,
                disk_mbs: None,
            };
            frame(&q, "r1", froze, 117);
            let frozen_ms = 1000;
            frame(
                &q,
                "r1",
                Frame::Thawed {
                    r: r.clone(),
                    frozen_ms,
                },
                118,
            );
            q.settle(b);
            assert_eq!(
                q.job_on_owner("x1").unwrap().frozen_attempt,
                Some(r.attempt)
            );
            let out = ends(b, &q, &r, &suite.rows[1..], &json!("Pass"));
            assert_eq!(
                told(&q, &out),
                (json!("Red"), Some(Verdict::Red), json!([suite.rows[0]]))
            );
            assert_eq!(in_a_row(&q), json!(0));
        })
    })
    .unwrap();
}
