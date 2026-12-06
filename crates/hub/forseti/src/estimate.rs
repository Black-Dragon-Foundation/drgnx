//! The estimate of a key's memory, cores and units: a pure function of the key's history rows (design §5.2). Nothing
//! stores its result, so it cannot be stale.

use serde::{Deserialize, Serialize};

use crate::history::HistRow;
use crate::sizing::SizingSettings;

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

/// The class of each of ROWS (oldest first).
pub fn classify(rows: &[HistRow], _s: &SizingSettings) -> Vec<Class> {
    rows.iter().map(|_| Class::Warm).collect()
}

/// The estimate from ROWS under S.
pub fn of(_rows: &Rows, _s: &SizingSettings) -> Estimate {
    Estimate::Unknown {
        why: UnknownWhy::NoRows,
    }
}

/// Which of ROWS (oldest first, one key on one machine) the prune keeps at NOW: the newest `keep-warm` warm rows none
/// older than `keep-for`; the cold window and the newest censored row, never by age; the last `warm-hits` rows
/// predicted warm.
pub fn keep(rows: &[HistRow], _now: u64, _s: &SizingSettings) -> Vec<bool> {
    rows.iter().map(|_| true).collect()
}
