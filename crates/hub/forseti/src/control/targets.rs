//! The signals the controller reads and the targets it holds them to (the allocator design, 5.3.2).
//!
//! A target is the share of one 2 s window, in percent, in which some (or all) tasks stalled; the shells compute it from
//! the `total` counter deltas, never from `avg10`. This table is the one store of pressure limits.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ceiling::Mode;
use crate::model::JobId;
use crate::model::MachineRole;

/// The pressure name of [`Signal::MemCritical`]: its words name no percentage.
pub const CRITICAL_MEMORY: &str = "critical memory";

/// One pressure the controller reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Signal {
    /// The memory row of hold and slow (the design, 5.3.2): with PSI, the maximum of [`Signal::MemSomeOutside`] and
    /// [`Signal::MemSomeOtherJobs`]; the system's own file is not read for it. Without PSI (macOS) it is the platform's
    /// memory-pressure signal, as the shell gives it.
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
    /// The highest memory some of the job slices (computed from `Pressure::per_job_mem_some`).
    MemSomeOtherJobs,
    /// Memory some of the cgroups outside the work slice: the maximum of the user session's slices and the system's
    /// slices (sibling files: PSI values do not add). The shell reads it; no target names it.
    MemSomeOutside,
    /// The machine's own word that its memory is critical (macOS's memory-pressure level, which is an event and no
    /// share of a window): present in [`Pressure::pct`] while it holds. No target names it; it has a rule of its own.
    MemCritical,
}

impl Signal {
    /// The name `WaitReason::Pressure` and `jobs why` give the signal's pressure.
    pub fn pressure_name(self) -> crate::model::PressureName {
        match self {
            Signal::MemSomeSystem
            | Signal::MemFullWork
            | Signal::MemSomeUser
            | Signal::MemSomeOtherJobs
            | Signal::MemSomeOutside => "memory",
            Signal::CpuSomeUser | Signal::CpuSomeWork => "cpu",
            Signal::IoFullSystem => "io",
            Signal::MemCritical => CRITICAL_MEMORY,
        }
    }

    /// Whether the signal measures the user's session, the jobs or the cgroups outside the work slice, not the work
    /// slice. Only these (and the memory row of hold and slow, which is made of them) start and keep a slow, and move
    /// `Slow` on to `Shed` or `Freeze` after four windows.
    pub fn senses_others(self) -> bool {
        matches!(
            self,
            Signal::MemSomeUser
                | Signal::CpuSomeUser
                | Signal::MemSomeOtherJobs
                | Signal::MemSomeOutside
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
    /// What each job read from the disks and wrote to them, MB/s. A job that is not here was not measured (its cgroup has
    /// no `io.stat`).
    pub per_job_disk: BTreeMap<JobId, f64>,
}

/// The targets of one stage set (a role and mode): the signals and their values, per stage. A signal that is absent
/// from a map has no target at that stage.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct StageTargets {
    /// No new start while one is reached.
    pub hold: BTreeMap<Signal, f64>,
    /// The band of a hold target, percent: a hold that one reached ends only under its target less the band, so a value
    /// that moves about the target does not start a job on every dip (the control-loops standard's hysteresis). A signal
    /// with no band ends its hold under the target.
    pub hold_band: BTreeMap<Signal, f64>,
    /// Slow one job while one is reached.
    pub slow: BTreeMap<Signal, f64>,
    /// Shed one job (away and dedicated) when one is reached.
    pub shed: BTreeMap<Signal, f64>,
    /// Freeze one job (present) when one is reached.
    pub freeze: BTreeMap<Signal, f64>,
    /// Freeze one job (away and dedicated) while the disk stays full of work; none: never.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_freeze: Option<DiskFreeze>,
    /// The hub starts no disk job on the machine while as many run as the learned number says
    /// ([`crate::disk_learn`]); none is on. The recording goes on either way.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_limit: Option<bool>,
    /// `cpu.weight` and `io.weight` of `drgnx-runner.slice`.
    pub runner_weight: u32,
}

/// When the disk's pressure freezes one job, and when that job goes on (the design, 5.3.5: the second revision of
/// 2026-12-24, 4).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case", deny_unknown_fields)]
pub struct DiskFreeze {
    /// The disk is full of work at this pressure ([`Signal::IoFullSystem`], percent) and over.
    pub over: f64,
    /// For this many windows in a row, with two or more jobs that run.
    pub windows: u32,
    /// The frozen job goes on under this pressure, percent.
    pub under: f64,
    /// The freeze helps when the pressure falls by this many points.
    pub fall: f64,
    /// It has this many windows to help; then the job goes on.
    pub look: u32,
}

impl Default for DiskFreeze {
    fn default() -> DiskFreeze {
        DiskFreeze {
            over: 70.0,
            windows: 15,
            under: 40.0,
            fall: 10.0,
            look: 5,
        }
    }
}

/// The targets of the three stage sets of a machine (`[jobs.sizing.machine.NAME.control]`). The default is the table of
/// the design, 5.3.2. The table has no target for [`Signal::MemSomeOtherJobs`] or [`Signal::MemSomeOutside`]: they make
/// the memory row ([`Signal::MemSomeSystem`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Targets {
    pub dedicated: StageTargets,
    pub away: StageTargets,
    pub present: StageTargets,
}

/// The IO hold's band of an away or dedicated machine, percent: a hold for IO ends under its target less this.
pub const IO_BAND: f64 = 5.0;
/// The IO hold's band of a present machine, percent (its target is small, to protect the user).
pub const IO_BAND_PRESENT: f64 = 0.5;

fn table(v: &[(Signal, f64)]) -> BTreeMap<Signal, f64> {
    v.iter().copied().collect()
}

impl Default for Targets {
    fn default() -> Targets {
        Targets {
            // a dedicated machine's CPU pressure never holds a start: the token total keeps its jobs to its cores (the
            // allocator design, 5.3.2, approved by the user 2026-12-21)
            dedicated: StageTargets {
                hold: table(&[(Signal::MemSomeSystem, 2.0), (Signal::IoFullSystem, 10.0)]),
                hold_band: table(&[(Signal::IoFullSystem, IO_BAND)]),
                slow: table(&[(Signal::MemSomeSystem, 10.0)]),
                shed: table(&[(Signal::MemFullWork, 20.0)]),
                freeze: BTreeMap::new(),
                disk_freeze: Some(DiskFreeze::default()),
                disk_limit: None,
                runner_weight: 100,
            },
            away: StageTargets {
                hold: table(&[
                    (Signal::MemSomeSystem, 1.0),
                    (Signal::CpuSomeWork, 50.0),
                    (Signal::IoFullSystem, 10.0),
                ]),
                hold_band: table(&[(Signal::IoFullSystem, IO_BAND)]),
                slow: table(&[(Signal::MemSomeSystem, 5.0)]),
                shed: table(&[(Signal::MemFullWork, 10.0)]),
                freeze: BTreeMap::new(),
                disk_freeze: Some(DiskFreeze::default()),
                disk_limit: None,
                runner_weight: 100,
            },
            present: StageTargets {
                hold: table(&[
                    (Signal::MemSomeUser, 0.1),
                    (Signal::CpuSomeUser, 2.0),
                    (Signal::CpuSomeWork, 30.0),
                    (Signal::IoFullSystem, 2.0),
                ]),
                hold_band: table(&[(Signal::IoFullSystem, IO_BAND_PRESENT)]),
                slow: table(&[(Signal::MemSomeUser, 0.5), (Signal::CpuSomeUser, 5.0)]),
                shed: BTreeMap::new(),
                freeze: table(&[(Signal::MemSomeUser, 2.0)]),
                disk_freeze: None,
                disk_limit: None,
                runner_weight: 1,
            },
        }
    }
}

impl Targets {
    /// These targets with the machine's IO limit PCT (the runner's `--io-pct`, `Limits::io_full_pct`): the IO hold of
    /// the dedicated and away sets reads it; none keeps the table's (the manager's call, 2026-12-21: one store of a
    /// machine's IO limit). The present set keeps its own, to protect the user.
    pub fn with_io_pct(mut self, pct: Option<f64>) -> Targets {
        if let Some(p) = pct {
            for set in [&mut self.dedicated, &mut self.away] {
                set.hold.insert(Signal::IoFullSystem, p);
            }
        }
        self
    }

    /// The targets for ROLE in MODE: a dedicated machine is always away and has its own set.
    pub fn of(&self, role: MachineRole, mode: Mode) -> &StageTargets {
        match (role, mode) {
            (MachineRole::Dedicated, _) => &self.dedicated,
            (MachineRole::Shared, Mode::Away) => &self.away,
            (MachineRole::Shared, Mode::Present) => &self.present,
        }
    }
}
