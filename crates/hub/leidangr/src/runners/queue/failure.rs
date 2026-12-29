//! What a runner's `finished` frame says of a failure, as the job's typed [`jb::Failure`] (jobs panel, D1): the failed
//! step, its exit and the words it left (the runner's `result.json` `step`), the tests that failed (the result's counts),
//! and, for a fetch artifact's download, the hosts its network reaches. A verdict this cannot say more of (infra, a time
//! box) is left to the store's transition, which fills the failure from the verdict.

use super::jb;
use forseti::{JobSpec, Verdict};
use serde_json::Value;

/// How many failing tests a [`jb::Failure::Tests`] names.
const FIRST_TESTS: usize = 5;

/// The failure of a job that ran SPEC and ended VERDICT with RESULT (the runner's `result.json`, its rows merged in);
/// none for a pass, an infra, and when the result says nothing of the failure. A time out names BOX_S, the time box its
/// runner was offered it with ([`super::attempts::Attempt::box_s`]; 0: none was kept, the store's transition fills the
/// job's own).
pub(super) fn failure_of(
    spec: &JobSpec,
    verdict: &Verdict,
    result: &Value,
    box_s: u64,
) -> Option<jb::Failure> {
    if matches!(verdict, Verdict::Timeout) && box_s > 0 {
        return Some(jb::Failure::TimedOut { limit_s: box_s });
    }
    if jb::passed(verdict) || matches!(verdict, Verdict::Infra(_) | Verdict::Timeout) {
        return None;
    }
    let fetch = spec
        .derived
        .build
        .as_ref()
        .is_some_and(|b| b.kind == "fetch");
    let step = result.get("step").filter(|s| s.is_object());
    let num = |v: &Value, k: &str| v.get(k).and_then(Value::as_u64).map(|n| n as u32);
    let int = |v: &Value, k: &str| v.get(k).and_then(Value::as_i64).map(|n| n as i32);
    if let Some(s) = step {
        let (n, of) = (num(s, "index").unwrap_or(1), num(s, "of").unwrap_or(1));
        let (exit, signal) = (int(s, "exit"), int(s, "signal"));
        let tail = jb::tail_of(&lines(s.get("tail")));
        return Some(if fetch {
            jb::Failure::Fetch {
                hosts: spec.derived.hosts.clone(),
                step: n,
                steps: of,
                exit,
                tail,
            }
        } else {
            jb::Failure::Step {
                step: n,
                steps: of,
                exit,
                signal,
                tail,
            }
        });
    }
    if fetch {
        return Some(jb::Failure::Fetch {
            hosts: spec.derived.hosts.clone(),
            step: 1,
            steps: 1,
            exit: None,
            tail: vec![],
        });
    }
    let failing = lines(result.get("failing"));
    if failing.is_empty() {
        return None;
    }
    let counts = result.get("counts").unwrap_or(&Value::Null);
    let failed = num(counts, "failed").unwrap_or(0) + num(counts, "crashed").unwrap_or(0);
    Some(jb::Failure::Tests {
        ran: num(counts, "ran").unwrap_or(0),
        failed: failed.max(failing.len() as u32),
        first: failing.into_iter().take(FIRST_TESTS).collect(),
    })
}

/// FAILURE of a job that ended VERDICT, as its stage's `compile-errors` WORDS tell it: a red step whose last line holds one is
/// a tree that does not compile ([`forseti::classify::last_line_says`]).
pub(super) fn or_no_compile(
    failure: Option<jb::Failure>,
    verdict: &Verdict,
    words: &[String],
) -> Option<jb::Failure> {
    match failure? {
        jb::Failure::Step {
            step,
            steps,
            exit,
            signal,
            tail,
        } => Some(
            match forseti::classify::last_line_says(&tail, words)
                .filter(|_| matches!(verdict, Verdict::Red))
            {
                Some(line) => jb::Failure::DoesNotCompile { line, exit, tail },
                None => jb::Failure::Step {
                    step,
                    steps,
                    exit,
                    signal,
                    tail,
                },
            },
        ),
        other => Some(other),
    }
}

/// VERDICT of a fetch job of SPEC whose runner's result is RESULT, judged by its preset's network lines
/// (`derived.net_errors`) over its failed step's tail ([`forseti::classify::fetch_network`]).
pub(super) fn fetch_verdict(spec: &JobSpec, verdict: Verdict, result: &Value) -> Verdict {
    let tail = lines(result.get("step").and_then(|s| s.get("tail")));
    forseti::classify::fetch_network(verdict, &tail, &spec.derived.net_errors)
}

/// An array of strings, as they are; anything else is empty.
fn lines(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|l| l.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn spec() -> JobSpec {
        super::super::blank_spec("j")
    }

    // [D] pure: a runner's step in the result is the failed step; a result with only failing tests says tests; a result
    // with neither says nothing (the transition fills it)
    #[test]
    fn a_result_gives_its_step_its_tests_or_nothing() {
        let step =
            json!({"step": {"index": 2, "of": 3, "exit": 7, "signal": null, "tail": ["boom"]}});
        assert_eq!(
            failure_of(&spec(), &Verdict::Red, &step, 0),
            Some(jb::Failure::Step {
                step: 2,
                steps: 3,
                exit: Some(7),
                signal: None,
                tail: vec!["boom".into()]
            })
        );
        let tests = json!({"counts": {"ran": 9, "failed": 2}, "failing": ["a", "b"]});
        assert_eq!(
            failure_of(&spec(), &Verdict::Red, &tests, 0),
            Some(jb::Failure::Tests {
                ran: 9,
                failed: 2,
                first: vec!["a".into(), "b".into()]
            })
        );
        assert_eq!(failure_of(&spec(), &Verdict::Red, &json!({}), 0), None);
        assert_eq!(failure_of(&spec(), &Verdict::Pass, &step, 0), None);
    }

    // [D] pure: the last line of a red job's output, by its preset's words, says that the tree does not compile; the same
    // words before the end, a stage whose preset has none, a crash and a pass do not
    #[test]
    fn the_last_line_says_that_the_tree_does_not_compile() {
        let words = vec!["does not compile".to_string()];
        let told = |verdict: Verdict, tail: &[&str], words: &[String]| {
            let r =
                json!({"step": {"index": 1, "of": 1, "exit": 101, "signal": null, "tail": tail}});
            or_no_compile(failure_of(&spec(), &verdict, &r, 0), &verdict, words)
        };
        let red = ["error[E0432]: x", "x: this tree does not compile"];
        assert_eq!(
            told(Verdict::Red, &red, &words),
            Some(jb::Failure::DoesNotCompile {
                line: red[1].into(),
                exit: Some(101),
                tail: vec![red[0].into(), red[1].into()],
            })
        );
        let step = |f: Option<jb::Failure>| matches!(f, Some(jb::Failure::Step { .. }));
        let printed = ["it does not compile", "1 test failed"];
        assert!(step(told(Verdict::Red, &printed, &words)));
        assert!(step(told(Verdict::Red, &red, &[])));
        assert!(step(told(Verdict::Crash, &red, &words)));
        assert_eq!(told(Verdict::Pass, &red, &words), None);
    }

    // [D] pure (`jobs why` of 2026-12-09 said "ran past its 3600 s time box" for a job a 30 s box ended): a time out
    // names the box its runner was offered it with, never the job's own box; with none kept the store fills the job's
    #[test]
    fn a_time_out_names_the_box_its_runner_was_offered() {
        let mut s = spec();
        s.timeout_s = 3600;
        assert_eq!(
            failure_of(&s, &Verdict::Timeout, &json!({}), 30),
            Some(jb::Failure::TimedOut { limit_s: 30 })
        );
        assert_eq!(failure_of(&s, &Verdict::Timeout, &json!({}), 0), None);
    }
}
