//! The cargo preset's `used-report` keeps the proof of a cold run in the job log: one `Dirty` line for each unit cargo
//! rebuilt, with its reason (docs/develop/ci.md, "Why a run was cold").

use super::*;

/// [D] the shim runs cargo with `-v`, whose `Running` and `Fresh` lines are many and long: they are dropped from
/// stderr, and a `Dirty` line (the reason) and the other lines stay
#[test]
fn a_build_stages_log_keeps_the_dirty_lines_and_drops_the_running_and_fresh_ones() {
    saman::entry(|b| {
        let (_, _, _, err) = used_report_run(b, &["clippy", "--workspace"], "0", "");
        assert!(
            err.contains("Dirty b v1: the file `b.rs` has changed"),
            "{err}"
        );
        assert!(err.contains("Checking b v1"), "{err}");
        assert!(
            !err.contains("Fresh a v1") && !err.contains("Running"),
            "{err}"
        );
        // a failed build keeps its lines and its exit code
        let (code, _, _, err) = used_report_run(b, &["build"], "3", "");
        assert_eq!(code, Some(3));
        assert!(err.contains("Dirty b v1"), "{err}");
    })
    .unwrap();
}

/// [D] a tree that does not compile: the last line of the log is the preset's word for it (`compile-errors`), from a build
/// and from clippy, and cargo's exit code stays. A denied lint, a build that was killed and a pass do not say it.
#[test]
fn the_last_line_of_a_build_that_does_not_compile_says_so() {
    let words = vordr::preset::builtin("cargo")
        .unwrap()
        .results
        .compile_errors;
    let ends = "error: could not compile `b` (lib) due to 1 previous error";
    let code = format!("error[E0432]: unresolved import\n{ends}");
    let lint = format!("error: unused variable: `x`\n{ends}");
    let killed = "error: could not compile `b` (lib)";
    saman::entry(|b| {
        for sub in ["build", "clippy"] {
            let (exit, _, _, err) = used_report_run(b, &[sub, "--workspace"], "101", &code);
            assert_eq!(exit, Some(101), "{sub}");
            assert_eq!(err.lines().last(), Some(&*words[0]), "{sub}: {err}");
        }
        for (sub, exit, says) in [
            ("clippy", "101", &*lint),
            ("build", "101", killed),
            ("build", "0", &code),
        ] {
            let (_, _, _, err) = used_report_run(b, &[sub], exit, says);
            assert!(!err.contains(&words[0]), "{sub} {exit}: {err}");
        }
    })
    .unwrap();
}
