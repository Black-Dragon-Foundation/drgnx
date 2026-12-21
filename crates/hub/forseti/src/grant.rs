//! The need, `{jobs}` and the grant of a job (allocator design 5.3): the need of a cold run from the estimate, and what a
//! job the controller let start holds. The old sizing (`size`, `size_for`, the probe and `held_mib`) is gone (design 5.7):
//! the controller decides whether a job starts.

use serde::{Deserialize, Serialize};

use crate::estimate::Estimate;
use crate::history::Predicted;
use crate::model::Grant;
use crate::sizing::SizingSettings;
use crate::warm::WarmMode;

/// The memory of cargo and the shell around a build's units, MiB: the largest non-unit process.
pub const BASE_MIB: u64 = 256;

/// One unit's memory before any peak is measured, MiB: a fixed figure (the dead key `unit-mib` set it), for a preset or
/// pack that names no `unit-mib` of its own.
pub const UNIT_MIB: u64 = 2048;

/// What the hub knows of a run when it offers it: the figures of the key that the runner cannot read (it has no
/// history).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Basis {
    pub estimate: Estimate,
    pub mode: WarmMode,
    pub predicted: Predicted,
    /// The preset's or pack's `unit-mib`.
    pub unit_mib: Option<u64>,
    /// The command has `{jobs}`.
    pub has_jobs: bool,
    /// After an `oom` at this `{jobs}` with no pass since.
    pub oom_jobs: Option<u32>,
    /// The evictions of this job so far (`jobs why` shows them). At `evict-max` the job is protected.
    pub evictions: u32,
    /// The machine's settings, as the hub resolved them.
    pub settings: SizingSettings,
}

impl Basis {
    /// The memory of one unit of this run, MiB: the preset's or pack's `unit-mib`, else [`UNIT_MIB`].
    pub fn unit_mib(&self) -> u64 {
        self.unit_mib.unwrap_or(UNIT_MIB)
    }
}

/// The memory of the I-th unit (0-based) of a build whose measured UNITS are known, biggest first: its peak; past the
/// list, the smaller of the last peak and UNIT_MIB (a key that measured nothing counts UNIT_MIB for each).
fn unit_peak(units: &[(String, u64)], i: usize, unit_mib: u64) -> u64 {
    match units.get(i) {
        Some(u) => u.1,
        None => units.last().map_or(unit_mib, |u| u.1.min(unit_mib)),
    }
}

/// The sum of the N biggest units.
pub fn top_sum(units: &[(String, u64)], n: u32, unit_mib: u64) -> u64 {
    (0..n as usize).map(|i| unit_peak(units, i, unit_mib)).sum()
}

/// The need of a cold run at N units: `max(base + top_sum(units, n), the largest cold sample at jobs ≤ n)`. A key with
/// no cold window counts UNIT_MIB for each unit.
pub fn need(est: &Estimate, n: u32, unit_mib: u64) -> u64 {
    match est {
        Estimate::Known { cold, units, .. } => {
            let by_units = BASE_MIB + top_sum(units, n, unit_mib);
            let by_rows = cold
                .iter()
                .filter(|c| c.jobs.max(1) <= n)
                .map(|c| c.sample_mib)
                .max()
                .unwrap_or(0);
            by_units.max(by_rows)
        }
        _ => BASE_MIB + u64::from(n) * unit_mib,
    }
}

/// The grant and the `{jobs}` of a job the controller let start: its whole core range (the CPU is shared by `cpu.weight`
/// and the jobserver tokens, design 5.3.4, never by a cap; a `par_peak` learned under a cap must never keep a run at
/// it), the cap the machine's guard gives (GUARD_MIB, never under the job's own minimum) and the memory the controller
/// counted for it (EST_MIB). The controller decides whether the job starts; this only states what it holds. The range
/// is clamped to the MACHINE_CORES (M4 and L7 of the 2026-12-21 audit: a stage with no `cores` has a range up to 1024, and
/// a stage outside the jobserver that writes `-j {jobs}` must get the machine's cores, never 1024 processes).
pub fn grant_for(
    spec: &crate::model::JobSpec,
    est_mib: u64,
    guard_mib: u64,
    machine_cores: u32,
) -> (Grant, u32) {
    let cores = spec.cores.max.max(spec.cores.min).min(machine_cores).max(1);
    let has_jobs = spec.command.iter().any(|a| a.contains("{jobs}"));
    let grant = Grant {
        cores,
        mem_cap_mib: guard_mib.max(spec.mem_mib.min),
        reserve_mib: est_mib,
    };
    (grant, if has_jobs { cores } else { 1 })
}
