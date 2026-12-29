//! The freeze rules (the allocator design, 5.3.5): the cooldown after a thaw, the thaw rule and `freeze-max`.

use crate::model::JobId;

use super::{Action, Facts, Knobs, Running, WINDOW_MS, growth_left};

/// The cooldown after a thaw, in windows: 2 for the first freeze of a job, doubled at each one after.
pub(super) fn cooldown_windows(freezes: u32) -> u64 {
    2u64 << freezes.saturating_sub(1).min(32)
}

/// The end of the cooldown of a job frozen FREEZES times and thawed at NOW_MS.
pub(super) fn cooldown_until(freezes: u32, now_ms: u64) -> u64 {
    now_ms + cooldown_windows(freezes) * WINDOW_MS
}

/// The jobs of F in their cooldown: their record's has not ended (the one store of it), or this step already gave them one in
/// ACTS (`serve` writes it after the step). None of them is frozen for a waiting head or for the disk now; for a shortage of
/// memory another job of their priority goes first.
pub(super) fn cooling(f: &Facts, acts: &[Action]) -> Vec<JobId> {
    f.running
        .iter()
        .filter(|r| r.cool_until_ms > f.now_ms)
        .map(|r| r.job.clone())
        .chain(acts.iter().filter_map(|a| match a {
            Action::Cool { job, .. } => Some(job.clone()),
            _ => None,
        }))
        .collect()
}

/// The cooldown of JOB from NOW_MS (after a thaw, or a freeze the platform refused), for `serve` to write in its record:
/// its length follows the record's freeze count in F (at least one).
pub(super) fn cool(f: &Facts, job: &JobId) -> Action {
    let freezes = f
        .running
        .iter()
        .find(|r| r.job == *job)
        .map_or(0, |r| r.freezes);
    Action::Cool {
        job: job.clone(),
        until_ms: cooldown_until(freezes.max(1), f.now_ms),
    }
}

/// The cooldown of JOB, which went on at `freeze-max` and not because its room was there: it runs for `freeze-max` before a
/// new freeze.
pub(super) fn cool_long(f: &Facts, job: &JobId, k: &Knobs) -> Action {
    Action::Cool {
        job: job.clone(),
        until_ms: f.now_ms + k.freeze_max_s * 1000,
    }
}

/// The memory that the thaw of J asks for, MiB: what it has in swap and reads back, the growth it can still have, and its
/// cache margin. Not what it still holds: that is counted as used already.
pub(super) fn thaw_need(j: &Running, f: &Facts, k: &Knobs) -> u64 {
    takes(j, f) + k.margin(j.est.mem_p95_mib.unwrap_or(0))
}

/// The memory that J takes after its thaw, MiB.
pub(super) fn takes(j: &Running, f: &Facts) -> u64 {
    j.swap_mib + growth_left(j, f)
}

/// Whether J was frozen longer than `freeze-max` at NOW_MS.
pub(super) fn past_max(j: &Running, now_ms: u64, k: &Knobs) -> bool {
    j.frozen_since_ms
        .is_some_and(|since| now_ms.saturating_sub(since) >= k.freeze_max_s * 1000)
}
