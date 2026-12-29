//! The machine controller: one pure function `step(ctl, facts, event, targets, settings) -> (ctl, actions)` (the
//! allocator design, 5.3). `sleipnir serve` builds the facts, runs `step` on each event and does the actions through
//! the pool; nothing here reads a clock, a file or a cgroup. Times are `u64` ms from the caller.

use serde::{Deserialize, Serialize};

use crate::ceiling::{self, Mode};
use crate::model::{JobId, MachineRole, Priority};
use crate::sizing::SizingSettings;

mod freeze;
mod pause;
mod rank;
mod step;
mod targets;

#[cfg(test)]
mod tests;

pub use targets::{CRITICAL_MEMORY, DiskFreeze, Pressure, Signal, StageTargets, Targets};

/// The pressure window, ms: every trigger window and every settle deadline is this long.
pub const WINDOW_MS: u64 = 2000;

pub use crate::estimate::KeyEstimate;

/// Why a state holds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    /// A target is reached.
    Over {
        signal: Signal,
        pct: f64,
        target: f64,
    },
    /// The next job does not fit.
    NoFit { need_mib: u64, free_mib: i64 },
    /// The memory is free, but the next job goes over the machine's ceiling for all its jobs
    /// ([`crate::model::WaitReason::OverCeiling`]).
    OverCeiling {
        need_mib: u64,
        used_mib: u64,
        ceiling_mib: u64,
    },
    /// A job with no rows started less than a window ago.
    Settle,
    /// The hub chose this runner to drain for its head job.
    Drain { head: JobId },
    /// A change of mode or role, or a start: one window of Hold.
    ModeChange,
    /// The work slice had a contention OOM.
    ContentionOom,
    /// A job of priority PRIO waits for room here, and the controller makes it room from running jobs of a lower priority
    /// (the priority-room design, 2026-12-20): it slows, then freezes them; it never kills for priority.
    PriorityRoom { prio: Priority },
    /// JOB is frozen here for memory: it goes on before a job of an equal or a lower priority starts.
    PausedFirst { job: JobId },
}

impl Reason {
    /// The reason, on a machine in MODE, as the hub's job store words a wait (`jobs why`).
    pub fn wait_reason(&self, mode: ceiling::Mode) -> crate::model::WaitReason {
        use crate::model::WaitReason;
        match self {
            Reason::Over {
                signal,
                pct,
                target,
            } => WaitReason::Over {
                what: signal.pressure_name(),
                value: *pct,
                target: *target,
                mode,
            },
            Reason::NoFit { need_mib, free_mib } => WaitReason::NoRoom {
                need_mib: *need_mib,
                free_mib: *free_mib,
            },
            Reason::OverCeiling {
                need_mib,
                used_mib,
                ceiling_mib,
            } => WaitReason::OverCeiling {
                need_mib: *need_mib,
                used_mib: *used_mib,
                ceiling_mib: *ceiling_mib,
            },
            Reason::Drain { head } => WaitReason::HeadProtection(head.clone()),
            Reason::Settle => WaitReason::Gap {
                secs: WINDOW_MS / 1000,
            },
            Reason::ModeChange | Reason::ContentionOom => WaitReason::Busy,
            Reason::PriorityRoom { prio } => WaitReason::PriorityRoom {
                prio: prio.number(),
            },
            Reason::PausedFirst { job } => WaitReason::PausedFirst(job.clone()),
        }
    }
}

/// The controller's state. Every state but `Fill` carries its reason.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    Fill,
    Hold(Reason),
    Slow {
        reason: Reason,
        windows: u32,
    },
    /// One window after a kill by the runner (a shed, or the one-job kill of a present machine).
    Shed {
        reason: Reason,
        job: JobId,
        windows: u32,
    },
    Freeze {
        reason: Reason,
        job: JobId,
        windows: u32,
    },
}

impl State {
    /// The reason that holds JOB off this machine in this state, if one does: every state but `Fill` holds a job by its
    /// reason, except the drain for JOB itself (a machine that drains for a head keeps the room for that head; the head
    /// is judged by the room, never held by its own reservation).
    pub fn holds(&self, job: &JobId) -> Option<Reason> {
        match self {
            State::Fill => None,
            State::Hold(Reason::Drain { head }) if head == job => None,
            State::Hold(reason)
            | State::Slow { reason, .. }
            | State::Shed { reason, .. }
            | State::Freeze { reason, .. } => Some(reason.clone()),
        }
    }
}

/// The controller's state: everything `step` keeps between events.
#[derive(Clone, Debug, PartialEq)]
pub struct Ctl {
    pub state: State,
    /// A job with no rows started: no other such start before this time (`SettleDone`).
    pub settle_until_ms: Option<u64>,
    /// Consecutive windows in which the others were not at a slow target (the design, 5.3.5): two undo the last slow.
    pub under_windows: u32,
    /// The armed re-read (5.3.8).
    pub reread_at_ms: Option<u64>,
    /// The jobs slowed, in the order they were slowed.
    pub slowed: Vec<JobId>,
    /// The jobserver token total: the free cores (5.3.4).
    pub tokens: u32,
    /// The jobs that were asked to end for critical memory and did not: none of them is asked again.
    pub unended: Vec<JobId>,
    /// The jobs whose last freeze the platform refused and whose cooldown for it still runs: a pause of one gives no memory
    /// now, so a shortage does not ask for it again. Not stored: a controller that starts again asks once more.
    pub refused: Vec<JobId>,
    /// The last frame sent: a frame goes out only when it differs.
    pub sent: Option<StateFrame>,
    /// The head that waits for room here, from the hub's last `job waiting` (`Event::Head`); not stored: after a restart
    /// the hub sends it again (the priority-room design, 7).
    pub room_head: Option<RoomHead>,
    /// The room the controller makes for that head; none: it makes none now.
    pub room: Option<RoomAct>,
    /// While a job is frozen for memory and the start rule lets a job in: the priority that a job must be over to start
    /// ([`StateFrame::above`]).
    pub above: Option<Priority>,
    /// The windows in a row in which the disk was at its freeze target with two or more jobs that run.
    pub disk_windows: u32,
    /// The disk work of each job in those windows: the sum of its MB/s of each.
    pub disk_work: std::collections::BTreeMap<JobId, f64>,
    /// What the window of this step was for the pause at a full disk; none: the step is no window. For the recording only
    /// (`disk_learn`): no rule reads it.
    pub disk_window: Option<DiskWindow>,
    /// The last look at a freeze for memory; none: no job is frozen for memory. Not stored: after a restart the look
    /// starts again.
    pub pause: Option<PauseLook>,
}

/// One window as the pause at a full disk judged it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskWindow {
    /// It counts: the disk was full, with two or more jobs that run.
    Full,
    /// It does not count, and the count starts again.
    Calm,
    /// A job was paused in it, so the rule did not look.
    Paused,
}

/// The controller's last look at a machine on which a job is frozen for memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PauseLook {
    /// Free for jobs then, MiB: while it rises the reclaim works, and no other job is acted on.
    pub free_mib: i64,
    /// The reclaim goes on until free for jobs is over the cache margin and its band.
    pub pushing: bool,
}

/// What the controller does for a head that waits for room: the head's priority and when it acted last (the next stage
/// waits one window). The jobs it slowed are `Ctl::slowed` (a room starts only in a state with none slowed, and a
/// pressure ends it): they are unslowed when the room is made or the head goes.
#[derive(Clone, Debug, PartialEq)]
pub struct RoomAct {
    pub prio: Priority,
    pub acted_ms: u64,
    /// The free for jobs when it acted, MiB: what a freeze truly freed is the rise from it (the user's choice A,
    /// 2026-12-21), never the frozen jobs' need on paper.
    pub free_mib: i64,
}

/// The head of the hub's queue that waits for room on this runner: its priority and its `mem_p95`, MiB (the hub's
/// `job waiting` frame).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomHead {
    pub prio: Priority,
    pub need_mib: u64,
}

impl RoomHead {
    /// Whether a head of this priority may take room from running jobs: only `urgent` (P1) and `gate` (P2) heads (the
    /// user, 2026-12-20).
    pub fn takes_room(&self) -> bool {
        self.prio >= Priority::P2
    }
}

/// A running job as the controller sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct Running {
    pub job: JobId,
    pub priority: Priority,
    /// Its `need` now (anon, without page cache), MiB.
    pub need_mib: u64,
    /// Its `memory.current`, MiB.
    pub current_mib: u64,
    /// Its slice's `memory.peak` so far, MiB: a job that already reached its estimate owes no more growth ([`owed`]).
    pub peak_mib: u64,
    pub est: KeyEstimate,
    pub elapsed_s: f64,
    /// How many times the controller acted on it.
    pub acted: u32,
    pub slowed: bool,
    pub frozen_since_ms: Option<u64>,
    /// The freeze was for a waiting head of this priority (a priority freeze); none: a freeze for pressure, or no freeze.
    pub frozen_for: Option<Priority>,
    pub tokens: u32,
    /// How many times it was frozen (its record's count, the one store: `serve` fills it from the job's record).
    pub freezes: u32,
    /// No new freeze of it before this time, ms (its record's, written by `serve` on [`Action::Cool`]); 0: none.
    pub cool_until_ms: u64,
    /// The pressure its freeze was for (its record's), so the thaw knows if it waits for memory or for the disk.
    pub frozen_signal: Option<Signal>,
    /// What it has in swap now, MiB (its slice's `memory.swap.current`).
    pub swap_mib: u64,
    /// The reclaim of its frozen memory.
    pub push: Push,
    /// It may use swap. A keyed job may not: a freeze of it for memory frees nothing.
    pub may_swap: bool,
    /// Its stage has a parser that reads rows: a test job, which waits longer in the rank than a build.
    pub test_job: bool,
    /// It has a cache in common, for writing, with another running job, which can wait for a lock that this one holds.
    pub shares_lock: bool,
    /// The user paused it: it stands still already, and only the user lets it go on.
    pub held: bool,
    /// The memory that a look measured for it, MiB; 0: none read it yet, or this platform measures no job.
    pub read_mib: u64,
}

impl Running {
    /// Its processes run: neither the controller nor the user holds them.
    pub fn runs(&self) -> bool {
        self.frozen_since_ms.is_none() && !self.held
    }

    /// The controller froze it for a pressure of the machine's memory (not of its disk, and not for a waiting job).
    pub fn paused_for_memory(&self) -> bool {
        self.frozen_since_ms.is_some() && self.frozen_for.is_none() && !self.paused_for_disk()
    }

    /// The controller froze it for the pressure of the machine's disk.
    pub fn paused_for_disk(&self) -> bool {
        self.frozen_since_ms.is_some()
            && self.frozen_for.is_none()
            && self.frozen_signal == Some(Signal::IoFullSystem)
    }
}

/// Where the reclaim of a frozen job's memory stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Push {
    /// A step may be ordered.
    #[default]
    Can,
    /// A step runs, or its effect is not read yet.
    Runs,
    /// The last step moved next to nothing: no more is ordered in this freeze.
    Dry,
}

/// The job the hub would give next, with its estimate and the memory it declares at least (its `mem.min`): the start
/// rule judges it by the one room formula with both, as the runner's admission does ([`admit_room`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Next {
    pub job: JobId,
    pub est: KeyEstimate,
    pub min_mib: u64,
}

/// The head of the hub's queue, which waited `head-wait`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Head {
    pub job: JobId,
    pub est: KeyEstimate,
    /// The hub chose this runner to drain for the head.
    pub drain_here: bool,
}

/// Everything `step` reads of the machine, from one look.
#[derive(Clone, Debug, PartialEq)]
pub struct Facts {
    pub now_ms: u64,
    pub role: MachineRole,
    pub mode: Mode,
    pub avail_mib: u64,
    pub floor_mib: u64,
    pub ceiling_mib: u64,
    pub user_need_mib: u64,
    /// The free swap (zram and swap files too); 0: the machine has none, or it is full.
    pub swap_free_mib: u64,
    pub cores: u32,
    pub pressure: Pressure,
    pub running: Vec<Running>,
    pub next: Option<Next>,
    pub head: Option<Head>,
    /// A job waits in the hub for this runner.
    pub waiting: bool,
    /// False: no pressure file can be read; the controller runs on the estimates alone (5.9).
    pub psi: bool,
}

/// What happened.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// A fresh pressure reading: a trigger event, or the bounded re-read.
    Window,
    JobEnded(JobId),
    Killed(JobId),
    Thawed(JobId),
    /// The platform refused the freeze of a job (`serve` undid its record): the job runs, and no state names it frozen.
    FreezeFailed(JobId),
    /// The platform refused the thaw of a job (`serve` kept its record frozen and told the hub nothing): it is frozen.
    ThawFailed(JobId),
    /// The slow of a job could not be done (its slice not found, or its limits not written): it is not slowed.
    SlowFailed(JobId),
    /// The lift of a job's slow could not be done: it is still slowed.
    UnslowFailed(JobId),
    /// A change of the work slice's `memory.events`.
    WorkEvents {
        oom_grew: bool,
    },
    SettleDone,
    ReRead,
    JobWaiting,
    /// The hub's head that waits for room here changed (`job waiting` with its priority and need; none: `no-job`, or a
    /// `job waiting` with no head).
    Head(Option<RoomHead>),
    Presence(Mode),
    Role(MachineRole),
    Settings,
}

/// What `serve` does next. Data only.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Ask the hub for a job that fits in FREE_FOR_JOBS_MIB.
    Pull {
        free_for_jobs_mib: i64,
    },
    ArmSettle {
        at_ms: u64,
    },
    ArmReRead {
        at_ms: u64,
    },
    DisarmReRead,
    /// `cpu.weight` of the job's slice to 1. Its memory gets no limit: the controller never sets one on a running job.
    Slow {
        job: JobId,
    },
    Unslow {
        job: JobId,
    },
    Shed {
        job: JobId,
    },
    /// JOB was asked to end for critical memory, window after window, and still runs: said once, then another may go.
    Unended {
        job: JobId,
    },
    Freeze {
        job: JobId,
        reclaim_mib: u64,
        /// A priority freeze: for a waiting head of this priority; none: a freeze for pressure.
        for_prio: Option<Priority>,
        /// A freeze for the disk: the disk work of the job then, MB/s; none: another freeze, or it was not measured.
        disk_mbs: Option<u64>,
    },
    /// The next step of the reclaim of frozen JOB's memory: MIB MiB to swap.
    Reclaim {
        job: JobId,
        mib: u64,
    },
    Thaw {
        job: JobId,
    },
    /// No new freeze of JOB before UNTIL_MS: `serve` writes it in the job's record (its one store), and the facts carry
    /// it back ([`Running::cool_until_ms`]).
    Cool {
        job: JobId,
        until_ms: u64,
    },
    KillPresent {
        job: JobId,
    },
    RunnerWeights {
        cpu: u32,
        io: u32,
    },
    Tokens {
        total: u32,
    },
    Send(StateFrame),
}

/// The terms of `free for jobs`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FreeTerms {
    pub avail_mib: u64,
    pub floor_mib: u64,
    pub reserve_mib: u64,
    pub owed_mib: u64,
}

/// What a runner tells the hub about its controller: a hint, sent on change only.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StateFrame {
    pub state: State,
    pub free_for_jobs_mib: i64,
    pub mode: Mode,
    pub role: MachineRole,
    pub ceiling_mib: u64,
    pub need_mib: u64,
    pub terms: FreeTerms,
    /// The machine's `cache-margin-mib`: the room a cache needs on top of a job's estimate, in the one room formula
    /// ([`fits`]).
    #[serde(default = "default_cache_margin")]
    pub cache_margin_mib: u64,
    /// While the runner drains for a head that does not fit: the backfill window ([`backfill_window`]); none: no job but
    /// the head may start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backfill: Option<Backfill>,
    /// While a job is frozen here for memory: only a job of a strictly higher priority than this one may start beside it;
    /// none: no job may, or none is frozen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub above: Option<Priority>,
    /// The swap that a freeze for memory may use here, MiB ([`pause_swap_mib`]): with enough of it a job counts with its
    /// usual need, not with its `mem_p95` ([`KeyEstimate::counted_mib`]). 0: this machine freezes no job for memory.
    #[serde(default)]
    pub pause_swap_mib: u64,
    /// What the runner would have for jobs with none of ours on it, from this look; none: a frame that says none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when_empty: Option<WhenEmpty>,
}

/// What a runner would have for jobs with none of ours on it: the hub reads it to know whether a job can ever start
/// there ([`crate::room`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhenEmpty {
    /// `free memory - floor - reserve + the memory that a look measured for each job there`, MiB.
    pub free_mib: i64,
    /// No job was there for a whole window.
    pub settled: bool,
}

/// The backfill window of a runner that drains for a head (the allocator design, 5.2; approved by the user 2026-12-21).
/// By the running jobs' wall estimates, the head's room exists in `before_s` seconds, and then `spare_mib` more than it
/// needs. A smaller job may start beside the held head when it ends before then (its `wall_p95 <= before_s`) or its room
/// is spare then (its estimate `<= spare_mib`), so it never delays the head.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Backfill {
    pub before_s: u64,
    pub spare_mib: u64,
}

/// The backfill window of the head with estimate HEAD on the machine of F, with FREE MiB free for jobs now: walk the
/// running jobs by the time they end by estimate (`wall_p95 − elapsed`; a job with no `wall_p95` never counts), adding
/// the room each gives back (its need and its owed growth), until the head fits ([`fits`]' need). None: the head does
/// not fit even when they all end, so no time bounds a backfill.
pub fn backfill_window(
    f: &Facts,
    s: &SizingSettings,
    head: &KeyEstimate,
    free: i64,
) -> Option<Backfill> {
    let k = Knobs::of(s);
    let e = est_mib(head, f);
    let need = (e + k.margin(e)) as i64;
    // each job's end by estimate and the room it gives back: its need and the owed growth it counts
    let mut ends: Vec<(f64, i64)> = f
        .running
        .iter()
        .filter_map(|r| {
            let w = r.est.wall_p95_s?;
            let owed = owed_of(r, f, k.owed_share);
            Some(((w - r.elapsed_s).max(0.0), (r.need_mib + owed) as i64))
        })
        .collect();
    ends.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut room = free;
    for (left_s, back) in ends {
        room += back;
        if room > need {
            return Some(Backfill {
                before_s: left_s.floor() as u64,
                spare_mib: (room - need - 1) as u64,
            });
        }
    }
    None
}

/// Whether a job with estimate EST may start beside the head a runner drains for, by that runner's FRAME: the frame
/// has a backfill window, the job has a memory and a wall estimate (a job with none never backfills), and it ends
/// before the head's room exists or its room is spare then. The room now is the one formula's, judged apart.
pub fn may_backfill(est: &KeyEstimate, frame: &StateFrame) -> bool {
    let mem = est.counted_mib(frame.pause_swap_mib);
    let (Some(b), Some(mem), Some(wall)) = (frame.backfill, mem, est.wall_p95_s) else {
        return false;
    };
    wall <= b.before_s as f64 || mem <= b.spare_mib
}

/// The reason FRAME's state holds JOB, of priority PRIO with estimate EST, off its machine: [`State::holds`], except that
/// a job that may backfill ([`may_backfill`]) is not held by the drain for another head, and a light job (not HEAVY) with a
/// memory estimate is not held by the disk's pressure on a machine no user sits at ([`StateFrame::lets_light`]). One with no
/// estimate is held: the settle that guards such a start runs in `fill` only. While a job is frozen for memory and the
/// start rule lets a job in ([`StateFrame::above`]), a job of a higher priority is not held, and any other waits for the
/// frozen one.
pub fn holds_for(
    frame: &StateFrame,
    job: &JobId,
    prio: Priority,
    est: &KeyEstimate,
    heavy: bool,
) -> Option<Reason> {
    if let (State::Freeze { job: paused, .. }, Some(above)) = (&frame.state, frame.above) {
        return (prio <= above).then(|| Reason::PausedFirst {
            job: paused.clone(),
        });
    }
    match frame.state.holds(job) {
        Some(Reason::Drain { .. }) if may_backfill(est, frame) => None,
        Some(_) if !heavy && est.mem_p95_mib.is_some() && frame.lets_light() => None,
        other => other,
    }
}

impl StateFrame {
    /// What the machine's jobs hold and can still take, MiB: the part of its ceiling that is used.
    pub fn used_mib(&self) -> u64 {
        self.need_mib + self.terms.owed_mib
    }

    /// What is left under the machine's ceiling for one more job, MiB; none: it told no ceiling (0).
    pub fn ceiling_left_mib(&self) -> Option<u64> {
        (self.ceiling_mib > 0).then(|| self.ceiling_mib.saturating_sub(self.used_mib()))
    }

    /// What counts here of NEED_MIB, a job's estimate and its cache margin. While no job holds or owes memory here, no
    /// job's end gives more room, so the need is at most what an empty machine admits ([`largest_admitted`]): a job whose
    /// need is over that starts alone and does not wait for ever (the desktop, 2026-12-27: one build of 27,650 MiB, and no
    /// build started for the night). An estimate over the ceiling itself is not cut: the job's cap here would end it.
    pub fn need_here(&self, need_mib: u64) -> u64 {
        let c = self.ceiling_mib;
        // the need of a job whose estimate is the whole ceiling
        let whole = c + c.div_ceil(10).max(self.cache_margin_mib);
        if c > 0 && self.used_mib() == 0 && need_mib <= whole {
            need_mib.min(largest_admitted(c, self.cache_margin_mib))
        } else {
            need_mib
        }
    }

    /// This frame for a machine that has a job which the frame does not count yet (admitted after the look that made it):
    /// the machine is not empty, so no need is cut ([`StateFrame::need_here`]).
    pub fn beside_a_job(&self) -> StateFrame {
        StateFrame {
            need_mib: self.need_mib.max(1),
            ..self.clone()
        }
    }

    /// Whether the runner that said this frame holds, slows, sheds or freezes for a pressure over its target.
    pub fn over_target(&self) -> bool {
        match &self.state {
            State::Fill => false,
            State::Hold(reason)
            | State::Slow { reason, .. }
            | State::Shed { reason, .. }
            | State::Freeze { reason, .. } => matches!(reason, Reason::Over { .. }),
        }
    }

    /// Whether the runner that said this frame may pull a job: in `fill`, while it drains with a backfill window, while a
    /// job is frozen for memory and a more important one may start beside it, or while the disk's pressure holds it and
    /// lets light jobs in. The runner's pull and the hub's standing pull read this one rule; which job a pull gets is
    /// [`holds_for`]'s.
    pub fn takes_pulls(&self) -> bool {
        match &self.state {
            State::Fill => true,
            State::Hold(Reason::Drain { .. }) => self.backfill.is_some(),
            State::Freeze { .. } => self.above.is_some() || self.lets_light(),
            _ => self.lets_light(),
        }
    }

    /// Whether the state is a hold or a freeze for the disk's pressure on an away or dedicated machine: a light job (a
    /// formatter, a check of a file) adds no load that such a state is for (desktop, 2026-12-22: a `fmt` waited for "io
    /// pressure"). A present user is protected from its reads too.
    fn lets_light(&self) -> bool {
        let (State::Hold(reason) | State::Freeze { reason, .. }) = &self.state else {
            return false;
        };
        self.mode == Mode::Away
            && matches!(
                reason,
                Reason::Over {
                    signal: Signal::IoFullSystem,
                    ..
                }
            )
    }
}

/// The default `cache-margin-mib` of a frame that does not carry one.
fn default_cache_margin() -> u64 {
    1024
}

/// The controller's knobs of the sizing settings (`near-end`, `owed-share`, `freeze-max`, `cache-margin-mib`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Knobs {
    pub near_end: f64,
    pub owed_share: f64,
    pub freeze_max_s: u64,
    pub cache_margin_mib: u64,
}

impl Knobs {
    pub(crate) fn of(s: &SizingSettings) -> Knobs {
        Knobs {
            near_end: s.near_end,
            owed_share: s.owed_share,
            freeze_max_s: s.freeze_max_s,
            cache_margin_mib: s.cache_margin_mib,
        }
    }

    /// The room a cache needs on top of an estimate of MEM_P95_MIB: `max(cache-margin-mib, ceil(mem_p95 / 10))`.
    pub(crate) fn margin(&self, mem_p95_mib: u64) -> u64 {
        mem_p95_mib.div_ceil(10).max(self.cache_margin_mib)
    }
}

/// The room a cache needs on top of a job's estimate with the default settings: `max(1024, ceil(mem_p95 / 10))` (the
/// hub's placement hint, [`fits`]; the controller reads `cache-margin-mib`).
pub fn cache_margin(mem_p95_mib: u64) -> u64 {
    mem_p95_mib.div_ceil(10).max(1024)
}

/// The mode the controller works in: a dedicated machine is always away.
pub(crate) fn mode_of(f: &Facts) -> Mode {
    if f.role == MachineRole::Dedicated {
        Mode::Away
    } else {
        f.mode
    }
}

/// The swap that a freeze for memory may use on the machine of F, MiB. 0 where no job is frozen for memory before one is
/// shed: a machine with no swap or no pressure file, and one with a user at it (the user's room comes first there, so its
/// starts keep the careful figure).
pub fn pause_swap_mib(f: &Facts) -> u64 {
    if f.psi && mode_of(f) == Mode::Away {
        f.swap_free_mib
    } else {
        0
    }
}

/// What a job with estimate EST takes on this machine: the figure that counts here ([`KeyEstimate::counted_mib`]); with no
/// rows, `cache_margin(0)` away and on a dedicated machine, `ceiling / 2` present.
pub fn est_mib(est: &KeyEstimate, f: &Facts) -> u64 {
    est_in(est, mode_of(f), f.ceiling_mib, pause_swap_mib(f))
}

/// [`est_mib`] for a machine in MODE with CEILING_MIB, where a freeze may use PAUSE_SWAP_MIB.
fn est_in(est: &KeyEstimate, mode: Mode, ceiling_mib: u64, pause_swap_mib: u64) -> u64 {
    match est.counted_mib(pause_swap_mib) {
        Some(m) => m,
        None if mode == Mode::Present => ceiling_mib / 2,
        None => cache_margin(0),
    }
}

/// What a start asks for with the estimate EST_MIB: the estimate and its cache margin, `max(CACHE_MARGIN_MIB, 10 %)`. The room
/// formula ([`fits`]) admits a job with it, and a pause asks by it whether a job took more than it was given (`rank::to_pause`).
fn start_need(est_mib: u64, cache_margin_mib: u64) -> u64 {
    est_mib + est_mib.div_ceil(10).max(cache_margin_mib)
}

/// What a job takes of a runner: its estimate and what its start asks for (the estimate with its cache margin).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Claim {
    pub est_mib: u64,
    pub need_mib: u64,
}

/// The [`Claim`] of a job with estimate EST, which declares at least MIN_MIB, on the runner that said FRAME.
pub fn claim(est: &KeyEstimate, min_mib: u64, frame: &StateFrame) -> Claim {
    let mode = if frame.role == MachineRole::Dedicated {
        Mode::Away
    } else {
        frame.mode
    };
    let e = est_in(est, mode, frame.ceiling_mib, frame.pause_swap_mib).max(min_mib);
    Claim {
        est_mib: e,
        need_mib: start_need(e, frame.cache_margin_mib),
    }
}

/// The one room formula (the manager's call, 2026-12-20): whether a job with estimate EST, which declares at least
/// MIN_MIB, fits a runner whose controller said FRAME, when FREE_MIB MiB are free for jobs: the memory terms of the start
/// rule (5.3.3, rules 2 and 3 and the ceiling). The controller's start rule, the runner's admission ([`admit_room`]) and
/// the hub's answer to a pull read this one function. A frame with no ceiling (0: none told yet) checks no ceiling. On a
/// machine where no job holds memory the need counts up to what an empty machine admits ([`StateFrame::need_here`]);
/// MIN_MIB always counts whole. Err: what stops it: the memory (`NoRoom`, with the job's need and its cache margin), or,
/// where the memory is free, the ceiling alone (`OverCeiling`).
pub fn fits(
    est: &KeyEstimate,
    min_mib: u64,
    frame: &StateFrame,
    free_mib: i64,
) -> Result<(), crate::model::WaitReason> {
    use crate::model::WaitReason;
    let mode = if frame.role == MachineRole::Dedicated {
        Mode::Away
    } else {
        frame.mode
    };
    let e = est_in(est, mode, frame.ceiling_mib, frame.pause_swap_mib).max(min_mib);
    let need = frame
        .need_here(start_need(e, frame.cache_margin_mib))
        .max(min_mib);
    if free_mib <= need as i64 {
        return Err(WaitReason::NoRoom {
            need_mib: need,
            free_mib,
        });
    }
    if frame.ceiling_mib > 0 && frame.used_mib() + e > frame.ceiling_mib {
        return Err(WaitReason::OverCeiling {
            need_mib: e,
            used_mib: frame.used_mib(),
            ceiling_mib: frame.ceiling_mib,
        });
    }
    Ok(())
}

/// The largest estimate that [`fits`] admits on an empty machine with CEILING_MIB and the cache margin MARGIN_MIB: what
/// an `oom` re-run's estimate is cut to, so a job that used one machine's whole cap still starts on the next.
pub fn largest_admitted(ceiling_mib: u64, margin_mib: u64) -> u64 {
    let room = ceiling_mib.saturating_sub(1);
    (room.saturating_mul(10) / 11).min(room.saturating_sub(margin_mib))
}

/// The one room check of a runner's admission: whether a job with estimate EST, which declares at least MIN_MIB, fits
/// the room that the controller's last state FRAME says (`free for jobs` and the ceiling). The runner's admission, the
/// controller's start rule and the hub's placement hint read this one formula, so they never disagree (the manager's
/// call, 2026-12-20: one room formula, owned by forseti). Err: the job waits for room, with the reason of [`fits`].
pub fn admit_room(
    est: &KeyEstimate,
    min_mib: u64,
    frame: &StateFrame,
) -> Result<(), crate::model::WaitReason> {
    fits(est, min_mib, frame, frame.free_for_jobs_mib)
}

/// What the running jobs can still take: `owed-share × Σ` their growth ([`growth_of`]), and the memory that a job which
/// was frozen has in swap and reads back ([`back_of`]). A job that already reached its estimate (its slice's
/// `memory.peak`) owes no growth, also while its need between two steps is near zero.
pub fn owed(f: &Facts, s: &SizingSettings) -> u64 {
    let k = Knobs::of(s);
    let grow: u64 = f.running.iter().map(|r| growth_of(r, f)).sum();
    let back: u64 = f.running.iter().map(back_of).sum();
    (grow as f64 * k.owed_share) as u64 + back
}

/// The growth running job R can have while it runs: up to the figure that counts here ([`est_mib`]); up to its
/// `mem_p95` when it is over that figure already, or when it was frozen before (it is one of the large runs, and no start
/// may take its room again). 0 once it is older than its `wall_p95`.
fn growth_left(r: &Running, f: &Facts) -> u64 {
    if r.est.wall_p95_s.is_some_and(|w| r.elapsed_s >= w) {
        return 0;
    }
    let seen = r.need_mib.max(r.peak_mib);
    let counted = est_mib(&r.est, f);
    let top = if seen > counted || r.freezes > 0 {
        r.est.mem_p95_mib.unwrap_or(counted)
    } else {
        counted
    };
    top.saturating_sub(seen)
}

/// The growth R owes now: none while it is frozen for a pressure of the machine (it cannot grow, and its thaw asks for
/// its growth again).
fn growth_of(r: &Running, f: &Facts) -> u64 {
    if r.frozen_since_ms.is_some() && r.frozen_for.is_none() {
        return 0;
    }
    growth_left(r, f)
}

/// What R reads back from swap after a freeze, MiB.
fn back_of(r: &Running) -> u64 {
    if r.frozen_since_ms.is_none() && r.freezes > 0 {
        r.swap_mib
    } else {
        0
    }
}

/// R's part of [`owed`], with OWED_SHARE.
fn owed_of(r: &Running, f: &Facts, owed_share: f64) -> u64 {
    (growth_of(r, f) as f64 * owed_share) as u64 + back_of(r)
}

/// `avail − floor − reserve(role, mode) − owed`, with its terms. On a dedicated machine the floor term is 0: the start
/// rule's cache margin is its one margin (M6 of the 2026-12-21 utilization audit, the manager's call; the floor and the
/// cache margin held a fitting job twice).
pub fn free_for_jobs(f: &Facts, s: &SizingSettings) -> (i64, FreeTerms) {
    let reserve = ceiling::reserve(f.role, mode_of(f), f.user_need_mib, s).mib;
    let terms = FreeTerms {
        avail_mib: f.avail_mib,
        floor_mib: if f.role == MachineRole::Dedicated {
            0
        } else {
            f.floor_mib
        },
        reserve_mib: reserve,
        owed_mib: owed(f, s),
    };
    let free = f.avail_mib as i64
        - terms.floor_mib as i64
        - terms.reserve_mib as i64
        - terms.owed_mib as i64;
    (free, terms)
}

impl Ctl {
    /// The controller after a start of `serve`: it holds one window, and takes the slowed and frozen jobs from F.
    pub fn start(f: &Facts) -> Ctl {
        let slowed: Vec<JobId> = f
            .running
            .iter()
            .filter(|r| r.slowed)
            .map(|r| r.job.clone())
            .collect();
        let frozen: Vec<&Running> = f
            .running
            .iter()
            .filter(|r| r.frozen_since_ms.is_some())
            .collect();
        let reason = Reason::ModeChange;
        let state = if let Some(j) = frozen.first() {
            State::Freeze {
                reason,
                job: j.job.clone(),
                windows: 0,
            }
        } else if !slowed.is_empty() {
            State::Slow { reason, windows: 0 }
        } else {
            State::Hold(reason)
        };
        // a job's freeze count and cooldown are its record's (`Running::freezes`, `cool_until_ms`): nothing to rebuild
        Ctl {
            state,
            settle_until_ms: None,
            under_windows: 0,
            reread_at_ms: None,
            slowed,
            tokens: f.cores,
            unended: vec![],
            refused: vec![],
            sent: None,
            room_head: None,
            room: None,
            above: None,
            disk_windows: 0,
            disk_work: Default::default(),
            disk_window: None,
            pause: None,
        }
    }
}

pub use step::step;
