//! What wakes the queue's owner (the queue on events, `drgnx/AGENTS.md` "Events, not timers").
//!
//! The owner has two kinds of work at the end of a batch. The pass (the clock half of the old tick: graces, the wall
//! maximum, the health check, the store's deadlines) and the placement (the queued jobs, in order, each placed or told
//! why it waits). Neither runs on a timer of 2 s any more:
//!
//! - A message says what it wants as a [`Wake`]. A link frame says it by its kind ([`LinkWake`]); a frame that may
//!   change what placement reads (`ready`, `room`) and an ask say it by [`Core::wake_key`], a fingerprint of what
//!   placement reads, taken before and after the message. Only the owner thread writes [`Core::wake`].
//! - Time reaches the owner as one deadline: [`Queue::next_due_in`] is the least of the typed [`Deadline`]s of the
//!   state, and the task `exec:queue-clock` sleeps to it once. The owner publishes it at the end of each batch
//!   ([`Queue::publish_clock`]).
//! - What no event can say, the measured use of the jobs that run here, is read by the task `exec:queue-sample` while a
//!   job runs here or a job waits for this machine's own admission, and only then ([`Clock::sampling`]).
//!
//! Nothing here is stored: a rebuilt state asks for one pass and gives the same deadline.

use super::*;
use std::hash::{Hash, Hasher};

/// What a message or a deadline asks of the owner at the end of its batch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Wake {
    /// The clock half runs: graces, the wall maximum, the health check, the store's deadlines.
    pub(super) pass: bool,
    /// The placement runs: the queued jobs are ordered, each placed or told why it waits.
    pub(super) place: bool,
}

impl Wake {
    /// Nothing asked.
    pub(super) const NONE: Wake = Wake {
        pass: false,
        place: false,
    };
    /// A pass and a placement.
    pub(super) const BOTH: Wake = Wake {
        pass: true,
        place: true,
    };

    /// Whether anything is asked.
    pub(super) fn any(self) -> bool {
        self.pass || self.place
    }

    /// What either asks.
    pub(super) fn or(self, other: Wake) -> Wake {
        Wake {
            pass: self.pass || other.pass,
            place: self.place || other.place,
        }
    }
}

/// What a link event asks, by what it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LinkWake {
    /// A log position, a clock reading, a test row or a sign of life: no state that a pass reads changes.
    Never,
    /// A frame that may or may not change what placement reads: it asks when [`Core::wake_key`] moved.
    ByKey,
    /// Any other frame is an event of a job, a runner or a link.
    Always,
}

impl LinkWake {
    /// What link event EV asks. A frame of a kind that is not named here asks for both: a new frame is an event until
    /// someone says it is not.
    pub(super) fn of(ev: &LinkEvent) -> LinkWake {
        match ev {
            LinkEvent::Logged { .. } | LinkEvent::Clock { .. } => LinkWake::Never,
            LinkEvent::Frame { frame, .. } => match frame {
                Frame::Row { .. }
                | Frame::Tests { .. }
                | Frame::Active { .. }
                | Frame::Log { .. }
                | Frame::Logged { .. }
                | Frame::StreamData { .. }
                | Frame::StreamCredit { .. }
                | Frame::Telemetry { .. }
                | Frame::TelemetryRange { .. }
                | Frame::TelemetryRanged { .. }
                | Frame::Ping { .. }
                | Frame::Pong { .. }
                | Frame::Starting { .. }
                | Frame::Unknown => LinkWake::Never,
                Frame::State { .. } | Frame::Pull { .. } => LinkWake::ByKey,
                _ => LinkWake::Always,
            },
            LinkEvent::LogGap { .. } | LinkEvent::Lost { .. } | LinkEvent::Bye { .. } => {
                LinkWake::Always
            }
        }
    }
}

/// What the owner publishes for the tasks that wait on the clock ([`Queue::clock_rx`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Clock {
    /// The least time the state waits for (seconds since the epoch); none: it waits for no time.
    pub due: Option<u64>,
    /// A job runs here: its use of memory has no event, so it is read on the interval of [`SAMPLE`].
    pub sampling: bool,
}

/// How often the use of the jobs that run here is read while one runs: no kernel event says that `memory.current`
/// changed (a PSI trigger and the cgroup's memory events are the plan's batch 8).
pub const SAMPLE: Duration = Duration::from_secs(2);

/// What the clock waits for: each time a state of the queue changes by itself. One variant for each source in
/// [`Queue::deadlines_in`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Deadline {
    /// A detached attempt's grace ends.
    Grace,
    /// A running attempt's silence passes its wall maximum.
    WallMax,
    /// An attempt asked for its log gets no word.
    Ask,
    /// An offer gets no answer.
    Offer,
    /// A runner does not say that the attempt it was told to stop has ended.
    LastAttempt,
    /// The log of a lost attempt is not read in its time.
    RowRead,
    /// A job of the store has a time (a deadline, a stop's wait).
    StoreDue,
    /// A runner's health check is due.
    HealthCheck,
    /// A health check's wait ends.
    CheckWait,
    /// The gap between two canaries is over.
    CanaryGap,
    /// A drain of a machine passes a bound.
    Drain,
    /// The store's retention runs (daily).
    Retention,
}

/// The steps in which a runner's free memory and free disk ask for a placement while a job waits ([`Core::wake_key`]).
const MEM_STEP_MIB: i64 = 256;
const DISK_STEP_MIB: u64 = 1024;

/// What [`Core::needs`] found: MiB of memory and of disk that would let a waiting job start.
#[derive(Default)]
struct Needs {
    mem: Vec<i128>,
    disk: Vec<i128>,
}

/// How many of NEEDS the free figure FREE reaches.
fn reached(needs: &[i128], free: impl Into<i128>) -> usize {
    let free = free.into();
    needs.iter().filter(|need| free >= **need).count()
}

/// The wall maximum is looked at on this grid (seconds): an attempt that is heard from moves its deadline at each frame,
/// and the deadline moves the owner's published value only when it crosses a step.
const WALL_GRID_S: u64 = 5;

impl Core {
    /// The pass that the messages so far asked for, at NOW: the clock half always, the placement when it was asked for
    /// or when the clock half changed what it reads.
    pub(super) fn pass(&mut self, b: &saman::Blocking, q: &Queue, now: u64) -> Ticked {
        #[cfg(any(test, feature = "test-support"))]
        q.passes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let asked = std::mem::take(&mut self.wake);
        let t = q.tick_in(b, self, now, asked.place);
        q.graph_in(self, now);
        t
    }

    /// A fingerprint of what placement reads that no message names: the version of the job store (a job's phase
    /// moved), each runner's state, link, room, slots, images, battery and holds. The same value before and after a
    /// message says that the message changed none of it. The figures only a view or the ladder reads (the memory a
    /// `ready` says, the time it was sampled) and a newer room with the same content are not in it.
    ///
    /// The free memory and disk of a runner move with every look that it takes while a job runs. They are read for a job
    /// that waits only, so with none that waits they are not in the value. With one they are in it as a step
    /// ([`MEM_STEP_MIB`], [`DISK_STEP_MIB`], for the words of a wait) and as the count of the waiting jobs' needs that
    /// the figure reaches ([`Needs`]): a job never waits for a step, only for what the last plan found it to need. Both are
    /// functions of the figure alone, so many small moves add up.
    pub(super) fn wake_key(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.store.version().hash(&mut h);
        self.on.len().hash(&mut h);
        self.local_enabled.hash(&mut h);
        self.paused.hash(&mut h);
        self.prefs.len().hash(&mut h);
        let waits = self.store.live_arcs().iter().any(|j| j.phase.queued());
        let needs = self.needs();
        let mem = |free: i64| (free.div_euclid(MEM_STEP_MIB), reached(&needs.mem, free));
        let room = |free: u64| (free / DISK_STEP_MIB, reached(&needs.disk, free));
        for (name, r) in &self.runners {
            name.hash(&mut h);
            format!("{:?}", self.state_of(name)).hash(&mut h);
            r.session.id().hash(&mut h);
            r.hello_link.hash(&mut h);
            r.next_check.hash(&mut h);
            r.check.is_some().hash(&mut h);
            r.upgrade.is_some().hash(&mut h);
            r.r.enabled.len().hash(&mut h);
            r.features.len().hash(&mut h);
            r.linger.hash(&mut h);
            // the pull that stands is what a placement gives a job to
            r.pull.filter(|_| waits).map(mem).hash(&mut h);
            match &r.ready {
                Some(rd) => {
                    let state = &rd.state;
                    std::mem::discriminant(&state.state).hash(&mut h);
                    if waits {
                        // what a waiting job's words say of the runner (its state with its reason, its free memory),
                        // what a job that is passed there waits for, and what a hold of the runner's is lifted by
                        state
                            .state
                            .holds()
                            .map(|why| std::mem::discriminant(&why))
                            .hash(&mut h);
                        mem(state.free_for_jobs_mib).hash(&mut h);
                        state
                            .when_empty
                            .map(|w| (mem(w.free_mib), w.settled))
                            .hash(&mut h);
                        rd.disk.map(|d| (room(d.free_mib), d.stop_mib)).hash(&mut h);
                        format!("{:?}", state.above).hash(&mut h);
                    }
                    rd.slots.hash(&mut h);
                    rd.images.hash(&mut h);
                    rd.on_battery.hash(&mut h);
                }
                None => 0u8.hash(&mut h),
            }
            for held in [&r.busy_held, &r.never_held] {
                held.keys().for_each(|k| k.hash(&mut h));
                held.len().hash(&mut h);
            }
        }
        h.finish()
    }

    /// What the waiting jobs were found to need by the plan that looked at them last, and what the rooms kept for some
    /// need.
    fn needs(&self) -> Needs {
        let mut needs = Needs::default();
        for job in self.store.live_arcs() {
            let Phase::Ready {
                why: Why::Machines(each),
                ..
            } = &job.phase
            else {
                continue;
            };
            for refusal in each {
                match refusal.reason {
                    WaitReason::NoRoom { need_mib, .. } => needs.mem.push(i128::from(need_mib)),
                    WaitReason::DiskNeed {
                        need_mib,
                        reserved_mib,
                        stop_mib,
                        ..
                    } => needs.disk.push(
                        i128::from(need_mib) + i128::from(reserved_mib) + i128::from(stop_mib),
                    ),
                    WaitReason::DiskFloorStop { stop_mib, .. } => {
                        needs.disk.push(i128::from(stop_mib));
                    }
                    _ => {}
                }
            }
        }
        for kept in self.rooms.values().filter_map(|r| r.kept.as_ref()) {
            let beside: u64 = kept.beside.iter().map(|(_, c)| c.est_mib).sum();
            needs.mem.push(i128::from(kept.claim.need_mib));
            needs.mem.push(i128::from(kept.claim.need_mib + beside) + 1);
        }
        needs
    }

    /// A state that placement reads changed: the batch ends with a pass and a placement.
    pub(super) fn ask_place(&mut self) {
        self.wake = self.wake.or(Wake::BOTH);
    }

    /// What an ask changed, as one value: [`Core::wake_key`] and the store's count of writes (an ask that writes a row
    /// placement reads, a switch or an allow, moves it).
    pub(super) fn ask_key(&self) -> (u64, u64) {
        (self.wake_key(), self.store.touched())
    }

    /// F run over this state as the message ASK_KEY says, then what it changed asks for a pass and a placement.
    pub(super) fn around(&mut self, f: impl FnOnce(&mut Core)) {
        let before = self.ask_key();
        f(self);
        if self.ask_key() != before {
            self.wake = self.wake.or(Wake::BOTH);
        }
    }
}

impl Queue {
    /// Every time the state waits for, each with its source. A time that no pass would act on is not here (a check
    /// due on a runner whose link is down), so a published deadline is never one that the clock would fire for nothing.
    pub(super) fn deadlines_in(&self, st: &Core, now: u64) -> Vec<(Deadline, u64)> {
        let mut out = vec![];
        for (kind, at) in st.attempts.deadlines() {
            let d = match kind {
                attempts::Due::Grace => Deadline::Grace,
                attempts::Due::WallMax => Deadline::WallMax,
                attempts::Due::Ask => Deadline::Ask,
                attempts::Due::Offer => Deadline::Offer,
                attempts::Due::LastAttempt => Deadline::LastAttempt,
            };
            // the wall maximum moves with each frame of its attempt: on a grid, so the published value moves rarely
            let at = if d == Deadline::WallMax {
                at.div_ceil(WALL_GRID_S) * WALL_GRID_S
            } else {
                at
            };
            out.push((d, at));
        }
        out.extend(st.store.next_due().map(|t| (Deadline::StoreDue, t)));
        out.extend(st.row_reads.deadlines().map(|t| (Deadline::RowRead, t)));
        for (name, r) in &st.runners {
            let jobs_off = self.paused_in(st, name);
            let up = matches!(
                st.state_of(name),
                Some(
                    RunnerState::Ready
                        | RunnerState::Benched(_)
                        | RunnerState::Unproven { .. }
                        | RunnerState::Unanswered { .. }
                )
            );
            match &r.check {
                None if up && !jobs_off && r.next_check != 0 && r.next_check != u64::MAX => {
                    out.push((Deadline::HealthCheck, r.next_check));
                }
                Some(c) => {
                    // a check parked for the runner's own state has no time limit ([`health::Facts::parked`])
                    if !c.facts.parked() {
                        out.push((Deadline::CheckWait, c.started + health::CHECK_WAIT_S));
                    }
                    let on_battery = r.ready.as_ref().map(|n| n.on_battery);
                    if !jobs_off && c.may_offer(on_battery, r.version, u64::MAX) {
                        out.push((Deadline::CanaryGap, c.last_offer + 2));
                    }
                }
                None => {}
            }
        }
        for began in st.drain_since.values() {
            out.push((Deadline::Drain, began + forseti::drain::DRAIN_EVICT_P5_S));
            out.push((Deadline::Drain, began + forseti::drain::DRAIN_ABANDON_S));
        }
        out.extend(
            st.drain_off
                .values()
                .filter(|until| **until > now)
                .map(|until| (Deadline::Drain, *until)),
        );
        out.push((
            Deadline::Retention,
            jb::retention::next_run(st.store_pruned, now),
        ));
        out
    }

    /// The least time the state waits for, none when it waits for none.
    pub(super) fn next_due_in(&self, st: &Core, now: u64) -> Option<u64> {
        self.deadlines_in(st, now)
            .into_iter()
            .map(|(_, at)| at)
            .min()
    }

    /// What the owner tells the tasks that wait on the clock, at the end of a batch: the deadline, and whether a job
    /// runs here. The value moves only when it differs.
    pub(super) fn publish_clock(&self, st: &Core, now: u64) {
        let c = Clock {
            due: self.next_due_in(st, now),
            sampling: st.wants_sampling(),
        };
        self.clock.send_if_modified(|cur| {
            if *cur == c {
                false
            } else {
                *cur = c;
                true
            }
        });
    }

    /// The published clock, for a task that waits on it.
    pub fn clock_rx(&self) -> tokio::sync::watch::Receiver<Clock> {
        self.clock.subscribe()
    }

    /// The clock reached the published deadline: one `Due` for the owner.
    pub fn due_soon(&self) {
        self.mail.tell(Msg::Due);
    }

    /// A reading of the use of the jobs that run here is due: one `Sample` for the owner.
    pub fn sample_soon(&self) {
        self.mail.tell(Msg::Sample);
    }
}
