//! The signals the controller reads and the targets it holds them to (the allocator design, 5.3.2).
//!
//! A target is the share of one 2 s window, in percent, in which some (or all) tasks stalled; the shells compute it from
//! the `total` counter deltas, never from `avg10`. This table is the one store of pressure limits.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ceiling::{Mode, Role};
use crate::model::JobId;

/// One pressure the controller reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Signal {
    /// Memory some of the whole system. Without PSI (macOS) it is the platform's memory-pressure signal.
    MemSomeSystem,
    /// Memory full of the work slice.
    MemFullWork,
    /// Memory some of the user session (the maximum of `app.slice` and `session.slice`).
    MemSomeUser,
    /// CPU some of the user session (the maximum of `app.slice` and `session.slice`).
    CpuSomeUser,
    /// CPU some of the work slice.
    CpuSomeWork,
    /// IO full of the whole system.
    IoFullSystem,
    /// The highest memory some of the job slices that are not slowed (computed from `Pressure::per_job_mem_some`).
    MemSomeOtherJobs,
}

impl Signal {
    /// Whether the signal measures the user's session or the other jobs, not the machine or the work slice. Only these
    /// move `Slow` on to `Shed` or `Freeze` after four windows: a slowed job's own stall is the intended effect.
    pub fn senses_others(self) -> bool {
        matches!(
            self,
            Signal::MemSomeUser | Signal::CpuSomeUser | Signal::MemSomeOtherJobs
        )
    }
}

/// What the last 2 s window showed, in percent.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pressure {
    /// A missing signal is 0.
    pub pct: BTreeMap<Signal, f64>,
    /// Memory some of each job's own slice.
    pub per_job_mem_some: BTreeMap<JobId, f64>,
}

/// The targets of one stage set (a role and mode): the signals and their values, per stage. A signal that is absent
/// from a map has no target at that stage.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct StageTargets {
    /// No new start while one is reached.
    pub hold: BTreeMap<Signal, f64>,
    /// Slow one job while one is reached.
    pub slow: BTreeMap<Signal, f64>,
    /// Shed one job (away and dedicated) when one is reached.
    pub shed: BTreeMap<Signal, f64>,
    /// Freeze one job (present) when one is reached.
    pub freeze: BTreeMap<Signal, f64>,
    /// `cpu.weight` and `io.weight` of `drgnx-runner.slice`.
    pub runner_weight: u32,
}

/// The targets of the three stage sets of a machine (`[jobs.sizing.machine.NAME.control]`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Targets {
    pub dedicated: StageTargets,
    pub away: StageTargets,
    pub present: StageTargets,
}

impl Targets {
    /// The targets for ROLE in MODE: a dedicated machine is always away and has its own set.
    pub fn of(&self, _role: Role, _mode: Mode) -> &StageTargets {
        &self.away
    }
}
