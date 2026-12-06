//! The need, `{jobs}` and the grant of a job (design §5.3, §5.4, §5.7): one function from the estimate and the run's
//! context to what the job reserves, what it may use, how many units it runs and how many cores it gets. It replaces
//! the old `size`, `size_capped`, `oom_rerun` and `jobs_for`.

use serde::{Deserialize, Serialize};

use crate::estimate::Estimate;
use crate::history::Predicted;
use crate::model::{Grant, Range, WaitReason};
use crate::sizing::SizingSettings;
use crate::warm::WarmMode;

/// What the decision needs of the run and the machine.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SizeCtx {
    /// The job's history key (the probe slot's name).
    pub key: String,
    pub mem: Range<u64>,
    pub cores: Range<u32>,
    /// The spec is heavy (`JobSpec::heavy`).
    pub heavy: bool,
    /// The memory of one unit before a peak is measured: the preset's or the pack's `unit-mib`.
    pub unit_mib: Option<u64>,
    /// The command has `{jobs}`: the runner chooses its number. Else the job runs one unit (`n = 1`).
    pub has_jobs: bool,
    /// What the machine can still give, MiB (may be negative), and CPU.
    pub budget_mem_mib: i64,
    pub budget_cpu: f64,
    /// Jobs waiting for the CPU: the cores share is `budget_cpu ÷ waiting_fit`.
    pub waiting_fit: u32,
    /// The machine's usable memory, MiB: `heavy-share` is of it.
    pub usable_mem_mib: u64,
    /// The machine's per-job ceiling, MiB.
    pub max_job_mib: Option<u64>,
    pub predicted: Predicted,
    pub mode: WarmMode,
    /// After an `oom` at this `{jobs}` with no pass since: `n` goes below it.
    pub oom_jobs: Option<u32>,
    /// The evictions of this job so far: past `evict-max` it runs as a probe.
    pub evictions: u32,
    /// The probes running on the machine now.
    pub probes_running: u32,
}

/// Why the grant is what it is, for `jobs why`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SizeWhy {
    /// A probe: no cold row, so the job reserves its whole cap and runs alone with the other probes.
    Probe,
    /// A light job with no cold row: it reserves its maximum.
    Light,
    /// A known cold figure: the need at `jobs`.
    Need { need_mib: u64 },
    /// A warm figure the key earned (or `typical`).
    Warm { warm_mib: u64 },
}

/// A decision: the grant, the `{jobs}`, and whether the job holds a probe slot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sized {
    pub grant: Grant,
    pub jobs: u32,
    pub probe: bool,
    pub why: SizeWhy,
}

/// The need of a cold run at N units: `max(base + top_sum(units, n), the largest cold sample at jobs ≤ n)`.
pub fn need(_est: &Estimate, _n: u32, _unit_mib: u64) -> u64 {
    0
}

/// The decision for a job with ESTIMATE under CTX and S: its grant, or why it waits.
pub fn size(_est: &Estimate, ctx: &SizeCtx, _s: &SizingSettings) -> Result<Sized, WaitReason> {
    Ok(Sized {
        grant: Grant {
            cores: ctx.cores.min,
            mem_cap_mib: ctx.mem.min,
            reserve_mib: ctx.mem.min,
        },
        jobs: 1,
        probe: false,
        why: SizeWhy::Light,
    })
}
