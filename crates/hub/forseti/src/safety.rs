//! Memory safety, the pure half: the cap on all our work, and the platform's own memory-pressure levels (a Mac's
//! kernel event). The controller that acts on the pressure is [`crate::control`].

use serde::{Deserialize, Serialize};

use crate::model::MachineRole;

/// How far `MemoryMax` comes down per 2 s tick (the oomd spike: 1 GiB stands).
pub const STEP_MIB: u64 = 1024;
/// `MemoryMax` sits this far above `MemoryHigh` once it has come down.
pub const MAX_ABOVE_HIGH_MIB: u64 = 512;

/// The cap's bound while no scheduler runs: dedicated `MemTotal − 3 GiB`, workstation `MemTotal − 8 GiB` (the user's
/// usual apps and their reserve).
pub fn static_ceiling(role: MachineRole, mem_total_mib: u64) -> u64 {
    let keep = match role {
        MachineRole::Dedicated => 3072,
        MachineRole::Shared => 8192,
    };
    mem_total_mib.saturating_sub(keep)
}

/// `cap = ours_used + MemAvailable − reserve_user − floor`, never above `ceiling` (`ours_used` is our slice's
/// `memory.current` less its file pages).
pub fn cap_target(
    ours_used_mib: u64,
    mem_available_mib: u64,
    reserve_user_mib: u64,
    floor_mib: u64,
    ceiling: u64,
) -> u64 {
    (ours_used_mib + mem_available_mib)
        .saturating_sub(reserve_user_mib + floor_mib)
        .min(ceiling)
}

/// Which of the two writes goes first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CapOrder {
    RaiseMaxFirst,
    LowerHighFirst,
}

/// The values to write to the top slice: `MemoryHigh`, `MemoryMax`, in `order`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapWrite {
    pub high: u64,
    pub max: u64,
    pub order: CapOrder,
}

/// One tick toward `target`. Raising: `MemoryMax` first (to `target + 512`), then `MemoryHigh = target`. Lowering:
/// `MemoryHigh = target` at once, then `MemoryMax` down by at most `step_mib` toward `target + 512`.
pub fn cap_step(_cur_high: u64, cur_max: u64, target: u64, step_mib: u64) -> CapWrite {
    let want_max = target + MAX_ABOVE_HIGH_MIB;
    if want_max > cur_max {
        CapWrite {
            high: target,
            max: want_max,
            order: CapOrder::RaiseMaxFirst,
        }
    } else {
        CapWrite {
            high: target,
            max: want_max.max(cur_max.saturating_sub(step_mib)),
            order: CapOrder::LowerHighFirst,
        }
    }
}

/// A platform's own memory-pressure level (a Mac's kernel event): normal, tight, pressure, danger. Where no pressure
/// file can be read, the controller reads it as memory some of the system.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Level {
    Normal,
    Tight,
    Pressure,
    Danger,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_ceilings_per_profile() {
        // [D] pure
        assert_eq!(static_ceiling(MachineRole::Dedicated, 65536), 65536 - 3072);
        assert_eq!(static_ceiling(MachineRole::Shared, 32768), 32768 - 8192);
        assert_eq!(static_ceiling(MachineRole::Shared, 4096), 0);
    }

    #[test]
    fn lowering_moves_high_at_once_and_max_by_one_step() {
        // [D] pure
        let w = cap_step(20_000, 20_512, 10_000, STEP_MIB);
        assert_eq!(
            w,
            CapWrite {
                high: 10_000,
                max: 20_512 - 1024,
                order: CapOrder::LowerHighFirst
            }
        );
        // The last step stops at target + 512.
        let w = cap_step(10_000, 11_000, 10_000, STEP_MIB);
        assert_eq!((w.high, w.max), (10_000, 10_512));
    }

    #[test]
    fn raising_moves_max_first() {
        // [D] pure
        let w = cap_step(10_000, 10_512, 14_000, STEP_MIB);
        assert_eq!(
            w,
            CapWrite {
                high: 14_000,
                max: 14_512,
                order: CapOrder::RaiseMaxFirst
            }
        );
    }

    #[test]
    fn cap_target_follows_the_formula() {
        // [D] pure
        assert_eq!(
            cap_target(6000, 10_000, 4096, 1536, 30_000),
            6000 + 10_000 - 4096 - 1536
        );
        assert_eq!(cap_target(6000, 10_000, 0, 2048, 9000), 9000);
        assert_eq!(cap_target(0, 1000, 4096, 1536, 9000), 0);
    }
}
