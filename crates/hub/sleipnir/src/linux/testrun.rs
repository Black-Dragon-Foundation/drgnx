//! Reads a test tool's output while the job runs, so a runner can tell the hub how far the run is (`tests` frames).
//! One reader today: `nextest`, the human status lines of cargo-nextest as the version pinned in
//! `test/container/mise.toml` prints them (`docs/develop/sleipnir.md`, "Test progress"). Pure.

pub use crate::proto::{RunningTest, TestProgress};

/// The readers a stage's `progress` may name (`vordr::jobs::PROGRESS` holds the same list; a hub row keeps the two
/// equal).
pub const READERS: [&str; 1] = ["nextest"];

/// A reader of one run's output, a line at a time.
#[derive(Debug, Default)]
pub struct Reader {
    now: TestProgress,
}

impl Reader {
    /// A reader for the output of NAME (one of [`READERS`]); none for another name.
    pub fn named(name: &str) -> Option<Reader> {
        READERS.contains(&name).then(Reader::default)
    }

    /// Reads LINE, which the tool printed at NOW_MS (milliseconds since the epoch); true when the progress changed.
    pub fn line(&mut self, _line: &str, _now_ms: u64) -> bool {
        false
    }

    /// The progress so far.
    pub fn now(&self) -> &TestProgress {
        &self.now
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Output captured from the nextest version `test/container/mise.toml` pins (0.9.152), assembled from the lines of
    /// real runs: the `Starting` line, `PASS`, `FAIL`, a `SLOW` line, the failure's output, the summary and the recap.
    const FIXTURE: &str = include_str!("testrun/nextest-0.9.152.txt");

    fn progress(lines: &[&str], at: u64) -> TestProgress {
        let mut r = Reader::named("nextest").unwrap();
        for (i, l) in lines.iter().enumerate() {
            r.line(l, at + i as u64);
        }
        r.now().clone()
    }

    // [D] pure: at the fixture's end the counts are the summary line's; in the middle, the slow test is running; the
    // failure's output and the recap after the summary count nothing
    #[test]
    fn nextest_output_gives_counts_and_running_tests() {
        let lines: Vec<&str> = FIXTURE.lines().collect();
        let mid = progress(&lines[..4], 1_000_000);
        assert_eq!(mid.total, Some(6));
        assert_eq!(mid.skipped, 3);
        assert_eq!((mid.ran, mid.failed), (2, 0));
        assert_eq!(mid.running.len(), 1, "{mid:?}");
        assert_eq!(
            mid.running[0].name,
            "ferja::small_pipes the_built_binary_through_small_pipes_finishes"
        );
        let end = progress(&lines, 1_000_000);
        assert_eq!(
            (end.ran, end.failed, end.skipped, end.total),
            (6, 1, 3, Some(6)),
            "{end:?}"
        );
        assert!(end.running.is_empty(), "{end:?}");
    }

    // [D] pure: a SLOW line marks its test slow, from `> 60 s` before the line; a `TRY n FAIL` line says the test runs
    // again as attempt n+1, and a `TRY n SLOW` line marks that attempt slow
    #[test]
    fn a_slow_test_is_marked_slow_and_a_retry_marked_retry() {
        let slow = progress(
            &["        SLOW [> 60.000s] (─────────) ferja::small_pipes builds_offline"],
            1_000_000,
        );
        assert_eq!(
            slow.running,
            vec![RunningTest {
                name: "ferja::small_pipes builds_offline".into(),
                since_ms: 940_000,
                slow: true,
                retry: None,
            }]
        );
        let retried = progress(
            &[
                "    Starting 3 tests across 1 binary",
                "        TRY 1 FAIL [   0.011s] ( 1/3) ferja::pipes flaky_one",
                "        TRY 2 SLOW [> 60.000s] (───) ferja::pipes flaky_one",
            ],
            2_000_000,
        );
        assert_eq!(retried.ran, 0, "a try that fails is no ended test");
        assert_eq!(retried.running.len(), 1, "{retried:?}");
        assert_eq!(retried.running[0].retry, Some(2));
        assert!(retried.running[0].slow);
    }

    // [D] pure: a test that passes or fails leaves the running list, and is counted once
    #[test]
    fn a_test_that_ends_leaves_the_running_list() {
        let p = progress(
            &[
                "    Starting 2 tests across 1 binary",
                "        SLOW [> 60.000s] (───) b t1",
                "        PASS [  61.500s] (1/2) b t1",
                "        SLOW [> 60.000s] (───) b t2",
                "        FAIL [  62.000s] (2/2) b t2",
            ],
            3_000_000,
        );
        assert!(p.running.is_empty(), "{p:?}");
        assert_eq!((p.ran, p.failed), (2, 1));
    }
}
