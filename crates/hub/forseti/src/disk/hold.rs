//! The one disk admission test: a job starts on a disk when its need fits above the stop floor, counting the disk that
//! the jobs admitted before it have reserved and not written yet (runners repair batch 4, F5).
//!
//! `free - need - reserved >= stop`, all in MiB. The test reads the measured free space only. It does not ask whether a
//! disk pass runs: a pass for the quota, a budget, an order or a clock never holds a job, and a pass for the floor frees
//! space by itself (its end changes the free space, and the runner tells the hub in its `room`).

use crate::model::{JobSpec, Kind, WaitReason};
use serde::{Deserialize, Serialize};

/// Whether a job of SPEC may use the lower half of the stop floor ([`floor_of`]): one over the result of a build, whose end
/// lets the result go, so where only needed results are left it is what frees the disk; and a health check's canary, which
/// writes nothing, and without which a runner with a new bundle could start none of those.
pub fn low(spec: &JobSpec) -> bool {
    spec.derived.start_from.is_some() || spec.kind == Kind::Canary
}

/// The free space that a job may not go under, for the stop floor STOP: half of it for a job that [`low`] names (LOW). The
/// hub's placement, the runner's admission and the stop of running jobs ([`to_stop`]) read it here, so no job starts where
/// it would be stopped, and none is held where it may start.
pub fn floor_of(stop: u64, low: bool) -> u64 {
    if low { stop / 2 } else { stop }
}

/// A running job as the stop of a full disk sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grown {
    /// How much it wrote since its start.
    pub by: u64,
    /// It may use the lower half of the stop floor ([`low`]).
    pub low: bool,
}

/// What the disk watch read when it stopped a job for a full disk: the free space, the stop floor of that job and what it
/// had written since its start. The job runs again when its need, which is at least that much, fits over the floor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Full {
    pub free_mib: u64,
    pub stop_mib: u64,
    pub wrote_mib: u64,
}

/// Which of JOBS is stopped on a disk with FREE left and the stop floor STOP: under the floor the one that grew most of
/// those that keep the whole floor, and under half of it, when no such job is left, the one of the others that grew most (the
/// first of two that grew the same).
pub fn to_stop(free: u64, stop: u64, jobs: &[Grown]) -> Option<usize> {
    [false, true].into_iter().find_map(|over| {
        if free >= floor_of(stop, over) {
            return None;
        }
        let of = jobs.iter().enumerate().filter(|(_, j)| j.low == over);
        of.max_by_key(|(i, j)| (j.by, std::cmp::Reverse(*i)))
            .map(|(i, _)| i)
    })
}

/// Why a job needing NEED_MIB must wait on a disk with FREE_MIB free, RESERVED_MIB reserved by admitted jobs and a stop
/// floor of STOP_MIB; none when it fits. One that names no need waits for the floor alone.
pub fn disk_hold(
    free_mib: u64,
    need_mib: u64,
    reserved_mib: u64,
    stop_mib: u64,
) -> Option<WaitReason> {
    if need_mib == 0 && free_mib < stop_mib {
        return Some(WaitReason::DiskFloorStop { free_mib, stop_mib });
    }
    let after = i128::from(free_mib) - i128::from(need_mib) - i128::from(reserved_mib);
    (after < i128::from(stop_mib)).then_some(WaitReason::DiskNeed {
        free_mib,
        need_mib,
        reserved_mib,
        stop_mib,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The table of docs/develop/forseti.md, "A full disk", for a stop floor of 20: the free space, whether a build that
    /// needs 5 starts there, whether one that runs is stopped, and the same two for a job over a result that needs nothing.
    const TABLE: [(u64, [bool; 2], [bool; 2]); 8] = [
        // free, build (starts, is stopped), over a result (starts, is stopped)
        (100, [true, false], [true, false]),
        (25, [true, false], [true, false]),
        // over the floor, and the need does not fit: it waits, one that runs goes on
        (24, [false, false], [true, false]),
        (20, [false, false], [true, false]),
        // under the floor: no build starts or runs; the jobs whose ends free the disk do both
        (19, [false, true], [true, false]),
        (10, [false, true], [true, false]),
        // under half of it: nothing starts, and what runs is stopped, a job over a result after the last build
        (9, [false, true], [false, true]),
        (0, [false, true], [false, true]),
    ];

    // [D] pure: every row of the table, by the rules that the placement, the admission and the disk watch use
    #[test]
    fn a_full_disk_goes_by_its_table() {
        const STOP: u64 = 20;
        for (free, build, over) in TABLE {
            for (low, need, [starts, stopped]) in [(false, 5, build), (true, 0, over)] {
                let hold = disk_hold(free, need, 0, floor_of(STOP, low));
                assert_eq!(hold.is_none(), starts, "{free} free, low {low}: starts");
                let one = [Grown { by: 1, low }];
                let is = to_stop(free, STOP, &one).is_some();
                assert_eq!(is, stopped, "{free} free, low {low}: stopped");
                assert!(!(starts && stopped), "no job starts where it is stopped");
            }
            // the two together: the build goes first, whatever each wrote
            let both = [Grown { by: 9, low: true }, Grown { by: 1, low: false }];
            let first = to_stop(free, STOP, &both);
            assert_eq!(first, build[1].then_some(1), "{free} free: the first to go");
        }
    }

    // [D] pure: a job over a result starts between half of the floor and the floor, and the stop leaves it there: it ends
    // and lets the result go. A build there is stopped, and under half everything is, builds first
    #[test]
    fn a_full_disk_stops_builds_first_and_a_job_low_under_half() {
        let build = |by| Grown { by, low: false };
        let tests = |by| Grown { by, low: true };
        let jobs = [tests(900), build(5), build(7)];
        assert_eq!(to_stop(20, 20, &jobs), None);
        assert_eq!(to_stop(15, 20, &jobs), Some(2), "the build that grew most");
        assert_eq!(to_stop(15, 20, &jobs[..1]), None, "the tests go on");
        assert_eq!(to_stop(9, 20, &jobs), Some(2), "builds first");
        assert_eq!(to_stop(9, 20, &jobs[..1]), Some(0));
        for free in 0..25 {
            for over in [false, true] {
                let starts = disk_hold(free, 0, 0, floor_of(20, over)).is_none();
                let one = [Grown { by: 1, low: over }];
                assert_eq!(starts, to_stop(free, 20, &one).is_none(), "{free} {over}");
            }
        }
    }
}
