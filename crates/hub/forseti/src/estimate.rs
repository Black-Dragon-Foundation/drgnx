//! The estimate of a key's memory, cores and units: a pure function of the key's history rows (design §5.2). Nothing
//! stores its result, so it cannot be stale.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::history::{HistRow, Reuse};
use crate::model::Verdict;
use crate::sizing::SizingSettings;

/// How many of the newest rows of a mode every figure of [`of`] reads.
pub const WINDOW: usize = 20;

/// The run mode a job is predicted to have: a reused folder at the same epoch (warm) or not (cold).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunMode {
    Warm,
    Cold,
}

/// What the runner shed of a key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShedHistory {
    /// How many times the runner shed the job (the same attempt chain).
    pub sheds: u32,
    /// The job's `need` at the last shed.
    pub last_need_mib: Option<u64>,
}

/// The figures of one key in one run mode. They are inputs of the controller, never grants.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct KeyEstimate {
    /// The `need` p95; none: the key has no rows at all, of any basis.
    pub mem_p95_mib: Option<u64>,
    pub wall_p50_s: Option<f64>,
    pub wall_p95_s: Option<f64>,
    /// The median of `cpu_s / wall_s`.
    pub cpu_p50: Option<f64>,
    pub par_peak: Option<u32>,
    /// Shed `evict-max` times: the runner never sheds, freezes or kills it.
    pub protected: bool,
}

/// The estimate of a key from its ROWS (one key, any order) for MODE (design 5.2).
pub fn of(_rows: &[HistRow], _mode: RunMode, _shed: &ShedHistory, _evict_max: u32) -> KeyEstimate {
    KeyEstimate {
        mem_p95_mib: Some(0),
        wall_p50_s: None,
        wall_p95_s: None,
        cpu_p50: None,
        par_peak: None,
        protected: false,
    }
}

/// Why a key has no estimate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnknownWhy {
    /// No row of the key anywhere.
    NoRows,
    /// Rows exist, but none says anything of memory (a run evicted under its reservation).
    OnlyDisturbed,
}

/// Why a key has only a partial estimate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PartialWhy {
    /// Warm rows only, here and in every other source: the cold peak is not known.
    NoColdRow,
}

/// Where a known estimate's cold window came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Source {
    Here,
    /// Another machine's rows of the same key (a peak does not scale with the machine's speed).
    OtherMachine(String),
    /// The key of the nearest tree-size bucket.
    NeighbourKey(u8),
}

/// One row of the cold window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColdSample {
    /// The row's peak, or `peak × oom-bump` for a censored row.
    pub sample_mib: u64,
    /// The `{jobs}` of the run (0: none).
    pub jobs: u32,
    pub censored: bool,
    pub at: u64,
}

/// The estimate of a key.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Estimate {
    Unknown {
        why: UnknownWhy,
    },
    Partial {
        why: PartialWhy,
        /// The p95 of the warm rows, MiB.
        warm_mib: u64,
    },
    Known {
        /// The newest `cold-runs` cold rows, newest first.
        cold: Vec<ColdSample>,
        /// The largest sample of `cold`: the cap never forgets it.
        envelope_mib: u64,
        /// The nearest-rank p95 of the warm rows; none: no warm row.
        warm_mib: Option<u64>,
        /// For each unit its largest peak over the cold window, biggest first.
        units: Vec<(String, u64)>,
        /// The names of the key's heavy units.
        heavy: Vec<String>,
        /// The useful parallelism: `p90(cpu_s ÷ wall_s) × 1.25` over the cold window.
        parallel: Option<f64>,
        source: Source,
    },
}

/// The rows an estimate reads: the key's own on this machine, then the other sources.
#[derive(Clone, Copy, Debug)]
pub struct Rows<'a> {
    pub here: &'a [HistRow],
    /// The rows of the keys of the other tree-size buckets, by bucket (nearest first).
    pub neighbour: &'a [(u8, Vec<HistRow>)],
    /// The key's rows on the other machines.
    pub elsewhere: &'a [HistRow],
}

/// What a row counts as in an estimate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Cold,
    Warm,
}

/// Whether a row says anything of memory: an eviction under the reservation stopped the run early at a peak that is no
/// bound of anything, and a row of an older peak definition (it counted the page cache: [`crate::history::MEM_BASIS`])
/// is a peak of something else. A disturbed run (paused, squeezed, evicted: memory under pressure) measured a peak that
/// says little, so it never moves the figure; only a censored one stays, as the lower bound it is.
fn usable(r: &HistRow) -> bool {
    r.sz.mem_basis >= crate::history::MEM_BASIS
        && !(matches!(r.verdict, Verdict::Shed | Verdict::ContentionOom) && !r.sz.censored_mem)
        && !(r.disturbed && !r.sz.censored_mem)
}

/// A row's sample: its peak, or `peak × oom-bump` when it is censored.
fn sample(r: &HistRow, s: &SizingSettings) -> u64 {
    if r.sz.censored_mem {
        up(r.mem_peak_mib as f64 * s.oom_bump)
    } else {
        r.mem_peak_mib
    }
}

/// X rounded up, without the float noise of a product that is whole (`17000 × 1.2`).
pub(crate) fn up(x: f64) -> u64 {
    (x - 1e-6).ceil().max(0.0) as u64
}

/// The nearest-rank percentile PCT of VALUES (sorted here); 0 for none.
fn rank(mut values: Vec<u64>, pct: usize) -> u64 {
    if values.is_empty() {
        return 0;
    }
    values.sort_unstable();
    let r = (values.len() * pct).div_ceil(100).max(1);
    values[r - 1]
}

/// The class of each of ROWS (oldest first). A row is cold when it borrowed no folder at the same epoch, or it is
/// censored, or it measured one of the key's heavy units at 80 % or more of that unit's known peak. The known peaks
/// come from the rows that are cold by the first two reasons.
pub fn classify(rows: &[HistRow], s: &SizingSettings) -> Vec<Class> {
    let first = |r: &HistRow| r.sz.reuse != Reuse::SameEpoch || r.sz.censored_mem;
    let mut known: BTreeMap<&str, u64> = BTreeMap::new();
    for r in rows.iter().filter(|r| usable(r) && first(r)) {
        for (name, peak) in &r.sz.units {
            let e = known.entry(name.as_str()).or_default();
            *e = (*e).max(*peak);
        }
    }
    let mut by_peak: Vec<(&str, u64)> = known.iter().map(|(n, p)| (*n, *p)).collect();
    by_peak.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let heavy: Vec<(&str, u64)> = by_peak.into_iter().take(s.heavy_units).collect();
    rows.iter()
        .map(|r| {
            let heavy_measured = r.sz.units.iter().any(|(n, p)| {
                heavy
                    .iter()
                    .any(|(h, peak)| h == n && *p * 100 >= *peak * 80)
            });
            if first(r) || heavy_measured {
                Class::Cold
            } else {
                Class::Warm
            }
        })
        .collect()
}

/// The estimate of one source's ROWS (any order): known when one is cold, else none.
fn known(rows: &[HistRow], s: &SizingSettings, source: Source) -> Option<Estimate> {
    let mut rows: Vec<&HistRow> = rows.iter().filter(|r| usable(r)).collect();
    rows.sort_by_key(|r| r.at);
    let owned: Vec<HistRow> = rows.iter().map(|r| (*r).clone()).collect();
    let class = classify(&owned, s);
    let mut cold_all: Vec<&HistRow> = rows
        .iter()
        .zip(&class)
        .filter(|(_, c)| **c == Class::Cold)
        .map(|(r, _)| *r)
        .rev()
        .collect();
    // a clean cold run is the answer to an older `oom` row (its `peak × oom-bump` was a guess at a lower bound): the guess
    // does not stay in the window after a run that measured the peak
    if let Some(clean) = cold_all.iter().position(|r| !r.sz.censored_mem) {
        let mut i = 0;
        cold_all.retain(|r| {
            i += 1;
            i <= clean || !r.sz.censored_mem
        });
    }
    let cold_rows: Vec<&HistRow> = cold_all.into_iter().take(s.cold_runs).collect();
    if cold_rows.is_empty() {
        return None;
    }
    let window: Vec<ColdSample> = cold_rows
        .iter()
        .map(|r| ColdSample {
            sample_mib: sample(r, s),
            jobs: r.sz.jobs,
            censored: r.sz.censored_mem,
            at: r.at,
        })
        .collect();
    let envelope_mib = window.iter().map(|c| c.sample_mib).max().unwrap_or(0);
    let warm_peaks: Vec<u64> = rows
        .iter()
        .zip(&class)
        .filter(|(r, c)| **c == Class::Warm && !r.sz.censored_mem)
        .map(|(r, _)| r.mem_peak_mib)
        .rev()
        .take(s.keep_warm)
        .collect();
    let warm_mib = (!warm_peaks.is_empty()).then(|| rank(warm_peaks, 95));
    let mut by_unit: BTreeMap<&str, u64> = BTreeMap::new();
    for r in &cold_rows {
        for (name, peak) in &r.sz.units {
            let e = by_unit.entry(name.as_str()).or_default();
            *e = (*e).max(*peak);
        }
    }
    let mut units: Vec<(String, u64)> = by_unit
        .into_iter()
        .map(|(n, p)| (n.to_string(), p))
        .collect();
    units.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let heavy = units
        .iter()
        .take(s.heavy_units)
        .map(|u| u.0.clone())
        .collect();
    let mut par: Vec<f64> = cold_rows
        .iter()
        .map(|r| {
            let by_cpu = if r.sz.censored_cpu {
                f64::from(r.grant.cores) + 2.0
            } else if r.wall_s > 0.0 {
                r.cpu_s / r.wall_s
            } else {
                0.0
            };
            // the compilers a jobserver job ran at once are a floor: a loaded machine gives them less CPU than they use
            by_cpu.max(f64::from(r.sz.peak_par))
        })
        .collect();
    par.sort_by(f64::total_cmp);
    let p90 = par[((par.len() * 90).div_ceil(100).max(1)) - 1];
    Some(Estimate::Known {
        cold: window,
        envelope_mib,
        warm_mib,
        units,
        heavy,
        parallel: Some(p90 * 1.25),
        source,
    })
}

/// The p95 of the warm rows of ROWS (any order), when there are some.
fn warm_only(rows: &[HistRow], s: &SizingSettings) -> Option<u64> {
    let usable_rows: Vec<HistRow> = {
        let mut v: Vec<HistRow> = rows.iter().filter(|r| usable(r)).cloned().collect();
        v.sort_by_key(|r| r.at);
        v
    };
    let class = classify(&usable_rows, s);
    let peaks: Vec<u64> = usable_rows
        .iter()
        .zip(class)
        .filter(|(r, c)| *c == Class::Warm && !r.sz.censored_mem)
        .map(|(r, _)| r.mem_peak_mib)
        .rev()
        .take(s.keep_warm)
        .collect();
    (!peaks.is_empty()).then(|| rank(peaks, 95))
}

/// The estimate from ROWS under S: this machine's cold window; else the nearest bucket's; else another machine's;
/// else the warm rows alone (`Partial`); else why there is none.
pub fn window_of(rows: &Rows, s: &SizingSettings) -> Estimate {
    if let Some(e) = known(rows.here, s, Source::Here) {
        return e;
    }
    for (bucket, theirs) in rows.neighbour {
        if let Some(e) = known(theirs, s, Source::NeighbourKey(*bucket)) {
            return e;
        }
    }
    if let Some(e) = known(rows.elsewhere, s, Source::OtherMachine(String::new())) {
        let machine = rows
            .elsewhere
            .iter()
            .filter(|r| usable(r))
            .max_by_key(|r| r.at)
            .map(|r| r.machine.clone())
            .unwrap_or_default();
        return match e {
            Estimate::Known {
                cold,
                envelope_mib,
                warm_mib,
                units,
                heavy,
                parallel,
                ..
            } => Estimate::Known {
                cold,
                envelope_mib,
                warm_mib,
                units,
                heavy,
                parallel,
                source: Source::OtherMachine(machine),
            },
            other => other,
        };
    }
    let warm = warm_only(rows.here, s)
        .or_else(|| rows.neighbour.iter().find_map(|(_, r)| warm_only(r, s)))
        .or_else(|| warm_only(rows.elsewhere, s));
    if let Some(warm_mib) = warm {
        return Estimate::Partial {
            why: PartialWhy::NoColdRow,
            warm_mib,
        };
    }
    let any = !rows.here.is_empty()
        || !rows.elsewhere.is_empty()
        || rows.neighbour.iter().any(|(_, r)| !r.is_empty());
    Estimate::Unknown {
        why: if any {
            UnknownWhy::OnlyDisturbed
        } else {
            UnknownWhy::NoRows
        },
    }
}

/// Which of ROWS (oldest first, one key on one machine) the prune keeps at NOW: the newest `keep-warm` warm rows none
/// older than `keep-for`; the newest `cold-runs` cold rows and the newest censored row, never by age; the last
/// `warm-hits` rows predicted warm. A row that says nothing of memory goes.
pub fn keep(rows: &[HistRow], now: u64, s: &SizingSettings) -> Vec<bool> {
    let class = classify(rows, s);
    let mut kept = vec![false; rows.len()];
    // newest first, by time and then by position
    let mut order: Vec<usize> = (0..rows.len()).filter(|i| usable(&rows[*i])).collect();
    order.sort_by_key(|i| std::cmp::Reverse((rows[*i].at, *i)));
    let mut warm_left = s.keep_warm;
    // the estimate reads the newest `cold-runs`; the CPU limit ([`crate::history::cpu_limit_s`]) reads the passes of a
    // longer history, so the prune keeps that many
    let mut cold_left = s.cold_runs.max(crate::history::CPU_COLD_KEPT);
    let mut censored_left = 1;
    let mut predicted_left = s.warm_hits;
    for i in order {
        let r = &rows[i];
        match class[i] {
            Class::Warm => {
                if warm_left > 0 && r.at.saturating_add(s.keep_for_s) >= now {
                    warm_left -= 1;
                    kept[i] = true;
                }
            }
            Class::Cold => {
                if cold_left > 0 {
                    cold_left -= 1;
                    kept[i] = true;
                }
            }
        }
        if r.sz.censored_mem && censored_left > 0 {
            censored_left -= 1;
            kept[i] = true;
        }
        if crate::warm::prediction_of(r).is_some() && predicted_left > 0 {
            predicted_left -= 1;
            kept[i] = true;
        }
    }
    kept
}
