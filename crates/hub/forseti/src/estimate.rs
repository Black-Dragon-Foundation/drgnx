//! The estimate of a key's memory, cores and units: a pure function of the key's history rows (design §5.2). Nothing
//! stores its result, so it cannot be stale.

use serde::{Deserialize, Serialize};

use crate::history::{HistRow, Reuse};
use crate::model::Verdict;
use crate::sizing::SizingSettings;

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
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KeyEstimate {
    /// The `need` p95; none: the key has no rows at all, of any basis.
    pub mem_p95_mib: Option<u64>,
    /// The usual `need`: the figure that three of four runs stay under (the design, 5.2.1). None: too few runs measured
    /// it, or the job can't be frozen (it has keys, or it is protected), or it ran out of memory before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_usual_mib: Option<u64>,
    pub wall_p50_s: Option<f64>,
    pub wall_p95_s: Option<f64>,
    /// The median of `cpu_s / wall_s`.
    pub cpu_p50: Option<f64>,
    pub par_peak: Option<u32>,
    /// Shed `evict-max` times: the runner never sheds, freezes or kills it.
    pub protected: bool,
}

impl KeyEstimate {
    /// The memory a job with this estimate counts with on a machine where a freeze may push PAUSE_SWAP_MIB to swap (0: the
    /// machine freezes no job for memory). The one place that decides which figure counts: the start rule, the room for a
    /// waiting head, the backfill, the grant and `owed` read it. None: the key has no rows.
    pub fn counted_mib(&self, _pause_swap_mib: u64) -> Option<u64> {
        self.mem_p95_mib
    }
}

/// The estimate of a key from its ROWS (one key, any order) for MODE (design 5.2). Every figure reads the newest
/// `window` (20) rows of C (`jobs.sizing.history.window`).
pub fn of(
    rows: &[HistRow],
    mode: RunMode,
    shed: &ShedHistory,
    evict_max: u32,
    c: &crate::history::Counts,
) -> KeyEstimate {
    let n = c.window;
    let in_mode: Vec<&HistRow> = rows
        .iter()
        .filter(|r| is_warm(r) == (mode == RunMode::Warm))
        .collect();
    let all: Vec<&HistRow> = rows.iter().collect();
    // a mode with no pass of its own reads the other rows (a warm run: the cold rows, they are all there is); by its
    // passes, not by its rows, so a prune that drops a mode's rows that say nothing does not change the figures
    let passes = pass_rows(&in_mode, n);
    let passes = if passes.is_empty() {
        pass_rows(&all, n)
    } else {
        passes
    };
    // a censored row is a lower bound only while it is among the newest rows of the key over all modes ([`bounding`]):
    // a mode with few rows of its own does not carry a bound from before a window of later runs
    let live = bounding(&in_mode, &all, n);
    // a mode with no row of its own reads the other rows by the same rule (manager's call, 2026-12-21: the desktop's
    // nextest key had only warm runs, so its cold mode read `1.5 x` the largest peak of all rows, a stale censored one,
    // and reserved 21942 MiB for runs that peaked at 11003): their p95, and `1.5 x max` only for rows of an older basis
    let mut mem = mem_of(&live, n);
    if mem.is_none() {
        mem = mem_of(&bounding(&all, &all, n), n);
    }
    let protected = evict_max > 0 && shed.sheds >= evict_max;
    if protected {
        let need = shed.last_need_mib.unwrap_or(0);
        mem = Some(mem.unwrap_or(0).max(need));
    }
    let walls: Vec<f64> = passes.iter().map(|r| r.wall_s).collect();
    let cpu: Vec<f64> = passes
        .iter()
        .filter(|r| r.wall_s > 0.0)
        .map(|r| r.cpu_s / r.wall_s)
        .collect();
    // a pass whose parallelism reached its grant's cores was bound by them (the c42 one-core cap), and one that ran as
    // many compilers as its pool held tokens was bound by the tokens (H4 of the 2026-12-21 audit): it says nothing of
    // the key's own parallelism, and a key with only such passes has none (the whole token total)
    let par = passes
        .iter()
        .map(|r| {
            r.sz.peak_par.max(if r.wall_s > 0.0 {
                (r.cpu_s / r.wall_s).ceil() as u32
            } else {
                0
            })
        })
        .zip(passes.iter())
        .filter(|(p, r)| r.grant.cores == 0 || *p < r.grant.cores)
        .filter(|(p, r)| r.sz.tokens == 0 || *p < r.sz.tokens)
        .map(|(p, _)| p)
        .max();
    KeyEstimate {
        mem_p95_mib: mem,
        mem_usual_mib: None,
        wall_p50_s: rank_f(walls.clone(), 50),
        wall_p95_s: rank_f(walls, 95),
        cpu_p50: rank_f(cpu, 50),
        par_peak: par,
        protected,
    }
}

/// The rows of PICK that may bound an estimate: every row that is not censored, and a censored one only while it is
/// among the newest N rows of ALL (the key's rows of every mode). A censored peak is a lower bound of a run
/// that was stopped; once a window of later runs measured the key, it bounds nothing. The one censored rule of the
/// estimate and of the prune ([`keep`]).
fn bounding<'a>(pick: &[&'a HistRow], all: &[&HistRow], n: usize) -> Vec<&'a HistRow> {
    let recent = newest(all, n, |_| true);
    pick.iter()
        .copied()
        .filter(|r| !r.sz.censored_mem || recent.iter().any(|x| std::ptr::eq(*x, *r)))
        .collect()
}

/// A row of a warm run: it borrowed a folder of the same epoch and ran to the end. The one rule of the estimate's mode
/// rows and of the warm mode ([`crate::warm::mode`]).
pub(crate) fn is_warm(r: &HistRow) -> bool {
    r.sz.reuse == Reuse::SameEpoch && !r.sz.censored_mem
}

/// The newest N of ROWS that PICK takes, in time order of `at`.
fn newest<'a>(rows: &[&'a HistRow], n: usize, pick: impl Fn(&HistRow) -> bool) -> Vec<&'a HistRow> {
    let mut v: Vec<&HistRow> = rows.iter().copied().filter(|r| pick(r)).collect();
    v.sort_by_key(|r| std::cmp::Reverse(r.at));
    v.truncate(n);
    v
}

/// The `need` p95 of the newest rows of ROWS (one mode). A row that says little (shed or contention-oom, or disturbed,
/// and not censored) does not count. Rows of the current basis give the nearest-rank p95 of the uncensored peaks, at
/// least the highest censored bound ([`censored_bound`]); with none of them, rows of an older basis give `1.5 × max` as
/// a lower bound.
fn mem_of(rows: &[&HistRow], n: usize) -> Option<u64> {
    let (read, fresh) = mem_rows(rows, n);
    if read.is_empty() {
        return None;
    }
    if !fresh {
        return read
            .iter()
            .map(|r| r.mem_peak_mib)
            .max()
            .map(|m| up(m as f64 * 1.5));
    }
    let clean: Vec<u64> = read
        .iter()
        .filter(|r| !r.sz.censored_mem)
        .map(|r| r.mem_peak_mib)
        .collect();
    let bound = read
        .iter()
        .filter(|r| r.sz.censored_mem)
        .map(|r| censored_bound(r))
        .max();
    Some(rank(clean, 95).max(bound.unwrap_or(0)))
}

/// The rows of ROWS that [`mem_of`] reads: the newest N that say something of memory and are of the current
/// basis (true), else the newest of an older basis (false).
fn mem_rows<'a>(rows: &[&'a HistRow], n: usize) -> (Vec<&'a HistRow>, bool) {
    let says = |r: &HistRow| {
        r.sz.censored_mem
            || !(matches!(r.verdict, Verdict::Shed | Verdict::ContentionOom) || r.disturbed)
    };
    let fresh = newest(rows, n, |r| {
        says(r) && r.sz.mem_basis >= crate::history::MEM_BASIS
    });
    if !fresh.is_empty() {
        return (fresh, true);
    }
    let older = newest(rows, n, |r| {
        says(r) && r.sz.mem_basis < crate::history::MEM_BASIS
    });
    (older, false)
}

/// The newest N passes of ROWS that the wall, CPU and parallelism figures of [`of`] read.
fn pass_rows<'a>(rows: &[&'a HistRow], n: usize) -> Vec<&'a HistRow> {
    newest(rows, n, |r| r.verdict == Verdict::Pass && !r.disturbed)
}

/// The lower bound a censored row R gives (the manager's call, 2026-12-21): a run that died of memory (`oom`,
/// `contention-oom`) needed more than its peak, so `peak × OOM_BUMP`; any other censored run (the runner shed it)
/// stopped at a peak it did reach, so its peak.
fn censored_bound(r: &HistRow) -> u64 {
    if matches!(r.verdict, Verdict::Oom | Verdict::ContentionOom) {
        up(r.mem_peak_mib as f64 * OOM_BUMP)
    } else {
        r.mem_peak_mib
    }
}

/// The nearest-rank percentile PCT of VALUES; none for no value.
fn rank_f(mut values: Vec<f64>, pct: usize) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    let r = (values.len() * pct).div_ceil(100).max(1);
    Some(values[r - 1])
}

/// What the peak of a run that died of memory counts as: `peak × OOM_BUMP` (a fixed figure; the dead key `oom-bump`
/// set it; [`censored_bound`]).
pub const OOM_BUMP: f64 = 1.5;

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

/// Which of ROWS (one key on one machine, oldest first) the prune keeps: exactly the rows that the estimate reads for
/// either mode ([`of`]: the memory rows and the passes of each mode, a censored row only inside the window by
/// [`bounding`]), the rows the warm mode reads (the newest `warm-hits`, [`crate::warm::mode`]), the cold passes the CPU
/// limit reads (`jobs.sizing.history.cpu-cold-kept`) and the rows of the expected time and the disk need
/// ([`crate::history::expected`]). So a prune never changes an estimate or a mode (the one estimator,
/// the manager's call 2026-12-21: the prune's own classes and keys went with the second estimator).
pub fn keep(rows: &[HistRow], s: &SizingSettings) -> Vec<bool> {
    let all: Vec<&HistRow> = rows.iter().collect();
    let mut kept = vec![false; rows.len()];
    let mut mark = |picked: &[&HistRow]| {
        for p in picked {
            if let Some(i) = all.iter().position(|r| std::ptr::eq(*r, *p)) {
                kept[i] = true;
            }
        }
    };
    let (c, n) = (&s.history, s.history.window);
    for warm in [true, false] {
        let in_mode: Vec<&HistRow> = all.iter().copied().filter(|r| is_warm(r) == warm).collect();
        mark(&mem_rows(&bounding(&in_mode, &all, n), n).0);
        mark(&pass_rows(&in_mode, n));
    }
    mark(&newest(&all, c.cpu_cold_kept, crate::history::cpu_row));
    mark(&crate::history::expected_rows(rows, &s.history));
    for i in crate::warm::mode_rows(rows, s.warm_hits) {
        kept[i] = true;
    }
    kept
}
