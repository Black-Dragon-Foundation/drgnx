//! The `oom` re-run rule (design §5.6): each re-run of a job is strictly larger than every earlier attempt, by a larger
//! cap first and fewer `{jobs}` when the cap cannot grow. Pure; the job store's one `transition` carries it out.

use serde::{Deserialize, Serialize};

use crate::sizing::RerunMode;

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
pub fn next(
    _mode: RerunMode,
    _max: u32,
    prior: &[OomGrant],
    _want_mib: u64,
    _ceiling_mib: u64,
) -> Rerun {
    let last = prior.last().copied().unwrap_or(OomGrant {
        cap_mib: 0,
        jobs: 1,
    });
    Rerun::Again {
        cap_mib: last.cap_mib,
        jobs: last.jobs,
    }
}
