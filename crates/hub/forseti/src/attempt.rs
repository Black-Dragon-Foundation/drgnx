//! One attempt on a runner: the one record of it, from its admission to its close (design: runners repair, batches 3 and 6
//! part 2). The runner is the one admitter; each attempt it admits has one [`Attempt`] in its `Meta`, and only
//! [`Attempt::step`] changes its [`Phase`]. The phase says what the attempt holds (memory while it counts), whether the
//! hub names it (a running attempt the hub's list does not name is held for its grace, then ended), whether its result
//! is kept for the hub, and when the record is closed ([`Attempt::owed`] says what the runner then removes: the
//! reservation file, the job slice, the folder). The hub holds no copy of it: it hears the runner's [`RoomView`] (what is
//! free and what is held, with a [`Version`]) and offers a job only where [`RoomView::offerable`] says it fits.
//!
//! The pure parts only: the state type, its steps, what a set of attempts holds, the settle at a runner's start, and the
//! hub's view of a runner's room. The shell (files, systemd, frames) is in `sleipnir`.

use serde::{Deserialize, Serialize};

/// Why an attempt's record is closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Release {
    /// The hub took its result.
    Collected,
    /// The hub does not want its result: it names no such attempt.
    HubDropped,
    /// The link was lost and attempts do not outlive it.
    LinkLost,
    /// Found at the runner's start with nothing alive behind it (an admitted attempt: its launch was in memory).
    Swept,
}

/// How the job of an attempt ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Cause {
    /// It ran to its result.
    Finished,
    /// It could not run or its unit is gone with no result (a start that failed, a kill from outside).
    Failed,
    /// The hub cancelled it.
    Cancelled,
    /// The hub named it in no list for its whole grace.
    Reaped,
}

/// Where an attempt is. `Closed` is last: no phase goes back.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    /// Admitted, not launched (the slot, the image, the sync): its whole reserve counts.
    Admitted { at: u64 },
    /// Launched, and the hub names it: it counts what it reserved beyond what it uses.
    Started { at: u64 },
    /// Launched, and no list of the hub names it: kept until UNTIL (seconds; set once, never grown), then cancelled as
    /// [`Cause::Reaped`]. A list that names it again makes it `Started`.
    Held { launched: u64, until: u64 },
    /// Cancel or reap asked: its unit is being stopped. The end then says CAUSE (`Cancelled` or `Reaped`).
    Cancelling { launched: u64, cause: Cause },
    /// Its job ended at SINCE (it had launched at LAUNCHED, none: it never did) and its outputs are given back. It
    /// holds no memory.
    Collecting {
        since: u64,
        launched: Option<u64>,
        cause: Cause,
    },
    /// Its result is kept for the hub (a `finished` frame owed or sent). The folder stays until the hub takes it.
    Kept { cause: Cause },
    /// Over: the hub took it, or it is dropped. The runner removes what it [owes](Attempt::owed).
    Closed { why: Release },
}

/// What happens to an attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The job is launched at AT.
    Launch { at: u64 },
    /// The hub's list of attempts at NOW: whether it names this one. GRACE_S is the attempt's grace in seconds. A list
    /// touches only a launched attempt: it holds one it does not name, and takes the hold from one it names.
    Named { named: bool, now: u64, grace_s: u64 },
    /// The clock, in seconds: a held attempt past its deadline is cancelled.
    Tick { now: u64 },
    /// The hub cancels it at AT (one that never launched ends at once).
    Cancel { at: u64 },
    /// The job has its result at AT, ending as CAUSE (a cancelling attempt ends as the cause it was cancelled with).
    Ended { at: u64, cause: Cause },
    /// Its outputs are given back: its result is kept.
    Given,
    /// The hub took the result.
    Collect,
    /// The record ends for a reason that is not a collect.
    Close(Release),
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
    /// [`BadStep`] when the phase does not take EVENT; the attempt stays as it was.
    pub fn step(&mut self, event: Event) -> Result<(), BadStep> {
        use Phase as P;
        let next = match (self.phase, event) {
            (P::Admitted { .. }, Event::Launch { at }) => P::Started { at },
            // the hub's list and the clock hold and reap a launched attempt; for any other phase they are observations
            (
                P::Started { at: launched },
                Event::Named {
                    named: false,
                    now,
                    grace_s,
                },
            ) => P::Held {
                launched,
                until: now.saturating_add(grace_s),
            },
            (P::Held { launched, .. }, Event::Named { named: true, .. }) => {
                P::Started { at: launched }
            }
            (P::Held { launched, until }, Event::Tick { now }) if now >= until => P::Cancelling {
                launched,
                cause: Cause::Reaped,
            },
            // a result kept for a hub whose list no longer names the attempt: the hub dropped it (its `finished` got no
            // `done`: the hub answers a `done` only for an attempt it holds), so no collect will ever come; it closes
            // here and its folder goes, never waiting for disk pressure
            (P::Kept { .. }, Event::Named { named: false, .. }) => P::Closed {
                why: Release::HubDropped,
            },
            (p, Event::Named { .. } | Event::Tick { .. }) => p,
            // a cancel: an attempt that never launched ends at once, a launched one is stopped, one that ends already
            // has nothing to stop
            (P::Admitted { .. }, Event::Cancel { at }) => P::Collecting {
                since: at,
                launched: None,
                cause: Cause::Cancelled,
            },
            (P::Started { at: launched } | P::Held { launched, .. }, Event::Cancel { .. }) => {
                P::Cancelling {
                    launched,
                    cause: Cause::Cancelled,
                }
            }
            (
                p @ (P::Cancelling { .. }
                | P::Collecting { .. }
                | P::Kept { .. }
                | P::Closed { .. }),
                Event::Cancel { .. },
            ) => p,
            // the end: a cancelling attempt ends with the cause it was cancelled with
            (P::Admitted { .. }, Event::Ended { at, cause }) => P::Collecting {
                since: at,
                launched: None,
                cause,
            },
            (
                P::Started { at: launched } | P::Held { launched, .. },
                Event::Ended { at, cause },
            ) => P::Collecting {
                since: at,
                launched: Some(launched),
                cause,
            },
            (
                P::Cancelling {
                    launched,
                    cause: cancelled,
                },
                Event::Ended { at, .. },
            ) => P::Collecting {
                since: at,
                launched: Some(launched),
                cause: cancelled,
            },
            // an attempt the hub dropped has no result to keep
            (
                P::Collecting {
                    cause: Cause::Reaped,
                    ..
                },
                Event::Given,
            ) => P::Closed {
                why: Release::HubDropped,
            },
            (P::Collecting { cause, .. }, Event::Given) => P::Kept { cause },
            (P::Kept { .. }, Event::Collect) => P::Closed {
                why: Release::Collected,
            },
            // the hub's `done` that comes after a list which no longer named the attempt (it closed as dropped): over
            // already, nothing more to take
            (
                p @ P::Closed {
                    why: Release::HubDropped,
                },
                Event::Collect,
            ) => p,
            (
                P::Admitted { .. }
                | P::Started { .. }
                | P::Held { .. }
                | P::Cancelling { .. }
                | P::Collecting { .. }
                | P::Kept { .. },
                Event::Close(why),
            ) => P::Closed { why },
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

    /// Whether it holds memory: admitted, started, held or being cancelled.
    pub fn counts(&self) -> bool {
        matches!(
            self.phase,
            Phase::Admitted { .. }
                | Phase::Started { .. }
                | Phase::Held { .. }
                | Phase::Cancelling { .. }
        )
    }

    /// Whether its record is closed.
    pub fn over(&self) -> bool {
        matches!(self.phase, Phase::Closed { .. })
    }

    /// Whether its job has ended: its outputs are given back or kept, or it is closed.
    pub fn ended(&self) -> bool {
        matches!(
            self.phase,
            Phase::Collecting { .. } | Phase::Kept { .. } | Phase::Closed { .. }
        )
    }

    /// When the job launched, if it has (0: an attempt that ended before it launched).
    pub fn started(&self) -> Option<u64> {
        match self.phase {
            Phase::Started { at } => Some(at),
            Phase::Held { launched, .. } | Phase::Cancelling { launched, .. } => Some(launched),
            Phase::Collecting { launched, .. } => launched,
            Phase::Closed { .. } | Phase::Kept { .. } | Phase::Admitted { .. } => None,
        }
    }

    /// When it was admitted when it is not launched yet, else when it launched or ended; the time its phase began.
    pub fn since(&self) -> u64 {
        match self.phase {
            Phase::Admitted { at } | Phase::Started { at } => at,
            Phase::Collecting { since, .. } => since,
            Phase::Held { launched, .. } | Phase::Cancelling { launched, .. } => launched,
            Phase::Kept { .. } | Phase::Closed { .. } => 0,
        }
    }

    /// How its job ended or is ending, once the cause is known.
    pub fn cause(&self) -> Option<Cause> {
        match self.phase {
            Phase::Cancelling { cause, .. }
            | Phase::Collecting { cause, .. }
            | Phase::Kept { cause } => Some(cause),
            Phase::Admitted { .. }
            | Phase::Started { .. }
            | Phase::Held { .. }
            | Phase::Closed { .. } => None,
        }
    }

    /// What the runner owes the machine at this phase: what must be gone now. The reservation file goes with the
    /// memory, the slice with the unit, the folder with the close.
    pub fn owed(&self) -> Owed {
        let down = !self.counts();
        Owed {
            reservation: down,
            slice: down,
            folder: self.over(),
        }
    }

    /// What a restart reads off the machine ([`Seen`]), as one rule: an admitted attempt is swept (its launch was in
    /// memory); a launched one whose unit is up with no result stays as it is; one with a result, or whose unit is
    /// gone, ended (and its outputs are kept: what a restart can give back is the folder's result); one collecting is
    /// kept. Run twice, it gives what it gave once.
    ///
    /// # Errors
    /// [`BadStep`] when a step it takes is not allowed (the phases it takes them from are the ones it matches).
    pub fn settle(&mut self, seen: Seen, now: u64) -> Result<(), BadStep> {
        let ended = |cause| Event::Ended { at: now, cause };
        let events: Vec<Event> = match self.phase {
            Phase::Admitted { .. } if seen.result => vec![ended(Cause::Failed), Event::Given],
            // an admitted attempt this serve does not hold (`unit_alive` says it does): its launch was in memory
            Phase::Admitted { .. } if !seen.unit_alive => vec![Event::Close(Release::Swept)],
            Phase::Started { .. } | Phase::Held { .. } | Phase::Cancelling { .. }
                if seen.result =>
            {
                vec![ended(Cause::Finished), Event::Given]
            }
            Phase::Started { .. } | Phase::Held { .. } | Phase::Cancelling { .. }
                if !seen.unit_alive =>
            {
                vec![ended(Cause::Failed), Event::Given]
            }
            Phase::Collecting { .. } => vec![Event::Given],
            Phase::Admitted { .. }
            | Phase::Started { .. }
            | Phase::Held { .. }
            | Phase::Cancelling { .. }
            | Phase::Kept { .. }
            | Phase::Closed { .. } => vec![],
        };
        events.into_iter().try_for_each(|e| self.step(e))
    }
}

/// What the runner owes the machine for an attempt in its phase: each field says that the thing must be gone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Owed {
    /// The reservation file other schedulers read (the projection of an attempt that holds memory).
    pub reservation: bool,
    /// The job's systemd slice, its cgroups and its conmon scopes (the unit is down).
    pub slice: bool,
    /// The attempt's folder (its record is closed: the disk plan may take it).
    pub folder: bool,
}

/// What a restart reads off the machine for one attempt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    /// Its unit is active.
    pub unit_alive: bool,
    /// Its folder holds its result.
    pub result: bool,
}

/// What the reservations of RS hold, MiB: the reserve of each that counts. The runner's budget takes the beyond-use part
/// of it ([`crate::budget`]); this is the whole, which a job with no use yet holds.
pub fn held_mib<'a>(rs: impl IntoIterator<Item = &'a Attempt>) -> u64 {
    rs.into_iter()
        .filter(|r| r.counts())
        .map(|r| r.reserve_mib)
        .sum()
}

/// At a runner's start: each attempt of RS settled ([`Attempt::settle`]) at NOW by what SEEN reads off the machine for
/// it. The bad steps are returned (none is expected).
pub fn sweep(rs: &mut [Attempt], now: u64, seen: &dyn Fn(&Attempt) -> Seen) -> Vec<BadStep> {
    let mut bad = vec![];
    for r in rs {
        let s = seen(r);
        if let Err(b) = r.settle(s, now) {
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
    /// The jobs it refused for room that it has not admitted yet, with their need: unlike `waits` (the hub's gate, dropped
    /// when the need fits) a job stays here until it is admitted or the hub withdraws it, because the running jobs give
    /// memory back for it until then. The hub reads it to withdraw a job it no longer offers here.
    #[serde(default)]
    pub wanted: Vec<WaitRow>,
}

impl RoomView {
    /// The jobs this room still holds a refusal of (a wait or a wanted row) that are not LIVE: the hub no longer offers
    /// them here (stopped, ended, placed elsewhere), so it withdraws each with a `cancel`, and the runner ends the row.
    pub fn withdrawals(&self, live: impl Fn(&str) -> bool) -> Vec<String> {
        let mut dead: Vec<String> = Vec::new();
        for w in self.waits.iter().chain(&self.wanted) {
            if !live(&w.job) && !dead.contains(&w.job) {
                dead.push(w.job.clone());
            }
        }
        dead
    }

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
            wanted: self.last.wanted.clone(),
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
        let mut wanted: Vec<WaitRow> = self
            .last
            .wanted
            .iter()
            .filter(|w| w.job != job)
            .cloned()
            .collect();
        wanted.push(WaitRow {
            job: job.to_string(),
            need_mib,
        });
        self.last = RoomView {
            version: self.last.version.next(),
            free_mib,
            waits,
            wanted,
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

    /// JOB is admitted, or the hub withdrew it: it is no refused job any more. Whether a wait row went (the next read then
    /// says a room).
    pub fn admitted(&mut self, job: &str) -> bool {
        let before = (
            self.last.waits.len(),
            self.last.disk_waits.len(),
            self.last.wanted.len(),
        );
        self.last.wanted.retain(|w| w.job != job);
        self.last.waits.retain(|w| w.job != job);
        self.last.disk_waits.retain(|w| w.job != job);
        let went = (
            self.last.waits.len(),
            self.last.disk_waits.len(),
            self.last.wanted.len(),
        ) != before;
        self.dirty |= went;
        went
    }

    /// A new link (the hello of a hub): the refusals of an old one are the old hub's, and the new hub offers what it wants
    /// again, so no job stays wanted for a link that ended. Whether a row went (the next read then says a room).
    pub fn forget_wanted(&mut self) -> bool {
        let went = !self.last.wanted.is_empty();
        self.last.wanted.clear();
        self.dirty |= went;
        went
    }

    /// Whether a job refused for room still waits: no room has said that its need now fits.
    pub fn room_waiting(&self) -> bool {
        !self.last.waits.is_empty()
    }

    /// What the jobs refused for room need, MiB each: the running jobs of the jobserver give memory back for them
    /// ([`crate::alloc::after_waiting`]).
    pub fn waiting_needs_mib(&self) -> Vec<u64> {
        self.last.wanted.iter().map(|w| w.need_mib).collect()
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

    fn ended(at: u64, cause: Cause) -> Event {
        Event::Ended { at, cause }
    }

    fn named(named: bool, now: u64) -> Event {
        Event::Named {
            named,
            now,
            grace_s: 60,
        }
    }

    // [D] pure: a phase takes only the steps in its order, and Closed is last
    #[test]
    fn a_phase_takes_the_steps_in_its_order() {
        let mut r = Attempt::admitted("j", 1, 100, 100, 5);
        assert!(r.counts() && r.started().is_none());
        assert!(r.step(Event::Given).is_err(), "nothing to give back yet");
        assert!(r.step(Event::Collect).is_err(), "nothing to collect yet");
        r.step(Event::Launch { at: 6 }).unwrap();
        assert_eq!(r.started(), Some(6));
        assert!(r.step(Event::Launch { at: 7 }).is_err(), "launched once");
        r.step(ended(8, Cause::Finished)).unwrap();
        assert_eq!(
            r.phase,
            Phase::Collecting {
                since: 8,
                launched: Some(6),
                cause: Cause::Finished
            }
        );
        assert!(!r.counts(), "a collecting one holds nothing");
        assert!(r.ended());
        r.step(Event::Given).unwrap();
        assert_eq!(
            r.phase,
            Phase::Kept {
                cause: Cause::Finished
            }
        );
        r.step(Event::Collect).unwrap();
        assert_eq!(
            r.phase,
            Phase::Closed {
                why: Release::Collected
            }
        );
        assert!(r.over());
        let bad = r.step(Event::Close(Release::Swept)).unwrap_err();
        assert_eq!(bad.from, r.phase, "a bad step leaves it as it was");
    }

    // [D] pure (the hub's list is the truth): a launched attempt the list does not name is held with a deadline that is
    // set once; a list that names it takes the hold; the clock past the deadline cancels it, and it ends as reaped
    #[test]
    fn a_launched_attempt_the_hub_does_not_name_is_held_then_reaped() {
        let mut r = Attempt::admitted("j", 1, 100, 100, 5);
        r.step(named(false, 10)).unwrap();
        assert_eq!(
            r.phase,
            Phase::Admitted { at: 5 },
            "a list never touches an admitted attempt"
        );
        r.step(Event::Launch { at: 6 }).unwrap();
        r.step(named(false, 10)).unwrap();
        assert_eq!(
            r.phase,
            Phase::Held {
                launched: 6,
                until: 70
            }
        );
        assert!(r.counts(), "a held attempt still holds its memory");
        r.step(named(false, 40)).unwrap();
        assert_eq!(
            r.phase,
            Phase::Held {
                launched: 6,
                until: 70
            },
            "the deadline is set once and never grows"
        );
        r.step(Event::Tick { now: 69 }).unwrap();
        assert_eq!(
            r.phase,
            Phase::Held {
                launched: 6,
                until: 70
            }
        );
        r.step(named(true, 50)).unwrap();
        assert_eq!(r.phase, Phase::Started { at: 6 }, "the hub names it again");
        r.step(named(false, 100)).unwrap();
        r.step(Event::Tick { now: 160 }).unwrap();
        assert_eq!(
            r.phase,
            Phase::Cancelling {
                launched: 6,
                cause: Cause::Reaped
            }
        );
        assert!(r.counts(), "its unit is still being stopped");
        r.step(ended(161, Cause::Finished)).unwrap();
        assert_eq!(
            r.cause(),
            Some(Cause::Reaped),
            "a cancelling attempt ends with the cause it was cancelled with"
        );
    }

    // [D] pure: a cancel ends an attempt that never launched at once, and stops a launched one
    #[test]
    fn a_cancel_ends_an_unlaunched_attempt_and_stops_a_launched_one() {
        let mut r = Attempt::admitted("j", 1, 100, 100, 5);
        r.step(Event::Cancel { at: 9 }).unwrap();
        assert_eq!(
            r.phase,
            Phase::Collecting {
                since: 9,
                launched: None,
                cause: Cause::Cancelled
            }
        );
        assert_eq!(r.started(), None, "it never launched");
        let mut s = at(Phase::Held {
            launched: 3,
            until: 70,
        });
        s.step(Event::Cancel { at: 9 }).unwrap();
        assert_eq!(
            s.phase,
            Phase::Cancelling {
                launched: 3,
                cause: Cause::Cancelled
            }
        );
        s.step(Event::Cancel { at: 10 }).unwrap();
        assert_eq!(
            s.cause(),
            Some(Cause::Cancelled),
            "a second cancel changes nothing"
        );
    }

    // [D] pure: what the attempts hold is the reserve of those that count
    #[test]
    fn what_is_held_is_the_reserve_of_the_attempts_whose_unit_may_run() {
        let rs = [
            at(Phase::Admitted { at: 1 }),
            at(Phase::Started { at: 1 }),
            at(Phase::Held {
                launched: 1,
                until: 9,
            }),
            at(Phase::Cancelling {
                launched: 1,
                cause: Cause::Cancelled,
            }),
            at(Phase::Collecting {
                since: 1,
                launched: None,
                cause: Cause::Failed,
            }),
            at(Phase::Kept {
                cause: Cause::Finished,
            }),
            at(Phase::Closed {
                why: Release::Collected,
            }),
        ];
        assert_eq!(held_mib(&rs), 400);
    }

    // [D] pure (audit item 8): a result kept for a hub that no longer names the attempt (its `finished` got no `done`)
    // closes as dropped at the list, and its folder is owed; a list that names it leaves it kept; the `done` that follows a
    // list that dropped it changes nothing
    #[test]
    fn a_kept_result_the_hub_no_longer_names_closes_as_dropped() {
        let kept = Phase::Kept {
            cause: Cause::Finished,
        };
        let list = |named| Event::Named {
            named,
            now: 50,
            grace_s: 60,
        };
        let mut named = at(kept);
        named.step(list(true)).unwrap();
        assert_eq!(named.phase, kept, "a list that names it leaves it kept");
        let mut dropped = at(kept);
        dropped.step(list(false)).unwrap();
        assert_eq!(
            dropped.phase,
            Phase::Closed {
                why: Release::HubDropped
            }
        );
        assert!(dropped.owed().folder, "its folder goes with the close");
        dropped.step(Event::Collect).unwrap();
        assert_eq!(
            dropped.phase,
            Phase::Closed {
                why: Release::HubDropped
            },
            "the done that came after the list changes nothing"
        );
        // a collected attempt is no longer a dropped one: a later list leaves its close as it was
        let mut taken = at(kept);
        taken.step(Event::Collect).unwrap();
        taken.step(list(false)).unwrap();
        assert_eq!(
            taken.phase,
            Phase::Closed {
                why: Release::Collected
            }
        );
    }

    // [D] pure: what the runner owes the machine at each phase: the reservation file and the slice go with the memory,
    // the folder with the close
    #[test]
    fn the_runner_owes_the_machine_what_the_phase_says() {
        let owed = |p| at(p).owed();
        let none = Owed::default();
        for live in [
            Phase::Admitted { at: 1 },
            Phase::Started { at: 1 },
            Phase::Held {
                launched: 1,
                until: 9,
            },
            Phase::Cancelling {
                launched: 1,
                cause: Cause::Reaped,
            },
        ] {
            assert_eq!(owed(live), none, "{live:?}: all of it is live");
        }
        let down = Owed {
            reservation: true,
            slice: true,
            folder: false,
        };
        assert_eq!(
            owed(Phase::Collecting {
                since: 1,
                launched: Some(1),
                cause: Cause::Finished
            }),
            down
        );
        assert_eq!(
            owed(Phase::Kept {
                cause: Cause::Finished
            }),
            down
        );
        assert_eq!(
            owed(Phase::Closed {
                why: Release::HubDropped
            }),
            Owed {
                folder: true,
                ..down
            }
        );
    }

    // [D] pure: the settle at a start: an admitted attempt is swept, a launched one with its unit up stays, one with a
    // result or with no unit ended and its result is kept, one collecting is kept; run twice it gives what it gave once
    #[test]
    fn the_settle_is_the_same_twice() {
        let up = Seen {
            unit_alive: true,
            result: false,
        };
        let done = Seen {
            unit_alive: false,
            result: true,
        };
        let gone = Seen {
            unit_alive: false,
            result: false,
        };
        let case = |p, s: Seen| {
            let mut r = at(p);
            r.settle(s, 20).unwrap();
            let once = r.clone();
            r.settle(s, 21).unwrap();
            assert_eq!(r, once, "settled twice is settled once: {p:?} {s:?}");
            r.phase
        };
        let closed = |why| Phase::Closed { why };
        assert_eq!(
            case(Phase::Admitted { at: 1 }, gone),
            closed(Release::Swept)
        );
        assert_eq!(case(Phase::Started { at: 1 }, up), Phase::Started { at: 1 });
        assert_eq!(
            case(
                Phase::Held {
                    launched: 1,
                    until: 99
                },
                up
            ),
            Phase::Held {
                launched: 1,
                until: 99
            },
            "a hold stands across a restart with its deadline"
        );
        assert_eq!(
            case(Phase::Started { at: 1 }, done),
            Phase::Kept {
                cause: Cause::Finished
            }
        );
        assert_eq!(
            case(Phase::Started { at: 1 }, gone),
            Phase::Kept {
                cause: Cause::Failed
            }
        );
        assert_eq!(
            case(
                Phase::Cancelling {
                    launched: 1,
                    cause: Cause::Cancelled
                },
                gone
            ),
            Phase::Kept {
                cause: Cause::Cancelled
            }
        );
        assert_eq!(
            case(
                Phase::Collecting {
                    since: 2,
                    launched: Some(1),
                    cause: Cause::Finished
                },
                done
            ),
            Phase::Kept {
                cause: Cause::Finished
            }
        );
        assert_eq!(
            case(
                Phase::Kept {
                    cause: Cause::Finished
                },
                gone
            ),
            Phase::Kept {
                cause: Cause::Finished
            }
        );
        assert_eq!(
            case(closed(Release::Collected), gone),
            closed(Release::Collected)
        );
        let mut rs = vec![at(Phase::Admitted { at: 1 }), at(Phase::Started { at: 1 })];
        assert!(sweep(&mut rs, 30, &|_| gone).is_empty());
        assert_eq!(rs[0].phase, closed(Release::Swept));
        assert_eq!(
            rs[1].phase,
            Phase::Kept {
                cause: Cause::Failed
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
