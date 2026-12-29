//! Heartbeats (docs/develop/standards/concurrency.md, "Beats"): what an owner thread, a loop or a canary task says of
//! itself so that another thread can tell a stall from idle time, without a lock and without asking.
//!
//! A [`Beat`] has one writer, its owner, and one reader, the hub's control thread. It holds atomics only:
//! - a state ([`State`]): `Idle` (waiting for work, never a stall), `Busy` (at work; a stall when its progress stands
//!   still past its budget) or `Dead` (the owner panicked: [`Beat::guard`] sets it);
//! - a label: an index into the names the owner gave at [`Beat::new`], so a reader names the operation with no lock;
//! - a progress counter: every call of the owner's writers raises it, so a reader that sees the same number at two
//!   looks knows that nothing moved between them;
//! - the time of the last write, on the system's monotonic clock (a beat is about real stalls, never a virtual clock).
//!
//! The reader judges: a beat does not know whether it is late. [`listen`] hands the reader each beat, as a `Weak` that
//! ends with its owner.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use stund::real::Instant;

/// What a beat's owner is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Waiting for work: never a stall.
    Idle,
    /// At work: a stall when the progress does not move for the budget.
    Busy,
    /// The owner panicked.
    Dead,
    /// At work inside one call that takes as long as the disk takes (a commit, a `VACUUM`): never a stall, however
    /// old. The reader reports its age. A thread that takes no new work is a hang by other signs (the canary, the
    /// control plane's own looks), never by this state.
    Slow,
}

impl State {
    fn of(code: u8) -> State {
        match code {
            1 => State::Busy,
            2 => State::Dead,
            3 => State::Slow,
            _ => State::Idle,
        }
    }
}

/// What a beat's stall means for the hub (the watchdog's judge reads it; the beat only carries it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Health {
    /// A fault of the process itself (the control thread, a runtime canary, the accept loop): a stall holds the systemd
    /// ping, so the service manager restarts the hub.
    Process,
    /// A part of the hub that can be stuck while the process lives (a store, the runners' queue, a child, a link): a stall
    /// gives a dump, a notice and `degraded` in `status`, and holds no ping.
    Service,
    /// Shown in `status` only.
    Shown,
}

impl Health {
    fn of(code: u8) -> Health {
        match code {
            0 => Health::Process,
            1 => Health::Service,
            _ => Health::Shown,
        }
    }
}

/// The process's origin for the times of beats.
fn origin() -> Instant {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    *ORIGIN.get_or_init(stund::real::instant)
}

fn now_ms() -> u64 {
    u64::try_from(
        stund::real::instant()
            .saturating_duration_since(origin())
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

/// One heartbeat: see the module.
pub struct Beat {
    name: &'static str,
    labels: &'static [&'static str],
    budget: Duration,
    health: AtomicU8,
    /// Whether the beat is a canary of the runtime: the hub's own work on the runtime ([`crate::stall::own`]) makes it late.
    runtime_bound: AtomicBool,
    state: AtomicU8,
    label: AtomicUsize,
    progress: AtomicU64,
    since_ms: AtomicU64,
    /// How many holds of the hub's own work had ended at the last write ([`crate::stall::own_ends`]).
    own_ends: AtomicU64,
}

/// A [`Beat`] as it was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BeatNow {
    pub name: &'static str,
    pub state: State,
    /// The operation the owner named at its last [`Beat::busy`] (empty when none).
    pub label: &'static str,
    /// Raised by each write of the owner.
    pub progress: u64,
    /// The time since the owner's last write.
    pub age: Duration,
    /// How long a `Busy` beat may stand still.
    pub budget: Duration,
    /// What a stall of this beat means for the hub.
    pub health: Health,
}

struct Registry {
    beats: Vec<Weak<Beat>>,
    tx: Option<Sender<Weak<Beat>>>,
}

fn registry() -> &'static Mutex<Registry> {
    static REG: OnceLock<Mutex<Registry>> = OnceLock::new();
    REG.get_or_init(|| {
        Mutex::new(Registry {
            beats: Vec::new(),
            tx: None,
        })
    })
}

impl Beat {
    /// A beat NAME whose operations are LABELS, standing still at most BUDGET while `Busy`; HEALTH says what its stall
    /// means for the hub. It starts `Idle`. The listener, if one is installed, gets it as a `Weak`.
    pub fn new(
        name: &'static str,
        labels: &'static [&'static str],
        budget: Duration,
        health: Health,
    ) -> Arc<Beat> {
        let beat = Arc::new(Beat {
            name,
            labels,
            budget,
            health: AtomicU8::new(health as u8),
            runtime_bound: AtomicBool::new(false),
            state: AtomicU8::new(State::Idle as u8),
            label: AtomicUsize::new(usize::MAX),
            progress: AtomicU64::new(0),
            since_ms: AtomicU64::new(now_ms()),
            own_ends: AtomicU64::new(crate::stall::own_ends()),
        });
        let mut reg = crate::lock(registry());
        reg.beats.retain(|w| w.strong_count() > 0);
        reg.beats.push(Arc::downgrade(&beat));
        if let Some(tx) = &reg.tx {
            // a listener that ended is no one to tell
            crate::delivered(tx.send(Arc::downgrade(&beat)), "a beat's listener");
        }
        beat
    }

    fn wrote(&self) {
        self.progress.fetch_add(1, Ordering::Relaxed);
        self.since_ms.store(now_ms(), Ordering::Relaxed);
        self.own_ends
            .store(crate::stall::own_ends(), Ordering::Relaxed);
    }

    /// The owner starts the operation LABEL (an index into the labels given at [`Beat::new`]).
    pub fn busy(&self, label: usize) {
        self.label.store(label, Ordering::Relaxed);
        self.state.store(State::Busy as u8, Ordering::Relaxed);
        self.wrote();
    }

    /// The owner enters one call that takes as long as the disk takes (the operation LABEL): see [`State::Slow`]. The
    /// owner calls [`Beat::busy`] again when the call ends and its work goes on, or [`Beat::idle`].
    pub fn slow(&self, label: usize) {
        self.label.store(label, Ordering::Relaxed);
        self.state.store(State::Slow as u8, Ordering::Relaxed);
        self.wrote();
    }

    /// The owner waits for work.
    pub fn idle(&self) {
        self.state.store(State::Idle as u8, Ordering::Relaxed);
        self.wrote();
    }

    /// The owner made progress inside its operation.
    pub fn tick(&self) {
        self.wrote();
    }

    /// The beat as it is now.
    pub fn now(&self) -> BeatNow {
        let label = self.label.load(Ordering::Relaxed);
        let mut state = State::of(self.state.load(Ordering::Relaxed));
        let age =
            Duration::from_millis(now_ms().saturating_sub(self.since_ms.load(Ordering::Relaxed)));
        // a canary of the runtime that is late while the hub's own work holds the runtime, or that has not written since
        // that work ended, is slow, not stalled; so is one that is late for a reason that is not a hold of the hub's code
        // (the machine's, or none the evidence shows: `stall::judge::reads_slow`), until the lateness has lasted the
        // unit's own `WatchdogSec`. The judge reads the kernel now: only a late canary asks, and no thread reads a disk
        // for it.
        if state == State::Busy
            && self.runtime_bound.load(Ordering::Relaxed)
            && (crate::stall::own_for(
                stund::real::instant(),
                self.own_ends.load(Ordering::Relaxed),
            )
            .is_some()
                || (age > self.budget
                    && crate::stall::judge::reads_slow(
                        &crate::stall::late_verdict(self.budget, age),
                        age,
                    )))
        {
            state = State::Slow;
        }
        BeatNow {
            name: self.name,
            state,
            label: self.labels.get(label).copied().unwrap_or(""),
            progress: self.progress.load(Ordering::Relaxed),
            age,
            budget: self.budget,
            health: Health::of(self.health.load(Ordering::Relaxed)),
        }
    }

    /// Whether this beat has not been written since a hold of the hub's own work ended, the hold now over and still under
    /// its bound: its lateness is that work's until its next write ([`crate::stall::own_for`]).
    pub fn in_own_work_tail(&self) -> bool {
        let now = stund::real::instant();
        crate::stall::own_now(now).is_none()
            && crate::stall::own_for(now, self.own_ends.load(Ordering::Relaxed)).is_some()
    }

    /// What a stall of this beat means for the hub, from now on. The owner of a thread that does not know its place in
    /// the hub (a store thread) gets a `Shown` beat; the one that opened the store says `Service`.
    pub fn set_health(&self, health: Health) {
        self.health.store(health as u8, Ordering::Relaxed);
    }

    /// This beat is a canary of the runtime (the owner is a task on its workers): while the hub's own work holds the runtime
    /// ([`crate::stall::own`]), [`Beat::now`] reads it `Slow`, never `Busy`, so the reader does not judge the lateness that
    /// work makes. The hold ends by itself at its bound, and the beat reads `Busy` again.
    pub fn set_runtime_bound(&self, bound: bool) {
        self.runtime_bound.store(bound, Ordering::Relaxed);
    }

    /// A guard for the owner's thread or task: dropped by a panic, it sets the beat `Dead`; dropped otherwise, `Idle`.
    pub fn guard(self: &Arc<Self>) -> DeadOnPanic {
        DeadOnPanic(self.clone())
    }
}

/// See [`Beat::guard`].
pub struct DeadOnPanic(Arc<Beat>);

impl Drop for DeadOnPanic {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.state.store(State::Dead as u8, Ordering::Relaxed);
            self.0.wrote();
        } else {
            self.0.idle();
        }
    }
}

/// Every beat that lives now and each one made later, as `Weak` (a beat whose owner ended no longer upgrades). The
/// reader is the hub's control thread; a second call takes over from the first.
pub fn listen() -> Receiver<Weak<Beat>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let mut reg = crate::lock(registry());
    reg.beats.retain(|w| w.strong_count() > 0);
    for w in &reg.beats {
        crate::delivered(tx.send(w.clone()), "a beat's listener");
    }
    reg.tx = Some(tx);
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    // a thread that holds the guard and panics leaves its beat Dead; one that ends normally leaves it Idle
    #[test]
    fn a_panicked_owner_reads_dead() {
        let beat = Beat::new("t-dead", &["work"], Duration::from_secs(1), Health::Process);
        let b = beat.clone();
        let owner = crate::spawn_thread("t-owner", move |_| {
            let _guard = b.guard();
            b.busy(0);
            panic!("the owner panics on purpose");
        })
        .expect("a thread");
        assert!(owner.join().is_err(), "the owner panicked");
        assert_eq!(beat.now().state, State::Dead);

        let fine = Beat::new("t-fine", &["work"], Duration::from_secs(1), Health::Process);
        let f = fine.clone();
        let owner = crate::spawn_thread("t-owner", move |_| {
            let _guard = f.guard();
            f.busy(0);
        })
        .expect("a thread");
        assert!(owner.join().is_ok());
        assert_eq!(fine.now().state, State::Idle);
    }

    // every write of the owner moves the progress, and the label names the operation
    #[test]
    fn the_writers_move_progress_and_name_the_operation() {
        let beat = Beat::new(
            "t-progress",
            &["a", "b"],
            Duration::from_secs(1),
            Health::Shown,
        );
        let start = beat.now();
        assert_eq!(start.health, Health::Shown);
        beat.set_health(Health::Service);
        assert_eq!(beat.now().health, Health::Service);
        assert_eq!((start.state, start.label), (State::Idle, ""));
        beat.busy(1);
        let busy = beat.now();
        assert_eq!((busy.state, busy.label), (State::Busy, "b"));
        assert!(busy.progress > start.progress);
        beat.tick();
        assert!(beat.now().progress > busy.progress);
        beat.idle();
        assert_eq!(beat.now().state, State::Idle);
    }

    // a slow call is a state of its own: it names the operation and keeps its age, and the next busy or idle ends it
    #[test]
    fn a_slow_call_is_its_own_state_with_a_label_and_an_age() {
        let beat = Beat::new(
            "t-slow",
            &["a", "commit"],
            Duration::from_secs(1),
            Health::Shown,
        );
        beat.busy(0);
        beat.slow(1);
        let slow = beat.now();
        assert_eq!((slow.state, slow.label), (State::Slow, "commit"));
        beat.busy(0);
        assert_eq!(beat.now().state, State::Busy);
        beat.slow(1);
        beat.idle();
        assert_eq!(beat.now().state, State::Idle);
    }

    // the hub's own work on the runtime holds a canary late: a runtime-bound beat reads `Slow` (age reported, never
    // judged) while the hold lasts, `Busy` after it; a beat that is not bound to the runtime is never changed
    #[test]
    fn a_runtime_bound_beat_reads_slow_while_the_hub_holds_the_runtime() {
        let canary = Beat::new(
            "t-canary",
            &["tick"],
            Duration::from_millis(250),
            Health::Process,
        );
        canary.set_runtime_bound(true);
        let plain = Beat::new(
            "t-plain",
            &["work"],
            Duration::from_millis(250),
            Health::Process,
        );
        canary.busy(0);
        plain.busy(0);
        assert_eq!(canary.now().state, State::Busy);
        let hold = crate::stall::own("test:dump", Duration::from_secs(60));
        assert_eq!(canary.now().state, State::Slow);
        assert_eq!(canary.now().label, "tick", "the label stays");
        assert_eq!(plain.now().state, State::Busy);
        // an idle or dead canary is not turned into anything
        canary.idle();
        assert_eq!(canary.now().state, State::Idle);
        canary.busy(0);
        drop(hold);
        // the canary has not ticked since the hold ended: still late from it
        assert_eq!(canary.now().state, State::Slow);
        canary.tick();
        assert_eq!(canary.now().state, State::Busy);
    }

    // a hold that outlasts its bound no longer excuses: the canary reads `Busy`, and the reader judges it
    #[test]
    fn a_hold_past_its_bound_does_not_excuse_a_canary() {
        let canary = Beat::new(
            "t-bound",
            &["tick"],
            Duration::from_millis(250),
            Health::Process,
        );
        canary.set_runtime_bound(true);
        canary.busy(0);
        // a zero bound is over at once: the guard lives, the excuse does not
        let _hold = crate::stall::own("test:dump", Duration::ZERO);
        assert_eq!(canary.now().state, State::Busy);
        assert_eq!(crate::stall::own_counts(), vec![("test:dump", 1)]);
    }

    // a listener gets the beats that live and the beats made later
    #[test]
    fn the_listener_gets_old_and_new_beats() {
        let old = Beat::new("t-listen-old", &[], Duration::from_secs(1), Health::Shown);
        let rx = listen();
        let new = Beat::new("t-listen-new", &[], Duration::from_secs(1), Health::Shown);
        let names: Vec<&str> = rx
            .try_iter()
            .filter_map(|w| w.upgrade())
            .map(|b| b.now().name)
            .collect();
        assert!(names.contains(&"t-listen-old"), "{names:?}");
        assert!(names.contains(&"t-listen-new"), "{names:?}");
        drop((old, new));
    }
}
