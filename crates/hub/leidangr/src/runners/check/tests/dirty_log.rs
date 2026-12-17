//! The cargo preset's `used-report` keeps the proof of a cold run in the job log: one `Dirty` line for each unit cargo
//! rebuilt, with its reason (docs/develop/ci.md, "Why a run was cold").

use super::*;

/// [D] the shim runs cargo with `-v`, whose `Running` and `Fresh` lines are many and long: they are dropped from
/// stderr, and a `Dirty` line (the reason) and the other lines stay
#[test]
fn a_build_stages_log_keeps_the_dirty_lines_and_drops_the_running_and_fresh_ones() {
    saman::entry(|b| {
        let (_, _, _, err) = used_report_run(b, &["clippy", "--workspace"], "0");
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
        let (code, _, _, err) = used_report_run(b, &["build"], "3");
        assert_eq!(code, Some(3));
        assert!(err.contains("Dirty b v1"), "{err}");
    })
    .unwrap();
}
