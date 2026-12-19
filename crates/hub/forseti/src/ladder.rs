//! The memory ladder, one actor's step (design §5.5, §6.3): the level state that applies at once (stop admitting, shrink
//! the pool) and at most one step that frees memory (a pause, an eviction or, on a workstation, a kill), after which the
//! ladder waits for the step to show. Pure: `serve` and `LocalRunner` carry out what [`step`] returns.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::model::{JobId, Limits, MachineRole, MachineState, RunningJob};
use crate::safety::{Action, Level};
use crate::sizing::SizingSettings;
use crate::trigger::{Bar, Signal, Window};

/// One PSI reading in three windows, percent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Psi3 {
    pub avg10: f64,
    pub avg60: f64,
    pub avg300: f64,
}

/// What the ladder reads beyond the machine's own state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Signals {
    /// The system's memory PSI `some`.
    pub some: Psi3,
    /// Our slice's memory PSI `full`.
    pub full: Psi3,
    /// The user's apps' memory PSI `some` (a workstation).
    pub app_some: Option<Psi3>,
    /// How fast `MemAvailable` fell over the last 3 s, MiB per second (negative: it rose).
    pub fall_mib_s: f64,
    /// The level the platform's own memory-pressure event gives (a Mac's), when it has one: a memory fact, held for no
    /// time.
    pub platform: Option<Level>,
    /// How long our slice has used more than its `MemoryHigh`, seconds: past [`crate::safety::OVER_HIGH_FOR_S`] it asks
    /// for pressure like `psi-full`.
    pub over_high_s: Option<u64>,
}

/// A running job as the ladder weighs it.
#[derive(Clone, Debug, PartialEq)]
pub struct LadderJob {
    pub job: RunningJob,
    /// What its memory grew by in the last window, MiB.
    pub grew_mib: u64,
    /// How often the ladder evicted it before.
    pub evictions: u32,
    pub paused: bool,
    /// The user's `jobs pause` froze it (not the ladder): its memory is not the ladder's to take below the last level.
    pub user_paused: bool,
}

/// What the ladder did last, and until when it waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Step {
    Pause,
    Evict,
    Kill,
    /// A `serve` that started again: a PSI trigger waits one settle.
    Restart,
}

/// The ladder of one machine.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ladder {
    /// The last step, when it was done, and how long it settles, seconds.
    pub settling: Option<(Step, u64, u64)>,
    /// Since when each signal's bar holds.
    pub above: BTreeMap<Signal, u64>,
}

impl Ladder {
    /// The state of a `serve` that starts at NOW: it settles once, so a PSI trigger waits.
    pub fn restart(now: u64, settle_s: u64) -> Ladder {
        Ladder {
            settling: Some((Step::Restart, now, settle_s)),
            above: BTreeMap::new(),
        }
    }
}

/// Why a step was taken, for the log and `jobs why`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum LadderWhy {
    /// A long build paused: it grew most in the last window.
    Grew { mib: u64 },
    /// An eviction: the job is above its reservation by `over_mib`.
    AboveReserve { over_mib: u64 },
    /// An eviction by priority, growth or age; it frees `frees_mib`.
    Order { frees_mib: u64 },
    /// Another program's memory is short, and no job of ours is above its reservation: the job is frozen, never evicted.
    /// The numbers are the machine's now: what it has available, the floor it keeps, what our jobs use and what the rest
    /// of the machine uses.
    ExternalLoad {
        available_mib: u64,
        floor_mib: u64,
        ours_mib: u64,
        others_mib: u64,
    },
}

/// The signal that set a step's level, with the numbers it read, so the log, `jobs why` and the `evicted` event name
/// the cause and never the level alone.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CauseDetail {
    pub signal: Signal,
    /// `MemAvailable`, MiB.
    pub available_mib: u64,
    /// The memory the machine keeps (the floor, and a workstation's reserve for the user), MiB.
    pub floor_mib: u64,
    /// How fast `MemAvailable` fell over the last 3 s, MiB per second.
    pub fall_mib_s: f64,
    /// The wait after a step for this signal, seconds.
    pub settle_s: u64,
    /// The memory PSI reading the signal read, percent (`some` for the system, `full` for our slice).
    pub psi: f64,
}

impl CauseDetail {
    /// The cause as one line: the signal and its numbers.
    pub fn text(&self) -> String {
        format!(
            "{} (available {} MiB, floor {} MiB, fall {:.0} MiB/s, memory pressure {:.1} %, settle {} s)",
            self.signal.name(),
            self.available_mib,
            self.floor_mib,
            self.fall_mib_s,
            self.psi,
            self.settle_s
        )
    }
}

/// What our jobs use, and what the rest of the machine uses, MiB: `(ours, others)`. Ours is the sum of the running
/// jobs' used memory (never the page cache); the others' is the machine's total less what is available less ours.
pub fn split_load(m: &MachineState) -> (u64, u64) {
    let ours: u64 = m.running.iter().map(|j| j.current_mib).sum();
    let others = m
        .mem_total_mib
        .saturating_sub(m.mem_available_mib)
        .saturating_sub(ours);
    (ours, others)
}

/// A job a ladder froze for another program's load, and the memory it needs to run: its reservation, MiB.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frozen {
    pub job: JobId,
    pub reserve_mib: u64,
}

/// Where each frozen job may go on: the first of RUNNERS (name, memory free for jobs, MiB) that has room for its
/// reservation, in the order given; a runner's room is taken by the jobs sent to it. A job no runner has room for stays.
pub fn moves(frozen: &[Frozen], runners: &[(String, u64)]) -> Vec<(JobId, String)> {
    let mut room: Vec<(&str, u64)> = runners
        .iter()
        .map(|(n, free)| (n.as_str(), *free))
        .collect();
    let mut out = vec![];
    for f in frozen {
        if let Some(r) = room.iter_mut().find(|(_, free)| *free >= f.reserve_mib) {
            r.1 -= f.reserve_mib;
            out.push((f.job.clone(), r.0.to_string()));
        }
    }
    out
}

/// What one tick decides.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StepOut {
    pub level: Level,
    /// The signal that set the level.
    pub cause: Option<Signal>,
    /// Level state, applied at once: stop admitting (tight and above) and shrink the pool (pressure and above).
    pub stop_admitting: bool,
    pub shrink_pool: bool,
    /// At most one step: the action and its reason.
    pub act: Option<(Action, LadderWhy)>,
    /// The signal that set the level, with the numbers it read; none at normal.
    pub detail: Option<CauseDetail>,
}

/// The inputs of a tick.
pub struct LadderIn<'a> {
    pub m: &'a MachineState,
    pub limits: &'a Limits,
    pub s: &'a SizingSettings,
    pub signals: Signals,
    pub jobs: &'a [LadderJob],
    pub now: u64,
}

/// The memory above the floor (`base`) under which the machine is short: where `MemAvailable` itself turns tight.
pub const TIGHT_HEADROOM_MIB: u64 = 2048;

/// The memory above the floor under which a fall of the available memory counts as a fall: twice the tight headroom.
/// Above it the machine has room for the fall, and only memory pressure confirms it.
pub const FALL_HEADROOM_MIB: u64 = 2 * TIGHT_HEADROOM_MIB;

/// A trigger's reading in WINDOW.
fn reading(p: &Psi3, w: Window) -> f64 {
    match w {
        Window::Avg10 => p.avg10,
        Window::Avg60 => p.avg60,
        Window::Avg300 => p.avg300,
    }
}

/// The level each signal asks for now, before its hold time. `base` is the memory the machine keeps (the floor, and a
/// workstation's reserve for the user).
fn asked(sig: Signal, i: &LadderIn, workstation: bool, base: u64) -> Level {
    let t = i.s.triggers.get(sig);
    let Some(cap) = t.up_to else {
        return Level::Normal;
    };
    let avail = i.m.mem_available_mib;
    let natural = match sig {
        Signal::MemAvailable => {
            if avail < base {
                Level::Danger
            } else if !workstation && avail < base + 1024 {
                Level::Pressure
            } else if avail < base + TIGHT_HEADROOM_MIB {
                Level::Tight
            } else {
                Level::Normal
            }
        }
        Signal::MemFall => {
            let ahead = (i.signals.fall_mib_s.max(0.0) * i.s.settle_s as f64) as u64;
            // a projection alone is no fact: the fall counts when the memory is short already, or the machine stalls on
            // memory (the system's `some` over its admission bar). 24 GB available with a fast fall asks no danger.
            let short = avail < base + FALL_HEADROOM_MIB;
            let stalled = i.m.psi.mem_some10.max(i.signals.some.avg10) > i.limits.psi.mem_some10;
            if i.signals.fall_mib_s > 0.0
                && avail.saturating_sub(ahead) <= base
                && (short || stalled)
            {
                Level::Danger
            } else {
                Level::Normal
            }
        }
        Signal::PsiFull => {
            let bar = match t.bar {
                Bar::Percent(p) => p,
                _ => crate::safety::OURS_FULL_LIMIT,
            };
            let over_high = i
                .signals
                .over_high_s
                .is_some_and(|s| s >= crate::safety::OVER_HIGH_FOR_S);
            if over_high || reading(&i.signals.full, t.window) > bar {
                Level::Pressure
            } else {
                Level::Normal
            }
        }
        Signal::PsiSome => {
            let (bar, level) = match t.bar {
                Bar::Percent(p) => (p, Level::Pressure),
                _ => (i.limits.psi.mem_some10, Level::Tight),
            };
            let mut p = i.signals.some;
            p.avg10 = p.avg10.max(i.m.psi.mem_some10);
            if reading(&p, t.window) > bar {
                level
            } else {
                Level::Normal
            }
        }
        Signal::AppPsi => {
            let mut p = i.signals.app_some.unwrap_or_default();
            p.avg10 = p.avg10.max(i.m.psi.app_mem_some10.unwrap_or(0.0));
            let (bar, level) = match t.bar {
                Bar::Percent(b) => (b, Level::Danger),
                _ => (5.0, Level::Danger),
            };
            let tight_bar = i.limits.psi.app_mem_some10.unwrap_or(f64::INFINITY);
            let v = reading(&p, t.window);
            if v > bar {
                level
            } else if matches!(t.bar, Bar::Builtin) && v > tight_bar {
                Level::Tight
            } else {
                Level::Normal
            }
        }
    };
    natural.min(cap)
}

/// The wait after a step taken for CAUSE, seconds.
fn settle_for(cause: Option<Signal>, i: &LadderIn, workstation: bool) -> u64 {
    let Some(sig) = cause else {
        return i.s.settle_s;
    };
    if let Some(own) = i.s.triggers.get(sig).settle_s {
        return own;
    }
    if sig.is_fact() {
        // a workstation waits as long as it did between its kills
        if workstation {
            i.s.danger_settle_s.max(crate::safety::KILL_EVERY_S)
        } else {
            i.s.danger_settle_s
        }
    } else {
        i.s.settle_s
    }
}

/// Whether a job frozen since SINCE may go on at NOW: the settle (SETTLE_S, `danger-settle`) has passed since it was frozen
/// and the machine is calm, which is AVAILABLE_MIB above the floor FLOOR_MIB by [`TIGHT_HEADROOM_MIB`]. Pure: the job
/// store's writer asks it on the runner's `ready`, the one wake source (a calm is no event, so a one-shot settle deadline
/// is what bounds it; the next `ready` after it is the look).
pub fn thaw_due(since: u64, now: u64, settle_s: u64, available_mib: u64, floor_mib: u64) -> bool {
    now >= since.saturating_add(settle_s)
        && available_mib >= floor_mib.saturating_add(TIGHT_HEADROOM_MIB)
}

/// One tick of the ladder: the new state and what to do.
pub fn step(state: &Ladder, i: &LadderIn) -> (Ladder, StepOut) {
    let workstation = i.m.role == MachineRole::Shared;
    let base = if workstation {
        i.limits.reserve_user_mib + i.limits.floor_mib
    } else {
        i.limits.floor_mib
    };
    let now = i.now;
    let mut next = state.clone();
    // each signal's level, held for its `for` before it may reach pressure
    let mut level = Level::Normal;
    let mut cause = None;
    for sig in Signal::ALL {
        let want = asked(sig, i, workstation, base);
        if want == Level::Normal {
            next.above.remove(&sig);
            continue;
        }
        let since = *next.above.entry(sig).or_insert(now);
        let held = now.saturating_sub(since) >= i.s.triggers.get(sig).for_s;
        let got = if want >= Level::Pressure && !held {
            Level::Tight
        } else {
            want
        };
        if got > level {
            level = got;
            cause = Some(sig);
        }
    }
    if let Some(p) = i.signals.platform
        && p > level
    {
        level = p;
        cause = Some(Signal::MemAvailable);
    }
    let acts = level >= Level::Pressure;
    if let Some((_, since, wait)) = next.settling
        && !acts
        && now >= since.saturating_add(wait)
    {
        next.settling = None;
    }
    // a stop needs the pressure AND a memory that is short: with `MemAvailable` above the floor's headroom
    // ([`TIGHT_HEADROOM_MIB`] over `base`, where the fact itself turns tight) pressure alone never stops admissions
    // (proof run 10j2: one job's stalls read as 89 % on a machine with 25 GB available and stopped every offer); it may
    // still order a victim at pressure and above, below
    let short = i.m.mem_available_mib < base + TIGHT_HEADROOM_MIB;
    let mut out = StepOut {
        level,
        cause,
        stop_admitting: level >= Level::Tight && short,
        shrink_pool: level >= Level::Pressure,
        act: None,
        detail: cause.map(|signal| CauseDetail {
            signal,
            available_mib: i.m.mem_available_mib,
            floor_mib: base,
            fall_mib_s: i.signals.fall_mib_s,
            settle_s: settle_for(cause, i, workstation),
            psi: match signal {
                Signal::PsiFull => i.signals.full.avg10,
                Signal::AppPsi => i
                    .signals
                    .app_some
                    .map_or(0.0, |p| p.avg10)
                    .max(i.m.psi.app_mem_some10.unwrap_or(0.0)),
                _ => i.signals.some.avg10.max(i.m.psi.mem_some10),
            },
        }),
    };
    if !acts {
        return (next, out);
    }
    let settled = match next.settling {
        None => true,
        Some((Step::Restart, since, wait)) => {
            now >= since.saturating_add(wait)
                || (level == Level::Danger && cause.is_some_and(Signal::is_fact))
        }
        Some((_, since, wait)) => now >= since.saturating_add(wait),
    };
    if !settled {
        return (next, out);
    }
    let last_was_pause = matches!(next.settling, Some((Step::Pause, _, _)));
    let wait = settle_for(cause, i, workstation);
    let pausable = i
        .jobs
        .iter()
        .filter(|j| j.job.long_build && !j.paused)
        .max_by(|a, b| {
            a.grew_mib
                .cmp(&b.grew_mib)
                .then(a.job.started.cmp(&b.job.started))
                .then(a.job.id.cmp(&b.job.id))
        });
    if !workstation
        && level == Level::Pressure
        && !last_was_pause
        && let Some(j) = pausable
    {
        next.settling = Some((Step::Pause, now, wait));
        out.act = Some((
            Action::Pause(j.job.id.clone()),
            LadderWhy::Grew { mib: j.grew_mib },
        ));
        return (next, out);
    }
    let deficit = (base + 1024)
        .saturating_sub(i.m.mem_available_mib)
        .max(1024);
    // others' load never evicts or kills a job within its reservation (design §5.5), on a dedicated machine and on a
    // workstation alike (the user, 2026-12-14: on a desktop the user uses, our jobs give way): only a job above its
    // reservation is a victim. With none above it, the memory is short for another program's sake: the largest job is
    // frozen (it stays, and its time box keeps running) and the machine says whose load it is. The kernel's OOM, with
    // our jobs as its first choice, is the last resort.
    let above: Vec<LadderJob> = i
        .jobs
        .iter()
        // a user's pause is no victim below the last level; at it (the kernel's OOM is near) it is, as any job above its reservation
        .filter(|j| {
            j.job.current_mib > j.job.reserve_mib && (!j.user_paused || level >= Level::Danger)
        })
        .cloned()
        .collect();
    if above.is_empty() {
        let frozen = i.jobs.iter().filter(|j| !j.paused).max_by(|a, b| {
            a.job
                .current_mib
                .cmp(&b.job.current_mib)
                .then(b.job.id.cmp(&a.job.id))
        });
        if let Some(j) = frozen {
            let (ours_mib, others_mib) = split_load(i.m);
            next.settling = Some((Step::Pause, now, wait));
            out.act = Some((
                Action::Pause(j.job.id.clone()),
                LadderWhy::ExternalLoad {
                    available_mib: i.m.mem_available_mib,
                    floor_mib: base,
                    ours_mib,
                    others_mib,
                },
            ));
        }
        return (next, out);
    }
    if let Some(id) = victim(&above, deficit, i.s, now) {
        let j = i.jobs.iter().find(|j| j.job.id == id);
        let over = j.map_or(0, |j| j.job.current_mib.saturating_sub(j.job.reserve_mib));
        let frees = j.map_or(0, |j| j.job.current_mib);
        let (action, step) = if workstation {
            (Action::Kill(id), Step::Kill)
        } else {
            (Action::Evict(id), Step::Evict)
        };
        next.settling = Some((step, now, wait));
        let why = if over > 0 {
            LadderWhy::AboveReserve { over_mib: over }
        } else {
            LadderWhy::Order { frees_mib: frees }
        };
        out.act = Some((action, why));
    }
    (next, out)
}

/// The victim of an eviction at DEFICIT_MIB, by the order of the design (§5.5): jobs that free enough (a quarter of
/// the deficit), then above their reservation (the most over first), lowest priority, largest growth, not evicted
/// before, least wall time, newest start, larger id.
pub fn victim(jobs: &[LadderJob], deficit_mib: u64, s: &SizingSettings, now: u64) -> Option<JobId> {
    let want = deficit_mib * s.free_share_pct / 100;
    let big: Vec<&LadderJob> = jobs.iter().filter(|j| j.job.current_mib >= want).collect();
    let pool: Vec<&LadderJob> = if big.is_empty() {
        jobs.iter().collect()
    } else {
        big
    };
    let over = |j: &LadderJob| j.job.current_mib.saturating_sub(j.job.reserve_mib);
    pool.into_iter()
        .min_by(|a, b| {
            over(b)
                .cmp(&over(a))
                .then(a.job.priority.cmp(&b.job.priority))
                .then(b.grew_mib.cmp(&a.grew_mib))
                .then(a.evictions.cmp(&b.evictions))
                .then(
                    now.saturating_sub(a.job.started)
                        .cmp(&now.saturating_sub(b.job.started)),
                )
                .then(b.job.started.cmp(&a.job.started))
                .then(b.job.id.cmp(&a.job.id))
        })
        .map(|j| j.job.id.clone())
}

#[cfg(test)]
mod load_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Priority;
    use crate::testkit::{machine, running};

    fn level_at(role: MachineRole, avail: u64, some: f64, app: Option<f64>) -> Level {
        let lim = Limits::for_role(role, 32768, 16);
        let mut m = machine(role);
        m.mem_available_mib = avail;
        m.psi.mem_some10 = some;
        m.psi.app_mem_some10 = app;
        let s = SizingSettings::default();
        let i = LadderIn {
            m: &m,
            limits: &lim,
            s: &s,
            signals: Signals::default(),
            jobs: &[],
            now: 1000,
        };
        step(&Ladder::default(), &i).1.level
    }

    /// [D] pure: each memory threshold ± 1 (floor 2048). A fact that may evict is held for its `for` first, so the
    /// first reading of pressure shows as tight.
    #[test]
    fn the_levels_follow_the_memory_facts() {
        let d = MachineRole::Dedicated;
        assert_eq!(level_at(d, 2048 + 2048, 0.0, None), Level::Normal);
        assert_eq!(level_at(d, 2048 + 2047, 0.0, None), Level::Tight);
        assert_eq!(level_at(d, 2048 + 1024, 0.0, None), Level::Tight);
        assert_eq!(
            level_at(d, 2048 + 1023, 0.0, None),
            Level::Tight,
            "held for 1 s first"
        );
        assert_eq!(level_at(d, 20_000, 10.0, None), Level::Normal);
        assert_eq!(level_at(d, 20_000, 11.0, None), Level::Tight);
        assert_eq!(
            level_at(d, 20_000, 90.0, None),
            Level::Tight,
            "PSI some stops at tight"
        );
        let w = MachineRole::Shared;
        let base = 4096 + 1536;
        assert_eq!(level_at(w, base + 2048, 0.0, Some(0.0)), Level::Normal);
        assert_eq!(level_at(w, base + 2047, 0.0, Some(0.0)), Level::Tight);
        assert_eq!(level_at(w, 20_000, 2.5, Some(0.0)), Level::Tight);
        assert_eq!(level_at(w, 20_000, 0.0, Some(2.0)), Level::Normal);
        assert_eq!(level_at(w, 20_000, 0.0, Some(2.5)), Level::Tight);
    }

    /// [D] pure (proof run 10j2: one job of ours stalled on its limit, the system's memory `some` read 89 % with 25 GB
    /// available, and every offer was refused) A stop of admissions needs the pressure AND a short memory: high pressure
    /// with plenty of `MemAvailable` leaves the level tight but does not stop; the same pressure with the memory short
    /// does, and so does a short memory alone. At pressure and above, the ladder still acts on the pressure.
    #[test]
    fn pressure_alone_never_stops_admissions_but_pressure_with_short_memory_does() {
        let lim = Limits::for_role(MachineRole::Dedicated, 32768, 16);
        let s = SizingSettings::default();
        let stop = |avail: u64, some: f64| {
            let mut m = machine(MachineRole::Dedicated);
            m.mem_available_mib = avail;
            m.psi.mem_some10 = some;
            let i = LadderIn {
                m: &m,
                limits: &lim,
                s: &s,
                signals: Signals::default(),
                jobs: &[],
                now: 1000,
            };
            let out = step(&Ladder::default(), &i).1;
            (out.level, out.stop_admitting)
        };
        // floor 2048: the memory is short under 2048 + 2048
        assert_eq!(
            stop(20_000, 90.0),
            (Level::Tight, false),
            "plenty of memory"
        );
        assert_eq!(stop(4095, 90.0), (Level::Tight, true), "short");
        assert_eq!(stop(4096, 90.0), (Level::Tight, false), "just not short");
        assert_eq!(stop(4095, 0.0), (Level::Tight, true), "short alone");
        assert_eq!(stop(20_000, 0.0), (Level::Normal, false));
        // the pressure bar that may evict (`psi-full`) with plenty of memory: it acts, it does not stop
        let mut m = machine(MachineRole::Dedicated);
        m.mem_available_mib = 20_000;
        let calm = Signals {
            full: Psi3 {
                avg10: 90.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let at = |now: u64, state: &Ladder| {
            step(
                state,
                &LadderIn {
                    m: &m,
                    limits: &lim,
                    s: &s,
                    signals: calm,
                    jobs: &[],
                    now,
                },
            )
        };
        let (st, _) = at(1000, &Ladder::default());
        let (_, out) = at(1011, &st);
        assert_eq!(out.level, Level::Pressure);
        assert!(!out.stop_admitting, "{out:?}");
        assert!(
            out.shrink_pool,
            "the pressure's other effects stay: {out:?}"
        );
    }

    /// [D] pure: the second reading, a second later, is the held level.
    #[test]
    fn a_held_fact_reaches_its_level_and_a_restart_waits_a_pressure_psi() {
        let lim = Limits::for_role(MachineRole::Dedicated, 32768, 16);
        let s = SizingSettings::default();
        let jobs = [LadderJob {
            job: running("a", Priority::P4, 10, 512, 4000),
            grew_mib: 10,
            evictions: 0,
            paused: false,
            user_paused: false,
        }];
        let mut m = machine(MachineRole::Dedicated);
        m.mem_available_mib = 1000;
        let at = |now: u64, state: &Ladder, m: &MachineState| {
            step(
                state,
                &LadderIn {
                    m,
                    limits: &lim,
                    s: &s,
                    signals: Signals::default(),
                    jobs: &jobs,
                    now,
                },
            )
        };
        let (st, out) = at(1000, &Ladder::default(), &m);
        assert_eq!((out.level, out.act.is_some()), (Level::Tight, false));
        let (_, out) = at(1001, &st, &m);
        assert_eq!(out.level, Level::Danger);
        assert!(out.act.is_some());
        // a restarted serve passes a memory-fact danger at once, once held, and waits a PSI trigger
        let (st, _) = at(1000, &Ladder::restart(1000, 15), &m);
        let (_, out) = at(1001, &st, &m);
        assert!(
            out.act.is_some(),
            "a fact passes through the restart window"
        );
        let mut calm_mem = m.clone();
        calm_mem.mem_available_mib = 20_000;
        let psi = Signals {
            full: Psi3 {
                avg10: 90.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mk = |now: u64, state: &Ladder| {
            step(
                state,
                &LadderIn {
                    m: &calm_mem,
                    limits: &lim,
                    s: &s,
                    signals: psi,
                    jobs: &jobs,
                    now,
                },
            )
        };
        let (st, _) = mk(1000, &Ladder::restart(1000, 15));
        let (st, out) = mk(1011, &st);
        assert_eq!(out.level, Level::Pressure);
        assert!(out.act.is_none(), "PSI waits the restart's settle: {out:?}");
        let (_, out) = mk(1016, &st);
        assert!(out.act.is_some());
    }
}
