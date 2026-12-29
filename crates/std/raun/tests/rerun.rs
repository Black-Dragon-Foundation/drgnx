//! `raun::proc::rerun_test`: a test body runs in a child of its own binary with the environment the test gives.

use std::ffi::OsStr;

const MARK: &str = "RAUN_RERUN_MARK";

#[test]
fn a_rerun_child_has_the_environment_it_is_given() {
    match stig::var(MARK) {
        // the child: the variable is here, and only because the parent gave it
        Some(v) => assert_eq!(v, "given"),
        None => {
            let run = raun::proc::rerun_test(
                "a_rerun_child_has_the_environment_it_is_given",
                false,
                &[(MARK, OsStr::new("given"))],
            )
            .unwrap();
            assert!(run.status.success(), "the child failed:\n{}", run.output);
            assert!(
                run.output
                    .contains("a_rerun_child_has_the_environment_it_is_given"),
                "the child ran the test: {}",
                run.output
            );
        }
    }
}

#[test]
fn a_failing_rerun_child_is_reported_with_its_output() {
    match stig::var("RAUN_RERUN_FAIL") {
        Some(_) => panic!("the child's own failure"),
        None => {
            let run = raun::proc::rerun_test(
                "a_failing_rerun_child_is_reported_with_its_output",
                false,
                &[("RAUN_RERUN_FAIL", OsStr::new("1"))],
            )
            .unwrap();
            assert!(!run.status.success());
            assert!(
                run.output.contains("the child's own failure"),
                "{}",
                run.output
            );
        }
    }
}
