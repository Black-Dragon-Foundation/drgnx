//! What each attempt did on the disk, minute by minute, for its result (`result.disk_minutes`): how long all its processes
//! waited for the disk, what it read and wrote, and what the whole machine moved in the same time. In memory only: nothing
//! is written to the disk for it before the hub has the result, and a `serve` that starts again starts empty (the hub sees
//! which minutes are missing).
//!
//! It has a read of its own at each whole minute of the clock, only while a job runs ([`Serve::disk_minute_tick`]). The
//! controller's looks cannot feed it: they come when a pressure rises, so the calm minutes would be missing, and the
//! figures would show a slower disk than there is.
//!
//! It is a recording. The controller and the admission never read it (docs/develop/sleipnir.md, "The disk's minutes").

use std::collections::BTreeMap;
use std::io::Write;
use std::time::Duration;

use forseti::control::DiskWindow;
use forseti::disk_learn::{LOOK_S, MAX_MINUTES, Minute, Windows};
use jord::linux::probe::{JobRead, PressureRead};

use super::{Next, Serve, calls, control_link::ctl_ms, now_ms};
use crate::jobs::result::DiskEnd;

const MIB: u64 = 1024 * 1024;
const LOOK_MS: u64 = LOOK_S * 1000;

/// The minutes whose windows are kept: the open one, and those that a late read may still close.
const KEPT: usize = 3;

/// What a read knows of the machine.
struct Now {
    /// The clock, in ms since the epoch: it names the minute.
    wall_ms: u64,
    /// The monotonic clock, ms: it measures.
    ms: u64,
    /// The user holds a job of this machine paused.
    paused: bool,
    machine_bytes: Option<u64>,
}

/// The counters of an attempt at one time.
#[derive(Clone, Copy, Default)]
struct Counts {
    wall_ms: u64,
    ms: u64,
    wait_us: u64,
    read: u64,
    written: u64,
    /// How long it was held by a freeze or a pause.
    held_ms: u64,
    /// None: not read then.
    machine: Option<u64>,
}

struct Track {
    /// The number of the minute that is open, and the counters at its begin and at the last read.
    minute: u64,
    begin: Counts,
    last: Counts,
    by_hand: bool,
    closed: Vec<Minute>,
}

impl Track {
    /// The track of an attempt that launched at STARTED (seconds since the epoch), which is at MS of the monotonic clock.
    /// Its slice was new, so every counter began at 0. A first read that comes long after (this `serve` started later)
    /// gives one long minute, and the hub sees by its length that it is a gap.
    fn new(started: u64, ms: u64) -> Track {
        let begin = Counts {
            wall_ms: started * 1000,
            ms,
            ..Counts::default()
        };
        Track {
            minute: started / LOOK_S,
            begin,
            last: begin,
            by_hand: false,
            closed: vec![],
        }
    }

    /// The open minute as it is at the counters LAST, with its windows of ALL; none when nothing was measured in it.
    fn open(&self, last: &Counts, all: &BTreeMap<u64, Windows>) -> Option<Minute> {
        let d = |f: fn(&Counts) -> u64| f(last).saturating_sub(f(&self.begin));
        let mib = |bytes: u64| (bytes + MIB / 2) / MIB;
        let machine = last.machine.zip(self.begin.machine);
        (d(|c| c.ms) > 0).then(|| Minute {
            at: (self.minute + 1) * LOOK_S,
            ms: d(|c| c.ms),
            wait_ms: d(|c| c.wait_us) / 1000,
            read_mib: mib(d(|c| c.read)),
            written_mib: mib(d(|c| c.written)),
            machine_mib: machine.map_or(0, |(now, then)| mib(now.saturating_sub(then))),
            frozen: d(|c| c.held_ms) > 0,
            by_hand: self.by_hand,
            windows: all.get(&self.minute).copied().unwrap_or_default(),
        })
    }
}

/// The minutes of the attempts that live here, by run id.
#[derive(Default)]
pub(super) struct DiskMinutes {
    of: BTreeMap<String, Track>,
    /// The minute of the clock whose read was asked for last.
    asked: Option<u64>,
    /// The user held a job of this machine paused at some time since the last read.
    by_hand: bool,
    /// The machine's windows, by the number of the minute in which they closed.
    pub(super) windows: BTreeMap<u64, Windows>,
}

impl std::fmt::Debug for DiskMinutes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DiskMinutes({})", self.of.len())
    }
}

impl DiskMinutes {
    /// How long at WALL_MS to the next read: to the next whole minute, or none when the one of this minute was not asked
    /// for yet.
    fn wait(&self, wall_ms: u64) -> Duration {
        if self.asked != Some(wall_ms / LOOK_MS) {
            return Duration::ZERO;
        }
        Duration::from_millis(LOOK_MS - wall_ms % LOOK_MS)
    }

    /// The user pauses a job of this machine now: the minute is no fair one, also when the pause ends before its read.
    pub(super) fn paused_by_hand(&mut self) {
        self.by_hand = true;
    }

    /// Window W of the controller closed at WALL_MS and was MS long. The first one after a start of the recording stands
    /// behind a mark, so that no row of windows goes on over the time that nobody recorded.
    pub(super) fn window(&mut self, wall_ms: u64, w: DiskWindow, ms: u64) {
        let first = self.windows.is_empty();
        let of = self.windows.entry(wall_ms / LOOK_MS).or_default();
        if first {
            of.push(DiskWindow::Paused, 0);
        }
        of.push(w, ms);
        while self.windows.len() > KEPT {
            self.windows.pop_first();
        }
    }

    /// The read at NOW found JOB of attempt ID, which launched at STARTED and was held for HELD_MS in all. The first read
    /// of a new minute closes the one before.
    fn look(&mut self, id: &str, now: &Now, job: &JobRead, started: u64, held_ms: u64) {
        let bytes = job.io_bytes.unwrap_or(0);
        let counts = Counts {
            wall_ms: now.wall_ms,
            ms: now.ms,
            wait_us: job.io_full_us,
            read: bytes.saturating_sub(job.io_written),
            written: job.io_written,
            held_ms,
            machine: now.machine_bytes,
        };
        let by_hand = self.by_hand || now.paused;
        let minute = now.wall_ms / LOOK_MS;
        let t = self.of.entry(id.to_string()).or_insert_with(|| {
            let ran = now.wall_ms.saturating_sub(started * 1000);
            Track::new(started, now.ms.saturating_sub(ran))
        });
        t.last = counts;
        t.by_hand |= by_hand;
        if minute != t.minute {
            if t.closed.len() < MAX_MINUTES {
                t.closed.extend(t.open(&counts, &self.windows));
            }
            t.minute = minute;
            t.begin = counts;
            t.by_hand = now.paused;
        }
    }

    /// The minutes of attempt ID, which launched at STARTED, was held for HELD_MS in all, and ended with END: what its own
    /// runner process read before its slice went, so the last minute is whole. The machine's bytes were not read then. None:
    /// nothing was measured.
    pub(super) fn ended(
        &self,
        id: &str,
        started: u64,
        held_ms: u64,
        end: Option<&DiskEnd>,
    ) -> Option<Vec<Minute>> {
        let new;
        let t = match self.of.get(id) {
            Some(t) => t,
            None => {
                end?;
                new = Track::new(started, 0);
                &new
            }
        };
        let last = end.map_or(t.last, |e| Counts {
            wall_ms: e.at_ms,
            ms: t.last.ms + e.at_ms.saturating_sub(t.last.wall_ms),
            wait_us: e.wait_us,
            read: e.read,
            written: e.written,
            held_ms,
            machine: None,
        });
        let open = t
            .open(&last, &self.windows)
            .filter(|_| t.closed.len() < MAX_MINUTES);
        let open = open.map(|m| Minute {
            by_hand: m.by_hand || self.by_hand,
            ..m
        });
        Some(t.closed.iter().copied().chain(open).collect())
    }

    /// Only the attempts that KEEP says live here still.
    pub(super) fn keep(&mut self, keep: impl Fn(&str) -> bool) {
        self.of.retain(|id, _| keep(id));
    }
}

impl<W: Write + 'static> Serve<W> {
    /// How long to the next read of the disk's minutes; none while no job runs, on a machine with no pressure files, and
    /// before the hello (nothing would run the read).
    pub(super) fn disk_minute_wait(&self) -> Option<Duration> {
        let runs = |l: &super::Live| !l.ended() && l.meta.started().is_some();
        let measures = self.hello
            && !self.running("hello")
            && self.platform.pressure_trigger()
            && self.live.values().any(runs);
        measures.then(|| self.link.disk_minutes.wait(now_ms()))
    }

    /// The read of the minute, when it is due: on a class of its own, and one at a time. A minute whose read before is
    /// still in flight has none, and the next minute is longer by it.
    pub(super) fn disk_minute_tick(&mut self) -> Next {
        if self.disk_minute_wait() != Some(Duration::ZERO) {
            return Next::Go;
        }
        self.link.disk_minutes.asked = Some(now_ms() / LOOK_MS);
        if self.running("disk-minute") {
            return Next::Go;
        }
        let ids: Vec<String> = self.started().iter().map(|m| m.r.run_id()).collect();
        let platform = self.platform.clone();
        self.call(
            &calls::DISK_MINUTE,
            "disk-minute",
            None,
            move |b| (platform.pressure_read(b, &ids), now_ms(), ctl_ms()),
            |s, _, done| {
                match done {
                    Ok((read, wall_ms, ms)) => s.disk_minute_read(read, wall_ms, ms),
                    Err(e) => annall::eline!("sleipnir serve: the disk's minute: {e}"),
                }
                Next::Go
            },
        )
    }

    /// READ, made at WALL_MS (MS of the monotonic clock), goes into the minutes of the attempts that run. Nothing here
    /// decides by them.
    fn disk_minute_read(&mut self, read: Option<PressureRead>, wall_ms: u64, ms: u64) {
        let Some(read) = read else {
            return;
        };
        let running = || self.live.values().filter(|l| !l.ended());
        let now = Now {
            wall_ms,
            ms,
            paused: running().any(|l| l.control.by_user.is_some()),
            machine_bytes: read.machine_io_bytes,
        };
        let minutes = &mut self.link.disk_minutes;
        for l in running() {
            let id = l.meta.r.run_id();
            if let (Some(job), Some(started)) = (read.jobs.get(&id), l.meta.started()) {
                let held = l.control.frozen_total_ms(wall_ms);
                minutes.look(&id, &now, job, started, held);
            }
        }
        minutes.by_hand = now.paused;
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: [D] pure, reads made by hand.
    use super::*;

    /// When the job of the tests launched: 10 s after a whole minute, seconds since the epoch.
    const START: u64 = 6010;

    /// A read S seconds after the whole minute before [`START`], at which the job waited WAIT_S in all, read READ MiB and
    /// wrote WRITTEN; PAUSED: the user holds a job there.
    fn look(d: &mut DiskMinutes, s: u64, [wait_s, read, written]: [u64; 3], paused: bool) {
        let now = Now {
            wall_ms: (6000 + s) * 1000,
            ms: 77_000 + s * 1000,
            paused,
            machine_bytes: Some((read + written) * 2 * MIB),
        };
        let job = JobRead {
            io_bytes: Some((read + written) * MIB),
            io_written: written * MIB,
            io_full_us: wait_s * 1_000_000,
            ..JobRead::default()
        };
        d.look("j_1", &now, &job, START, 0);
        d.by_hand = paused;
    }

    /// The end of the job S seconds after that minute, with its counters then.
    fn end(s: u64, [wait_s, read, written]: [u64; 3]) -> DiskEnd {
        DiskEnd {
            at_ms: (6000 + s) * 1000,
            wait_us: wait_s * 1_000_000,
            read: read * MIB,
            written: written * MIB,
        }
    }

    fn minutes(d: &DiskMinutes, end: Option<DiskEnd>) -> Vec<Minute> {
        d.ended("j_1", START, 0, end.as_ref()).unwrap()
    }

    // [D] a minute has what changed in it and not the counters' totals, read and written apart; the first begins with the
    // job; a pause by the user that ended before the read marks its own minute only; the end closes the last one; reads
    // that did not come for many minutes give one long minute, which the hub's rule calls a gap; and an attempt that is
    // gone is forgotten
    #[test]
    fn a_minute_has_what_changed_in_it() {
        let mut d = DiskMinutes::default();
        look(&mut d, 60, [35, 200, 40], false);
        d.paused_by_hand();
        look(&mut d, 120, [36, 200, 41], false);
        look(&mut d, 180, [36, 200, 41], false);
        look(&mut d, 780, [336, 500, 41], false);
        let first = Minute {
            at: 6060,
            ms: 50_000,
            wait_ms: 35_000,
            read_mib: 200,
            written_mib: 40,
            ..Minute::default()
        };
        let second = Minute {
            at: 6120,
            ms: 60_000,
            wait_ms: 1000,
            written_mib: 1,
            machine_mib: 2,
            by_hand: true,
            ..Minute::default()
        };
        let calm = Minute {
            at: 6180,
            ms: 60_000,
            ..Minute::default()
        };
        let gap = Minute {
            at: 6240,
            ms: 600_000,
            wait_ms: 300_000,
            read_mib: 300,
            machine_mib: 600,
            ..Minute::default()
        };
        let last = Minute {
            at: 6840,
            ms: 20_000,
            wait_ms: 4000,
            read_mib: 7,
            ..Minute::default()
        };
        assert!(gap.ms > forseti::disk_learn::MOST_MS && first.ms < forseti::disk_learn::MOST_MS);
        assert_eq!(minutes(&d, None), [first, second, calm, gap]);
        assert_eq!(
            minutes(&d, Some(end(800, [340, 507, 41]))),
            [first, second, calm, gap, last]
        );
        d.keep(|id| id != "j_1");
        assert_eq!(d.ended("j_1", START, 0, None), None);
    }

    // [D] a job that ended before any read has its one minute from its end, and a time held in it marks it
    #[test]
    fn a_job_shorter_than_a_minute_has_its_facts_from_its_end() {
        let d = DiskMinutes::default();
        let end = end(35, [5, 100, 20]);
        let one = Minute {
            at: 6060,
            ms: 25_000,
            wait_ms: 5000,
            read_mib: 100,
            written_mib: 20,
            frozen: true,
            ..Minute::default()
        };
        assert_eq!(d.ended("j_1", START, 3000, Some(&end)), Some(vec![one]));
    }

    // [D] the windows go into the minute in which they closed, in their order and for each job the same; an end in the minute
    // has those so far; the first of a recording stands behind a mark; and old minutes go
    #[test]
    fn the_windows_go_into_the_minute_in_which_they_closed() {
        use DiskWindow::{Calm, Full, Paused};
        let mut d = DiskMinutes::default();
        let of = |m: &Minute| m.windows.iter().collect::<Vec<_>>();
        d.window(6_012_000, Full, 2000);
        d.window(6_059_999, Calm, 2000);
        d.window(6_060_000, Full, 2000);
        look(&mut d, 61, [0, 0, 0], false);
        d.window(6_070_000, Full, 2000);
        let all = minutes(&d, Some(end(75, [0, 0, 0])));
        assert_eq!(of(&all[0]), [Paused, Full, Calm]);
        assert_eq!(of(&all[1]), [Full, Full]);
        let short = d.ended("j_2", 6065, 0, Some(&end(75, [0, 0, 0])));
        assert_eq!(of(&short.unwrap()[0]), [Full, Full]);
        for minute in 2..9 {
            d.window(6_000_000 + minute * LOOK_MS, Calm, 2000);
        }
        assert_eq!(d.windows.len(), KEPT);
    }

    // [D] the next read is at the next whole minute of the clock, and at once when this minute has none yet, also after the
    // clock went back
    #[test]
    fn a_read_is_due_at_each_whole_minute() {
        let mut d = DiskMinutes::default();
        assert_eq!(d.wait(6_010_000), Duration::ZERO);
        d.asked = Some(100);
        assert_eq!(d.wait(6_010_000), Duration::from_secs(50));
        assert_eq!(d.wait(6_060_000), Duration::ZERO);
        assert_eq!(d.wait(5_990_000), Duration::ZERO);
    }
}
