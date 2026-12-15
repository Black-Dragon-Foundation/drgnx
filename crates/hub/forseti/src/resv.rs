//! One reservation: the memory an attempt holds on a runner, from its admission to its end (design: runners repair,
//! batch 3). The runner is the one admitter; each attempt it admits has one [`Resv`] in its `Meta`, and only
//! [`Resv::step`] changes its phase. The hub holds no copy of it: it hears the runner's [`RoomView`] (what is free and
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
    /// Its job ended and its result is being read: it holds nothing any more.
    Collecting { since: u64 },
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
pub struct Resv {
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

impl Resv {
    /// A new reservation, admitted at AT.
    pub fn admitted(job: &str, attempt: u32, need_mib: u64, reserve_mib: u64, at: u64) -> Resv {
        Resv {
            job: job.to_string(),
            attempt,
            need_mib,
            reserve_mib,
            phase: Phase::Admitted { at },
        }
    }

    /// The one change of the phase.
    ///
    /// # Errors
    /// [`BadStep`] when the phase does not take EVENT; the reservation stays as it was.
    pub fn step(&mut self, event: Event) -> Result<(), BadStep> {
        let next = match (self.phase, event) {
            (Phase::Admitted { .. }, Event::Launch { at }) => Phase::Started { at },
            (Phase::Started { .. }, Event::Ended { at }) => Phase::Collecting { since: at },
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
            Phase::Collecting { .. } | Phase::Released { .. } | Phase::Admitted { .. } => None,
        }
    }

    /// When it was admitted when it is not launched yet, else when it launched or ended; the time its phase began.
    pub fn since(&self) -> u64 {
        match self.phase {
            Phase::Admitted { at } | Phase::Started { at } => at,
            Phase::Collecting { since } => since,
            Phase::Released { .. } => 0,
        }
    }
}

/// What the reservations of RS hold, MiB: the reserve of each that counts. The runner's budget takes the beyond-use part
/// of it ([`crate::budget`]); this is the whole, which a job with no use yet holds.
pub fn held_mib<'a>(rs: impl IntoIterator<Item = &'a Resv>) -> u64 {
    rs.into_iter()
        .filter(|r| r.counts())
        .map(|r| r.reserve_mib)
        .sum()
}

/// At a runner's start: what each reservation of RS is, given what is alive. `unit_alive` says whether the attempt's
/// unit is active (the shell asks systemd). An admitted attempt did not launch: its launch state was in the memory
/// that is gone, so it is swept (the hub offers the job again). A started one with a live unit stays; without, it
/// failed. A collecting one stays (its result is read on). Run twice, it gives what it gave once.
pub fn sweep(rs: &mut [Resv], unit_alive: &dyn Fn(&Resv) -> bool) -> Vec<BadStep> {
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
}

impl RoomView {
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

    /// What JOB holds by this view, MiB, if the runner says it holds anything for it.
    pub fn held_by(&self, job: &str) -> Option<u64> {
        self.held
            .iter()
            .find(|h| h.job == job)
            .map(|h| h.reserve_mib)
    }
}

/// Whether the runner's room changed: its free memory moved by at least STEP_MIB, its stop changed, or the set of what
/// it holds changed (a job or a figure). The runner sends a `room` frame when this is true.
pub fn room_changed(
    last: &RoomView,
    free_mib: i64,
    stopped: bool,
    held: &[HeldRow],
    step_mib: u64,
) -> bool {
    let step = i64::try_from(step_mib).unwrap_or(i64::MAX);
    (free_mib - last.free_mib).abs() >= step.max(1)
        || stopped != last.stopped
        || held != last.held.as_slice()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(phase: Phase) -> Resv {
        let mut r = Resv::admitted("j", 1, 100, 100, 5);
        r.phase = phase;
        r
    }

    // [D] pure: a phase takes only the steps in its order, and Released is last
    #[test]
    fn a_phase_takes_the_steps_in_its_order() {
        let mut r = Resv::admitted("j", 1, 100, 100, 5);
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
            at(Phase::Collecting { since: 1 }),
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
            at(Phase::Collecting { since: 2 }),
        ];
        rs[1].job = "alive".into();
        let alive = |r: &Resv| r.job == "alive";
        assert!(sweep(&mut rs, &alive).is_empty());
        assert_eq!(
            rs[0].phase,
            Phase::Released {
                why: Release::Swept
            }
        );
        assert_eq!(rs[1].phase, Phase::Started { at: 1 });
        assert_eq!(rs[2].phase, Phase::Collecting { since: 2 });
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

    // [D] pure: a change is a step of free memory, the stop, or the held set
    #[test]
    fn the_room_changed_by_a_step_the_stop_or_the_held_set() {
        let last = RoomView {
            free_mib: 1000,
            ..RoomView::default()
        };
        assert!(!room_changed(&last, 1010, false, &[], 64));
        assert!(room_changed(&last, 1064, false, &[], 64));
        assert!(room_changed(&last, 1000, true, &[], 64));
        let held = [HeldRow {
            job: "a".into(),
            reserve_mib: 1,
        }];
        assert!(room_changed(&last, 1000, false, &held, 64));
    }
}
