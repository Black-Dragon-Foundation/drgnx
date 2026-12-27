//! What each attempt did on the disk, minute by minute, for its result (`result.disk_minutes`): how long all its processes
//! waited for the disk, what it read and wrote, and what the whole machine moved in the same time. The controller's own
//! looks feed it, so it reads no file and has no timer. In memory only: nothing is written to the disk for it before the
//! hub has the result, and a `serve` that starts again starts empty (the hub sees which minutes are missing).
//!
//! It is a recording. The controller and the admission never read it (docs/develop/sleipnir.md, "The disk's minutes").

use std::collections::BTreeMap;

use forseti::disk_learn::{LOOK_S, MAX_MINUTES, Minute};
use jord::linux::probe::JobRead;

const MIB: u64 = 1024 * 1024;

/// What a look knows of the machine.
pub(super) struct Now {
    /// The clock, in seconds since the epoch: it names the minute.
    pub wall_s: u64,
    /// The monotonic clock, ms: it measures.
    pub ms: u64,
    /// The user holds a job of this machine paused.
    pub by_hand: bool,
    pub machine_bytes: Option<u64>,
}

/// The counters at one look.
#[derive(Clone, Copy, Default)]
struct Counts {
    ms: u64,
    wait_us: u64,
    read: u64,
    written: u64,
    machine: u64,
}

struct Track {
    /// The number of the minute that is open, and the counters at its begin and at the last look.
    minute: u64,
    begin: Counts,
    last: Counts,
    frozen: bool,
    by_hand: bool,
    closed: Vec<Minute>,
}

impl Track {
    /// The open minute as it is at the last look; none when nothing was measured in it.
    fn open(&self) -> Option<Minute> {
        let d = |f: fn(&Counts) -> u64| f(&self.last).saturating_sub(f(&self.begin));
        let mib = |bytes: u64| (bytes + MIB / 2) / MIB;
        (d(|c| c.ms) > 0).then(|| Minute {
            at: (self.minute + 1) * LOOK_S,
            ms: d(|c| c.ms),
            wait_ms: d(|c| c.wait_us) / 1000,
            read_mib: mib(d(|c| c.read)),
            written_mib: mib(d(|c| c.written)),
            machine_mib: mib(d(|c| c.machine)),
            frozen: self.frozen,
            by_hand: self.by_hand,
        })
    }
}

/// The minutes of the attempts that live here, by run id.
#[derive(Default)]
pub(super) struct DiskMinutes(BTreeMap<String, Track>);

impl std::fmt::Debug for DiskMinutes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DiskMinutes({})", self.0.len())
    }
}

impl DiskMinutes {
    /// A look at NOW read JOB of attempt ID, which is FROZEN or not. The first look of a new minute closes the one before.
    pub(super) fn look(&mut self, id: &str, now: &Now, job: &JobRead, frozen: bool) {
        let bytes = job.io_bytes.unwrap_or(0);
        let counts = Counts {
            ms: now.ms,
            wait_us: job.io_full_us,
            read: bytes.saturating_sub(job.io_written),
            written: job.io_written,
            machine: now.machine_bytes.unwrap_or(0),
        };
        let minute = now.wall_s / LOOK_S;
        let t = self.0.entry(id.to_string()).or_insert_with(|| Track {
            minute,
            begin: counts,
            last: counts,
            frozen: false,
            by_hand: false,
            closed: vec![],
        });
        t.last = counts;
        t.frozen |= frozen;
        t.by_hand |= now.by_hand;
        if minute != t.minute {
            if t.closed.len() < MAX_MINUTES {
                t.closed.extend(t.open());
            }
            t.minute = minute;
            t.begin = counts;
            t.frozen = frozen;
            t.by_hand = now.by_hand;
        }
    }

    /// The minutes of attempt ID so far, the open one with them.
    pub(super) fn of(&self, id: &str) -> Vec<Minute> {
        let Some(t) = self.0.get(id) else {
            return vec![];
        };
        let open = t.open().filter(|_| t.closed.len() < MAX_MINUTES);
        t.closed.iter().copied().chain(open).collect()
    }

    /// Only the attempts that KEEP says live here still.
    pub(super) fn keep(&mut self, keep: impl Fn(&str) -> bool) {
        self.0.retain(|id, _| keep(id));
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: [D] pure, looks made by hand.
    use super::*;

    /// A look S seconds after a whole minute, at which the job waited WAIT_S in all, read READ MiB and wrote WRITTEN.
    fn look(d: &mut DiskMinutes, s: u64, [wait_s, read, written]: [u64; 3], by_hand: bool) {
        let now = Now {
            wall_s: 6000 + s,
            ms: 77 + s * 1000,
            by_hand,
            machine_bytes: Some((read + written) * 2 * MIB),
        };
        let job = JobRead {
            io_bytes: Some((read + written) * MIB),
            io_written: written * MIB,
            io_full_us: wait_s * 1_000_000,
            ..JobRead::default()
        };
        d.look("j_1", &now, &job, false);
    }

    // [D] a minute has what changed in it and not the counters' totals, read and written apart; a pause by the user marks
    // its own minute only; the open minute is told at the end; and an attempt that is gone is forgotten
    #[test]
    fn a_minute_has_what_changed_in_it() {
        let mut d = DiskMinutes::default();
        look(&mut d, 10, [5, 100, 10], false);
        look(&mut d, 40, [20, 150, 10], true);
        look(&mut d, 60, [35, 200, 40], false);
        look(&mut d, 90, [36, 200, 41], false);
        let first = Minute {
            at: 6060,
            ms: 50_000,
            wait_ms: 30_000,
            read_mib: 100,
            written_mib: 30,
            machine_mib: 260,
            frozen: false,
            by_hand: true,
        };
        let open = Minute {
            at: 6120,
            ms: 30_000,
            wait_ms: 1000,
            read_mib: 0,
            written_mib: 1,
            machine_mib: 2,
            ..Minute::default()
        };
        assert_eq!(d.of("j_1"), [first, open]);
        assert!(d.of("j_2").is_empty());
        d.keep(|id| id != "j_1");
        assert!(d.of("j_1").is_empty());
    }
}
