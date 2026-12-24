//! `serve`'s blocking calls (serve frame loop design, items 2, 3 and 5). The loop is the one owner of `serve`'s state:
//! it never waits on the machine. Each call that may block (a probe, a machine read, an admission, a launch, a mark, a
//! sync, the log reads) runs on a blocking class ([`saman::blocking::Class`]) with owned inputs, and its result comes
//! back to the loop as [`Event::Done`], which the owner applies. A full class refuses the call at once: the owner turns
//! that into the frame's normal refusal, never a wait.
//!
//! - **One call at a time per attempt.** A call for an attempt holds it: a frame for that attempt waits in the
//!   attempt's own queue, in order, and the owner hands the frames on when the call ends. Frames for other attempts,
//!   and pings, go on. One frame does not wait for one kind of call: a stop of an attempt that has not started takes
//!   the attempt from the calls that bring its inputs.
//! - **A stuck call shows.** A `pong` names the oldest call in flight ([`SlowCall`]); the owner's own beat
//!   (`serve-owner`) is read by a watchdog thread that writes one line to `serve`'s log when the loop itself stands
//!   still past its budget.
//! - **No loop, no thread.** A `Serve` driven by hand (a unit test, no events) runs each call where it is asked for,
//!   in order, as before; the loop's tests drive the classes.
//! - **Deferred.** A `Serve` driven by the runner model ([`super::Hand`], test builds) keeps each call in flight as the
//!   live loop does (the attempt's frames wait), and its work waits until the driver runs or refuses it.

use super::{Event, Next, Serve};
use crate::proto::{Frame, JobRef, SlowCall};
use saman::blocking::Class;
use std::any::Any;
use std::collections::{BTreeMap, VecDeque};
use std::io::Write;
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;
use stund::Instant;

/// The time a call is sent at (the loop's own clock, [`stund::Instant`]).
fn sent_now() -> stund::Pace {
    stund::Pace::sent_at(Instant::now())
}

/// The probes of the machine and of this runner's folder: the contract, the hello's attempt scan, the inventory and the
/// disk report. Start values (the proof run measures them).
pub(super) static PROBE: Class = Class::new("serve-probe", 1, 4);
/// The machine reads of `ready` (`/proc`, cgroups, the slots), the telemetry targets, the watchdog's files.
pub(super) static SAMPLE: Class = Class::new("serve-sample", 1, 2);
/// An offer's admission and a grow, in order.
pub(super) static ADMIT: Class = Class::new("serve-admit", 1, 16);
/// An attempt's checkout, preparation, launch and end.
pub(super) static ATTEMPT: Class = Class::new("serve-attempt", 2, 32);
/// The end of an attempt that builds no artifact (its result made whole, its pool folders released) and the books that
/// close every end (a walk of the slot's build tree, the folders it gives back): the end of a job never waits behind a
/// start, and a burst of starts never refuses an end. The queue holds an end for each job that runs, so it is wide.
pub(super) static END: Class = Class::new("serve-end", 4, 256);
/// The end of an attempt that builds an artifact: its commit hashes, links and syncs every file of a folder, minutes for a
/// large fetch. A class of its own, so that such a commit never holds a thread of [`ATTEMPT`]: the end of every other
/// job (its result, its reservation given back) goes through whatever commits are slow (proof ipf9).
pub(super) static COMMIT: Class = Class::new("serve-commit", 2, 32);
/// Marks, kills, pauses, weights, keys to a helper, the island.
pub(super) static CONTROL: Class = Class::new("serve-control", 2, 64);
/// The writes of the attempts' control records (`act::write_record`): one thread, so they land in the order they were
/// made; off the loop, as each is an atomic write that waits for the disk.
// fixed: invariant — the order of one attempt's records is their meaning, and one thread keeps it; the queue holds one
// record for each act of a look
pub(super) static RECORD: Class = Class::new("serve-record", 1, 64);
/// The reclaims of frozen jobs: each write lasts as long as the disk takes for its MiB, so they never hold a thread that a
/// kill or a thaw waits for.
// fixed: invariant — one step of one job at a time is what the controller asks for; the queue holds the steps of others
pub(super) static RECLAIM: Class = Class::new("serve-reclaim", 1, 8);
/// The inputs: blobs, bundle chunks and their unpack, the origin fetch.
pub(super) static SYNC: Class = Class::new("serve-sync", 2, 32);
/// The log reads of every attempt: one pass at a time.
pub(super) static PUMP: Class = Class::new("serve-pump", 1, 1);
/// The disk guard: the free-space check's reconcile and sizing, a pass's plan and its removals (one pass at a time), and
/// the removal of the output pool's finished layers (`gone`, after a settle).
pub(super) static GUARD: Class = Class::new("serve-guard", 1, 2);
/// The settle of the output pool (its merges and walks, after a job's result): a class of its own, so a settle never
/// waits behind the guard's long removals (desktop, 2026-12-21: a settle queued behind a 168 s trash pass while the jobs
/// of its share waited). One settle is in flight at a time (`settle_due` owes the next), so the class is never full.
pub(super) static SETTLE: Class = Class::new("serve-settle", 1, 1);
/// The pool folders' merges, one call a folder: the settle scheduler's budget (`jobs.sizing.merge.max`) says how many
/// start; a budget over the threads waits in the queue.
// fixed: invariant — the budget's default top is 4, and a merge is disk work that more threads do not speed past the
// disk's own queue; the queue holds one merge for each pool folder a runner keeps at once
pub(super) static MERGE: Class = Class::new("serve-merge", 4, 64);
/// The sync that covers the pool folders' files against a power loss: a class of its own, because it can take minutes on a
/// busy disk (76 s on the desktop, 2026-12-22) and a merge that a job waits for must not wait behind it. One sync is in
/// flight at a time, so the class is never full.
pub(super) static DURABLE: Class = Class::new("serve-durable", 1, 1);
/// The artifact copies: an export's staging and its chunks' reads, an import's chunks' writes and its end.
pub(super) static COPY: Class = Class::new("serve-copy", 2, 32);

/// The workers that start the calls and wait for their classes (the calls themselves run on the classes' threads).
const WORKERS: usize = 2;

/// How long the loop may stand still in one frame, event or tick before the watchdog says so.
pub(super) const OWNER_BUDGET: Duration = Duration::from_secs(1);
/// How often the watchdog reads the owner's beat.
const WATCH_EVERY: Duration = Duration::from_millis(250);
/// What the owner's beat names: [`Serve`]'s kinds of work (a frame, the tick, each kind of event: `Event::beat`), and its
/// start (before the first frame).
pub(super) const OWNER_LABELS: &[&str] = &[
    "frame",
    "event",
    "tick",
    "start",
    "call's end",
    "telemetry event",
    "cleanup's end",
    "disk pass's plan",
    "folder change",
    "unit change",
    "drained queue",
    "pressure event",
    "presence event",
    "output folder let go",
];

/// What a call holds: an attempt, by job and attempt number (from 1); or an artifact copy ([`copy_key`]).
pub(super) type AttemptKey = (String, u32);

/// The key of artifact copy COPY: its frames wait their turn as an attempt's do (attempt 0, which no job has).
pub(super) fn copy_key(copy: &str) -> AttemptKey {
    (format!("copy:{copy}"), 0)
}

/// What the owner does with a call's result.
/// It gets the owner thread's token: the owner applies it on that thread, where a store or file read may block.
type Then<W> =
    Box<dyn FnOnce(&mut Serve<W>, &saman::Blocking, villa::Result<Box<dyn Any + Send>>) -> Next>;

/// A call in flight.
struct Flight<W: Write + 'static> {
    label: &'static str,
    /// The attempt it holds.
    key: Option<AttemptKey>,
    /// When it was sent: with STARTED, its time in its class's queue, for the `pong`'s slow call.
    since: stund::Pace,
    /// When it began on its class's thread (set there, once): its run time, for the `pong`'s slow call.
    started: Arc<OnceLock<stund::Pace>>,
    then: Then<W>,
}

/// The calls that bring an admitted attempt's inputs ([`super::sync_in`]).
const INPUT_CALLS: [&str; 4] = ["sync-need", "blob", "bundle", "origin-fetch"];

/// The work of a deferred call, its result boxed as a call's end is ([`Event::Done`]).
#[cfg(any(test, feature = "fake-platform"))]
pub(super) type Work = Box<dyn FnOnce(&saman::Blocking) -> Box<dyn Any + Send>>;

/// The owner's table of calls in flight (one writer: the owner) and the frames that wait for an attempt.
pub(super) struct Calls<W: Write + 'static> {
    exec: Option<saman::Executor>,
    next: u64,
    flight: BTreeMap<u64, Flight<W>>,
    waiting: BTreeMap<AttemptKey, VecDeque<Frame>>,
    /// Driven by hand with deferred calls ([`super::Hand`]): the work of each call in flight that the driver has not run
    /// or refused yet, by its number. None: no deferral.
    #[cfg(any(test, feature = "fake-platform"))]
    deferred: Option<BTreeMap<u64, Work>>,
}

impl<W: Write + 'static> Default for Calls<W> {
    fn default() -> Calls<W> {
        Calls {
            exec: None,
            next: 1,
            flight: BTreeMap::new(),
            waiting: BTreeMap::new(),
            #[cfg(any(test, feature = "fake-platform"))]
            deferred: None,
        }
    }
}

impl<W: Write + 'static> Calls<W> {
    /// From now on each call waits in a list until the driver runs or refuses it ([`super::Hand`]).
    #[cfg(any(test, feature = "fake-platform"))]
    pub(super) fn defer(&mut self) {
        self.deferred.get_or_insert_with(BTreeMap::new);
    }

    /// The deferred calls that wait, oldest first: number, label and the attempt each holds.
    #[cfg(any(test, feature = "fake-platform"))]
    pub(super) fn pending(&self) -> Vec<(u64, &'static str, Option<AttemptKey>)> {
        self.deferred
            .iter()
            .flat_map(|d| d.keys())
            .filter_map(|id| {
                let f = self.flight.get(id)?;
                Some((*id, f.label, f.key.clone()))
            })
            .collect()
    }

    /// Deferred call ID's work, taken to run or refuse (none: no such call waits), with its label; a run is marked started.
    #[cfg(any(test, feature = "fake-platform"))]
    pub(super) fn take_deferred(&mut self, id: u64, run: bool) -> Option<(&'static str, Work)> {
        let work = self.deferred.as_mut()?.remove(&id)?;
        let f = self.flight.get(&id)?;
        if run {
            f.started.get_or_init(sent_now);
        }
        Some((f.label, work))
    }

    /// The calls end with the loop: one that hangs is left on its thread, never waited for.
    pub(super) fn shut(&mut self) {
        if let Some(e) = self.exec.take() {
            e.shutdown_background();
        }
    }
}

/// The attempt (or copy) a frame from the hub is for; none: the runner's own frame.
pub(super) fn attempt_of(f: &Frame) -> Option<AttemptKey> {
    let r: &JobRef = match f {
        Frame::Export { copy, .. }
        | Frame::ImportBegin { copy, .. }
        | Frame::ImportChunk { copy, .. }
        | Frame::CopyCancel { copy } => return Some(copy_key(copy)),
        Frame::Job { r, .. }
        | Frame::SyncHave { r, .. }
        | Frame::Blob { r, .. }
        | Frame::Bundle { r, .. }
        | Frame::OriginFetch { r, .. }
        | Frame::Start { r, .. }
        | Frame::UnitsAsk { r, .. }
        | Frame::UnitsPlan { r, .. }
        | Frame::Attach { r, .. }
        | Frame::Cancel { r }
        | Frame::Done { r } => r,
        Frame::Key(k) => &k.r,
        _ => return None,
    };
    Some((r.job.clone(), r.attempt))
}

impl<W: Write + 'static> Serve<W> {
    /// WORK on CLASS as the call LABEL, holding attempt KEY (none: no attempt); THEN applies its result on the owner,
    /// with the owner thread's token.
    /// On a live loop the call runs on the class and its end comes back as [`Event::Done`]; a full class refuses it,
    /// and THEN gets that refusal. Driven by hand (no events), WORK runs here at once.
    pub(super) fn call<T, F, G>(
        &mut self,
        class: &'static Class,
        label: &'static str,
        key: Option<AttemptKey>,
        work: F,
        then: G,
    ) -> Next
    where
        T: Send + 'static,
        F: FnOnce(&saman::Blocking) -> T + Send + 'static,
        G: FnOnce(&mut Serve<W>, &saman::Blocking, villa::Result<T>) -> Next + 'static,
    {
        // driven by hand with deferred calls: the call is in flight and its work waits for the driver
        #[cfg(any(test, feature = "fake-platform"))]
        if self.calls.deferred.is_some() {
            let (id, _started) = self.flight_in(label, key, then);
            if let Some(d) = self.calls.deferred.as_mut() {
                d.insert(
                    id,
                    Box::new(move |b: &saman::Blocking| Box::new(work(b)) as Box<dyn Any + Send>),
                );
            }
            return Next::Go;
        }
        let Some(tx) = self.events.clone() else {
            // driven by hand, the work and THEN run on this thread, which no runtime owns
            return saman::entry(|b| {
                // the work is the class's, off the loop's mark; THEN is the loop's
                let done = {
                    let _off = saman::plane::off();
                    work(b)
                };
                then(self, b, Ok(done))
            })
            .unwrap_or_else(|e| {
                annall::eline!("sleipnir serve: the call `{label}` cannot run here: {e}");
                Next::Go
            });
        };
        let handle = match &self.calls.exec {
            Some(e) => e.handle(),
            None => match saman::Executor::new(WORKERS) {
                Ok(e) => self.calls.exec.insert(e).handle(),
                Err(e) => {
                    return saman::entry(|b| then(self, b, Err(e))).unwrap_or_else(|e| {
                        annall::eline!("sleipnir serve: the call `{label}` cannot end here: {e}");
                        Next::Go
                    });
                }
            },
        };
        let (id, started) = self.flight_in(label, key, then);
        handle
            .spawn("serve-call", async move {
                let done = class
                    .run(label, move |b| {
                        started.get_or_init(sent_now);
                        work(b)
                    })
                    .await
                    .map(|t| Box::new(t) as Box<dyn Any + Send>);
                saman::delivered(tx.send(Event::Done(id, done)), "a call's end");
            })
            .detach("a call's end comes back as an event");
        Next::Go
    }

    /// The call LABEL, holding KEY, in flight from now: its number, and the cell its start is set in. THEN gets its result
    /// as the type T its work gives.
    fn flight_in<T, G>(
        &mut self,
        label: &'static str,
        key: Option<AttemptKey>,
        then: G,
    ) -> (u64, Arc<OnceLock<stund::Pace>>)
    where
        T: Send + 'static,
        G: FnOnce(&mut Serve<W>, &saman::Blocking, villa::Result<T>) -> Next + 'static,
    {
        let id = self.calls.next;
        self.calls.next += 1;
        let then: Then<W> = Box::new(move |s, b, r| {
            let r = r.and_then(|r| {
                r.downcast::<T>().map(|r| *r).map_err(|_| {
                    villa::Error::internal(format!("the call `{label}` answered another type"))
                })
            });
            then(s, b, r)
        });
        let started = Arc::new(OnceLock::new());
        self.calls.flight.insert(
            id,
            Flight {
                label,
                key,
                since: sent_now(),
                started: started.clone(),
                then,
            },
        );
        (id, started)
    }

    /// Call ID ended with DONE: its result applied, then the frames that waited for its attempt handed on.
    pub(super) fn call_done(
        &mut self,
        b: &saman::Blocking,
        id: u64,
        done: villa::Result<Box<dyn Any + Send>>,
    ) -> Next {
        let Some(f) = self.calls.flight.remove(&id) else {
            return Next::Go;
        };
        // a class thread is free again: a settle its class refused may go
        self.settle_refused = false;
        let lap = stund::Lap::start();
        let next = (f.then)(self, b, done);
        // the watchdog's line says only "a call's end": this one names the call whose end held the loop past its budget
        let held = lap.secs();
        if held > OWNER_BUDGET.as_secs_f64() {
            annall::eline!(
                "sleipnir serve: the end of the call `{}` held the loop {:.0} ms",
                f.label,
                held * 1000.0
            );
        }
        if next == Next::Stop {
            return Next::Stop;
        }
        match f.key {
            Some(key) => self.hand_on(b, &key),
            None => Next::Go,
        }
    }

    /// Whether a call holds attempt KEY now.
    pub(super) fn busy(&self, key: &AttemptKey) -> bool {
        self.calls
            .flight
            .values()
            .any(|f| f.key.as_ref() == Some(key))
    }

    /// A call LABEL in flight that never ends by itself, for a test that driven by hand needs one running (a call that
    /// runs on the owner thread has ended before the next line); [`Serve::end_held_calls`] ends them.
    #[cfg(test)]
    pub(super) fn hold_call(&mut self, label: &'static str) -> u64 {
        let id = self.calls.next;
        self.calls.next += 1;
        self.calls.flight.insert(
            id,
            Flight {
                label,
                key: None,
                since: sent_now(),
                started: Arc::new(OnceLock::new()),
                then: Box::new(|_, _, _| Next::Go),
            },
        );
        id
    }

    /// Held call ID starts now on its class's thread (until now it waited in the class's queue).
    #[cfg(test)]
    pub(super) fn start_held(&mut self, id: u64) {
        if let Some(f) = self.calls.flight.get(&id) {
            f.started.get_or_init(sent_now);
        }
    }

    /// The calls [`Serve::hold_call`] made end, with nothing applied.
    #[cfg(test)]
    pub(super) fn end_held_calls(&mut self) {
        self.calls.flight.clear();
    }

    /// Whether a call LABEL runs now.
    pub(super) fn running(&self, label: &str) -> bool {
        self.calls.flight.values().any(|f| f.label == label)
    }

    /// Whether frame F must wait its attempt's turn (a call holds it, or frames wait before it); then it waits.
    pub(super) fn waits(&mut self, f: Frame) -> Option<Frame> {
        let Some(key) = attempt_of(&f) else {
            return Some(f);
        };
        // a stop never waits for the attempt's inputs: a fetch that does not come back would hold it for ever
        if let Frame::Cancel { r } = &f
            && self.syncing(r).is_some()
        {
            self.let_go_of_inputs(&key);
        }
        if !self.busy(&key) && !self.calls.waiting.contains_key(&key) {
            return Some(f);
        }
        self.calls.waiting.entry(key).or_default().push_back(f);
        None
    }

    /// Attempt KEY is to be stopped before it starts: the calls that bring its inputs hold it no longer, and the frames
    /// about its inputs that wait go. Such a call still runs on its class until it ends (a `pong` names it); its end
    /// finds the attempt waiting for nothing and changes nothing ([`Serve::syncing`]). Nothing changes while another
    /// call holds the attempt.
    fn let_go_of_inputs(&mut self, key: &AttemptKey) {
        let other = |f: &Flight<W>| f.key.as_ref() == Some(key) && !INPUT_CALLS.contains(&f.label);
        if self.calls.flight.values().any(other) {
            return;
        }
        for f in self.calls.flight.values_mut() {
            if f.key.as_ref() == Some(key) {
                f.key = None;
            }
        }
        self.calls.waiting.remove(key);
    }

    /// The frames that waited for attempt KEY, in order, until a call holds it again.
    fn hand_on(&mut self, b: &saman::Blocking, key: &AttemptKey) -> Next {
        while !self.busy(key) {
            let Some(q) = self.calls.waiting.get_mut(key) else {
                break;
            };
            let next = q.pop_front();
            if q.is_empty() {
                self.calls.waiting.remove(key);
            }
            let Some(f) = next else {
                break;
            };
            if self.dispatch(b, f) == Next::Stop {
                return Next::Stop;
            }
        }
        Next::Go
    }

    /// The oldest call in flight, as a `pong` names it.
    pub(super) fn slow(&self) -> Option<SlowCall> {
        let (id, f) = self.calls.flight.iter().next()?;
        let now = Instant::now();
        let ms = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        let sent = f.since.since(now);
        // run time on its thread, and the queue time before it (so far, when it has not started)
        let ran = f.started.get().map_or(Duration::ZERO, |s| s.since(now));
        Some(SlowCall {
            label: f.label.to_string(),
            attempt: f.key.as_ref().map(|(job, a)| match a {
                0 => job.clone(),
                _ => format!("{job}.{a}"),
            }),
            age_ms: ms(ran),
            queued_ms: ms(sent.saturating_sub(ran)),
            call: *id,
        })
    }
}

/// Where the owner's watchdog says a stand-still of the loop.
pub(super) type Say = Box<dyn Fn(&str) + Send + Sync>;

/// One step of the loop, from its `busy` to its end: a step past the budget says its whole length to SAY when it ends.
/// The watchdog's line comes while the loop still stands, so it can say only that the budget was passed.
pub(super) struct Step<'a> {
    label: &'static str,
    lap: stund::Lap,
    say: &'a Say,
}

impl<'a> Step<'a> {
    /// The step that BEAT was just told of.
    pub(super) fn start(beat: &saman::beat::Beat, say: &'a Say) -> Step<'a> {
        Step {
            label: beat.now().label,
            lap: stund::Lap::start(),
            say,
        }
    }
}

impl Drop for Step<'_> {
    fn drop(&mut self) {
        let secs = self.lap.secs();
        if secs > OWNER_BUDGET.as_secs_f64() {
            (self.say)(&format!(
                "sleipnir serve: the loop moves again after {:.0} ms in a {}",
                secs * 1000.0,
                self.label
            ));
        }
    }
}

/// The owner's beat: busy with a label while the loop handles a frame, an event or a tick, idle while it waits.
pub(super) fn owner_beat() -> Arc<saman::beat::Beat> {
    saman::beat::Beat::new(
        "serve-owner",
        OWNER_LABELS,
        OWNER_BUDGET,
        saman::beat::Health::Shown,
    )
}

/// A thread that reads BEAT and says one line to SAY (`serve`'s log) for each stand-still of the loop past its budget;
/// it ends with the beat.
pub(super) fn watch_owner(beat: Weak<saman::beat::Beat>, say: Arc<Say>) -> villa::Result<()> {
    saman::spawn_thread("serve-watchdog", move |_b| {
        let mut told: Option<u64> = None;
        loop {
            // timer: peer-may-vanish — a loop that stands still sends no notice; only a look on a clock can see it
            stund::real::sleep_blocking(WATCH_EVERY);
            let Some(b) = beat.upgrade() else {
                return;
            };
            let now = b.now();
            drop(b);
            if let Some(line) = stand_still(&now, &mut told) {
                say(&line);
            }
        }
    })
    .map(drop)
}

/// The line for a beat NOW that stands still past its budget, once per stand-still (TOLD: the progress last told).
pub(super) fn stand_still(now: &saman::beat::BeatNow, told: &mut Option<u64>) -> Option<String> {
    if now.state != saman::beat::State::Busy || now.age <= now.budget || *told == Some(now.progress)
    {
        return None;
    }
    *told = Some(now.progress);
    Some(format!(
        "sleipnir serve: the loop has stood still in a {} for {} ms (budget {} ms)",
        now.label,
        now.age.as_millis(),
        now.budget.as_millis()
    ))
}
