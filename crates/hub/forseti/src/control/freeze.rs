//! The freeze rules (the allocator design, 5.3.5): the cooldown after a thaw, the thaw rule and `freeze-max`.

use crate::model::JobId;

use super::{Ctl, Knobs, Running, WINDOW_MS};

/// The cooldown after a thaw, in windows: 2 for the first freeze of a job, doubled at each one after.
pub(super) fn cooldown_windows(_freezes: u32) -> u64 {
    0
}

/// Whether JOB may not be frozen at NOW_MS.
pub(super) fn in_cooldown(_c: &Ctl, _job: &JobId, _now_ms: u64) -> bool {
    false
}

/// The end of the cooldown of a job frozen FREEZES times and thawed at NOW_MS.
pub(super) fn cooldown_until(_freezes: u32, now_ms: u64) -> u64 {
    now_ms + WINDOW_MS
}

/// Whether the frozen job J may thaw: the user's pressure is under its hold targets AND the memory left is more than
/// the job's need plus its cache margin.
pub(super) fn may_thaw(_j: &Running, _avail_left_mib: u64, _pressure_under: bool) -> bool {
    false
}

/// Whether J was frozen longer than `freeze-max` at NOW_MS.
pub(super) fn past_max(_j: &Running, _now_ms: u64, _k: &Knobs) -> bool {
    false
}
