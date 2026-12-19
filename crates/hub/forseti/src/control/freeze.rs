//! The freeze rules (the allocator design, 5.3.5): the cooldown after a thaw, the thaw rule and `freeze-max`.

use crate::model::JobId;

use super::{Ctl, Knobs, Running, WINDOW_MS, cache_margin};

/// The cooldown after a thaw, in windows: 2 for the first freeze of a job, doubled at each one after.
pub(super) fn cooldown_windows(freezes: u32) -> u64 {
    2u64 << freezes.saturating_sub(1).min(32)
}

/// Whether JOB may not be frozen at NOW_MS.
pub(super) fn in_cooldown(c: &Ctl, job: &JobId, now_ms: u64) -> bool {
    c.cooldown.get(job).is_some_and(|cd| cd.until_ms > now_ms)
}

/// The end of the cooldown of a job frozen FREEZES times and thawed at NOW_MS.
pub(super) fn cooldown_until(freezes: u32, now_ms: u64) -> u64 {
    now_ms + cooldown_windows(freezes) * WINDOW_MS
}

/// Whether the frozen job J may thaw: the user's pressure is under its hold targets AND the memory left is more than
/// the job's need plus its cache margin.
pub(super) fn may_thaw(j: &Running, avail_left_mib: u64, pressure_under: bool) -> bool {
    pressure_under && avail_left_mib > j.need_mib + cache_margin(j.est.mem_p95_mib.unwrap_or(0))
}

/// Whether J was frozen longer than `freeze-max` at NOW_MS.
pub(super) fn past_max(j: &Running, now_ms: u64, k: &Knobs) -> bool {
    j.frozen_since_ms
        .is_some_and(|since| now_ms.saturating_sub(since) >= k.freeze_max_s * 1000)
}
