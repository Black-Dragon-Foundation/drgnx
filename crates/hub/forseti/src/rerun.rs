//! The `oom` re-run rule (the allocator design, 5.3.7): a job whose own limit ended it `oom` runs again while the
//! re-runs the setting allows are left (`oom-rerun`, `oom-rerun-max`), then it ends `needs more than the machine`. A
//! count only: every job slice has the same static `memory.max` (5.4), so no re-run gets a larger cap or fewer `{jobs}`.
//! Pure; the job store's one `transition` carries it out.

use serde::{Deserialize, Serialize};

use crate::sizing::RerunMode;

/// What one `oom` attempt had: its memory cap and its `{jobs}` (said in `jobs why`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OomGrant {
    pub cap_mib: u64,
    pub jobs: u32,
}

/// Why a job that ended `oom` ends for good.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OomEnd {
    /// The machine's re-runs are used (or the job is protected): it needs more than its cap, the machine's most.
    NeedsMoreThanTheMachine {
        need_mib: u64,
        ceiling_mib: u64,
        jobs: u32,
        /// The most the last attempt held, where its runner measured it.
        #[serde(default)]
        peak_mib: Option<u64>,
    },
    /// The re-runs the user's `oom-rerun` mode allows (`off`, `once`) are used.
    OomRerunsUsed { attempts: u32 },
}

/// What the store does with a job that ended `oom`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Rerun {
    /// Queue it again, as it was.
    Again,
    End(OomEnd),
}

/// Whether an `oom` attempt that held PEAK_MIB at most ended at its own cap: within a tenth of it (a Mac's watchdog
/// kills a measured headroom under the cap). Under it, the machine was short, not the job's cap.
pub fn reached(peak_mib: u64, cap_mib: u64) -> bool {
    cap_mib > 0 && peak_mib.saturating_mul(10) >= cap_mib.saturating_mul(9)
}

/// The next step for a job whose `oom` attempts had PRIOR (oldest first, the one that just ended last), on a machine
/// whose ceiling is CEILING_MIB, under MODE and MAX: again while the mode's re-runs are left. When they are used, the
/// `smart` mode (the machine's own count, 5.3.7) ends it [`OomEnd::NeedsMoreThanTheMachine`]; `off` and `once` (the
/// user's own limit) end it [`OomEnd::OomRerunsUsed`].
///
/// MOST_MIB, given for an attempt that [`reached`] its own cap, is the largest cap that any machine that could take the
/// job gives it: where none gives more than the attempt had, another run ends the same way, so `smart` ends it at once.
pub fn next(
    mode: RerunMode,
    max: u32,
    prior: &[OomGrant],
    ceiling_mib: u64,
    most_mib: Option<u64>,
) -> Rerun {
    let allowed = match mode {
        RerunMode::Off => 0,
        RerunMode::Once => 1,
        RerunMode::Smart => max,
    };
    let done = u32::try_from(prior.len().saturating_sub(1)).unwrap_or(u32::MAX);
    if done < allowed {
        let last = prior.last().map_or(0, |g| g.cap_mib);
        return match most_mib {
            Some(most) if mode == RerunMode::Smart && most <= last => {
                Rerun::End(machine_end(prior.last(), most))
            }
            _ => Rerun::Again,
        };
    }
    match mode {
        RerunMode::Smart => Rerun::End(machine_end(prior.last(), ceiling_mib)),
        RerunMode::Off | RerunMode::Once => Rerun::End(OomEnd::OomRerunsUsed {
            attempts: u32::try_from(prior.len()).unwrap_or(u32::MAX),
        }),
    }
}

/// The end of a job that needs more than the machine: LAST (its last `oom` attempt) ran at its cap and ended there.
pub fn machine_end(last: Option<&OomGrant>, ceiling_mib: u64) -> OomEnd {
    let g = last.copied().unwrap_or(OomGrant {
        cap_mib: ceiling_mib,
        jobs: 1,
    });
    OomEnd::NeedsMoreThanTheMachine {
        need_mib: g.cap_mib,
        ceiling_mib,
        jobs: g.jobs,
        peak_mib: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const G: OomGrant = OomGrant {
        cap_mib: 30_000,
        jobs: 8,
    };

    // [D] (5.3.7; L3 of the 2026-12-21 old-code audit) a count only: `smart` runs again up to its max, then the job
    // needs more than the machine; the cap and `{jobs}` of each re-run are the first one's
    #[test]
    fn an_oom_rerun_is_a_count_only() {
        assert_eq!(next(RerunMode::Smart, 3, &[G], 31_000, None), Rerun::Again);
        assert_eq!(
            next(RerunMode::Smart, 3, &[G; 3], 31_000, None),
            Rerun::Again
        );
        assert_eq!(
            next(RerunMode::Smart, 3, &[G; 4], 31_000, None),
            Rerun::End(OomEnd::NeedsMoreThanTheMachine {
                need_mib: 30_000,
                ceiling_mib: 31_000,
                jobs: 8,
                peak_mib: None
            })
        );
        assert_eq!(
            next(RerunMode::Once, 3, &[G; 2], 31_000, None),
            Rerun::End(OomEnd::OomRerunsUsed { attempts: 2 })
        );
        assert_eq!(
            next(RerunMode::Off, 3, &[G], 31_000, None),
            Rerun::End(OomEnd::OomRerunsUsed { attempts: 1 })
        );
    }

    // [D] an attempt that ended at its own cap goes again only where a machine gives more; one under its cap (the machine
    // was short) keeps the count's rule
    #[test]
    fn an_oom_at_the_cap_ends_at_once_where_no_machine_gives_more() {
        assert!(reached(27_000, 30_000) && !reached(26_999, 30_000) && !reached(9, 0));
        let end = Rerun::End(OomEnd::NeedsMoreThanTheMachine {
            need_mib: 30_000,
            ceiling_mib: 30_000,
            jobs: 8,
            peak_mib: None,
        });
        assert_eq!(next(RerunMode::Smart, 3, &[G], 31_000, Some(30_000)), end);
        assert_eq!(
            next(RerunMode::Smart, 3, &[G], 31_000, Some(40_000)),
            Rerun::Again
        );
        assert_eq!(next(RerunMode::Smart, 3, &[G], 31_000, None), Rerun::Again);
        // the user's own mode keeps its own end
        assert_eq!(
            next(RerunMode::Once, 3, &[G], 31_000, Some(30_000)),
            Rerun::Again
        );
    }
}
