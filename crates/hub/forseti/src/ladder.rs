//! The memory ladder, one actor's step (design §5.5, §6.3): the level state that applies at once (stop admitting, shrink
//! the pool) and at most one step that frees memory (a pause, an eviction or, on a workstation, a kill), after which the
//! ladder waits for the step to show. Pure: `serve` and `LocalRunner` carry out what [`step`] returns.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::model::{JobId, Limits, MachineState, RunningJob};
use crate::safety::{Action, Level};
use crate::sizing::SizingSettings;
use crate::trigger::Signal;

/// One PSI reading in three windows, percent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Psi3 {
    pub avg10: f64,
    pub avg60: f64,
    pub avg300: f64,
}

/// What the ladder reads beyond the machine's own state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Signals {
    /// The system's memory PSI `some`.
    pub some: Psi3,
    /// Our slice's memory PSI `full`.
    pub full: Psi3,
    /// The user's apps' memory PSI `some` (a workstation).
    pub app_some: Option<Psi3>,
    /// How fast `MemAvailable` fell over the last 3 s, MiB per second (negative: it rose).
    pub fall_mib_s: f64,
}

/// A running job as the ladder weighs it.
#[derive(Clone, Debug, PartialEq)]
pub struct LadderJob {
    pub job: RunningJob,
    /// What its memory grew by in the last window, MiB.
    pub grew_mib: u64,
    /// How often the ladder evicted it before.
    pub evictions: u32,
    pub paused: bool,
}

/// What the ladder did last, and until when it waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Step {
    Pause,
    Evict,
    Kill,
    /// A `serve` that started again: a PSI trigger waits one settle.
    Restart,
}

/// The ladder of one machine.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ladder {
    /// The last step, when it was done, and how long it settles, seconds.
    pub settling: Option<(Step, u64, u64)>,
    /// Since when each signal's bar holds.
    pub above: BTreeMap<Signal, u64>,
}

impl Ladder {
    /// The state of a `serve` that starts at NOW: it settles once, so a PSI trigger waits.
    pub fn restart(now: u64, settle_s: u64) -> Ladder {
        Ladder {
            settling: Some((Step::Restart, now, settle_s)),
            above: BTreeMap::new(),
        }
    }
}

/// Why a step was taken, for the log and `jobs why`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum LadderWhy {
    /// A long build paused: it grew most in the last window.
    Grew { mib: u64 },
    /// An eviction: the job is above its reservation by `over_mib`.
    AboveReserve { over_mib: u64 },
    /// An eviction by priority, growth or age; it frees `frees_mib`.
    Order { frees_mib: u64 },
}

/// What one tick decides.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StepOut {
    pub level: Level,
    /// The signal that set the level.
    pub cause: Option<Signal>,
    /// Level state, applied at once: stop admitting (tight and above) and shrink the pool (pressure and above).
    pub stop_admitting: bool,
    pub shrink_pool: bool,
    /// At most one step: the action and its reason.
    pub act: Option<(Action, LadderWhy)>,
}

/// The inputs of a tick.
pub struct LadderIn<'a> {
    pub m: &'a MachineState,
    pub limits: &'a Limits,
    pub s: &'a SizingSettings,
    pub signals: Signals,
    pub jobs: &'a [LadderJob],
    pub now: u64,
}

/// One tick of the ladder: the new state and what to do.
pub fn step(state: &Ladder, _i: &LadderIn) -> (Ladder, StepOut) {
    (
        state.clone(),
        StepOut {
            level: Level::Danger,
            cause: None,
            stop_admitting: false,
            shrink_pool: false,
            act: None,
        },
    )
}

/// The victim of an eviction at DEFICIT_MIB, by the order of the design (§5.5): jobs that free enough, above their
/// reservation first, lowest priority, largest growth, not evicted before, least wall time, newest, larger id.
pub fn victim(
    _jobs: &[LadderJob],
    _deficit_mib: u64,
    _s: &SizingSettings,
    _now: u64,
) -> Option<JobId> {
    None
}
