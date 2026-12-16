//! The runner's `room` frame (design: runners repair, batch 3): what a job may take here, what the runner holds and the jobs
//! it refused for room, with a [`forseti::attempt::Version`] that never goes back, not even over a restart of the runner. The
//! hub offers a job only where the last room it took covers the job's need; the runner is the one admitter and the one to
//! say so. The decisions are [`forseti::attempt::RoomOut`]'s (pure, with its property test); this file keeps the epoch.
//!
//! A room is sent on each change of what is free (a step of [`STEP_MIB`]), of the stop, or of what is held: an
//! admission, an end, a grow or a shrink, a `hello`. The read that finds the change is the machine read of `ready`; an
//! admission, an end and a `hello` ask for that read at once. The change of the measured use of a started attempt has no
//! kernel event (`memory.current` does not notify), so it is found by the existing 2 s read (batch 8 replaces it with a
//! PSI trigger); the step keeps the frame rate to the changes.

use std::path::Path;

use forseti::attempt::{DiskRoom, HeldRow, RoomOut, RoomView, epoch};

/// A step of free memory that is a change, MiB.
pub(super) const STEP_MIB: u64 = 64;

/// The file in the runner's root that keeps the epoch of its last start.
const EPOCH_FILE: &str = "room-epoch";

/// What the runner last said of its room.
#[derive(Debug)]
pub(super) struct Out {
    core: RoomOut,
}

impl Out {
    /// A runner that starts at NOW_MS: its epoch is later than its last start's, kept in ROOT.
    pub(super) fn start(b: &saman::Blocking, root: &Path, now_ms: u64) -> Out {
        let file = root.join(EPOCH_FILE);
        let stored = eitri::read_string(b, Path::new(&file), eitri::SMALL_FILE)
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0);
        let e = epoch(now_ms, stored);
        if let Err(err) = eitri::replace_file(b, Path::new(&file), e.to_string().as_bytes()) {
            annall::eline!("sleipnir serve: the room's epoch: {err}");
        }
        Out {
            core: RoomOut::new(e, STEP_MIB),
        }
    }

    /// The room as the machine read says it: the new room when it changed since the last one sent, else none.
    pub(super) fn changed(
        &mut self,
        free_mib: i64,
        stopped: bool,
        held: Vec<HeldRow>,
        disk: Option<DiskRoom>,
    ) -> Option<RoomView> {
        self.core.changed(free_mib, stopped, held, disk)
    }

    /// An offer of JOB was refused for disk: its need there, with the disk that admitted jobs reserve, is NEED_MIB; the disk
    /// as the admission read it is DISK. The room that says so, newer than the last.
    pub(super) fn refused_disk(&mut self, job: &str, need_mib: u64, disk: DiskRoom) -> RoomView {
        self.core.refused_disk(job, need_mib, disk)
    }

    /// A job waits for room: the machine has a reason to be read again, as memory freed outside drgnx says nothing.
    pub(super) fn room_waiting(&self) -> bool {
        self.core.room_waiting()
    }

    /// What the jobs refused for room need, MiB each: the jobserver's jobs give memory back for them.
    pub(super) fn waiting_needs_mib(&self) -> Vec<u64> {
        self.core.waiting_needs_mib()
    }

    /// A hub's hello: the jobs wanted for an earlier link are no more, the hub offers what it wants again.
    pub(super) fn forget_wanted(&mut self) -> bool {
        self.core.forget_wanted()
    }

    /// A job waits for disk: the disk check has a reason to read the free space again.
    pub(super) fn disk_waiting(&self) -> bool {
        self.core.disk_waiting()
    }

    /// An offer of JOB needing NEED_MIB was refused for room, the admission's own count being FREE_MIB: the room that
    /// says so, newer than the last.
    pub(super) fn refused(&mut self, job: &str, need_mib: u64, free_mib: i64) -> RoomView {
        self.core.refused(job, need_mib, free_mib)
    }

    /// JOB is admitted, or the hub withdrew it: it is no refused job any more. Whether a wait row went.
    pub(super) fn admitted(&mut self, job: &str) -> bool {
        self.core.admitted(job)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] the epoch of a start is later than the last one's, so the room of a restarted runner is newer, whatever the
    // clock says
    #[test]
    fn a_restarted_runners_first_room_is_newer_than_its_last() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let mut prev = None;
            for _ in 0..3 {
                // the clock does not move: the stored epoch still gives a later one
                let mut next = Out::start(b, d.path(), 1_000);
                let v = next.changed(5, false, vec![], None).unwrap().version;
                if let Some(p) = prev {
                    assert!(v > p, "{v:?} after {p:?}");
                }
                prev = Some(v);
            }
            assert!(prev.unwrap().epoch >= 1_002);
        })
        .unwrap();
    }
}
