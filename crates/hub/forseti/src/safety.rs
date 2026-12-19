//! Memory safety, the pure half: the cap on all our work, the ladder's levels and actions, and the resume of paused
//! jobs. The ladder's step is [`crate::ladder::step`].
//!
//! The shell writes the cap to its top slice every 2 s (`MemoryHigh`, `MemoryMax`), reads the PSI files every
//! second, and carries out the actions.

use serde::{Deserialize, Serialize};

use crate::model::{JobId, Limits, MachineRole, MachineState};

/// How far `MemoryMax` comes down per 2 s tick (the oomd spike: 1 GiB stands).
pub const STEP_MIB: u64 = 1024;
/// `MemoryMax` sits this far above `MemoryHigh` once it has come down.
pub const MAX_ABOVE_HIGH_MIB: u64 = 512;
/// Our own slice's memory `full avg10` above this, for [`OURS_FULL_FOR_S`], asks for pressure (both profiles): the
/// built-in bar of the `psi-full` trigger ([`crate::trigger`]).
pub const OURS_FULL_LIMIT: f64 = 50.0;
pub const OURS_FULL_FOR_S: u64 = 10;
/// A job over `MemoryHigh` freezes (no swap) and reaches oomd's 80 % in 18–25 s; a slice over its `MemoryHigh` for this
/// long asks for pressure like `psi-full` does.
pub const OVER_HIGH_FOR_S: u64 = 10;
/// A workstation waits this long after a kill (the least of its `danger-settle`).
pub const KILL_EVERY_S: u64 = 5;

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
/// `MemoryHigh = target` at once, then `MemoryMax` down by at most `step_mib` toward `target + 512`, which gives the
/// ladder time to evict by choice before the kernel kills inside our slice.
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

/// The ladder's levels: normal, tight (stop admitting), pressure, danger.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Level {
    Normal,
    Tight,
    Pressure,
    Danger,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    StopAdmitting,
    Pause(JobId),
    /// Stop and requeue.
    Evict(JobId),
    /// Stop: our newest job on a workstation in danger.
    Kill(JobId),
}

/// Calm ticks in a row before the ladder lets one paused job go on.
pub const CALM_TICKS: u32 = 3;

/// Whether this tick is calm enough to count toward a resume: the ladder is at normal (which for a dedicated machine
/// is `MemAvailable` at the pressure trigger, `floor + 1 GiB`, plus a further 1 GiB) and the memory pressure is at most
/// half its admission limit.
pub fn calm(level: Level, m: &MachineState, limits: &Limits) -> bool {
    level == Level::Normal && m.psi.mem_some10 * 2.0 <= limits.psi.mem_some10
}

/// The ladder's resume of paused jobs: one job per tick, the oldest paused first, once [`CALM_TICKS`] calm ticks have
/// run in a row. A tick that is not calm starts the count again.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Resume {
    calm: u32,
}

impl Resume {
    /// One tick: CALM says whether it was calm; PAUSED holds the paused jobs, oldest first. The job to resume now
    /// (taken out of PAUSED), if any.
    pub fn step(&mut self, calm: bool, paused: &mut Vec<String>) -> Option<String> {
        self.calm = if calm { self.calm.saturating_add(1) } else { 0 };
        (self.calm >= CALM_TICKS && !paused.is_empty()).then(|| paused.remove(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::machine;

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

    #[test]
    fn paused_jobs_resume_oldest_first_after_three_calm_ticks() {
        // [D] pure (mem-guard.sh's resume): the pause order, not the names' order; one per tick; a tick that is not
        // calm starts the count again
        let mut r = Resume::default();
        let mut paused: Vec<String> = vec!["zed".into(), "amy".into(), "kim".into()];
        assert_eq!(CALM_TICKS, 3);
        assert_eq!(r.step(true, &mut paused), None);
        assert_eq!(r.step(true, &mut paused), None);
        assert_eq!(r.step(false, &mut paused), None, "a restless tick");
        assert_eq!(r.step(true, &mut paused), None);
        assert_eq!(r.step(true, &mut paused), None);
        assert_eq!(r.step(true, &mut paused).as_deref(), Some("zed"));
        assert_eq!(paused, ["amy", "kim"]);
        assert_eq!(
            r.step(true, &mut paused).as_deref(),
            Some("amy"),
            "one per tick while it stays calm"
        );
        assert_eq!(r.step(false, &mut paused), None);
        assert_eq!(r.step(true, &mut paused), None, "restart the count");
        assert_eq!(r.step(true, &mut paused), None);
        assert_eq!(r.step(true, &mut paused).as_deref(), Some("kim"));
        assert!(paused.is_empty());
        assert_eq!(r.step(true, &mut paused), None, "nothing left");
    }

    #[test]
    fn calm_needs_the_ladder_at_normal_and_pressure_under_half_its_limit() {
        // [D] pure
        let lim = Limits::for_role(MachineRole::Dedicated, 32768, 16);
        let mut m = machine(MachineRole::Dedicated);
        m.mem_available_mib = 20_000;
        m.psi.mem_some10 = 0.0;
        assert!(calm(Level::Normal, &m, &lim));
        for l in [Level::Tight, Level::Pressure, Level::Danger] {
            assert!(!calm(l, &m, &lim), "{l:?}");
        }
        m.psi.mem_some10 = lim.psi.mem_some10 / 2.0;
        assert!(calm(Level::Normal, &m, &lim), "half the limit is calm");
        m.psi.mem_some10 = lim.psi.mem_some10 / 2.0 + 0.1;
        assert!(!calm(Level::Normal, &m, &lim));
    }
}
