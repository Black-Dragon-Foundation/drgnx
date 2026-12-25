//! The one disk admission test: a job starts on a disk when its need fits above the stop floor, counting the disk that
//! the jobs admitted before it have reserved and not written yet (runners repair batch 4, F5).
//!
//! `free - need - reserved >= stop`, all in MiB. The test reads the measured free space only. It does not ask whether a
//! disk pass runs: a pass for the quota, a budget, an order or a clock never holds a job, and a pass for the floor frees
//! space by itself (its end changes the free space, and the runner tells the hub in its `room`).

use crate::model::WaitReason;

/// The free space that a job may not go under, for the stop floor STOP. A job over the result of a build (OVER_A_RESULT)
/// may use half of the floor: its end lets the result go, so where only needed results are left it is what frees the disk.
/// Admission and the stop of running jobs ([`to_stop`]) read it here, so no job starts where it would be stopped.
pub fn floor_of(stop: u64, over_a_result: bool) -> u64 {
    if over_a_result { stop / 2 } else { stop }
}

/// A running job as the stop of a full disk sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grown {
    /// How much it wrote since its start.
    pub by: u64,
    pub over_a_result: bool,
}

/// Which of JOBS is stopped on a disk with FREE left and the stop floor STOP: under the floor the one that grew most of
/// those that work on no result, and under half of it, when no such job is left, the one over a result that grew most (the
/// first of two that grew the same).
pub fn to_stop(free: u64, stop: u64, jobs: &[Grown]) -> Option<usize> {
    [false, true].into_iter().find_map(|over| {
        if free >= floor_of(stop, over) {
            return None;
        }
        let of = jobs
            .iter()
            .enumerate()
            .filter(|(_, j)| j.over_a_result == over);
        of.max_by_key(|(i, j)| (j.by, std::cmp::Reverse(*i)))
            .map(|(i, _)| i)
    })
}

/// Why a job needing NEED_MIB must wait on a disk with FREE_MIB free, RESERVED_MIB reserved by admitted jobs and a stop
/// floor of STOP_MIB; none when it fits.
pub fn disk_hold(
    free_mib: u64,
    need_mib: u64,
    reserved_mib: u64,
    stop_mib: u64,
) -> Option<WaitReason> {
    if free_mib < stop_mib {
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

    // [D] pure: a job over a result starts between half of the floor and the floor, and the stop leaves it there: it ends
    // and lets the result go. A build there is stopped, and under half everything is, builds first
    #[test]
    fn a_full_disk_stops_builds_first_and_a_job_over_a_result_under_half() {
        let build = |by| Grown {
            by,
            over_a_result: false,
        };
        let tests = |by| Grown {
            by,
            over_a_result: true,
        };
        let jobs = [tests(900), build(5), build(7)];
        assert_eq!(to_stop(20, 20, &jobs), None);
        assert_eq!(to_stop(15, 20, &jobs), Some(2), "the build that grew most");
        assert_eq!(to_stop(15, 20, &jobs[..1]), None, "the tests go on");
        assert_eq!(to_stop(9, 20, &jobs), Some(2), "builds first");
        assert_eq!(to_stop(9, 20, &jobs[..1]), Some(0));
        for free in 0..25 {
            for over in [false, true] {
                let starts = disk_hold(free, 0, 0, floor_of(20, over)).is_none();
                let one = [Grown {
                    by: 1,
                    over_a_result: over,
                }];
                assert_eq!(starts, to_stop(free, 20, &one).is_none(), "{free} {over}");
            }
        }
    }
}
