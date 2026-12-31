//! Why a running job waits for the disk, in words (`jobs why`), and the line of a machine that removes down to its disk
//! limit (`jobs`). One look with the live telemetry: the watch ends after the first answer. A value that the hub does not
//! have gives no sentence, never a zero.

use runstav::methods::runners::{TelemetryBatch, TelemetrySample};
use serde_json::Value;
use std::collections::BTreeMap;
use tokio::sync::oneshot;

use super::disk::DiskView;
use forseti::disk::ItemState;

/// The share of the last 10 seconds, percent, from which `jobs why` says that a job waits for the disk.
const STALLED_PCT: f64 = 25.0;

/// What a runner's disk report says of the limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limit {
    /// What drgnx keeps there, and what it may keep, bytes.
    pub kept: u64,
    pub limit: u64,
    /// Some item there may go now.
    pub may_go: bool,
}

/// The limit of VIEW; none when the hub has no policy for that disk.
pub fn limit_of(view: &DiskView) -> Option<Limit> {
    let limit = view.policy.as_ref()?.total;
    let may_go = view
        .items
        .iter()
        .any(|(_, s)| matches!(s, ItemState::Idle | ItemState::Evictable));
    Some(Limit {
        kept: view.ours,
        limit,
        may_go,
    })
}

/// Bytes as whole GB, a started one counted: a disk over its limit is never "0 GB over".
fn gb(bytes: u64) -> u64 {
    bytes.div_ceil(sleipnir::sync::guard::GB)
}

/// The line of a machine whose cleaning for the limit runs.
pub fn over_line(l: Limit) -> Option<String> {
    (l.kept > l.limit && l.may_go).then(|| {
        format!(
            "disk {} GB over its limit, removing old results",
            gb(l.kept - l.limit)
        )
    })
}

fn value(s: &TelemetrySample, metric: &str) -> Option<f64> {
    s.values
        .iter()
        .find(|v| v.metric == metric)
        .map(|v| v.value)
}

/// The paragraph of `jobs why` for job JOB from the SAMPLES of its runner's jobs; NAMES says each job's stage. None
/// below [`STALLED_PCT`], and none when the job's own figure is missing.
pub fn paragraph(
    job: &str,
    samples: &[TelemetrySample],
    names: &BTreeMap<String, String>,
    limit: Option<Limit>,
) -> Vec<String> {
    // the newest sample of each job
    let mut newest: BTreeMap<&str, &TelemetrySample> = BTreeMap::new();
    for s in samples.iter().filter(|s| s.level == "job") {
        let held = newest.entry(&s.id).or_insert(s);
        if s.at_ms >= held.at_ms {
            *held = s;
        }
    }
    let Some(share) = newest.get(job).and_then(|s| value(s, "psi_io")) else {
        return Vec::new();
    };
    if share < STALLED_PCT {
        return Vec::new();
    }
    let mut out = vec![format!(
        "In the last 10 seconds it waited for the disk {share:.0} % of the time."
    )];
    let mut others: Vec<(f64, &str)> = newest
        .iter()
        .filter(|(id, _)| **id != job)
        .filter_map(|(id, s)| Some((value(s, "io_mibs")?, *id)))
        .filter(|(moved, _)| *moved >= 0.5)
        .collect();
    others.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    let named = |id: &str| match names.get(id) {
        Some(stage) => format!("{stage} {id}"),
        None => id.to_string(),
    };
    out.push(match others.as_slice() {
        [] => "No other job uses the disk: this is its own work.".to_string(),
        [(a, x)] => format!("Beside it, {} moves {a:.0} MB/s.", named(x)),
        [(a, x), (b, y), ..] => format!(
            "Beside it, {} moves {a:.0} MB/s and {} {b:.0} MB/s.",
            named(x),
            named(y)
        ),
    });
    if let Some(l) = limit {
        out.push(if l.kept <= l.limit {
            "The disk is under its limit. drgnx pauses no job for this: that would make all jobs later."
                .to_string()
        } else if l.may_go {
            format!(
                "The disk is {} GB over its limit of {} GB: drgnx removes old results now.",
                gb(l.kept - l.limit),
                gb(l.limit)
            )
        } else {
            format!(
                "The disk is {} GB over its limit, and what is left is in use or needed soon.",
                gb(l.kept - l.limit)
            )
        });
    }
    out
}

/// A sink that takes the first batch and then says it is gone, so the watch ends; and where that batch comes out.
pub fn one_look() -> (
    super::telemetry::Sink,
    oneshot::Receiver<Vec<TelemetrySample>>,
) {
    let (tx, rx) = oneshot::channel();
    let mut tx = Some(tx);
    let sink = Box::new(move |data: Value| {
        if let Some(tx) = tx.take()
            && let Ok(batch) = serde_json::from_value::<TelemetryBatch>(data)
        {
            saman::delivered(tx.send(batch.samples), "a look at a runner's jobs");
        }
        false
    });
    (sink, rx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use runstav::methods::runners::TelemetryValue;

    const GB: u64 = sleipnir::sync::guard::GB;

    fn sample(id: &str, psi: Option<f64>, mibs: Option<f64>) -> TelemetrySample {
        let values = [("psi_io", psi), ("io_mibs", mibs)]
            .into_iter()
            .filter_map(|(metric, v)| {
                v.map(|value| TelemetryValue {
                    metric: metric.to_string(),
                    value,
                })
            })
            .collect();
        TelemetrySample {
            at_ms: 1,
            level: "job".to_string(),
            id: id.to_string(),
            values,
        }
    }

    fn names() -> BTreeMap<String, String> {
        [("x1a2c", "build"), ("x1a2d", "clippy")]
            .into_iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    fn limit(kept: u64, may_go: bool) -> Option<Limit> {
        Some(Limit {
            kept: kept * GB,
            limit: 170 * GB,
            may_go,
        })
    }

    // [D] pure: the three sentences of a stalled job beside two others on a disk over its limit; the largest two only
    #[test]
    fn a_stalled_job_says_who_shares_the_disk_and_what_drgnx_does() {
        let samples = [
            sample("me", Some(45.0), Some(3.0)),
            sample("x1a2d", Some(5.0), Some(6.0)),
            sample("x1a2c", Some(9.0), Some(43.0)),
            sample("tiny", None, Some(1.0)),
        ];
        assert_eq!(
            paragraph("me", &samples, &names(), limit(182, true)),
            [
                "In the last 10 seconds it waited for the disk 45 % of the time.",
                "Beside it, build x1a2c moves 43 MB/s and clippy x1a2d 6 MB/s.",
                "The disk is 12 GB over its limit of 170 GB: drgnx removes old results now.",
            ]
        );
    }

    // [D] pure: alone, under the limit, and over a limit that nothing may be removed for
    #[test]
    fn each_other_case_has_its_sentence() {
        let alone = [sample("me", Some(25.0), None)];
        let said = paragraph("me", &alone, &names(), limit(100, true));
        assert_eq!(
            said[1..],
            [
                "No other job uses the disk: this is its own work.",
                "The disk is under its limit. drgnx pauses no job for this: that would make all jobs later.",
            ]
        );
        let said = paragraph("me", &alone, &names(), limit(182, false));
        assert_eq!(
            said[2],
            "The disk is 12 GB over its limit, and what is left is in use or needed soon."
        );
    }

    // [D] pure: under 25 %, or with no figure, there is no paragraph; a missing limit gives no sentence of it
    #[test]
    fn a_missing_value_gives_no_sentence() {
        for psi in [Some(24.9), None] {
            let s = [sample("me", psi, Some(50.0))];
            assert!(paragraph("me", &s, &names(), limit(182, true)).is_empty());
        }
        assert!(paragraph("me", &[], &names(), None).is_empty());
        let s = [sample("me", Some(60.0), None)];
        assert_eq!(paragraph("me", &s, &names(), None).len(), 2);
    }

    // [D] pure: the line of `jobs` stands only while the limit's cleaning can run
    #[test]
    fn the_machine_line_says_the_cleaning() {
        assert_eq!(
            limit(182, true).and_then(over_line).as_deref(),
            Some("disk 12 GB over its limit, removing old results")
        );
        assert_eq!(limit(182, false).and_then(over_line), None);
        assert_eq!(limit(170, true).and_then(over_line), None);
    }

    // [D] pure: the first batch comes out and the sink says it is gone, so the relay ends the watch
    #[test]
    fn the_watch_ends_after_one_look() {
        let (mut sink, mut rx) = one_look();
        let batch =
            serde_json::json!({"watch": 1, "runner": "r1", "every_ms": 1000, "samples": []});
        assert!(!sink(batch));
        assert_eq!(rx.try_recv().ok(), Some(Vec::new()));
    }
}
