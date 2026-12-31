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
    /// it, also with those of the stage's trees of a near size ([`usual_beside`]), or the job can't be frozen (it has
    /// keys, or it is protected), or it ran out of memory before.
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
    pub fn counted_mib(&self, pause_swap_mib: u64) -> Option<u64> {
        let p95 = self.mem_p95_mib?;
        // a run that is larger than usual must fit what a freeze can push out
        let usual = self
            .mem_usual_mib
            .filter(|u| *u < p95 && pause_swap_mib >= p95 - u);
        Some(usual.unwrap_or(p95))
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
    // and reserved 21942 MiB for runs that peaked at 11003): their p95, and `1.5 x max` only for rows of an older basis.
    // A run that was paused gives a bound and no measure, so a mode with only such rows has none of its own
    let own = mem_rows(&live, n).0.iter().any(|r| !r.disturbed);
    let need = if own {
        mem_of(&live, n)
    } else {
        mem_of(&bounding(&all, &all, n), n)
    };
    let mut mem = need.map(|m| m.p95);
    let mut usual = need.and_then(|m| m.usual);
    let protected = evict_max > 0 && shed.sheds >= evict_max;
    if protected {
        let need = shed.last_need_mib.unwrap_or(0);
        mem = Some(mem.unwrap_or(0).max(need));
        // no freeze ever takes it, so its start plans with its whole need
        usual = None;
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
        mem_usual_mib: usual,
        wall_p50_s: rank_f(walls.clone(), 50),
        wall_p95_s: rank_f(walls, 95),
        cpu_p50: rank_f(cpu, 50),
        par_peak: par,
        protected,
    }
}

/// The rows of PICK that may bound an estimate: every row that measured its run, and a [`bounds`] row only while it is
/// among the newest N rows of ALL (the key's rows of every mode). Its peak is a lower bound of a run that was stopped or
/// paused; once a window of later runs measured the key, it bounds nothing. The one rule of bounds of the estimate and of
/// the prune ([`keep`]).
fn bounding<'a>(pick: &[&'a HistRow], all: &[&HistRow], n: usize) -> Vec<&'a HistRow> {
    let recent = newest(all, n, |_| true);
    pick.iter()
        .copied()
        .filter(|r| !bounds(r) || recent.iter().any(|x| std::ptr::eq(*x, *r)))
        .collect()
}

/// A row whose peak is only a lower bound of the need: the run was stopped, or it was paused while it ran.
fn bounds(r: &HistRow) -> bool {
    r.sz.censored_mem || r.disturbed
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

/// The percentile of the usual need: three of four runs stay under it (the design, 5.2.1).
const USUAL_PCT: usize = 75;

/// The runs that the usual need asks for at least: with fewer the start keeps the careful figure.
const USUAL_RUNS: usize = 8;

/// The two memory figures of a set of rows.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Need {
    p95: u64,
    usual: Option<u64>,
}

/// The `need` figures of the newest rows of ROWS (one mode). A row that says little (shed or contention-oom, and not
/// censored) does not count. Rows of the current basis give the nearest-rank p95 of the peaks that measured their run, at
/// least the highest bound ([`bound_of`]); with none of them, rows of an older basis give `1.5 × max` as a lower bound,
/// and no usual need.
fn mem_of(rows: &[&HistRow], n: usize) -> Option<Need> {
    let (read, fresh) = mem_rows(rows, n);
    if read.is_empty() {
        return None;
    }
    if !fresh {
        return read.iter().map(|r| r.mem_peak_mib).max().map(|m| Need {
            p95: up(m as f64 * 1.5),
            usual: None,
        });
    }
    let (clean, lower) = split(read);
    let most = lower.iter().copied().max().unwrap_or(0);
    let p95 = rank(clean.clone(), 95).max(most);
    Some(Need {
        p95,
        usual: usual_of(clean, &lower).map(|u| u.min(p95)),
    })
}

/// The peaks of READ that measured their run, and the bounds ([`bound_of`]) of its other rows.
fn split(read: Vec<&HistRow>) -> (Vec<u64>, Vec<u64>) {
    let (lower, clean): (Vec<&HistRow>, Vec<&HistRow>) = read.into_iter().partition(|r| bounds(r));
    (
        clean.iter().map(|r| r.mem_peak_mib).collect(),
        lower.iter().map(|r| bound_of(r)).collect(),
    )
}

/// The runs that a usual need was read from, for the words of `jobs why`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UsualFrom {
    /// The key's own.
    #[default]
    Own,
    /// The key's own and those of the same stage on trees of a near size.
    Near,
    /// Half of the key's own: that figure is over the one of all the near runs together.
    Half,
    /// Those of another key of the stage only: another tree size or selection.
    Other,
    /// No run of the key or of its stage: those of other stages of its preset and toolchain in the project.
    Alike,
}

/// The usual need of a key that has too few runs of its own for one ([`KeyEstimate::mem_usual_mib`]), and what it was
/// read from: the figure of its runs in MODE (OWN, its rows) together with those of the same stage on trees of a near
/// size (NEAR: the rows of each key, the nearest size first), so that one large run is one run among many and never the
/// normal case. A key of NEAR joins whole, and only while the runs are fewer than [`USUAL_RUNS`]. When the key has two runs
/// or more, the figure is at least the one that half of them stay under: a tree that truly needs more is not hidden by its
/// smaller neighbours. None: too few runs, also with the neighbours'. Rows of the other mode and of an older basis do not
/// count.
pub fn usual_beside(
    own: &[HistRow],
    near: &[&[HistRow]],
    mode: RunMode,
    c: &crate::history::Counts,
) -> Option<(u64, UsualFrom)> {
    let of_mode = |rows: &[HistRow]| {
        let all: Vec<&HistRow> = rows.iter().collect();
        let in_mode: Vec<&HistRow> = all
            .iter()
            .copied()
            .filter(|r| is_warm(r) == (mode == RunMode::Warm))
            .collect();
        match mem_rows(&bounding(&in_mode, &all, c.window), c.window) {
            (read, true) => split(read),
            (_, false) => (vec![], vec![]),
        }
    };
    let (mut clean, mut lower) = of_mode(own);
    let mine = peaks(clean.clone(), &lower);
    let half = if mine.len() < 2 { 0 } else { rank(mine, 50) };
    let mut from = UsualFrom::Own;
    for rows in near {
        if peaks(clean.clone(), &lower).len() >= USUAL_RUNS {
            break;
        }
        let (c, l) = of_mode(rows);
        clean.extend(c);
        lower.extend(l);
        from = UsualFrom::Near;
    }
    let usual = usual_of(clean, &lower)?;
    Some(if half > usual {
        (half, UsualFrom::Half)
    } else {
        (usual, from)
    })
}

/// The usual need: the nearest-rank [`USUAL_PCT`] of the [`peaks`]. None: fewer than [`USUAL_RUNS`] of them, or no clean
/// peak.
fn usual_of(clean: Vec<u64>, lower: &[u64]) -> Option<u64> {
    if clean.is_empty() {
        return None;
    }
    let values = peaks(clean, lower);
    (values.len() >= USUAL_RUNS).then(|| rank(values, USUAL_PCT))
}

/// The peaks that the usual need reads: the CLEAN ones, and each bound in LOWER that is over their [`USUAL_PCT`] (a bound
/// under it says nothing: that run was stopped or paused before it was large).
fn peaks(clean: Vec<u64>, lower: &[u64]) -> Vec<u64> {
    let floor = rank(clean.clone(), USUAL_PCT);
    let mut values = clean;
    values.extend(lower.iter().copied().filter(|b| *b > floor));
    values
}

/// The rows of ROWS that [`mem_of`] reads: the newest N that say something of memory and are of the current
/// basis, with the paused ones beside them (true), else the newest of an older basis (false). Paused rows alone are read
/// only when there is nothing else.
fn mem_rows<'a>(rows: &[&'a HistRow], n: usize) -> (Vec<&'a HistRow>, bool) {
    let says = |r: &HistRow| {
        r.sz.censored_mem || !matches!(r.verdict, Verdict::Shed | Verdict::ContentionOom)
    };
    let now = |r: &HistRow| says(r) && r.sz.mem_basis >= crate::history::MEM_BASIS;
    let mut fresh = newest(rows, n, |r| now(r) && !r.disturbed);
    let paused = newest(rows, n, |r| now(r) && r.disturbed);
    if fresh.is_empty() {
        let older = newest(rows, n, |r| {
            says(r) && !r.disturbed && r.sz.mem_basis < crate::history::MEM_BASIS
        });
        if !older.is_empty() {
            return (older, false);
        }
    }
    fresh.extend(paused);
    (fresh, true)
}

/// The newest N passes of ROWS that the wall, CPU and parallelism figures of [`of`] read.
fn pass_rows<'a>(rows: &[&'a HistRow], n: usize) -> Vec<&'a HistRow> {
    newest(rows, n, |r| r.verdict == Verdict::Pass && !r.disturbed)
}

/// The lower bound a [`bounds`] row R gives (the manager's call, 2026-12-21): a run that died of memory (`oom`,
/// `contention-oom`) needed more than its peak, so `peak × OOM_BUMP`; any other one (the runner shed it, or paused it)
/// gives a peak it did reach, so its peak.
fn bound_of(r: &HistRow) -> u64 {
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
/// set it; [`bound_of`]).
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
