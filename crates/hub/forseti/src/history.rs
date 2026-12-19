//! History and expected times: every finished job leaves a row, and the next run's expected time, CPU and memory come
//! from the rows of the same key.

use serde::{Deserialize, Serialize};

use crate::model::{Expected, Grant, JobSpec, Verdict};

/// With no history at all, a job is expected to take this long.
pub const DEFAULT_MINUTES: f64 = 10.0;
/// The runs a median (the time, the CPU, the wall, the disk) is taken over.
pub const LAST_RUNS: usize = 5;
/// The runs the expected memory (the p95 that sizes a small job's start gap) is taken over.
const EXPECTED_RUNS: usize = 10;
/// Until the two-set prune: how many rows the queue's list keeps per key and machine.
pub const KEEP_ROWS: usize = 10;

/// Whether a run borrowed an output folder, and whether that folder was built at the same lock and toolchain epoch (the
/// slot's key). A run with no history of it (a migrated row) counts as `SameEpoch`: warm.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reuse {
    None,
    OtherEpoch,
    #[default]
    SameEpoch,
}

impl Reuse {
    /// The word the store keeps.
    pub fn word(self) -> &'static str {
        match self {
            Reuse::None => "none",
            Reuse::OtherEpoch => "other-epoch",
            Reuse::SameEpoch => "same-epoch",
        }
    }

    /// The value of a stored WORD; an unknown word is a migrated row's, so `SameEpoch`.
    pub fn from_word(word: &str) -> Reuse {
        match word {
            "none" => Reuse::None,
            "other-epoch" => Reuse::OtherEpoch,
            _ => Reuse::SameEpoch,
        }
    }
}

/// What a run was predicted to be at its start: a cold build (all of its work) or a warm one (a reused folder at the
/// same epoch with no heavy unit to rebuild).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Predicted {
    Cold,
    Warm,
}

/// What `HistRow::mem_peak_mib` means, as a number the row carries. Basis 2 is the job's `need`: `anon + shmem + (kernel −
/// slab_reclaimable)` (see [`HistRow::mem_peak_mib`]); basis 1 left the reclaimable slab in; a row without the field (basis
/// 0) counted the job's page cache too (Linux's `memory.peak`), which a build's written files inflated to many GiB, so an
/// estimate ignores it ([`crate::estimate`]).
pub const MEM_BASIS: u32 = 2;

fn old_mem_basis() -> u32 {
    0
}

/// What a row says about the sizing of its run (the design `2026-12-06-job-sizing`, §5.1). A row made now (`default`)
/// is a warm run that was not censored, with the current [`MEM_BASIS`]; a stored row that lacks the field has basis 0.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RowSizing {
    /// What the row's `mem_peak_mib` counts ([`MEM_BASIS`]); a stored row of an older definition has 0.
    #[serde(default = "old_mem_basis")]
    pub mem_basis: u32,
    /// The true need is above `mem_peak_mib`: the run ended `oom` (the peak is its cap), or the ladder evicted it
    /// while it used more than its reservation (the peak is its use then).
    #[serde(default)]
    pub censored_mem: bool,
    /// The `{jobs}` the run had; 0: the run took none.
    #[serde(default)]
    pub jobs: u32,
    #[serde(default)]
    pub reuse: Reuse,
    /// The prediction at the run's start; none: made before the prediction existed.
    #[serde(default)]
    pub predicted: Option<Predicted>,
    /// The reservation the run would have had as a warm run (`warm × reserve-margin`), MiB; 0: it had no warm figure.
    /// A warm prediction is a hit when the peak is at or under it.
    #[serde(default)]
    pub warm_figure_mib: u64,
    /// `cpu_s ≥ 0.9 × cores × wall_s`: the run used all its cores.
    #[serde(default)]
    pub censored_cpu: bool,
    /// The run's biggest processes by unit: `(unit, peak MiB)`, the 20 biggest.
    #[serde(default)]
    pub units: Vec<(String, u64)>,
    /// The most compilers (`rustc`) the run's cgroup ran at one look: what a job in the jobserver measured of its own
    /// parallelism (its result's `parallel.peak_rustc`); 0: it took no part, or none was measured. A floor of the key's
    /// useful parallelism ([`crate::estimate`]): CPU time over wall time under-reads it when the machine was loaded.
    #[serde(default)]
    pub peak_par: u32,
}

impl Default for RowSizing {
    /// A row made now: the current peak definition, and the migrated row's other fields (warm, not censored).
    fn default() -> RowSizing {
        RowSizing {
            mem_basis: MEM_BASIS,
            censored_mem: false,
            jobs: 0,
            reuse: Reuse::default(),
            predicted: None,
            warm_figure_mib: 0,
            censored_cpu: false,
            units: vec![],
            peak_par: 0,
        }
    }
}

/// One finished run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HistRow {
    pub key: String,
    pub machine: String,
    pub grant: Grant,
    pub wall_s: f64,
    pub cpu_s: f64,
    /// The job's peak non-reclaimable memory, MiB, the one definition on every OS: what the job holds that the kernel
    /// cannot take back without hurting it, never its page cache. Linux: the most of `anon + kernel + shmem` of the job's
    /// cgroup (`memory.stat`) seen while it ran. macOS: the most of the sum of its processes' physical footprint, with
    /// the largest child's `ru_maxrss` as a floor. A row of either OS is comparable with the other's, and with admission's
    /// own reading (what `MemAvailable` or the OS's level counts as used). Rows of an older definition carry
    /// `sz.mem_basis` 0 and are ignored by the estimate.
    pub mem_peak_mib: u64,
    pub verdict: Verdict,
    /// Paused, evicted or squeezed while it ran: its time says little.
    pub disturbed: bool,
    pub at: u64,
    /// It found its slot and images in place (a warm start).
    pub warm: bool,
    /// What it left on the disk, GB: its build dir plus its outputs, measured at its end (none: not measured).
    #[serde(default)]
    pub disk_gib: Option<u64>,
    /// What the job's cgroup read and wrote, MiB (`io.stat`); 0: not measured.
    #[serde(default)]
    pub io_mib: u64,
    /// What the row says of the run's sizing.
    #[serde(default)]
    pub sz: RowSizing,
}

/// The key runs of the same work share: the kind, then the suite (a check's stage), the class of the rows selected
/// (the selector dialect and the class it gives the selection, [`crate::dialect::class_of`]) and the tree's size bucket
/// (`Derived::tree_bucket`), or else the command with paths normalised (the job's tree and any
/// `.claude/worktrees/<name>` path become `{tree}`, a `.claude/tmp` path `{tmp}`), so a command run from two worktrees
/// has one history. The project is last in both: one project's runs never size another's (two fixtures' `test` stages
/// are two histories), and the suite's name stays the third part (`jobs history NAME`).
pub fn history_key(spec: &JobSpec) -> String {
    const SEP: char = '\u{1f}';
    let kind = spec.kind.name();
    let project = &spec.project.0;
    if let Some(suite) = &spec.suite {
        let dialect = spec.derived.dialect.as_deref();
        let class = crate::dialect::class_of(dialect, spec.select.as_deref());
        let bucket = spec
            .derived
            .tree_bucket
            .map_or(String::new(), |b| b.to_string());
        let dialect = dialect.unwrap_or("");
        return format!(
            "{kind}{SEP}suite{SEP}{suite}{SEP}{dialect}{SEP}{class}{SEP}{bucket}{SEP}{project}"
        );
    }
    let tree = spec.tree.to_string_lossy();
    let args = normalise_args(&spec.command, &tree);
    format!(
        "{kind}{SEP}cmd{SEP}{}{SEP}project={project}",
        args.join(&SEP.to_string())
    )
}

/// The keys of ALL that are KEY's stage on another tree (a suite key is `kind suite NAME dialect class bucket project`):
/// the same kind, suite, dialect and project, with another tree-size bucket or another selection class. A tree that grew
/// across a power of two, or a filtered run of a stage, has no rows of its own yet; the stage's other keys are its past.
/// Nearest first: the same class by the distance of the bucket, then the other classes. The u8 is the key's bucket.
pub fn sibling_keys<'a>(key: &str, all: impl Iterator<Item = &'a String>) -> Vec<(u8, &'a String)> {
    const SEP: char = '\u{1f}';
    let own: Vec<&str> = key.split(SEP).collect();
    if own.len() != 7 || own[1] != "suite" {
        return vec![];
    }
    let own_bucket: i32 = own[5].parse().unwrap_or(0);
    let mut found: Vec<((bool, i32), u8, &String)> = all
        .filter_map(|k| {
            let p: Vec<&str> = k.split(SEP).collect();
            let same = p.len() == 7
                && p[..4] == own[..4]
                && p[6] == own[6]
                && (p[4] != own[4] || p[5] != own[5]);
            let bucket: u8 = p.get(5)?.parse().ok()?;
            same.then(|| {
                (
                    (p[4] != own[4], (i32::from(bucket) - own_bucket).abs()),
                    bucket,
                    k,
                )
            })
        })
        .collect();
    found.sort();
    found.into_iter().map(|(_, b, k)| (b, k)).collect()
}

/// The start of the path that contains byte `at`: the arg's start, or just after a space, `=` or `:`.
fn path_start(s: &str, at: usize) -> usize {
    s[..at].rfind([' ', '=', ':']).map(|i| i + 1).unwrap_or(0)
}

/// Replaces each path through `marker` (from its start up to the end of `marker`, plus one more component when
/// `with_name`) by `token`.
fn replace_through(s: &str, marker: &str, with_name: bool, token: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find(marker) {
        let start = path_start(rest, i);
        let mut end = i + marker.len();
        if with_name {
            end += rest[end..].find('/').unwrap_or(rest.len() - end);
        }
        out.push_str(&rest[..start]);
        out.push_str(token);
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// The parallelism flags that name a number of jobs: a change of parallelism is never a new key.
const JOBS_FLAGS: [&str; 3] = ["-j", "--jobs", "--build-jobs"];

/// ARGS with the paths normalised ([`normalise`]) and every value of a parallelism flag written as `{jobs}`: `-j 6`,
/// `-j6`, `--jobs=6`, `--build-jobs 4`.
fn normalise_args(args: &[String], tree: &str) -> Vec<String> {
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let mut out = Vec::with_capacity(args.len());
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if JOBS_FLAGS.contains(&a.as_str()) && args.get(i + 1).is_some_and(|n| number(n)) {
            out.push(a.clone());
            out.push("{jobs}".into());
            i += 2;
            continue;
        }
        // `-j6`, `--jobs=6`: written as the two items `-j`, `{jobs}`, the same as `-j 6`
        let joined = JOBS_FLAGS.iter().find_map(|f| {
            let rest = a.strip_prefix(f)?;
            let value = rest.strip_prefix('=').unwrap_or(rest);
            (number(value) && (rest.starts_with('=') || *f == "-j")).then_some(*f)
        });
        match joined {
            Some(f) => {
                out.push(f.to_string());
                out.push("{jobs}".into());
            }
            None => out.push(normalise(a, tree)),
        }
        i += 1;
    }
    out
}

fn normalise(arg: &str, tree: &str) -> String {
    let mut a = if tree.len() > 1 {
        arg.replace(tree.trim_end_matches('/'), "{tree}")
    } else {
        arg.to_string()
    };
    a = replace_through(&a, "/.claude/worktrees/", true, "{tree}");
    replace_through(&a, "/.claude/tmp", false, "{tmp}")
}

/// The last N undisturbed rows that ran to a pass or a red, newest first: an `oom`, a timeout or an eviction ended the
/// run early, so its time, CPU and memory say little of a full run (they teach the estimate, [`crate::estimate`]).
fn last_undisturbed(rows: &[HistRow], n: usize) -> Vec<&HistRow> {
    let mut good: Vec<&HistRow> = rows
        .iter()
        .filter(|r| !r.disturbed && matches!(r.verdict, Verdict::Pass | Verdict::Red))
        .collect();
    good.sort_by_key(|r| std::cmp::Reverse(r.at));
    good.truncate(n);
    good
}

fn median(mut xs: Vec<f64>) -> f64 {
    xs.sort_by(f64::total_cmp);
    let n = xs.len();
    if n.is_multiple_of(2) {
        (xs[n / 2 - 1] + xs[n / 2]) / 2.0
    } else {
        xs[n / 2]
    }
}

/// Time (minutes, × `ratio`), mean CPU and IO of the newest [`LAST_RUNS`] of non-empty `rows` (newest first), and the
/// p95 peak memory (nearest rank) of all of them (up to [`EXPECTED_RUNS`]).
fn from_rows(all: &[&HistRow], ratio: f64) -> Expected {
    let rows = &all[..all.len().min(LAST_RUNS)];
    let minutes = median(rows.iter().map(|r| r.wall_s / 60.0).collect()) * ratio;
    let cpu = rows
        .iter()
        .map(|r| {
            if r.wall_s > 0.0 {
                r.cpu_s / r.wall_s
            } else {
                0.0
            }
        })
        .sum::<f64>()
        / rows.len() as f64;
    // a row of an older peak definition (page cache counted) says nothing of memory
    let mut peaks: Vec<u64> = all
        .iter()
        .filter(|r| r.sz.mem_basis >= MEM_BASIS)
        .map(|r| r.mem_peak_mib)
        .collect();
    peaks.sort_unstable();
    let rank = (peaks.len() * 95).div_ceil(100).max(1);
    Expected {
        minutes,
        cpu,
        mem_p95_mib: peaks.get(rank - 1).copied(),
        io_p95_mbps: io_p95_mbps(rows),
    }
}

/// The p95 (nearest rank) of the bandwidth of the `rows` that measured their IO: `io_mib ÷ wall_s`, MiB/s; none when
/// no row did.
fn io_p95_mbps(rows: &[&HistRow]) -> Option<f64> {
    let mut v: Vec<f64> = rows
        .iter()
        .filter(|r| r.io_mib > 0 && r.wall_s > 0.0)
        .map(|r| r.io_mib as f64 / r.wall_s)
        .collect();
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    let rank = (v.len() * 95).div_ceil(100).max(1);
    Some(v[rank - 1])
}

/// The expected time, CPU and memory:
///
/// - the median of the last 5 undisturbed `rows` (this machine's), with their mean CPU (cores) and the p95 of the
///   peak memory of the last 10;
/// - else the same from `other` machines' rows, the time × `speed_ratio`;
/// - else `suite_default` minutes;
/// - else 10 minutes.
///
/// The last two know no CPU or memory (`Expected::known()` is false).
pub fn expected(
    rows: &[HistRow],
    other: &[HistRow],
    speed_ratio: f64,
    suite_default: Option<f64>,
) -> Expected {
    let own = last_undisturbed(rows, EXPECTED_RUNS);
    if !own.is_empty() {
        return from_rows(&own, 1.0);
    }
    let elsewhere = last_undisturbed(other, EXPECTED_RUNS);
    if !elsewhere.is_empty() {
        return from_rows(&elsewhere, speed_ratio);
    }
    Expected {
        minutes: suite_default.unwrap_or(DEFAULT_MINUTES),
        cpu: 0.0,
        mem_p95_mib: None,
        io_p95_mbps: None,
    }
}

/// The p95 of the wall time, in seconds, of the last 5 undisturbed `rows` (this machine's), else of `other` machines'
/// × `speed_ratio`; none without history. Only passes count: a red says nothing of how long a pass takes (a stage
/// whose image lacks its tool fails in a second). Only runs that began cold count: a start is never known warm when the
/// job is offered, so warm runs (a stage compiled in 19 s) must not box a cold compile. The progress guard's wall is three of it, capped by the pack
/// (`sleipnir::linux::progress::wall_limit`).
pub fn wall_p95_s(rows: &[HistRow], other: &[HistRow], speed_ratio: f64) -> Option<u64> {
    let passes = |rs: &[HistRow]| -> Vec<HistRow> {
        rs.iter()
            .filter(|r| r.verdict == Verdict::Pass && (!r.warm || r.sz.reuse != Reuse::SameEpoch))
            .cloned()
            .collect()
    };
    let (own, other) = (passes(rows), passes(other));
    let (runs, ratio) = match last_undisturbed(&own, LAST_RUNS) {
        own if !own.is_empty() => (own, 1.0),
        _ => (last_undisturbed(&other, LAST_RUNS), speed_ratio),
    };
    let mut walls: Vec<f64> = runs.iter().map(|r| r.wall_s).collect();
    if walls.is_empty() {
        return None;
    }
    walls.sort_by(f64::total_cmp);
    let rank = (walls.len() * 95).div_ceil(100).max(1);
    Some((walls[rank - 1] * ratio).ceil() as u64)
}

/// The fewest cold passes a learned CPU limit is read from: fewer, and the pack's maximum stands.
pub const CPU_LIMIT_MIN_RUNS: usize = 10;
/// How many cold rows of a key and machine the prune keeps ([`crate::estimate::keep`]): the CPU limit needs more than
/// the estimate's `cold-runs` window.
pub const CPU_COLD_KEPT: usize = 20;
/// The least a learned CPU limit is, in CPU seconds.
pub const CPU_LIMIT_FLOOR_S: u64 = 120;

/// The CPU limit of a job, in CPU seconds, from the history of its key: the larger of 3 times the p95 and 2
/// times the largest `cpu_s` of the undisturbed cold passes of the runners SAME_CLASS names (the same CPU model and
/// architecture), and [`CPU_LIMIT_FLOOR_S`]; none under [`CPU_LIMIT_MIN_RUNS`] such runs (the pack's maximum stands).
/// A machine under load stretches a job's wall time, not its CPU time, so this limit does not end a correct job there.
pub fn cpu_limit_s(rows: &[HistRow], same_class: &dyn Fn(&HistRow) -> bool) -> Option<u64> {
    let mut cpu: Vec<f64> = rows
        .iter()
        .filter(|r| {
            r.verdict == Verdict::Pass
                && !r.disturbed
                && (!r.warm || r.sz.reuse != Reuse::SameEpoch)
                && same_class(r)
        })
        .map(|r| r.cpu_s)
        .collect();
    if cpu.len() < CPU_LIMIT_MIN_RUNS {
        return None;
    }
    cpu.sort_by(f64::total_cmp);
    let rank = (cpu.len() * 95).div_ceil(100).max(1);
    let p95 = cpu[rank - 1];
    let max = cpu[cpu.len() - 1];
    let limit = (3.0 * p95).max(2.0 * max).ceil() as u64;
    Some(limit.max(CPU_LIMIT_FLOOR_S))
}

/// A job's disk need, GB: the p95 (nearest rank) of its build dir plus outputs over the last 5 undisturbed `rows` that
/// measured it, else `declared` (the pack's or the starter's `disk_gib`). History replaces the declared value once
/// it has a measurement.
pub fn disk_need_gib(rows: &[HistRow], declared: u32) -> u64 {
    let mut sizes: Vec<u64> = last_undisturbed(rows, LAST_RUNS)
        .iter()
        .filter_map(|r| r.disk_gib)
        .collect();
    if sizes.is_empty() {
        return u64::from(declared);
    }
    sizes.sort_unstable();
    let rank = (sizes.len() * 95).div_ceil(100).max(1);
    sizes[rank - 1]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::spec;

    /// [D] pure (old Task 48): the p95 of what the job left on the disk replaces the pack's need once measured.
    #[test]
    fn history_replaces_the_packs_need() {
        assert_eq!(disk_need_gib(&[], 7), 7);
        let mut rows: Vec<HistRow> = (0..5)
            .map(|i| HistRow {
                disk_gib: Some(10 + i),
                ..row(1.0, 1.0, 512, 100 + i, false)
            })
            .collect();
        assert_eq!(disk_need_gib(&rows, 7), 14);
        rows[4].disturbed = true;
        assert_eq!(disk_need_gib(&rows, 7), 13, "a disturbed run says little");
        for r in &mut rows {
            r.disk_gib = None;
        }
        assert_eq!(
            disk_need_gib(&rows, 7),
            7,
            "no measurement: the declared need"
        );
    }

    fn row(wall_min: f64, cpu: f64, peak: u64, at: u64, disturbed: bool) -> HistRow {
        HistRow {
            key: "k".into(),
            machine: "m".into(),
            grant: Grant {
                cores: 2,
                mem_cap_mib: 4096,
                reserve_mib: 2048,
            },
            wall_s: wall_min * 60.0,
            cpu_s: wall_min * 60.0 * cpu,
            mem_peak_mib: peak,
            verdict: Verdict::Pass,
            disturbed,
            at,
            warm: true,
            disk_gib: None,
            io_mib: 0,
            sz: RowSizing::default(),
        }
    }

    /// [D] pure (Task 10b): the expected IO is the p95 (nearest rank) of the rows' MiB per second; a row that did not
    /// measure its IO counts for nothing, and a job with none has none.
    #[test]
    fn expected_io_is_the_p95_of_the_measured_runs() {
        let io = |wall_min: f64, io_mib: u64, at: u64| HistRow {
            io_mib,
            ..row(wall_min, 1.0, 512, at, false)
        };
        let rows = [
            io(1.0, 600, 1),  // 10 MiB/s
            io(2.0, 2400, 2), // 20
            io(1.0, 3000, 3), // 50
            io(1.0, 0, 4),    // not measured
        ];
        let e = expected(&rows, &[], 1.0, None);
        assert_eq!(e.io_p95_mbps, Some(50.0));
        let e = expected(&rows[3..], &[], 1.0, None);
        assert_eq!(e.io_p95_mbps, None);
        let e = expected(&[], &[], 1.0, None);
        assert_eq!(e.io_p95_mbps, None);
    }

    /// A run that built its output folder from nothing (no folder borrowed): what the wall's p95 is read from.
    fn cold(mut r: HistRow) -> HistRow {
        r.sz.reuse = Reuse::None;
        r
    }

    /// [D] pure (the switch proof run of 2026-12-12: a doctest stage that compiled was stopped at 57 s, three times the 19 s
    /// of its warm runs): a wall limit is read from the runs that began cold, because a start is never known warm when the
    /// job is offered. Warm runs alone give no p95 (the pack's limit stands), and a warm run never lowers the limit of
    /// the cold ones.
    #[test]
    fn the_wall_p95_reads_cold_runs_only() {
        let warm = [row(0.3, 1.0, 1, 1, false), row(0.3, 1.0, 1, 2, false)];
        assert_eq!(wall_p95_s(&warm, &[], 1.0), None, "warm runs alone");
        assert_eq!(wall_p95_s(&[], &warm, 1.0), None, "warm runs elsewhere");
        let mixed = [
            cold(row(4.0, 1.0, 1, 1, false)),
            row(0.3, 1.0, 1, 2, false),
            row(0.3, 1.0, 1, 3, false),
        ];
        assert_eq!(wall_p95_s(&mixed, &[], 1.0), Some(240), "the cold run's");
        // a slot that was cold, whatever its folder (a first start on a runner)
        let first = HistRow {
            warm: false,
            ..row(5.0, 1.0, 1, 4, false)
        };
        assert_eq!(wall_p95_s(&[first], &[], 1.0), Some(300));
    }

    /// [D] pure (design §5.7, the wall): the p95 of the last 5 undisturbed cold runs' wall time here, else elsewhere's ×
    /// the speed ratio, else none (no history: the pack's limit alone).
    #[test]
    fn wall_p95_comes_from_the_last_undisturbed_runs() {
        let rows = [
            row(100.0, 1.0, 1, 1, false), // older than the last 5
            row(10.0, 1.0, 1, 2, false),
            row(12.0, 1.0, 1, 3, false),
            row(500.0, 1.0, 1, 4, true), // disturbed
            row(11.0, 1.0, 1, 5, false),
            row(30.0, 1.0, 1, 6, false),
            row(9.0, 1.0, 1, 7, false),
        ]
        .map(cold);
        assert_eq!(wall_p95_s(&rows, &[], 2.0), Some(1800));
        assert_eq!(wall_p95_s(&[], &rows, 2.0), Some(3600));
        assert_eq!(wall_p95_s(&[], &[], 2.0), None);
    }

    /// [D] pure (step 9 rows v8: a go test stage boxed at 3 s): a red says nothing of how long a pass takes (a stage
    /// whose image lacks its tool fails in a second), so the wall's p95 reads the passes alone; with no pass, none
    #[test]
    fn the_wall_p95_reads_passes_only() {
        let red = |wall_min: f64, at: u64| HistRow {
            verdict: Verdict::Red,
            ..row(wall_min, 1.0, 1, at, false)
        };
        let rows = [row(2.0, 1.0, 1, 1, false), red(0.01, 2), red(0.01, 3)].map(cold);
        assert_eq!(wall_p95_s(&rows, &[], 1.0), Some(120));
        assert_eq!(wall_p95_s(&rows[1..], &[], 1.0), None);
    }

    /// A cold pass of MACHINE that used CPU_S CPU seconds, at time AT.
    fn cpu_row(machine: &str, cpu_s: f64, at: u64) -> HistRow {
        HistRow {
            machine: machine.into(),
            cpu_s,
            ..cold(row(1.0, 1.0, 1, at, false))
        }
    }

    /// [D] pure (proof run 9: an xtask job ended "it ran past its 255 s time box", a wall limit of 3 times a few quiet
    /// wall times, on a loaded laptop): the limit is CPU time, none before 10 cold passes of the runner's class, and the
    /// largest of 3 times the p95, 2 times the largest and the floor.
    #[test]
    fn the_cpu_limit_needs_ten_cold_passes_and_is_the_largest_of_three_bounds() {
        let any = |_: &HistRow| true;
        let nine: Vec<HistRow> = (1..=9).map(|i| cpu_row("m", 100.0, i)).collect();
        assert_eq!(cpu_limit_s(&nine, &any), None, "nine runs are too few");
        let ten: Vec<HistRow> = (1..=10).map(|i| cpu_row("m", 100.0, i)).collect();
        assert_eq!(cpu_limit_s(&ten, &any), Some(300), "3 x the p95");
        let small: Vec<HistRow> = (1..=10).map(|i| cpu_row("m", 20.0, i)).collect();
        assert_eq!(
            cpu_limit_s(&small, &any),
            Some(CPU_LIMIT_FLOOR_S),
            "the floor"
        );
        let mut spiked: Vec<HistRow> = (1..=19).map(|i| cpu_row("m", 100.0, i)).collect();
        spiked.push(cpu_row("m", 1000.0, 20));
        assert_eq!(cpu_limit_s(&spiked, &any), Some(2000), "2 x the largest");
        // a warm run, a disturbed one and a red say nothing of a cold pass's CPU
        let mut mixed = ten.clone();
        mixed[0].warm = true;
        mixed[0].sz.reuse = Reuse::SameEpoch;
        mixed[1].disturbed = true;
        mixed[2].verdict = Verdict::Red;
        assert_eq!(
            cpu_limit_s(&mixed, &any),
            None,
            "seven cold passes are too few"
        );
    }

    /// [D] pure: the history is of one runner class: another class's CPU times (another CPU model or architecture) are
    /// not this one's.
    #[test]
    fn the_cpu_limit_reads_the_runners_class_only() {
        let mut rows: Vec<HistRow> = (1..=10).map(|i| cpu_row("fast", 100.0, i)).collect();
        rows.extend((11..=20).map(|i| cpu_row("slow", 1000.0, i)));
        let fast = |r: &HistRow| r.machine == "fast";
        let slow = |r: &HistRow| r.machine == "slow";
        assert_eq!(cpu_limit_s(&rows, &fast), Some(300));
        assert_eq!(cpu_limit_s(&rows, &slow), Some(3000));
        assert_eq!(cpu_limit_s(&rows, &|r: &HistRow| r.machine == "none"), None);
    }

    /// [D] pure (Task 32): the expected memory is the p95 of the last 10 undisturbed runs' peaks, a peak 8 runs back
    /// still counts, the 11th does not, and the time stays the median of the last 5.
    #[test]
    fn expected_memory_is_learned_from_the_last_runs() {
        let mut rows: Vec<HistRow> = (1..=12).map(|i| row(10.0, 1.0, 1000, i, false)).collect();
        rows[3].mem_peak_mib = 7000; // the 4th of 12: 9th newest, inside the last 10
        let e = expected(&rows, &[], 1.0, None);
        assert_eq!(e.mem_p95_mib, Some(7000));
        rows[1].mem_peak_mib = 9000; // the 2nd of 12: 11th newest, outside
        let e = expected(&rows, &[], 1.0, None);
        assert_eq!(e.mem_p95_mib, Some(7000));
        assert_eq!(e.minutes, 10.0);
    }

    /// [D] pure (Task 32): a stage with no history has no learned memory, so admission falls back to the declared one.
    #[test]
    fn no_history_falls_back_to_the_declared_memory() {
        let e = expected(&[], &[], 1.0, Some(5.0));
        assert_eq!(e.mem_p95_mib, None);
        assert!(!e.known());
    }

    #[test]
    fn expected_uses_median_of_last_5_undisturbed() {
        // [D] pure: the time and CPU leave the oldest run and the disturbed one out; the memory's p95 keeps the oldest.
        let rows = [
            row(100.0, 1.0, 9000, 1, false), // older than the last 5
            row(10.0, 1.0, 1000, 2, false),
            row(12.0, 1.0, 1200, 3, false),
            row(500.0, 4.0, 8000, 4, true), // disturbed
            row(11.0, 2.0, 1100, 5, false),
            row(30.0, 1.0, 3000, 6, false),
            row(9.0, 0.0, 900, 7, false),
        ];
        let e = expected(&rows, &[], 1.6, Some(99.0));
        assert_eq!(e.minutes, 11.0);
        assert_eq!(e.cpu, 1.0);
        assert_eq!(e.mem_p95_mib, Some(9000));
        assert!(e.known());
        // An even count takes the middle two.
        let e = expected(&rows[1..3], &[], 1.6, None);
        assert_eq!(e.minutes, 11.0);
    }

    #[test]
    fn expected_falls_back_through_ratio_suite_and_10_minutes() {
        // [D] pure
        let other = [
            row(10.0, 2.0, 2000, 1, false),
            row(20.0, 2.0, 2500, 2, false),
        ];
        let disturbed = [row(1.0, 1.0, 100, 9, true)];
        let e = expected(&disturbed, &other, 1.6, Some(30.0));
        assert_eq!(e.minutes, 15.0 * 1.6);
        assert_eq!(e.cpu, 2.0);
        assert_eq!(e.mem_p95_mib, Some(2500));
        let e = expected(&[], &[], 1.6, Some(30.0));
        assert_eq!((e.minutes, e.known()), (30.0, false));
        let e = expected(&[], &disturbed, 1.6, None);
        assert_eq!((e.minutes, e.known()), (DEFAULT_MINUTES, false));
    }

    #[test]
    fn history_key_normalises_worktree_paths() {
        // [D] pure
        let at = |tree: &str, cmd: &[&str]| {
            let mut s = spec("j");
            s.tree = tree.into();
            s.command = cmd.iter().map(|c| c.to_string()).collect();
            history_key(&s)
        };
        let a = at(
            "/src/a/.claude/worktrees/one",
            &[
                "bash",
                "/src/a/.claude/worktrees/one/test/run.sh",
                "--out=/src/a/.claude/tmp/run-1/out.log",
            ],
        );
        let b = at(
            "/work/b/.claude/worktrees/two",
            &[
                "bash",
                "/work/b/.claude/worktrees/two/test/run.sh",
                "--out=/work/b/.claude/tmp/run-1/out.log",
            ],
        );
        assert_eq!(a, b);
        // Another worktree named in an argument is a token too.
        let c = at(
            "/src/main",
            &[
                "bash",
                "/src/a/.claude/worktrees/one/test/run.sh",
                "--out=/src/a/.claude/tmp/run-1/out.log",
            ],
        );
        assert_eq!(a, c);
        assert_ne!(a, at("/src/main", &["bash", "test/other.sh"]));
        // A suite's key is its suite and its selector's class, whatever the command.
        let mut s = spec("j");
        s.suite = Some("ert".into());
        s.select = Some("^drgnx-a/".into());
        let k = history_key(&s);
        s.command = vec!["anything".into()];
        assert_eq!(history_key(&s), k);
        s.suite = Some("ui1".into());
        assert_ne!(history_key(&s), k);
    }

    /// [D] pure (w5f step 9: the other fixtures' fast `test` passes boxed go's test at 3 s): two projects with the same
    /// suite, or the same command, keep their own histories, so one project's runs never size another's time box.
    #[test]
    fn two_projects_with_one_suite_keep_their_own_history() {
        let of = |project: &str, suite: Option<&str>| {
            let mut s = spec("j");
            s.project = crate::ProjectId(project.into());
            s.suite = suite.map(String::from);
            s.command = vec!["make".into(), "test".into()];
            history_key(&s)
        };
        assert_ne!(of("pgo", Some("test")), of("prust", Some("test")));
        assert_ne!(of("pgo", None), of("prust", None));
        assert_eq!(of("pgo", Some("test")), of("pgo", Some("test")));
    }

    fn keyed(dialect: Option<&str>, sel: Option<&str>) -> String {
        let mut s = spec("j");
        s.suite = Some("tests".into());
        s.derived.dialect = dialect.map(String::from);
        s.select = sel.map(String::from);
        history_key(&s)
    }

    #[test]
    fn selections_of_one_class_share_a_key() {
        // [D] pure: two `args` selections share a p95; all rows is another class
        let a = keyed(Some("args"), Some("--filter=a --filter=b"));
        assert_eq!(a, keyed(Some("args"), Some("--filter=c")));
        assert_ne!(a, keyed(Some("args"), None));
    }

    #[test]
    fn two_dialects_never_share_a_key() {
        // [D] pure: the same selection text under two dialects is two histories (the dialect is in the key)
        assert_ne!(
            keyed(Some("args"), Some("--filter=a")),
            keyed(Some("other"), Some("--filter=a"))
        );
        assert_ne!(keyed(Some("args"), None), keyed(Some("other"), None));
    }

    #[test]
    fn a_tree_ten_times_bigger_is_another_bucket() {
        // [D] pure
        let at = |bytes: Option<u64>| {
            let mut s = spec("j");
            s.suite = Some("ert".into());
            s.derived.tree_bucket = bytes.map(crate::model::tree_bucket);
            history_key(&s)
        };
        assert_eq!(at(Some(100 << 20)), at(Some(120 << 20)));
        assert_ne!(at(Some(100 << 20)), at(Some(1000 << 20)));
        assert_eq!(crate::model::tree_bucket(0), 0);
        assert_eq!(crate::model::tree_bucket(1 << 30), 10);
    }
}
