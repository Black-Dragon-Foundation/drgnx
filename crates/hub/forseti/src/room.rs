//! The room that the hub keeps for a job that waits: one state for each runner ([`Room`]), and the jobs that do not fit
//! there even alone ([`Lacks`]). [`step`] is the one writer of that state, and [`may_start`] the one answer to "may this
//! job start on this runner now?", for a pull and for a job that acts in place. Both are pure; nothing here reads a clock.

use std::collections::{BTreeMap, BTreeSet};

use crate::control::{Claim, StateFrame, claim, fits};
use crate::model::{JobId, Priority, WaitReason};

pub use crate::estimate::KeyEstimate;

/// Why a job does not fit on a runner even alone.
#[derive(Clone, Debug, PartialEq)]
pub enum Lacks {
    /// The memory that the runner had for jobs when it was last empty; AT_S: that time.
    Memory {
        need_mib: u64,
        free_mib: i64,
        at_s: u64,
    },
    /// The estimate is over the machine's ceiling.
    Ceiling { need_mib: u64, ceiling_mib: u64 },
    /// The free disk does not hold the job's need.
    Disk { need_mib: u64, free_mib: u64 },
}

/// The room that a runner keeps for one job.
#[derive(Clone, Debug, PartialEq)]
pub struct Kept {
    pub job: JobId,
    pub priority: Priority,
    /// What the job takes of this runner, by its estimate at the last look.
    pub claim: Claim,
    /// Since when the room is kept, seconds.
    pub since_s: u64,
    /// The earliest time at which the running jobs' ends give the job its memory, seconds; none: not known, so no
    /// shorter job takes that memory before it ([`may_start`]).
    pub opens_s: Option<u64>,
    /// The jobs that started on the runner after that, with what each takes.
    pub beside: Vec<(JobId, Claim)>,
}

/// What the hub keeps for one runner. Not stored: after a restart of the hub the first look makes it again.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Room {
    pub kept: Option<Kept>,
    pub passed: BTreeMap<JobId, Lacks>,
}

/// One runner as a look sees it: a runner that may take jobs and has said a `state`.
#[derive(Clone, Debug)]
pub struct Seat {
    pub frame: StateFrame,
    /// The free memory of its standing pull; none: it asks for no job now.
    pub pull_mib: Option<i64>,
    /// The jobs of ours there.
    pub running: Vec<JobId>,
    /// A job that acts in place runs there, one with a planned end (no server): the runner does not know it.
    pub in_place: bool,
    /// For each job of `running`: when it usually ends, seconds (none: it is over its usual time, or it is held), and
    /// the memory it took.
    pub ends: Vec<(Option<u64>, u64)>,
}

/// A runner that could take a waiting job (its files, its host, its features, no pause, no bench).
#[derive(Clone, Debug)]
pub struct Offer {
    pub runner: String,
    pub est: KeyEstimate,
    pub min_mib: u64,
    /// The job's disk need and the free disk, when the disk does not hold it now.
    pub disk_short: Option<(u64, u64)>,
    /// Seconds until the job would end there by the estimate: of two rooms, the one where it ends first.
    pub end_s: f64,
}

/// A job that waits, with the runners that could take it.
#[derive(Clone, Debug)]
pub struct Waiter {
    pub job: JobId,
    pub priority: Priority,
    pub offers: Vec<Offer>,
}

/// What happened.
#[derive(Clone, Copy, Debug)]
pub enum Event<'a> {
    /// The runners as they are now, and the waiting jobs in the order of the queue.
    Look {
        seats: &'a BTreeMap<String, Seat>,
        waiters: &'a [Waiter],
    },
    /// JOB started on RUNNER with CLAIM.
    Started {
        runner: &'a str,
        job: &'a JobId,
        claim: Claim,
    },
}

/// A change that the log says.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Kept {
        runner: String,
        job: JobId,
    },
    Opened {
        runner: String,
        job: JobId,
    },
    Passed {
        runner: String,
        job: JobId,
        lacks: Lacks,
    },
    Back {
        runner: String,
        job: JobId,
    },
}

/// The rooms after EVENT at NOW_S, and the changes to log. A runner with no seat keeps nothing.
pub fn step(
    rooms: &BTreeMap<String, Room>,
    event: Event<'_>,
    now_s: u64,
) -> (BTreeMap<String, Room>, Vec<Change>) {
    let mut changes = Vec::new();
    let next = match event {
        Event::Started { runner, job, claim } => {
            let mut next = rooms.clone();
            if let Some(room) = next.get_mut(runner) {
                room.passed.remove(job);
                match &mut room.kept {
                    Some(k) if k.job == *job => {
                        changes.push(Change::Opened {
                            runner: runner.to_string(),
                            job: job.clone(),
                        });
                        room.kept = None;
                    }
                    Some(k) => k.beside.push((job.clone(), claim)),
                    None => {}
                }
            }
            next
        }
        Event::Look { seats, waiters } => {
            let mut next: BTreeMap<String, Room> = seats
                .iter()
                .map(|(name, seat)| {
                    let room = rooms.get(name);
                    let passed = passed(name, seat, room, waiters, now_s, &mut changes);
                    (name.clone(), Room { kept: None, passed })
                })
                .collect();
            keep(rooms, &mut next, seats, waiters, now_s);
            changed_rooms(rooms, &next, &mut changes);
            next
        }
    };
    (next, changes)
}

/// The changes of who keeps each room.
fn changed_rooms(
    before: &BTreeMap<String, Room>,
    after: &BTreeMap<String, Room>,
    changes: &mut Vec<Change>,
) {
    let kept = |m: &BTreeMap<String, Room>, r: &str| {
        m.get(r)
            .and_then(|r| r.kept.as_ref())
            .map(|k| k.job.clone())
    };
    for runner in before
        .keys()
        .chain(after.keys().filter(|r| !before.contains_key(*r)))
    {
        let (old, new) = (kept(before, runner), kept(after, runner));
        if old == new {
            continue;
        }
        let runner = runner.clone();
        match (old, new) {
            (_, Some(job)) => changes.push(Change::Kept { runner, job }),
            (Some(job), None) => changes.push(Change::Opened { runner, job }),
            (None, None) => {}
        }
    }
}

/// What a look says of a job on a runner when it is empty.
enum OnEmpty {
    Fits,
    Lacks(Lacks),
    /// The figures say that it does not fit, and the runner is not settled (or says no figure).
    NotSettled,
}

/// Whether the job of OFFER fits SEAT when it is empty. One function for the way into `passed` and the way out.
fn on_empty(offer: &Offer, seat: &Seat, now_s: u64) -> OnEmpty {
    let frame = &seat.frame;
    let claim = claim(&offer.est, offer.min_mib, frame);
    if frame.ceiling_mib > 0 && claim.est_mib > frame.ceiling_mib {
        return OnEmpty::Lacks(Lacks::Ceiling {
            need_mib: claim.est_mib,
            ceiling_mib: frame.ceiling_mib,
        });
    }
    if let Some((need_mib, free_mib)) = offer.disk_short {
        return OnEmpty::Lacks(Lacks::Disk { need_mib, free_mib });
    }
    let Some(when) = frame.when_empty else {
        return OnEmpty::NotSettled;
    };
    let mut empty = frame.clone();
    empty.need_mib = 0;
    empty.terms.owed_mib = 0;
    match fits(&offer.est, offer.min_mib, &empty, when.free_mib) {
        Ok(()) => OnEmpty::Fits,
        Err(WaitReason::NoRoom { need_mib, .. }) if when.settled && !seat.in_place => {
            OnEmpty::Lacks(Lacks::Memory {
                need_mib,
                free_mib: when.free_mib,
                at_s: now_s,
            })
        }
        Err(_) => OnEmpty::NotSettled,
    }
}

/// The jobs that runner NAME has in `passed` after this look.
fn passed(
    name: &str,
    seat: &Seat,
    room: Option<&Room>,
    waiters: &[Waiter],
    now_s: u64,
    changes: &mut Vec<Change>,
) -> BTreeMap<JobId, Lacks> {
    let mut passed = room.map(|r| r.passed.clone()).unwrap_or_default();
    passed.retain(|j, _| waiters.iter().any(|w| w.job == *j));
    for w in waiters {
        let Some(offer) = offer_on(w, name) else {
            continue;
        };
        let back = match on_empty(offer, seat, now_s) {
            OnEmpty::Fits => true,
            // a lack of the ceiling or of the disk that is gone does not stand in for a lack of memory
            OnEmpty::NotSettled => !matches!(passed.get(&w.job), Some(Lacks::Memory { .. }) | None),
            OnEmpty::Lacks(lacks) => {
                let new = passed.insert(w.job.clone(), lacks.clone()).is_none();
                if new {
                    changes.push(Change::Passed {
                        runner: name.to_string(),
                        job: w.job.clone(),
                        lacks,
                    });
                }
                false
            }
        };
        if back && passed.remove(&w.job).is_some() {
            changes.push(Change::Back {
                runner: name.to_string(),
                job: w.job.clone(),
            });
        }
    }
    passed
}

fn offer_on<'a>(w: &'a Waiter, runner: &str) -> Option<&'a Offer> {
    w.offers.iter().find(|o| o.runner == runner)
}

/// The frame of SEAT as a start on it is judged now.
fn frame_now(seat: &Seat) -> StateFrame {
    if seat.running.is_empty() {
        seat.frame.clone()
    } else {
        seat.frame.beside_a_job()
    }
}

/// Whether the job of OFFER fits SEAT now.
fn fits_now(offer: &Offer, seat: &Seat) -> bool {
    let frame = frame_now(seat);
    let free = seat.pull_mib.unwrap_or(frame.free_for_jobs_mib);
    offer.disk_short.is_none() && fits(&offer.est, offer.min_mib, &frame, free).is_ok()
}

/// When the job that takes CLAIM of SEAT gets its memory: the time of the running job's end at which enough is free.
/// None: it does not wait for memory, the end of one of the jobs is not known (that job can end at any moment), or all
/// their ends do not give enough.
fn opens(claim: Claim, seat: &Seat) -> Option<u64> {
    let free = seat.pull_mib.unwrap_or(frame_now(seat).free_for_jobs_mib);
    let need = i64::try_from(claim.need_mib).unwrap_or(i64::MAX);
    if free >= need {
        return None;
    }
    let mut ends = Vec::with_capacity(seat.ends.len());
    for (at, mib) in &seat.ends {
        ends.push(((*at)?, i64::try_from(*mib).unwrap_or(i64::MAX)));
    }
    ends.sort_unstable();
    let mut have = free;
    ends.into_iter().find_map(|(at, mib)| {
        have = have.saturating_add(mib);
        (have >= need).then_some(at)
    })
}

/// Give each runner of NEXT the job that keeps its room: the first job of the order that the runner could take, that is
/// not passed there and that keeps no room on another runner, when it does not fit now. A job that keeps a room goes
/// before the others of its priority, and only a job of a strictly higher priority takes its room.
fn keep(
    before: &BTreeMap<String, Room>,
    next: &mut BTreeMap<String, Room>,
    seats: &BTreeMap<String, Seat>,
    waiters: &[Waiter],
    now_s: u64,
) {
    let mut held: BTreeMap<&str, &Kept> = BTreeMap::new();
    for name in seats.keys() {
        let still = before.get(name).and_then(|r| r.kept.as_ref()).filter(|k| {
            waiters
                .iter()
                .any(|w| w.job == k.job && offer_on(w, name).is_some())
                && next
                    .get(name)
                    .is_some_and(|r| !r.passed.contains_key(&k.job))
        });
        if let Some(k) = still {
            held.insert(name.as_str(), k);
        }
    }
    let mut order: Vec<&Waiter> = waiters.iter().collect();
    // a stable sort: within a priority the jobs that keep a room, then the order of the queue
    order.sort_by_key(|w| {
        (
            std::cmp::Reverse(w.priority),
            !held.values().any(|k| k.job == w.job),
        )
    });
    // the runners whose room this look has decided
    let mut decided: BTreeSet<&str> = BTreeSet::new();
    for w in order {
        let own = held
            .iter()
            .find(|(name, k)| k.job == w.job && !decided.contains(*name))
            .map(|(name, k)| (*name, *k));
        if let Some((name, k)) = own
            && let (Some(offer), Some(seat), Some(room)) =
                (offer_on(w, name), seats.get(name), next.get_mut(name))
        {
            let takes = claim(&offer.est, offer.min_mib, &seat.frame);
            room.kept = Some(Kept {
                priority: w.priority,
                claim: takes,
                opens_s: opens(takes, seat),
                ..k.clone()
            });
            decided.insert(name);
            continue;
        }
        let takes = |name: &str| held.get(name).is_none_or(|k| w.priority > k.priority);
        let open: Vec<(&str, &Offer, &Seat)> = w
            .offers
            .iter()
            .filter_map(|o| {
                let (name, seat) = seats.get_key_value(&o.runner)?;
                let passed = next
                    .get(name)
                    .is_some_and(|r| r.passed.contains_key(&w.job));
                (!decided.contains(name.as_str()) && !passed).then_some((name.as_str(), o, seat))
            })
            .collect();
        // a job that can start somewhere now keeps no room
        let mut starts = false;
        for (name, offer, seat) in &open {
            if takes(name) && fits_now(offer, seat) {
                starts = true;
                if !held.contains_key(name) {
                    decided.insert(name);
                }
            }
        }
        if starts {
            continue;
        }
        let first = open
            .iter()
            .filter(|(name, offer, seat)| takes(name) && !fits_now(offer, seat))
            .min_by(|a, b| a.1.end_s.total_cmp(&b.1.end_s));
        if let Some((name, offer, seat)) = first
            && let Some(room) = next.get_mut(*name)
        {
            let takes = claim(&offer.est, offer.min_mib, &seat.frame);
            room.kept = Some(Kept {
                job: w.job.clone(),
                priority: w.priority,
                claim: takes,
                since_s: now_s,
                opens_s: opens(takes, seat),
                beside: Vec::new(),
            });
            decided.insert(name);
        }
    }
}

/// A job that asks to start on a runner.
#[derive(Clone, Copy, Debug)]
pub struct Ask<'a> {
    pub job: &'a JobId,
    pub priority: Priority,
    pub est: &'a KeyEstimate,
    pub min_mib: u64,
    /// The runner's last state, as a start is judged now ([`StateFrame::beside_a_job`]).
    pub frame: &'a StateFrame,
    pub free_mib: i64,
    /// The jobs of ours there.
    pub running: &'a [JobId],
    /// Now, seconds.
    pub now_s: u64,
}

/// Put each job of ORDER that keeps a room before the jobs of its priority or a lower one that keep none; the others
/// stay as they are. The queue's placing calls it, so that a shorter job of the same priority cannot take the memory
/// first. OF: the job and its priority.
pub fn kept_first<T>(
    rooms: &BTreeMap<String, Room>,
    order: &mut [T],
    of: impl for<'a> Fn(&'a T) -> (&'a JobId, Priority),
) {
    let kept = |job: &JobId| {
        rooms
            .values()
            .any(|r| r.kept.as_ref().is_some_and(|k| k.job == *job))
    };
    for at in 0..order.len() {
        let (job, priority) = of(&order[at]);
        if !kept(job) {
            continue;
        }
        let to = order[..at].iter().position(|other| {
            let (job, other) = of(other);
            other <= priority && !kept(job)
        });
        if let Some(to) = to {
            order[to..=at].rotate_right(1);
        }
    }
}

/// Whether the job of ASK may start now on the runner of ROOM: it fits now, and, when the room is kept for another job
/// that is not less urgent, the empty runner still holds that job with its cache margin beside the estimates of this one
/// and of the jobs that started since, and the ceiling holds the estimates of all of them; or it fits now and, by the p95
/// of its own time, ends before the kept job can have its memory ([`Kept::opens_s`]). Err: why it waits.
pub fn may_start(room: Option<&Room>, ask: Ask<'_>) -> Result<(), WaitReason> {
    fits(ask.est, ask.min_mib, ask.frame, ask.free_mib)?;
    let Some(k) = room.and_then(|r| r.kept.as_ref()) else {
        return Ok(());
    };
    if k.job == *ask.job || ask.priority > k.priority {
        return Ok(());
    }
    let kept = || WaitReason::HeadProtection(k.job.clone());
    let when = ask.frame.when_empty.ok_or_else(kept)?;
    let mine = claim(ask.est, ask.min_mib, ask.frame);
    let since = k.beside.iter().filter(|(j, _)| ask.running.contains(j));
    // what the kept job's start will find taken: the estimates, not the margins (`owed` takes off no margin)
    let beside = since.map(|(_, c)| c.est_mib).sum::<u64>() + mine.est_mib;
    let under_ceiling =
        ask.frame.ceiling_mib == 0 || k.claim.est_mib + beside <= ask.frame.ceiling_mib;
    let ends_first = || {
        let at = k.opens_s.zip(ask.est.wall_p95_s);
        at.is_some_and(|(opens, wall)| ask.now_s.saturating_add(wall.ceil() as u64) <= opens)
    };
    if ((k.claim.need_mib + beside) as i64) < when.free_mib && under_ceiling || ends_first() {
        Ok(())
    } else {
        Err(kept())
    }
}
