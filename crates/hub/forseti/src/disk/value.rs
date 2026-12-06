//! The value of a disk item (spec §5.1): what it costs to make again, times how much it is used, per gigabyte it
//! holds. Pure: every time is an argument.
//!
//! - The use count decays by half each half-life; a use adds one ([`used`]). A read decays to `now` without a write
//!   ([`decay`]). A `decayed_at` after `now` (a restored register, a clock step back) counts as `now`.
//! - Until a cost is measured, the kind's prior stands in for it and the value is marked `prior`.
//! - A pool folder's cost is what a cold borrow cost over a warm one ([`PartitionCost`]).

use serde::{Deserialize, Serialize};

use super::DiskItem;
use super::policy::KindPolicy;

/// A disk item with the numbers the value reads. The runner's register stores these with the item.
///
/// The three value fields will move into [`DiskItem`] when its callers move onto the engine.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub item: DiskItem,
    /// What it costs to make the item again, seconds (`max(cpu_s, wall_s)` of the job that made it); none: not
    /// measured yet.
    #[serde(default)]
    pub cost_s: Option<f64>,
    /// Decayed use count, as of `decayed_at`.
    pub uses: f64,
    /// The time `uses` was last decayed, epoch seconds.
    pub decayed_at: u64,
}

/// What an item is worth: CPU-seconds saved per gigabyte it holds.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Value {
    pub per_gb: f64,
    /// The cost is the kind's prior: nothing was measured yet.
    pub prior: bool,
}

/// USES as they stand at NOW, when they were last decayed at DECAYED_AT: halved for each HALF_LIFE_S since. A
/// DECAYED_AT after NOW counts as NOW, so an item never gains value without a use.
pub fn decay(_uses: f64, _decayed_at: u64, _now: u64, _half_life_s: u64) -> f64 {
    -1.0
}

/// A use of E at NOW: its uses decay to NOW, then count one more.
pub fn used(_e: &mut Entry, _now: u64, _half_life_s: u64) {}

/// E's value at NOW under K. RATIO is the share of its bytes an eviction really frees (1.0: all of them).
pub fn value(_e: &Entry, _now: u64, _k: &KindPolicy, _ratio: f64) -> Value {
    Value {
        per_gb: -1.0,
        prior: false,
    }
}

/// How a pool folder was borrowed (spec §5.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Borrow {
    /// A new or emptied folder: the job paid for everything.
    Cold,
    /// A folder with its earlier work in it.
    Warm,
    /// A clone of another folder: counted as neither.
    Cloned,
}

/// The cost of the jobs on one pool partition: the last five of each kind of borrow.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PartitionCost {
    pub cold: Vec<f64>,
    pub warm: Vec<f64>,
}

impl PartitionCost {
    /// A job that borrowed a folder BORROW cost COST_S.
    pub fn record(&mut self, _borrow: Borrow, _cost_s: f64) {}
}

/// What a warm folder saves over a cold one: the median cold cost less the median warm cost, never below zero; none
/// while either list is empty.
pub fn saving(_c: &PartitionCost) -> Option<f64> {
    Some(-1.0)
}
