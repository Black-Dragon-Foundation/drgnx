//! The memory ceiling of a job is automatic (the user, 2026-12-16: "all this max min calculations should be automatic for
//! all steps"). A job's spec carries no stage number for it: `mem_mib.max` is [`AUTO`], and the only hard limit is the
//! machine's room. A key's own figure comes from its rows (`estimate`, `grant`): the grant, the live grow and the `oom`
//! re-run all go up to [`hard`] and not past it. A user's own `mem_mib` on a command stays a reservation as written.

use crate::model::Profile;
use crate::sizing::SizingSettings;

/// What a machine is for: `Dedicated` (a pure runner, nobody sits at it) or `Shared` (a person works on it too). Until the
/// record's own role comes ([`Role::from_profile`] stands in), the profile gives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    Dedicated,
    Shared,
}

impl Role {
    /// The role of PROFILE: a workstation is shared, a dedicated machine is dedicated.
    pub fn from_profile(p: Profile) -> Role {
        match p {
            Profile::Workstation => Role::Shared,
            Profile::Dedicated => Role::Dedicated,
        }
    }
}

/// Whether a person is at a `shared` machine now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mode {
    Present,
    Away,
}

/// What the user keeps free on a `shared` machine while present, MiB, when no `reserve-mib` says otherwise.
pub const DEFAULT_RESERVE_MIB: u64 = 4096;
/// What the user keeps free on a `shared` machine while present, threads, when no `reserve-threads` says otherwise.
pub const DEFAULT_RESERVE_THREADS: u32 = 4;

/// What the machine keeps for its user: memory and threads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reserve {
    pub mib: u64,
    pub threads: u32,
}

/// The reserve of ROLE in MODE (the user's need USER_NEED_MIB now): shared and present, `reserve-mib` and
/// `reserve-threads`; shared and away, the larger of `away-reserve-mib` and the user's need, no threads; dedicated, its own
/// keys in either mode.
pub fn reserve(role: Role, mode: Mode, user_need_mib: u64, s: &SizingSettings) -> Reserve {
    match (role, mode) {
        (Role::Dedicated, _) => Reserve {
            mib: s.dedicated_reserve_mib,
            threads: s.dedicated_reserve_threads,
        },
        (Role::Shared, Mode::Present) => Reserve {
            mib: s.reserve_mib.unwrap_or(DEFAULT_RESERVE_MIB),
            threads: s.reserve_threads.unwrap_or(DEFAULT_RESERVE_THREADS),
        },
        (Role::Shared, Mode::Away) => Reserve {
            mib: s.away_reserve_mib.max(user_need_mib),
            threads: 0,
        },
    }
}

/// The largest reserve ROLE can have in any mode, MiB: the one figure that enters the ceiling, so a change of mode never
/// moves it.
pub fn largest_reserve_mib(role: Role, s: &SizingSettings) -> u64 {
    match role {
        Role::Dedicated => s.dedicated_reserve_mib,
        Role::Shared => s
            .reserve_mib
            .unwrap_or(DEFAULT_RESERVE_MIB)
            .max(s.away_reserve_mib),
    }
}

/// The most memory a job may hold on a machine with MEM_TOTAL_MIB: `min(max-job-mib, MemTotal − floor − the largest reserve
/// of the role)`. The mode never enters it, and nothing the machine reads now does either.
pub fn machine(mem_total_mib: u64, floor_mib: u64, role: Role, s: &SizingSettings) -> u64 {
    let room = mem_total_mib
        .saturating_sub(floor_mib)
        .saturating_sub(largest_reserve_mib(role, s));
    s.max_job_mib.map_or(room, |m| m.min(room))
}

/// A spec whose `mem_mib.max` is this has no maximum of its own: the machine's room is its ceiling.
pub const AUTO: u64 = 0;

/// The most MiB a job with SPEC_MAX_MIB may hold on a machine that gives jobs MACHINE_MIB (none: no figure yet). An
/// [`AUTO`] job takes the machine's room, or no limit where the hub has no figure (the grant then waits for the room it
/// needs, and the live grow stops at the budget); an explicit maximum is the smaller of it and the machine's.
pub fn hard(spec_max_mib: u64, machine_mib: Option<u64>) -> u64 {
    match (spec_max_mib, machine_mib) {
        (AUTO, Some(m)) => m,
        (AUTO, None) => u64::MAX,
        (max, Some(m)) => max.min(m),
        (max, None) => max,
    }
}
