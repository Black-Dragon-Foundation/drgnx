//! The `oom` re-run rule (design §5.6): each re-run of a job is strictly larger than every earlier attempt, by a larger
//! cap first and fewer `{jobs}` when the cap cannot grow. Pure; the job store's one `transition` carries it out.

use serde::{Deserialize, Serialize};

use crate::sizing::RerunMode;

/// What a re-run's cap wants above the estimate's need: `need × CAP_MARGIN` (a fixed figure; the dead key `cap-margin`
/// set it).
pub const CAP_MARGIN: f64 = 1.2;

/// What one `oom` attempt had: its memory cap and its `{jobs}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OomGrant {
    pub cap_mib: u64,
    pub jobs: u32,
}

/// Why a job that ended `oom` ends for good.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OomEnd {
    /// Neither the cap nor the `{jobs}` can change: the machine cannot give more.
    NeedsMoreThanTheMachine {
        need_mib: u64,
        ceiling_mib: u64,
        jobs: u32,
    },
    /// The re-runs the mode allows are used.
    OomRerunsUsed { attempts: u32 },
}

/// What the store does with a job that ended `oom`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Rerun {
    /// Queue it again at this cap (at least) and at most this many units.
    Again {
        cap_mib: u64,
        jobs: u32,
    },
    End(OomEnd),
}

/// The next attempt of a job whose `oom` attempts had PRIOR (oldest first, the one that just ended last), when the
/// estimate now wants WANT_MIB and the machine's ceiling is CEILING_MIB, under MODE and MAX.
///
/// The next attempt is strictly larger than every earlier one: a larger cap first; when the cap is at the ceiling,
/// fewer `{jobs}` than every attempt at that cap. When neither can change the job ends
/// [`OomEnd::NeedsMoreThanTheMachine`] (in every mode); else, when the mode's re-runs are used, [`OomEnd::OomRerunsUsed`].
pub fn next(
    mode: RerunMode,
    max: u32,
    prior: &[OomGrant],
    want_mib: u64,
    ceiling_mib: u64,
) -> Rerun {
    let last = prior.last().copied().unwrap_or(OomGrant {
        cap_mib: 0,
        jobs: 1,
    });
    let max_cap = prior.iter().map(|p| p.cap_mib).max().unwrap_or(0);
    let candidate = if max_cap < ceiling_mib {
        let step = max_cap + max_cap / 4 + 1;
        Some((ceiling_mib.min(want_mib.max(step)), last.jobs))
    } else {
        let fewest = prior
            .iter()
            .filter(|p| p.cap_mib >= ceiling_mib)
            .map(|p| p.jobs)
            .min()
            .unwrap_or(last.jobs);
        (fewest > 1).then(|| (ceiling_mib, fewest - 1))
    };
    let Some((cap_mib, jobs)) = candidate else {
        return Rerun::End(OomEnd::NeedsMoreThanTheMachine {
            need_mib: want_mib,
            ceiling_mib,
            jobs: last.jobs,
        });
    };
    let allowed = match mode {
        RerunMode::Off => 0,
        RerunMode::Once => 1,
        RerunMode::Smart => max,
    };
    let done = u32::try_from(prior.len().saturating_sub(1)).unwrap_or(u32::MAX);
    if done >= allowed {
        return Rerun::End(OomEnd::OomRerunsUsed {
            attempts: u32::try_from(prior.len()).unwrap_or(u32::MAX),
        });
    }
    Rerun::Again { cap_mib, jobs }
}
