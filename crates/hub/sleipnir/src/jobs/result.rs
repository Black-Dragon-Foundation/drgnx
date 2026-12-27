//! `result.json`: what job-exec writes in the attempt's folder before it exits, and what the scheduler records.

use super::parse::{Counts, RowVerdict};
use forseti::{Grant, Verdict};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::Path;

/// One row's result, as the `row` frames carry it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowResult {
    pub name: String,
    pub verdict: RowVerdict,
    pub attempt: u32,
    pub machine: String,
    /// A few lines of the failure, as the tool printed them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
}

impl RowResult {
    /// ROW as attempt ATTEMPT on MACHINE reported it.
    pub fn of(row: &forseti::Row, attempt: u32, machine: &str) -> RowResult {
        RowResult {
            name: row.name.clone(),
            verdict: RowVerdict::of(row),
            attempt,
            machine: machine.to_string(),
            excerpt: row.excerpt.clone(),
        }
    }
}

/// A process kind's peak: the command, its unit (what the preset's `unit-from-argv` captures from its argv, else its
/// first path argument) and the biggest resident size one such process reached.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Peak {
    pub comm: String,
    pub unit: String,
    pub peak_mib: u64,
}

/// The step a failed attempt ended in: its number, how many there were, how it ended and the last lines of its output.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepEnd {
    /// 1-based.
    pub index: u32,
    /// How many steps the job has (1 for a job of one command).
    pub of: u32,
    /// Its exit code; none: a signal, or it never started.
    pub exit: Option<i32>,
    pub signal: Option<i32>,
    /// The last lines of its output: at most 20, at most 4 KiB.
    pub tail: Vec<String>,
}

/// The disk counters of the job's slice when its command had ended, read before the slice goes: the last minute of the
/// disk's recording (`serve::disk_minutes`) ends with them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskEnd {
    /// The time of the read, ms since the epoch.
    pub at_ms: u64,
    /// `total` of `io.pressure` `full`, µs.
    pub wait_us: u64,
    /// Bytes, of `io.stat`.
    pub read: u64,
    pub written: u64,
}

/// An attempt's result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ResultJson {
    pub verdict: Verdict,
    /// The step a verdict that is not a pass ended in; none for a pass, and for a result an older runner wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<StepEnd>,
    /// The named reason of an `infra` verdict, with its prefix (`infra: setup`); none otherwise.
    pub infra: Option<String>,
    pub counts: Counts,
    pub rows: Vec<RowResult>,
    /// The failed and crashed rows' names.
    pub failing: Vec<String>,
    pub machine: String,
    pub grant: Grant,
    pub wall_s: f64,
    pub cpu_s: f64,
    /// The job's peak non-reclaimable memory, MiB (`forseti::HistRow::mem_peak_mib` says what that is, on every OS).
    pub mem_peak_mib: u64,
    /// The job slice's `memory.peak`, which counts the page cache too, MiB (0: none). For diagnosis only: sizing never
    /// reads it.
    #[serde(default)]
    pub peak_with_cache_mib: u64,
    /// What the job read and wrote on disk, MiB (its cgroup's `io.stat`, a stacked device's bytes once; rounded up); 0:
    /// not measured. The hub's history turns it into the job's expected MiB/s.
    #[serde(default)]
    pub io_mib: u64,
    /// The part of [`Self::io_mib`] that it wrote, MiB (rounded up).
    #[serde(default)]
    pub written_mib: u64,
    /// Its disk counters at its end; none: this machine has none (a Mac), or its slice did not read. The runner takes it out
    /// of what the hub gets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_end: Option<DiskEnd>,
    /// A watched job's (a Mac's: no kernel cap) peak past its grant, MiB; none where the kernel enforces the cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_overshoot_mib: Option<u64>,
    /// The biggest processes by command and unit, MiB, biggest first (`peaks`); none: not sampled.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peaks: Vec<Peak>,
    /// What the job's compiler cache did for it (its `stats`, read after the job); none: the job named no cache with
    /// stats, the stats command gave nothing, or the cache did not work for the job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<super::cachestats::CacheStats>,
    /// What a traced stage read (recorded keys): the helper's recording, reduced; none: the stage was not traced, or the
    /// recorder ended before the job (the verdict is then `infra: recorder`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded: Option<forseti::recorded::Recorded>,
    /// The attempt's phases as the runner measured them, in the order they ended ([`super::phases`]): the checkout, the
    /// output folders, the launch, the setup, the command and the result's making. None for a result an older runner wrote.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub phases: Vec<forseti::phase_row::PhaseRow>,
    /// Something outside the job slowed it (paused, throttled); its time is not a fair sample.
    pub disturbed: bool,
    /// The attempt's log.
    pub log: String,
}

/// The file name.
pub const RESULT: &str = "result.json";

impl ResultJson {
    /// Writes it into DIR by rename, so a reader never sees half of it.
    pub fn write(&self, b: &saman::Blocking, dir: &Path) -> io::Result<()> {
        eitri::replace_file(
            b,
            std::path::Path::new(&dir.join(RESULT)),
            AsRef::<[u8]>::as_ref(&serde_json::to_vec_pretty(self).map_err(io::Error::other)?),
        )
        .map_err(io::Error::from)
    }

    /// Reads DIR's.
    pub fn read(b: &saman::Blocking, dir: &Path) -> io::Result<ResultJson> {
        serde_json::from_slice(&eitri::fs::read(b, dir.join(RESULT))?).map_err(io::Error::other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [D] The keys a reader (the hub, jobq's store) relies on, and a round trip through the file.
    #[test]
    fn result_json_shape() {
        saman::entry(|b| {
            let r = ResultJson {
                verdict: Verdict::Infra("setup".into()),
                step: None,
                infra: Some("infra: setup".into()),
                counts: Counts {
                    ran: 2,
                    passed: 1,
                    failed: 1,
                    skipped: 0,
                    crashed: 0,
                },
                rows: vec![RowResult {
                    name: "a::b".into(),
                    verdict: RowVerdict::Fail,
                    attempt: 1,
                    machine: "desk".into(),
                    excerpt: None,
                }],
                failing: vec!["a::b".into()],
                machine: "desk".into(),
                grant: Grant {
                    cores: 2,
                    mem_cap_mib: 4096,
                    reserve_mib: 2048,
                },
                wall_s: 1.5,
                cpu_s: 0.25,
                mem_peak_mib: 300,
                peak_with_cache_mib: 900,
                io_mib: 12,
                written_mib: 9,
                disk_end: None,
                mem_overshoot_mib: None,
                peaks: vec![],
                cache: None,
                recorded: None,
                phases: vec![],
                disturbed: false,
                log: "/r/jobs/a.1/a.1.log".into(),
            };
            let v = serde_json::to_value(&r).unwrap();
            let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
            keys.sort();
            assert_eq!(
                keys,
                [
                    "counts",
                    "cpu_s",
                    "disturbed",
                    "failing",
                    "grant",
                    "infra",
                    "io_mib",
                    "log",
                    "machine",
                    "mem_peak_mib",
                    "peak_with_cache_mib",
                    "rows",
                    "verdict",
                    "wall_s",
                    "written_mib"
                ]
            );
            let mut ck: Vec<&str> = v["counts"]
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            ck.sort();
            assert_eq!(ck, ["crashed", "failed", "passed", "ran", "skipped"]);
            assert_eq!(v["rows"][0]["verdict"], "fail");
            let d = tempfile::tempdir().unwrap();
            r.write(b, d.path()).unwrap();
            assert_eq!(ResultJson::read(b, d.path()).unwrap(), r);
            assert!(!eitri::fs::present(b, d.path().join(".result.json.tmp")));
        })
        .unwrap();
    }

    fn passing() -> ResultJson {
        ResultJson {
            verdict: Verdict::Pass,
            step: None,
            infra: None,
            counts: Counts::default(),
            rows: vec![],
            failing: vec![],
            machine: "desk".into(),
            grant: Grant {
                cores: 1,
                mem_cap_mib: 512,
                reserve_mib: 256,
            },
            wall_s: 1.0,
            cpu_s: 0.5,
            mem_peak_mib: 1,
            peak_with_cache_mib: 1,
            io_mib: 0,
            written_mib: 0,
            disk_end: None,
            mem_overshoot_mib: None,
            peaks: vec![],
            cache: None,
            recorded: None,
            phases: vec![],
            disturbed: false,
            log: "l".into(),
        }
    }

    /// [D] The phase rows go into the file and come back, with a name this reader does not know.
    #[test]
    fn a_result_carries_its_phase_rows() {
        saman::entry(|b| {
            let mut r = passing();
            r.phases = vec![
                forseti::phase_row::PhaseRow {
                    phase: "command".into(),
                    start: 100,
                    secs: 2.5,
                },
                forseti::phase_row::PhaseRow {
                    phase: "a-phase-of-a-newer-runner".into(),
                    start: 103,
                    secs: 0.5,
                },
            ];
            let v = serde_json::to_value(&r).unwrap();
            assert_eq!(v["phases"][0]["phase"], "command");
            assert_eq!(v["phases"][1]["phase"], "a-phase-of-a-newer-runner");
            let d = tempfile::tempdir().unwrap();
            r.write(b, d.path()).unwrap();
            assert_eq!(ResultJson::read(b, d.path()).unwrap(), r);
        })
        .unwrap();
    }

    /// [D] A result that an older runner wrote has no `phases`, and reads with none; a result with none writes no key.
    #[test]
    fn a_result_of_an_older_runner_has_no_phase_rows() {
        let mut v = serde_json::to_value(passing()).unwrap();
        assert!(v.get("phases").is_none());
        v.as_object_mut().unwrap().remove("phases");
        let r: ResultJson = serde_json::from_value(v).unwrap();
        assert!(r.phases.is_empty());
    }
}
