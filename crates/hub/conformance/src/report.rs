//! What a run prints, and the perf file.

use annall::out_line;
use serde_json::{Value, json};
use std::path::Path;

pub enum Outcome {
    Pass,
    Skip {
        reason: String,
        excused: bool,
    },
    Fail(String),
    /// A `pending` row that failed, as its mark expects: no failure.
    Pending {
        reason: String,
        what: String,
    },
}

#[derive(Default)]
pub struct Report {
    pub passed: usize,
    pub skipped: usize,
    pub unexcused_skips: usize,
    pub pending: usize,
    pub failed: usize,
    /// `measure` results: (name, milliseconds of each repeat).
    pub perf: Vec<(String, Vec<f64>)>,
    /// The rows this run ran: (name, milliseconds it took), in the order they ran.
    pub timed: Vec<(String, f64)>,
}

impl Report {
    /// Print the scenario's line and count it.
    pub fn add(&mut self, name: &str, outcome: &Outcome) {
        match outcome {
            Outcome::Pass => {
                self.passed += 1;
                out_line(&format!("PASS {name}"));
            }
            Outcome::Skip { reason, excused } => {
                self.skipped += 1;
                if !excused {
                    self.unexcused_skips += 1;
                }
                out_line(&format!("SKIP {name} ({reason})"));
            }
            Outcome::Fail(what) => {
                self.failed += 1;
                out_line(&format!("FAIL {name}: {what}"));
            }
            Outcome::Pending { reason, what } => {
                self.pending += 1;
                out_line(&format!("PENDING {name} ({reason}): {what}"));
            }
        }
    }

    pub fn summary(&self) -> String {
        let pending = if self.pending > 0 {
            format!(", {} pending", self.pending)
        } else {
            String::new()
        };
        format!(
            "{} passed, {} skipped{pending}, {} failed",
            self.passed, self.skipped, self.failed
        )
    }

    /// Exit 0 only with no FAIL; with `--require-all` a SKIP fails too unless its tag excuses it.
    pub fn exit_code(&self, require_all: bool) -> i32 {
        i32::from(self.failed > 0 || (require_all && self.unexcused_skips > 0))
    }

    /// The N slowest rows this run ran, the slowest first, one line each (the run's summary lists them).
    pub fn slowest_lines(&self, n: usize) -> Vec<String> {
        let mut rows: Vec<&(String, f64)> = self.timed.iter().collect();
        rows.sort_by(|a, b| b.1.total_cmp(&a.1));
        rows.into_iter()
            .take(n)
            .enumerate()
            .map(|(i, (name, ms))| format!("domr: slowest {}: {:.1} s {name}", i + 1, ms / 1000.0))
            .collect()
    }

    /// One line for the shard: how many rows it ran and how long they took in all.
    pub fn shard_line(&self, label: &str) -> String {
        let total: f64 = self.timed.iter().map(|(_, ms)| ms).sum();
        format!(
            "domr: shard {label}: {} rows, {:.1} s",
            self.timed.len(),
            total / 1000.0
        )
    }

    /// The perf file's text: the measurements and, for the shard balance, the time of each row this run ran.
    pub(crate) fn perf_json(&self) -> Value {
        let rows: Vec<Value> = self
            .perf
            .iter()
            .map(|(name, ms)| {
                let mut sorted = ms.clone();
                sorted.sort_by(f64::total_cmp);
                let median = sorted.get(sorted.len() / 2).copied().unwrap_or(0.0);
                json!({"name": name, "repeats": ms.len(), "ms": ms, "median_ms": median})
            })
            .collect();
        let cases: Vec<Value> = self
            .timed
            .iter()
            .map(|(name, ms)| json!({"name": name, "ms": ms}))
            .collect();
        json!({"measurements": rows, "cases": cases})
    }

    pub(crate) fn write_perf(&self, b: &saman::Blocking, path: &Path) -> Result<(), String> {
        let text = serde_json::to_string_pretty(&self.perf_json()).map_err(|e| e.to_string())?;
        eitri::fs::write(b, path, text + "\n")
            .map_err(|e| format!("cannot write {}: {e}", path.display()))
    }
}

/// A run's outcome under the row's `pending` mark (none: as it ran).  A pending row that fails is expected; one that
/// passes is a failure, so the mark is removed once its task lands.
pub fn judge(ran: Result<(), String>, pending: Option<&str>) -> Outcome {
    match (ran, pending) {
        (Ok(()), None) => Outcome::Pass,
        (Err(what), None) => Outcome::Fail(what),
        (Err(what), Some(reason)) => Outcome::Pending {
            reason: reason.to_string(),
            what,
        },
        (Ok(()), Some(reason)) => Outcome::Fail(format!(
            "it passes now: remove its \"pending\" mark ({reason})"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pending_row_fails_as_expected_and_a_pass_fails_the_run() {
        let mut r = Report::default();
        r.add("p", &judge(Err("step 3".into()), Some("Task 16a")));
        assert_eq!((r.pending, r.failed), (1, 0));
        assert_eq!(r.exit_code(true), 0);
        assert_eq!(r.summary(), "0 passed, 0 skipped, 1 pending, 0 failed");
        r.add("q", &judge(Ok(()), Some("Task 16a")));
        assert_eq!(r.failed, 1, "a pending row that passes fails the run");
        assert!(matches!(judge(Ok(()), None), Outcome::Pass));
        assert!(matches!(judge(Err(String::new()), None), Outcome::Fail(_)));
    }

    fn timed(rows: &[(&str, f64)]) -> Report {
        Report {
            timed: rows.iter().map(|(n, ms)| (n.to_string(), *ms)).collect(),
            ..Report::default()
        }
    }

    /// [D] The summary names the slowest rows, the slowest first, and the shard's rows and time.
    #[test]
    fn the_slowest_rows_and_the_shard_time_are_printed() {
        let r = timed(&[("a/fast", 20.0), ("b/slow", 61_500.0), ("c/mid", 1_200.0)]);
        let lines = r.slowest_lines(2);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines[0].contains("b/slow") && lines[0].contains("61.5 s"),
            "{lines:?}"
        );
        assert!(
            lines[1].contains("c/mid") && lines[1].contains("1.2 s"),
            "{lines:?}"
        );
        let shard = r.shard_line("2/4");
        assert!(
            shard.contains("2/4") && shard.contains("3 rows") && shard.contains("62.7 s"),
            "{shard}"
        );
    }

    /// [D] The perf file keeps each row's time (the next run's balance hint reads them back).
    #[test]
    fn the_perf_file_holds_the_time_of_each_row() {
        let r = timed(&[("a/b", 1500.5)]);
        let v = r.perf_json();
        assert_eq!(v["cases"][0]["name"], "a/b");
        assert_eq!(v["cases"][0]["ms"], 1500.5);
        assert!(v["measurements"].as_array().is_some_and(Vec::is_empty));
    }

    #[test]
    fn exit_codes() {
        let mut r = Report {
            skipped: 1,
            unexcused_skips: 1,
            ..Report::default()
        };
        assert_eq!(r.exit_code(false), 0);
        assert_eq!(
            r.exit_code(true),
            1,
            "--require-all fails a skip nothing excuses"
        );
        r.unexcused_skips = 0;
        assert_eq!(r.exit_code(true), 0);
        r.failed = 1;
        assert_eq!(r.exit_code(false), 1);
    }
}
