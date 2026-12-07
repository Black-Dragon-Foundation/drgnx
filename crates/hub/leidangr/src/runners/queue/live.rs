//! What the queue's owner knows of its running jobs that no store keeps: how far each one's tests are, and when it last
//! showed life (CPU, output, test progress). Both are live facts: not persisted, set again by the next frame after a
//! restart. The owner thread is the one writer ([`Core::live`]); every reader asks it at read time.

use std::collections::BTreeMap;

use runstav::methods::runners as wire;
use runstav::methods::runners::TestCounts;
use sleipnir::proto::TestProgress;

/// When a running job last showed life, by the hub's clock at receipt (seconds since the epoch). A runner's own clock
/// is never read here: a runner whose clock is minutes off does not make a job quiet, or never quiet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Activity {
    /// The attempt started or reattached.
    pub since: u64,
    /// The last time the runner (or the hub's own supervision) saw CPU above the guard's floor.
    pub cpu_at: Option<u64>,
    /// The last time the log grew.
    pub log_at: Option<u64>,
    /// The last time a `tests` frame came.
    pub tests_at: Option<u64>,
}

/// Since when A has been quiet: the latest of its facts, when it is QUIET_MIN minutes or more before NOW; none otherwise.
pub fn quiet_since(a: &Activity, now: u64, quiet_min: u64) -> Option<u64> {
    let latest = [Some(a.since), a.cpu_at, a.log_at, a.tests_at]
        .into_iter()
        .flatten()
        .max()
        .unwrap_or(a.since);
    (now >= latest.saturating_add(quiet_min.saturating_mul(60))).then_some(latest)
}

/// A sign of life of a running job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fact {
    /// CPU above the guard's floor.
    Cpu,
    /// The log grew.
    Log,
    /// A `tests` frame came.
    Tests,
}

/// The live facts of the running jobs, by job id.
#[derive(Debug, Default)]
pub(super) struct Live {
    tests: BTreeMap<String, TestProgress>,
    activity: BTreeMap<String, Activity>,
}

impl Live {
    /// Job ID's attempt started or reattached at NOW: its quiet clock begins.
    pub(super) fn begin(&mut self, id: &str, now: u64) {
        self.activity.insert(
            id.to_string(),
            Activity {
                since: now,
                ..Activity::default()
            },
        );
    }

    /// Job ID showed life at NOW. A job with no clock yet (one here, whose first reading this is) begins it now.
    pub(super) fn touch(&mut self, id: &str, now: u64, fact: Fact) {
        let a = self.activity.entry(id.to_string()).or_insert(Activity {
            since: now,
            ..Activity::default()
        });
        match fact {
            Fact::Cpu => a.cpu_at = Some(now),
            Fact::Log => a.log_at = Some(now),
            Fact::Tests => a.tests_at = Some(now),
        }
    }

    /// Job ID's tests are P at NOW (a sign of life too).
    pub(super) fn set_tests(&mut self, id: &str, p: TestProgress, now: u64) {
        self.tests.insert(id.to_string(), p);
        self.touch(id, now, Fact::Tests);
    }

    /// Keeps the live facts of the jobs IDS only: a job that ended here (a local one has no frame to end it) goes.
    pub(super) fn retain(&mut self, ids: &std::collections::BTreeSet<String>) {
        self.tests.retain(|id, _| ids.contains(id));
        self.activity.retain(|id, _| ids.contains(id));
    }

    /// The tests of job ID as its runner last told them.
    pub(super) fn tests(&self, id: &str) -> Option<&TestProgress> {
        self.tests.get(id)
    }

    /// Job ID ended or went back to the queue: nothing live is kept of it.
    pub(super) fn end(&mut self, id: &str) {
        self.tests.remove(id);
        self.activity.remove(id);
    }

    /// Job ID's quiet mark at NOW, when it has been quiet QUIET_MIN minutes or more.
    pub(super) fn quiet_at(&self, id: &str, now: u64, quiet_min: u64) -> Option<u64> {
        self.activity
            .get(id)
            .and_then(|a| quiet_since(a, now, quiet_min))
    }

    /// Job ID's live facts for its row at NOW.
    pub(super) fn row(&self, id: &str, now: u64, quiet_min: u64) -> LiveRow {
        LiveRow {
            tests: self.tests(id).map(|p| TestCounts {
                ran: p.ran,
                total: p.total,
                failed: p.failed,
                skipped: p.skipped,
            }),
            quiet_since: self.quiet_at(id, now, quiet_min),
        }
    }
}

/// A running job's live facts, as its row shows them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LiveRow {
    pub tests: Option<TestCounts>,
    pub quiet_since: Option<u64>,
}

/// PROGRESS as the wire says it (`runstav`'s copy, which has the schema).
pub fn progress_wire(p: &TestProgress) -> wire::TestProgress {
    wire::TestProgress {
        ran: p.ran,
        total: p.total,
        failed: p.failed,
        skipped: p.skipped,
        running: p
            .running
            .iter()
            .map(|r| wire::RunningTest {
                name: r.name.clone(),
                since_ms: r.since_ms,
                slow: r.slow,
                retry: r.retry,
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] pure (D5): the mark is the latest fact, once it is N minutes old; a job with no fact is quiet from its start
    #[test]
    fn quiet_since_is_the_latest_fact_when_n_minutes_old() {
        let a = Activity {
            since: 0,
            cpu_at: Some(0),
            log_at: Some(300),
            tests_at: Some(420),
        };
        assert_eq!(quiet_since(&a, 1020, 10), Some(420));
        assert_eq!(quiet_since(&a, 1000, 10), None);
        let none = Activity {
            since: 0,
            ..Activity::default()
        };
        assert_eq!(quiet_since(&none, 600, 10), Some(0));
        assert_eq!(quiet_since(&none, 599, 10), None);
        // the unit is whole minutes: 1 minute is 60 s
        assert_eq!(quiet_since(&none, 60, 1), Some(0));
    }
}
