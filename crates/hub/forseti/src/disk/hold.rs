//! The one disk admission test: a job starts on a disk when its need fits above the stop floor, counting the disk that
//! the jobs admitted before it have reserved and not written yet (runners repair batch 4, F5).
//!
//! `free - need - reserved >= stop`, all in MiB. The test reads the measured free space only. It does not ask whether a
//! disk pass runs: a pass for the quota, a budget, an order or a clock never holds a job, and a pass for the floor frees
//! space by itself (its end changes the free space, and the runner tells the hub in its `room`).

use crate::model::WaitReason;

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
