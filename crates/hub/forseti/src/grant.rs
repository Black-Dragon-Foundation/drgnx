//! The grant of a job (allocator design 5.3): what a job the controller let start holds, from the one estimate of its
//! key ([`crate::estimate::of`]). The old sizing (`size`, `size_for`, the probe and `held_mib`) is gone (design 5.7): the
//! controller decides whether a job starts. The cold window and its own need (`window_of`, `need`) are gone too (the
//! manager's call, 2026-12-21): `jobs why` and the grant read the same [`KeyEstimate`].

use serde::{Deserialize, Serialize};

use crate::estimate::KeyEstimate;
use crate::model::Grant;
use crate::sizing::SizingSettings;
use crate::warm::WarmMode;

/// What the hub knows of a run when it offers it: the figures of the key that the runner cannot read (it has no
/// history).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Basis {
    /// The estimate an offer to the machine carries: the one figure the grant and `jobs why` read.
    pub estimate: KeyEstimate,
    pub mode: WarmMode,
    /// The evictions of this job so far (`jobs why` shows them). At `evict-max` the job is protected.
    pub evictions: u32,
    /// The machine's settings, as the hub resolved them.
    pub settings: SizingSettings,
}

/// The memory a job with estimate EST, which declares at least MIN_MIB, reserves in its grant on a machine where a freeze
/// may push PAUSE_SWAP_MIB to swap: the figure that counts there ([`KeyEstimate::counted_mib`]), and never less than
/// MIN_MIB. The runner's admission and the line `need` of `jobs why` read this one function.
pub fn reserve_mib(est: &KeyEstimate, min_mib: u64, pause_swap_mib: u64) -> u64 {
    est.counted_mib(pause_swap_mib).unwrap_or(0).max(min_mib)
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
    // the count can be in a variable (a preset's `jobs-env`) or in a step of a build, not only in the command
    let steps = spec
        .derived
        .build
        .iter()
        .flat_map(|b| b.steps.iter().flatten());
    let has_jobs = spec
        .command
        .iter()
        .chain(spec.derived.env.iter().map(|(_, v)| v))
        .chain(steps)
        .any(|a| a.contains("{jobs}"));
    let grant = Grant {
        cores,
        mem_cap_mib: guard_mib.max(spec.mem_mib.min),
        reserve_mib: est_mib,
    };
    (grant, if has_jobs { cores } else { 1 })
}
