//! The need, `{jobs}` and the grant of a job (design §5.3, §5.4, §5.7): one function from the estimate and the run's
//! context to what the job reserves, what it may use, how many units it runs and how many cores it gets. It replaces
//! the old `size`, `size_capped`, `oom_rerun` and `jobs_for`.

use serde::{Deserialize, Serialize};

use crate::estimate::{Estimate, up};
use crate::history::Predicted;
use crate::model::{Grant, Range, WaitReason};
use crate::sizing::{SizingSettings, WarmReserve};
use crate::warm::WarmMode;

/// The memory of cargo and the shell around a build's units, MiB: the largest non-unit process.
pub const BASE_MIB: u64 = 256;

/// What the hub knows of a run when it offers it: the figures of the key that the runner cannot read (it has no
/// history). The runner adds its own machine's (the budget, the probes running) and decides ([`size`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Basis {
    pub estimate: Estimate,
    pub mode: WarmMode,
    pub predicted: Predicted,
    /// The preset's or pack's `unit-mib`.
    pub unit_mib: Option<u64>,
    /// The command has `{jobs}`.
    pub has_jobs: bool,
    /// After an `oom` at this `{jobs}` with no pass since.
    pub oom_jobs: Option<u32>,
    /// The evictions of this job so far (`jobs why` shows them). At `evict-max` the next attempt is a probe: it reserves
    /// its whole cap and waits for that room.
    pub evictions: u32,
    /// The machine's settings, as the hub resolved them.
    pub settings: SizingSettings,
}

/// What the decision needs of the run and the machine.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SizeCtx {
    /// The job's history key (the probe slot's name).
    pub key: String,
    pub mem: Range<u64>,
    pub cores: Range<u32>,
    /// The spec is heavy (`JobSpec::heavy`).
    pub heavy: bool,
    /// The memory of one unit before a peak is measured: the preset's or the pack's `unit-mib`.
    pub unit_mib: Option<u64>,
    /// The command has `{jobs}`: the runner chooses its number. Else the job runs one unit (`n = 1`).
    pub has_jobs: bool,
    /// What the machine can still give, MiB (may be negative), and CPU.
    pub budget_mem_mib: i64,
    pub budget_cpu: f64,
    /// Jobs waiting for the CPU: the cores share is `budget_cpu ÷ waiting_fit`.
    pub waiting_fit: u32,
    /// The machine's usable memory, MiB: `heavy-share` is of it.
    pub usable_mem_mib: u64,
    /// The machine's per-job ceiling, MiB.
    pub max_job_mib: Option<u64>,
    /// The most the machine can ever free for jobs, MiB: what is free now plus what our own running jobs would give back
    /// (less the floor and the user's reserve). A job's reservation never asks for more, so it never waits for a room
    /// that no end of any job can make.
    pub reachable_mib: u64,
    pub predicted: Predicted,
    pub mode: WarmMode,
    /// After an `oom` at this `{jobs}` with no pass since: `n` goes below it.
    pub oom_jobs: Option<u32>,
    /// The probes running on the machine now.
    pub probes_running: u32,
    /// What a probe starts at, MiB (`probe-start`), never over its ceiling; `u64::MAX`: its whole ceiling (the attempt after
    /// `evict-max` evictions, which no other load may leave above its reservation).
    pub probe_start_mib: u64,
}

/// Why the grant is what it is, for `jobs why`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SizeWhy {
    /// A probe: a heavy job with no cold row, so the job reserves its whole cap and runs with at most
    /// `probes` others like it.
    Probe,
    /// A light job with no cold row: it reserves its maximum.
    Light,
    /// A known cold figure: the need at `jobs`.
    Need { need_mib: u64 },
    /// A warm figure the key earned (or `typical`).
    Warm { warm_mib: u64, need_mib: u64 },
}

/// A decision: the grant, the `{jobs}`, and whether the job holds a probe slot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sized {
    pub grant: Grant,
    pub jobs: u32,
    pub probe: bool,
    pub why: SizeWhy,
}

/// The memory of the I-th unit (0-based) of a build whose measured UNITS are known, biggest first: its peak; past the
/// list, the smaller of the last peak and UNIT_MIB (a key that measured nothing counts UNIT_MIB for each).
fn unit_peak(units: &[(String, u64)], i: usize, unit_mib: u64) -> u64 {
    match units.get(i) {
        Some(u) => u.1,
        None => units.last().map_or(unit_mib, |u| u.1.min(unit_mib)),
    }
}

/// The sum of the N biggest units.
pub fn top_sum(units: &[(String, u64)], n: u32, unit_mib: u64) -> u64 {
    (0..n as usize).map(|i| unit_peak(units, i, unit_mib)).sum()
}

/// The need of a cold run at N units: `max(base + top_sum(units, n), the largest cold sample at jobs ≤ n)`. A key with
/// no cold window counts UNIT_MIB for each unit.
pub fn need(est: &Estimate, n: u32, unit_mib: u64) -> u64 {
    match est {
        Estimate::Known { cold, units, .. } => {
            let by_units = BASE_MIB + top_sum(units, n, unit_mib);
            let by_rows = cold
                .iter()
                .filter(|c| c.jobs.max(1) <= n)
                .map(|c| c.sample_mib)
                .max()
                .unwrap_or(0);
            by_units.max(by_rows)
        }
        _ => BASE_MIB + u64::from(n) * unit_mib,
    }
}

/// The cores of the grant: the share of the CPU budget, or the key's learned parallelism when that is less, within
/// the range.
fn cores_of(est: &Estimate, ctx: &SizeCtx) -> u32 {
    let share = (ctx.budget_cpu / f64::from(ctx.waiting_fit.max(1)))
        .floor()
        .max(1.0) as u32;
    let want = match est {
        Estimate::Known {
            parallel: Some(p), ..
        } => share.min(p.ceil().max(1.0) as u32),
        _ => share,
    };
    want.clamp(1, ctx.cores.max.max(1))
        .max(ctx.cores.min)
        .min(ctx.cores.max.max(ctx.cores.min))
}

/// [`size`] for JOB's SPEC on machine M under LIMITS and its BUDGET, from what the hub knew of the key (BASIS; none: no
/// history, the default settings). PROBES_RUNNING: the probes of this machine's jobs now. The one place a shell turns
/// its machine's state into a [`SizeCtx`].
pub fn size_for(
    basis: Option<&Basis>,
    key: &str,
    spec: &crate::model::JobSpec,
    m: &crate::model::MachineState,
    limits: &crate::model::Limits,
    budget: &crate::admit::Budget,
    probes_running: u32,
) -> Result<Sized, WaitReason> {
    let fallback = (
        SizingSettings::default(),
        Estimate::Unknown {
            why: crate::estimate::UnknownWhy::NoRows,
        },
    );
    let (settings, estimate) = match basis {
        Some(b) => (b.settings.clone(), b.estimate.clone()),
        None => fallback,
    };
    // after `evict-max` evictions the next attempt is a probe (design §5.5): the whole cap, reserved, so no other
    // program's load can leave the job above its reservation; it waits for that room. The estimate is not trusted here.
    let probe = basis.is_some_and(|b| b.evictions >= b.settings.evict_max);
    let estimate = if probe {
        Estimate::Unknown {
            why: crate::estimate::UnknownWhy::NoRows,
        }
    } else {
        estimate
    };
    let ctx = SizeCtx {
        key: key.to_string(),
        mem: spec.mem_mib,
        cores: spec.cores,
        heavy: probe || spec.heavy(),
        unit_mib: basis.and_then(|b| b.unit_mib),
        has_jobs: basis.is_some_and(|b| b.has_jobs),
        budget_mem_mib: budget.mem_mib,
        budget_cpu: budget.cpu,
        waiting_fit: 1,
        usable_mem_mib: m
            .mem_total_mib
            .saturating_sub(limits.floor_mib + limits.reserve_user_mib),
        max_job_mib: limits.max_job_mib,
        // what is free if all our running jobs ended: the memory the OS and the user's programs leave, less the floor and
        // the user's reserve
        reachable_mib: m
            .mem_available_mib
            .saturating_add(m.running.iter().map(|r| r.current_mib).sum::<u64>())
            .saturating_sub(limits.floor_mib + limits.reserve_user_mib),
        predicted: basis.map_or(Predicted::Cold, |b| b.predicted),
        mode: basis.map_or(WarmMode::Warm, |b| b.mode),
        oom_jobs: basis.and_then(|b| b.oom_jobs),
        probes_running,
        probe_start_mib: if probe {
            u64::MAX
        } else {
            settings.probe_start_mib
        },
    };
    size(&estimate, &ctx, &settings)
}

/// The grant and the `{jobs}` of a job the controller let start: the cores of its learned parallelism within its range, the
/// cap the machine's guard gives (GUARD_MIB, never under the job's own minimum) and the memory the controller counted
/// for it (EST_MIB). The controller decides whether the job starts; this only states what it holds.
pub fn grant_for(
    spec: &crate::model::JobSpec,
    est: &crate::estimate::KeyEstimate,
    est_mib: u64,
    guard_mib: u64,
) -> (Grant, u32) {
    let max = spec.cores.max.max(spec.cores.min).max(1);
    let cores = est
        .par_peak
        .unwrap_or(spec.cores.min)
        .clamp(spec.cores.min.max(1), max);
    let has_jobs = spec.command.iter().any(|a| a.contains("{jobs}"));
    let grant = Grant {
        cores,
        mem_cap_mib: guard_mib.max(spec.mem_mib.min),
        reserve_mib: est_mib,
    };
    (grant, if has_jobs { cores } else { 1 })
}

/// What a running job holds, MiB: the one rule, for a probe and every other job. A job is sized for its need (its GRANT_MIB,
/// the worst case it may use: the cap it can never pass); what admission counts as held is `peak so far × margin`, never
/// under `hold-floor`, never under the peak itself, never over the grant (a peak that passed the grant is the cap's breach,
/// which the ladder judges), from the first peak told. A key with history (P95_MIB: the p95 of the peaks of its past runs)
/// holds at least that p95 `× margin` from its start, so a build that is known to grow is not given away while it is
/// young: a cached clippy has a small p95 and a cold build keeps a large one. No peak told yet (PEAK_MIB 0) and no history
/// holds the whole grant. A view, never a store: the grant is unchanged, and a peak that rises raises the hold at the next
/// look (proof ipf13: 24 GB held by two jobs that used 3.6 GB; F8: 18 GB held by two jobs that used 0.5 GB).
pub fn held_mib(
    grant_mib: u64,
    peak_mib: u64,
    p95_mib: Option<u64>,
    s: &crate::sizing::HoldRule,
) -> u64 {
    let history = p95_mib.map_or(0, |p| up(p as f64 * s.margin));
    if peak_mib == 0 && history == 0 {
        return grant_mib;
    }
    let by_peak = if peak_mib == 0 {
        0
    } else {
        up(peak_mib as f64 * s.margin)
    };
    by_peak
        .max(history)
        .max(s.floor_mib)
        .min(grant_mib)
        .max(peak_mib)
}

/// The decision for a job with ESTIMATE under CTX and S: its grant, or why it waits.
pub fn size(est: &Estimate, ctx: &SizeCtx, s: &SizingSettings) -> Result<Sized, WaitReason> {
    let mem = ctx.mem;
    let auto = mem.max == crate::ceiling::AUTO;
    // the machine's room is the ceiling of a job with no maximum of its own (the runner's per-job figure, else its usable
    // memory); an explicit maximum (a user's own `mem_mib`) is the smaller of it and the runner's figure
    let room = ctx.max_job_mib.or(auto.then_some(ctx.usable_mem_mib));
    // never more than the machine can ever free for jobs (`reachable_mib`): a demand above it would wait for a room that
    // no end of any job can make, and every job behind it (proof ipf12: a probe of the machine's total less floor and
    // reserve, 2,786 MiB above what the OS leaves free)
    // (an explicit maximum is the user's own: a load of the moment never lowers it)
    let ceiling = crate::ceiling::hard(mem.max, room)
        .min(if auto { ctx.reachable_mib } else { u64::MAX })
        .max(mem.min);
    let unit = ctx.unit_mib.unwrap_or(s.unit_mib);
    let cores = cores_of(est, ctx);
    let n_max = if ctx.has_jobs { cores.max(1) } else { 1 };
    let n_max = match ctx.oom_jobs {
        Some(m) => n_max.min(m.saturating_sub(1).max(1)),
        None => n_max,
    };
    // a job with no maximum of its own is heavy by its class (the pack's flag), never by a number it does not have
    let heavy = ctx.heavy
        || (!auto
            && mem.max.saturating_mul(100) >= ctx.usable_mem_mib.saturating_mul(s.heavy_share_pct));
    let known = matches!(est, Estimate::Known { .. });
    let free = ctx.budget_mem_mib;
    let no_room = |need_mib: u64| WaitReason::NoRoom {
        need_mib,
        free_mib: free,
    };
    let largest = |fits: &dyn Fn(u32) -> bool| (1..=n_max).rev().find(|n| fits(*n)).unwrap_or(1);

    // a heavy job with no cold row is a probe: its whole cap, one at a time
    if !known && heavy {
        if ctx.probes_running >= s.probes {
            return Err(WaitReason::Probe {
                key: ctx.key.clone(),
            });
        }
        // it starts at the class figure, not the machine's room (a probe must not hold the machine): never over its
        // ceiling, never under its minimum; a miss is raised ahead of the tokens or re-run by its `oom`
        let start = ceiling.min(ctx.probe_start_mib).max(mem.min);
        if free < start as i64 {
            return Err(no_room(start));
        }
        let jobs = largest(&|n| up(need(est, n, unit) as f64 * s.cap_margin) <= start);
        return Ok(Sized {
            grant: Grant {
                cores,
                mem_cap_mib: start,
                reserve_mib: start,
            },
            jobs,
            probe: true,
            why: SizeWhy::Probe,
        });
    }
    if !known {
        // a light job with no cold row reserves its maximum, as far as the machine has it; one with no maximum of its
        // own starts at the light cap (one value for every stage), and an `oom` there re-runs larger at once
        if free < mem.min as i64 {
            return Err(no_room(mem.min));
        }
        let cap = if auto {
            s.light_cap_mib.clamp(mem.min, ceiling)
        } else {
            ceiling
        };
        let reserve = cap.min((free.max(0) as u64).max(mem.min));
        let jobs = largest(&|n| need(est, n, unit) <= cap);
        return Ok(Sized {
            grant: Grant {
                cores,
                mem_cap_mib: cap,
                reserve_mib: reserve,
            },
            jobs,
            probe: false,
            why: SizeWhy::Light,
        });
    }
    // a known key: reserve the need (or the warm figure it earned) at the most units that fit
    let warm = match est {
        Estimate::Known { warm_mib, .. } => *warm_mib,
        _ => None,
    };
    let warm_reserve = |need_n: u64| -> Option<u64> {
        let figure = up(warm? as f64 * s.reserve_margin);
        let earned = match s.warm_reserve {
            WarmReserve::Cold => false,
            WarmReserve::Typical => true,
            WarmReserve::Auto => ctx.mode == WarmMode::Warm,
        };
        (ctx.predicted == Predicted::Warm && earned).then_some(figure.min(need_n))
    };
    let reserve_at = |n: u32| {
        let need_n = need(est, n, unit);
        warm_reserve(need_n).unwrap_or(need_n)
    };
    let cap_at = |n: u32| up(need(est, n, unit) as f64 * s.cap_margin);
    let fits = |n: u32| cap_at(n) <= ceiling && (reserve_at(n) as i64) <= free;
    let jobs = if fits(1) { largest(&fits) } else { 1 };
    // a learned need above the job's own maximum (an old `oom` row of the key at a larger cap, `peak × oom-bump`) is no
    // reservation: the job's range is what its spec can hold, so the wait is for the ceiling at most (proof ipf9)
    let (need_mib, reserve) = (need(est, jobs, unit), reserve_at(jobs).min(ceiling));
    if (reserve as i64) > free {
        return Err(no_room(reserve));
    }
    let cap = cap_at(jobs).clamp(mem.min, ceiling);
    let reserve = reserve.min(cap);
    let why = match warm_reserve(need_mib) {
        Some(w) => SizeWhy::Warm {
            warm_mib: w,
            need_mib,
        },
        None => SizeWhy::Need { need_mib },
    };
    Ok(Sized {
        grant: Grant {
            cores,
            mem_cap_mib: cap,
            reserve_mib: reserve,
        },
        jobs,
        probe: false,
        why,
    })
}
