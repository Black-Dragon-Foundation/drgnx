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
    /// The run's `Summary` line came: the recap of the failures after it counts nothing.
    done: bool,
}

/// What a status word says of a test.
enum Status {
    /// The test ended well.
    Passed,
    /// The test ended badly.
    Failed,
    /// One attempt failed; the test runs again.
    Retrying,
    /// The test runs past the slow limit.
    Slow,
}

/// The status word of a line's first word, when it is one that a final result has.
fn ended(word: &str) -> Option<Status> {
    match word {
        "PASS" | "LEAK" | "FLAKY" => Some(Status::Passed),
        "FAIL" | "TIMEOUT" | "EXECFAIL" | "LEAK-FAIL" => Some(Status::Failed),
        w if w.starts_with("SIG") && w.len() > 3 => Some(Status::Failed),
        _ => None,
    }
}

/// The test's name in a status line: what follows the time in brackets and the `(n/total)` mark.
fn name_of(line: &str) -> Option<&str> {
    let rest = line.split_once("] ")?.1.trim_start();
    let rest = match rest.strip_prefix('(') {
        Some(r) => r.split_once(") ")?.1,
        None => rest,
    };
    let name = rest.trim();
    (!name.is_empty()).then_some(name)
}

/// The seconds in `[> 60.000s]`.
fn slow_after_ms(line: &str) -> u64 {
    line.split_once("[>")
        .and_then(|(_, r)| r.split_once('s'))
        .and_then(|(n, _)| n.trim().parse::<f64>().ok())
        .map_or(0, |s| (s * 1000.0) as u64)
}

impl Reader {
    /// A reader for the output of NAME (one of [`READERS`]); none for another name.
    pub fn named(name: &str) -> Option<Reader> {
        READERS.contains(&name).then(Reader::default)
    }

    /// Reads LINE, which the tool printed at NOW_MS (milliseconds since the epoch); true when the progress changed.
    pub fn line(&mut self, line: &str, now_ms: u64) -> bool {
        let text = line.trim_start();
        let mut words = text.split_whitespace();
        let Some(first) = words.next() else {
            return false;
        };
        if first == "Starting" {
            return self.starting(text);
        }
        if first == "Summary" && text.contains('[') {
            let changed = !self.done || !self.now.running.is_empty();
            self.done = true;
            self.now.running.clear();
            return changed;
        }
        if self.done {
            return false;
        }
        // `TRY n STATUS [..] (i/total) name`: an attempt; else `STATUS [..] (i/total) name`
        let (attempt, word) = if first == "TRY" {
            let n = words.next().and_then(|n| n.parse::<u32>().ok());
            match (n, words.next()) {
                (Some(n), Some(w)) => (Some(n), w),
                _ => return false,
            }
        } else {
            (None, first)
        };
        let status = match (attempt, word) {
            (_, "SLOW") => Status::Slow,
            (Some(_), w) if ended(w).is_some() => Status::Retrying,
            (None, w) => match ended(w) {
                Some(s) => s,
                None => return false,
            },
            _ => return false,
        };
        let Some(name) = name_of(text) else {
            return false;
        };
        match status {
            Status::Passed | Status::Failed => {
                self.now.running.retain(|t| t.name != name);
                self.now.ran += 1;
                if matches!(status, Status::Failed) {
                    self.now.failed += 1;
                }
            }
            Status::Retrying => {
                let next = attempt.map_or(2, |n| n + 1);
                self.mark(name, now_ms, false, Some(next));
            }
            Status::Slow => {
                let after = slow_after_ms(text);
                self.mark(
                    name,
                    now_ms.saturating_sub(after),
                    true,
                    attempt.filter(|n| *n > 1),
                );
            }
        }
        true
    }

    /// The `Starting N tests across M binaries (K tests skipped)` line: a new run begins.
    fn starting(&mut self, text: &str) -> bool {
        let mut words = text.split_whitespace().skip(1);
        let Some(total) = words.next().and_then(|n| n.parse::<u32>().ok()) else {
            return false;
        };
        if !words.next().is_some_and(|w| w.starts_with("test")) {
            return false;
        }
        let skipped = text
            .split_once('(')
            .and_then(|(_, r)| r.split_whitespace().next())
            .and_then(|n| n.parse::<u32>().ok())
            .unwrap_or(0);
        *self = Reader {
            now: TestProgress {
                total: Some(total),
                skipped,
                ..TestProgress::default()
            },
            done: false,
        };
        true
    }

    /// Test NAME runs: SINCE_MS is when it started; SLOW, that the tool calls it slow; RETRY, its attempt after the first.
    fn mark(&mut self, name: &str, since_ms: u64, slow: bool, retry: Option<u32>) {
        match self.now.running.iter_mut().find(|t| t.name == name) {
            Some(t) => {
                t.slow |= slow;
                if retry.is_some() {
                    t.retry = retry;
                }
                if slow {
                    t.since_ms = t.since_ms.min(since_ms);
                }
            }
            None => self.now.running.push(RunningTest {
                name: name.to_string(),
                since_ms,
                slow,
                retry,
            }),
        }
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
