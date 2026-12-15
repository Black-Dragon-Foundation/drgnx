//! One reservation: the memory an attempt holds on a runner, from its admission to its end (design: runners repair,
//! batch 3). The runner is the one admitter; each attempt it admits has one [`Attempt`] in its `Meta`, and only
//! [`Attempt::step`] changes its phase. The hub holds no copy of it: it hears the runner's [`RoomView`] (what is free and
//! what is held, with a [`Version`]) and offers a job only where [`RoomView::offerable`] says it fits.
//!
//! The pure parts only: the state type, its steps, what a set of reservations holds, the sweep at a runner's start, and
//! the hub's view of a runner's room. The shell (files, systemd, frames) is in `sleipnir`.

use serde::{Deserialize, Serialize};

/// Why a reservation ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Release {
    /// The attempt ran to its result and the hub took it.
    Finished,
    /// It could not run (its unit is gone, its start failed).
    Failed,
    /// The runner refused its start (its class, its inputs).
    LaunchRefused,
    /// The hub named no such attempt in its list, and the grace ended.
    HubDropped,
    /// The link was lost and attempts do not outlive it.
    LinkLost,
    /// Found at the runner's start with nothing alive behind it.
    Swept,
}

/// Where a reservation is. `Released` is last: no phase goes back.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    /// Admitted, not launched (the slot, the image, the sync): its whole reserve counts.
    Admitted { at: u64 },
    /// Launched: it counts what it reserved beyond what it uses.
    Started { at: u64 },
    /// Its job ended at SINCE and its result is being read; it had launched at LAUNCHED. It holds nothing any more.
    Collecting { since: u64, launched: u64 },
    /// Over.
    Released { why: Release },
}

/// What happens to a reservation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The job is launched at AT.
    Launch { at: u64 },
    /// The job has its result at AT.
    Ended { at: u64 },
    /// The reservation ends.
    Release(Release),
}

/// A step the phase does not allow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BadStep {
    /// The phase it was in.
    pub from: Phase,
    /// The event it was given.
    pub event: Event,
}

impl std::fmt::Display for BadStep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "a reservation in {:?} takes no {:?}",
            self.from, self.event
        )
    }
}

/// One attempt's reservation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attempt {
    /// The job.
    pub job: String,
    /// The attempt's number.
    pub attempt: u32,
    /// What the job needed when it was admitted, MiB (the grant's decision).
    pub need_mib: u64,
    /// What it holds, MiB; it changes with a grow or a shrink.
    pub reserve_mib: u64,
    /// Where it is.
    pub phase: Phase,
}

impl Attempt {
    /// A new reservation, admitted at AT.
    pub fn admitted(job: &str, attempt: u32, need_mib: u64, reserve_mib: u64, at: u64) -> Attempt {
        Attempt {
            job: job.to_string(),
            attempt,
            need_mib,
            reserve_mib,
            phase: Phase::Admitted { at },
        }
    }

    /// A reservation as a record states it: admitted at ADMITTED, and launched at STARTED if it has.
    pub fn restored(
        job: &str,
        attempt: u32,
        reserve_mib: u64,
        admitted: u64,
        started: Option<u64>,
    ) -> Attempt {
        let mut r = Attempt::admitted(job, attempt, reserve_mib, reserve_mib, admitted);
        if let Some(at) = started {
            r.phase = Phase::Started { at };
        }
        r
    }

    /// The one change of the phase.
    ///
    /// # Errors
    /// [`BadStep`] when the phase does not take EVENT; the reservation stays as it was.
    pub fn step(&mut self, event: Event) -> Result<(), BadStep> {
        let next = match (self.phase, event) {
            (Phase::Admitted { .. }, Event::Launch { at }) => Phase::Started { at },
            (Phase::Started { at: launched }, Event::Ended { at }) => Phase::Collecting {
                since: at,
                launched,
            },
            (
                Phase::Admitted { .. } | Phase::Started { .. } | Phase::Collecting { .. },
                Event::Release(why),
            ) => Phase::Released { why },
            _ => {
                return Err(BadStep {
                    from: self.phase,
                    event,
                });
            }
        };
        self.phase = next;
        Ok(())
    }

    /// Whether it holds memory: admitted or started.
    pub fn counts(&self) -> bool {
        matches!(self.phase, Phase::Admitted { .. } | Phase::Started { .. })
    }

    /// Whether it is over.
    pub fn over(&self) -> bool {
        matches!(self.phase, Phase::Released { .. })
    }

    /// When the job launched, if it has.
    pub fn started(&self) -> Option<u64> {
        match self.phase {
            Phase::Started { at } => Some(at),
            Phase::Collecting { launched, .. } => Some(launched),
            Phase::Released { .. } | Phase::Admitted { .. } => None,
        }
    }

    /// When it was admitted when it is not launched yet, else when it launched or ended; the time its phase began.
    pub fn since(&self) -> u64 {
        match self.phase {
            Phase::Admitted { at } | Phase::Started { at } => at,
            Phase::Collecting { since, .. } => since,
            Phase::Released { .. } => 0,
        }
    }
}

/// What the reservations of RS hold, MiB: the reserve of each that counts. The runner's budget takes the beyond-use part
/// of it ([`crate::budget`]); this is the whole, which a job with no use yet holds.
pub fn held_mib<'a>(rs: impl IntoIterator<Item = &'a Attempt>) -> u64 {
    rs.into_iter()
        .filter(|r| r.counts())
        .map(|r| r.reserve_mib)
        .sum()
}

/// At a runner's start: what each reservation of RS is, given what is alive. `unit_alive` says whether the attempt's
/// unit is active (the shell asks systemd). An admitted attempt did not launch: its launch state was in the memory
/// that is gone, so it is swept (the hub offers the job again). A started one with a live unit stays; without, it
/// failed. A collecting one stays (its result is read on). Run twice, it gives what it gave once.
pub fn sweep(rs: &mut [Attempt], unit_alive: &dyn Fn(&Attempt) -> bool) -> Vec<BadStep> {
    let mut bad = vec![];
    for r in rs {
        let event = match r.phase {
            Phase::Admitted { .. } => Some(Event::Release(Release::Swept)),
            Phase::Started { .. } if !unit_alive(r) => Some(Event::Release(Release::Failed)),
            Phase::Started { .. } | Phase::Collecting { .. } | Phase::Released { .. } => None,
        };
        if let Some(e) = event
            && let Err(b) = r.step(e)
        {
            // the phases that take it are the ones matched above: none is expected
            bad.push(b);
        }
    }
    bad
}

/// One version of a runner's room, compared by epoch then counter. The epoch is the runner's start (it never goes
/// back, even over a restart); the counter counts the changes since.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Version {
    /// The runner's start epoch.
    pub epoch: u64,
    /// The changes since.
    pub counter: u64,
}

impl Version {
    /// The first version of a runner that started with epoch EPOCH.
    pub fn first(epoch: u64) -> Version {
        Version { epoch, counter: 0 }
    }

    /// The next version.
    pub fn next(self) -> Version {
        Version {
            epoch: self.epoch,
            counter: self.counter.saturating_add(1),
        }
    }
}

/// The epoch of a runner that starts at NOW_MS, when STORED was the epoch of its last start: later than both.
pub fn epoch(now_ms: u64, stored: u64) -> u64 {
    now_ms.max(stored.saturating_add(1))
}

/// One attempt a runner holds memory for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldRow {
    /// The job.
    pub job: String,
    /// What it holds, MiB.
    pub reserve_mib: u64,
}

/// One job the runner refused for room: what it needs there by the runner's own sizing, which the hub cannot see.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitRow {
    /// The job.
    pub job: String,
    /// What it needs there, MiB.
    pub need_mib: u64,
}

/// What a runner's disk has for jobs, in MiB: the free space it measured and its stop floor. The hub offers a job where
/// [`crate::disk::hold::disk_hold`] finds no hold, with the need the runner said for a job it refused (the disk that
/// admitted jobs reserve and have not written yet counts there: the runner knows it, the hub cannot).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskRoom {
    pub free_mib: u64,
    pub stop_mib: u64,
}

/// The hub's view of a runner's room: the last `room` it took. It is replaced whole, never changed by a delta.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomView {
    /// Which room it is.
    pub version: Version,
    /// What a job may take, MiB (the runner's own count; below zero when it holds more than it has).
    pub free_mib: i64,
    /// The runner stops admitting (its memory ladder), whatever is free.
    pub stopped: bool,
    /// What the runner holds, by job.
    pub held: Vec<HeldRow>,
    /// The jobs it refused for room, with what each needs there; a job leaves the list when its need fits.
    pub waits: Vec<WaitRow>,
    /// What its disk has for jobs (none: the runner said nothing of its disk, so the runner decides).
    #[serde(default)]
    pub disk: Option<DiskRoom>,
    /// The jobs it refused for disk, with what each needs there (its own need and the disk reserved by admitted jobs).
    #[serde(default)]
    pub disk_waits: Vec<WaitRow>,
}

impl RoomView {
    /// Why JOB, which needs NEED_MIB of disk, may not be offered here, if its disk does not cover it: what the runner said
    /// it needs there counts when it is more.
    pub fn disk_hold(&self, job: &str, need_mib: u64) -> Option<crate::model::WaitReason> {
        let d = self.disk?;
        let said = self
            .disk_waits
            .iter()
            .find(|w| w.job == job)
            .map_or(0, |w| w.need_mib);
        let need = need_mib.max(said);
        crate::disk::hold::disk_hold(d.free_mib, need, need - need_mib, d.stop_mib)
    }

    /// Takes ROOM when it is newer than this view; says whether it did. An older or equal one changes nothing: a
    /// runner that restarted has a later epoch, so its first room is newer than any of its last life.
    pub fn take(&mut self, room: RoomView) -> bool {
        if room.version > self.version {
            *self = room;
            return true;
        }
        false
    }

    /// Whether a job needing NEED_MIB may be offered here by this view.
    pub fn offerable(&self, need_mib: u64) -> bool {
        !self.stopped && i64::try_from(need_mib).is_ok_and(|n| n <= self.free_mib)
    }

    /// Whether JOB, which needs at least MIN_MIB, may be offered here: what the runner said it needs, if it refused it,
    /// counts when it is more.
    pub fn offerable_job(&self, job: &str, min_mib: u64) -> bool {
        let said = self
            .waits
            .iter()
            .find(|w| w.job == job)
            .map_or(0, |w| w.need_mib);
        self.offerable(min_mib.max(said))
    }

    /// What JOB holds by this view, MiB, if the runner says it holds anything for it.
    pub fn held_by(&self, job: &str) -> Option<u64> {
        self.held
            .iter()
            .find(|h| h.job == job)
            .map(|h| h.reserve_mib)
    }
}

/// What a runner says of its room (the pure core of its `room` frames): the version, the last room sent, and the jobs
/// it refused. The shell reads the machine; this decides what is a change and what version it has.
#[derive(Clone, Debug)]
pub struct RoomOut {
    last: RoomView,
    step_mib: u64,
    /// What the last room says is no longer so (a refused job was admitted): the next read says a room.
    dirty: bool,
}

impl RoomOut {
    /// A runner that started with epoch EPOCH; a change is a move of free memory of STEP_MIB or more.
    pub fn new(epoch: u64, step_mib: u64) -> RoomOut {
        RoomOut {
            last: RoomView {
                version: Version::first(epoch),
                ..RoomView::default()
            },
            step_mib,
            dirty: false,
        }
    }

    /// The room as the machine read says it (FREE_MIB, STOPPED, HELD): the new room when it changed since the last one
    /// sent (a step of free memory, the stop, what is held, or a refused job whose need now fits), else none.
    pub fn changed(
        &mut self,
        free_mib: i64,
        stopped: bool,
        held: Vec<HeldRow>,
        disk: Option<DiskRoom>,
    ) -> Option<RoomView> {
        let waits: Vec<WaitRow> = self
            .last
            .waits
            .iter()
            .filter(|w| i64::try_from(w.need_mib).is_ok_and(|n| n > free_mib))
            .cloned()
            .collect();
        // a job refused for disk leaves the list when its need fits above the floor
        let disk_waits: Vec<WaitRow> = self
            .last
            .disk_waits
            .iter()
            .filter(|w| disk.is_none_or(|d| d.free_mib < d.stop_mib.saturating_add(w.need_mib)))
            .cloned()
            .collect();
        let step = i64::try_from(self.step_mib).unwrap_or(i64::MAX).max(1);
        let moved = (free_mib - self.last.free_mib).abs() >= step
            || stopped != self.last.stopped
            || held != self.last.held
            || waits != self.last.waits
            || disk_waits != self.last.disk_waits
            || self.disk_moved(disk)
            || self.dirty;
        if !moved && self.last.version.counter > 0 {
            return None;
        }
        self.dirty = false;
        self.last = RoomView {
            version: self.last.version.next(),
            free_mib,
            stopped,
            held,
            waits,
            disk,
            disk_waits,
        };
        Some(self.last.clone())
    }

    /// Whether DISK differs from the last room's in more than a step of free space: the stop, or a move of
    /// STEP_MIB or more of free space.
    fn disk_moved(&self, disk: Option<DiskRoom>) -> bool {
        match (self.last.disk, disk) {
            (None, None) => false,
            (Some(a), Some(b)) => {
                a.stop_mib != b.stop_mib || a.free_mib.abs_diff(b.free_mib) >= self.step_mib.max(1)
            }
            _ => true,
        }
    }

    /// An offer of JOB, which needs NEED_MIB, was refused for room: the admission's own count under its lock was
    /// FREE_MIB. The room says so at once, with a newer version and the need: the hub offers no job that needs more than
    /// that until a later room says there is more.
    pub fn refused(&mut self, job: &str, need_mib: u64, free_mib: i64) -> RoomView {
        let mut waits: Vec<WaitRow> = self
            .last
            .waits
            .iter()
            .filter(|w| w.job != job)
            .cloned()
            .collect();
        waits.push(WaitRow {
            job: job.to_string(),
            need_mib,
        });
        self.last = RoomView {
            version: self.last.version.next(),
            free_mib,
            waits,
            ..self.last.clone()
        };
        self.last.clone()
    }

    /// An offer of JOB was refused for disk: its need there with the disk that admitted jobs reserve is NEED_MIB, the
    /// disk as the admission read it is DISK. The room says so at once, newer than the last: the hub offers the job no more
    /// until a room says its disk covers that need.
    pub fn refused_disk(&mut self, job: &str, need_mib: u64, disk: DiskRoom) -> RoomView {
        let mut disk_waits: Vec<WaitRow> = self
            .last
            .disk_waits
            .iter()
            .filter(|w| w.job != job)
            .cloned()
            .collect();
        disk_waits.push(WaitRow {
            job: job.to_string(),
            need_mib,
        });
        self.last = RoomView {
            version: self.last.version.next(),
            disk: Some(disk),
            disk_waits,
            ..self.last.clone()
        };
        self.last.clone()
    }

    /// JOB is admitted: it is no refused job any more.
    pub fn admitted(&mut self, job: &str) {
        let before = (self.last.waits.len(), self.last.disk_waits.len());
        self.last.waits.retain(|w| w.job != job);
        self.last.disk_waits.retain(|w| w.job != job);
        self.dirty |= (self.last.waits.len(), self.last.disk_waits.len()) != before;
    }

    /// Whether a job refused for disk still waits: no room has said that its disk covers its need.
    pub fn disk_waiting(&self) -> bool {
        !self.last.disk_waits.is_empty()
    }

    /// The version of the last room.
    pub fn version(&self) -> Version {
        self.last.version
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(phase: Phase) -> Attempt {
        let mut r = Attempt::admitted("j", 1, 100, 100, 5);
        r.phase = phase;
        r
    }

    // [D] pure: a phase takes only the steps in its order, and Released is last
    #[test]
    fn a_phase_takes_the_steps_in_its_order() {
        let mut r = Attempt::admitted("j", 1, 100, 100, 5);
        assert!(r.counts() && r.started().is_none());
        assert!(r.step(Event::Ended { at: 6 }).is_err(), "not launched yet");
        r.step(Event::Launch { at: 6 }).unwrap();
        assert_eq!(r.started(), Some(6));
        assert!(r.step(Event::Launch { at: 7 }).is_err(), "launched once");
        r.step(Event::Ended { at: 8 }).unwrap();
        assert!(!r.counts(), "a collecting one holds nothing");
        r.step(Event::Release(Release::Finished)).unwrap();
        assert!(r.over());
        let bad = r.step(Event::Release(Release::Failed)).unwrap_err();
        assert_eq!(
            bad.from,
            Phase::Released {
                why: Release::Finished
            }
        );
        assert_eq!(r.phase, bad.from, "a bad step leaves it as it was");
    }

    // [D] pure: what the reservations hold is the reserve of those that count
    #[test]
    fn what_is_held_is_the_reserve_of_the_admitted_and_the_started() {
        let rs = [
            at(Phase::Admitted { at: 1 }),
            at(Phase::Started { at: 1 }),
            at(Phase::Collecting {
                since: 1,
                launched: 0,
            }),
            at(Phase::Released {
                why: Release::Finished,
            }),
        ];
        assert_eq!(held_mib(&rs), 200);
    }

    // [D] pure: the sweep at a start frees an admitted attempt, keeps a started one with a live unit and ends one
    // without; run twice it gives what it gave once
    #[test]
    fn the_sweep_is_the_same_twice() {
        let mut rs = vec![
            at(Phase::Admitted { at: 1 }),
            at(Phase::Started { at: 1 }),
            at(Phase::Collecting {
                since: 2,
                launched: 0,
            }),
        ];
        rs[1].job = "alive".into();
        let alive = |r: &Attempt| r.job == "alive";
        assert!(sweep(&mut rs, &alive).is_empty());
        assert_eq!(
            rs[0].phase,
            Phase::Released {
                why: Release::Swept
            }
        );
        assert_eq!(rs[1].phase, Phase::Started { at: 1 });
        assert_eq!(
            rs[2].phase,
            Phase::Collecting {
                since: 2,
                launched: 0
            }
        );
        let once = rs.clone();
        assert!(sweep(&mut rs, &alive).is_empty());
        assert_eq!(rs, once);
        assert!(sweep(&mut rs, &|_| false).is_empty());
        assert_eq!(
            rs[1].phase,
            Phase::Released {
                why: Release::Failed
            }
        );
    }

    // [D] pure: a restart gives a later epoch, so its room is newer than any room of its last life
    #[test]
    fn a_restarted_runners_room_is_newer_than_its_last_life() {
        let mut view = RoomView::default();
        let old = Version::first(epoch(1_000, 0)).next().next();
        assert!(view.take(RoomView {
            version: old,
            free_mib: 10,
            ..RoomView::default()
        }));
        let later = Version::first(epoch(1_000, old.epoch));
        assert!(
            later > old,
            "the clock did not move: the stored epoch still gives a later one"
        );
        assert!(view.take(RoomView {
            version: later,
            free_mib: 3,
            ..RoomView::default()
        }));
        assert!(
            !view.take(RoomView {
                version: old,
                free_mib: 99,
                ..RoomView::default()
            }),
            "an older room is not taken"
        );
        assert_eq!(view.free_mib, 3);
    }

    // [D] pure: a job is offerable by what is free and the runner's stop
    #[test]
    fn a_job_is_offerable_by_the_free_memory_and_the_stop() {
        let mut v = RoomView {
            free_mib: 500,
            ..RoomView::default()
        };
        assert!(v.offerable(500) && !v.offerable(501));
        v.stopped = true;
        assert!(!v.offerable(1));
        v.stopped = false;
        v.free_mib = -4;
        assert!(!v.offerable(0), "a room below zero fits nothing");
    }

    // [D] pure: the first read says a room, a read inside the step says nothing, a step or the stop or a held job says
    // one more, each with a newer version
    #[test]
    fn a_room_is_sent_on_a_change_with_a_newer_version() {
        let mut o = RoomOut::new(7, 64);
        let first = o.changed(1000, false, vec![], None).unwrap();
        assert_eq!(
            first.version,
            Version {
                epoch: 7,
                counter: 1
            }
        );
        assert!(
            o.changed(1010, false, vec![], None).is_none(),
            "inside the step"
        );
        let more = o.changed(1070, false, vec![], None).unwrap();
        assert!(more.version > first.version);
        assert!(
            o.changed(1070, true, vec![], None).is_some(),
            "the stop is a change"
        );
        let held = vec![HeldRow {
            job: "a".into(),
            reserve_mib: 5,
        }];
        let last = o.changed(1070, true, held.clone(), None).unwrap();
        assert_eq!(last.held, held);
        assert_eq!(o.version(), last.version);
    }

    // [D] pure: a job the runner refused for room is offerable by what the runner said it needs, not by the job's
    // minimum, until a room has room for that need; then it leaves the list
    #[test]
    fn a_refused_job_is_offerable_by_the_need_the_runner_said() {
        let mut o = RoomOut::new(1, 64);
        o.changed(22_468, false, vec![], None).unwrap();
        // the job's minimum is 64, the runner sized it at 22,528: refused at 22,468 free
        let refused = o.refused("x1", 22_528, 22_468);
        assert!(!refused.offerable_job("x1", 64), "not by its minimum");
        assert!(refused.offerable_job("x2", 64), "another job is");
        // the room grows, but not enough: still refused, the list stays
        assert!(o.changed(22_500, false, vec![], None).is_none());
        // enough: the room says so, the job leaves the list, and it is offerable again
        let more = o.changed(22_600, false, vec![], None).unwrap();
        assert!(more.waits.is_empty() && more.offerable_job("x1", 64));
        assert!(more.version > refused.version);
    }

    // [D] pure: an admitted job is no refused job
    #[test]
    fn an_admitted_job_leaves_the_refused_list() {
        let mut o = RoomOut::new(1, 64);
        o.changed(100, false, vec![], None).unwrap();
        o.refused("x1", 500, 100);
        o.admitted("x1");
        let next = o.changed(100, false, vec![], None).unwrap();
        assert!(next.waits.is_empty());
    }
}
