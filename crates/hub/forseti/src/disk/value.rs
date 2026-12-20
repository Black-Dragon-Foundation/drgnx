//! The value of a disk item (spec §5.1): what it costs to make again, times how much it is used, per gigabyte it
//! holds. Pure: every time is an argument.
//!
//! - The use count decays by half each half-life; a use adds one ([`used`]). A read decays to `now` without a write
//!   ([`decay`]). A `decayed_at` after `now` (a restored register, a clock step back) counts as `now`.
//! - Until a cost is measured, the kind's prior stands in for it and the value is marked `prior`.
//! - A pool folder's cost is what a cold borrow cost over a warm one ([`PartitionCost`]).

use serde::{Deserialize, Serialize};

use super::policy::KindPolicy;
use super::{DiskItem, GB};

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

/// ENTRIES with the measured cost COSTS names (whole seconds, by item id; the hub's [`super::Pins::costs`]) in place of
/// their own: the one rule by which an item's value reads the hub's cost. An entry COSTS does not name keeps its own.
pub fn with_costs(
    entries: &[Entry],
    costs: &std::collections::BTreeMap<String, u64>,
) -> Vec<Entry> {
    entries
        .iter()
        .map(|e| match costs.get(&e.item.id) {
            Some(c) => Entry {
                cost_s: Some(*c as f64),
                ..e.clone()
            },
            None => e.clone(),
        })
        .collect()
}

/// What an item is worth: CPU-seconds saved per gigabyte it holds.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Value {
    pub per_gb: f64,
    /// The cost is the kind's prior: nothing was measured yet.
    pub prior: bool,
}

/// One item's value as a runner's report carries it to the hub's `runner disk` (spec §5.5): the value per gigabyte (the
/// kind's prior when nothing was measured), the measured cost and the decayed use count.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ItemValue {
    pub per_gb: f64,
    /// `per_gb` rests on the kind's prior cost.
    pub prior: bool,
    /// What it costs to make again, seconds; none: not measured.
    #[serde(default)]
    pub cost_s: Option<f64>,
    /// The uses as they stand at the time of the report.
    pub uses: f64,
}

/// The value of each of ENTRIES at NOW under POLICY's rules for its kind, by item id.
pub fn item_values(
    entries: &[Entry],
    now: u64,
    policy: &super::policy::DiskPolicy,
) -> std::collections::BTreeMap<String, ItemValue> {
    entries
        .iter()
        .map(|e| {
            let k = policy.kind(e.item.kind);
            let v = value(e, now, &k);
            (
                e.item.id.clone(),
                ItemValue {
                    per_gb: v.per_gb,
                    prior: v.prior,
                    cost_s: e.cost_s,
                    uses: decay(e.uses, e.decayed_at, now, k.half_life_s),
                },
            )
        })
        .collect()
}

/// USES as they stand at NOW, when they were last decayed at DECAYED_AT: halved for each HALF_LIFE_S since. A
/// DECAYED_AT after NOW counts as NOW, so an item never gains value without a use.
pub fn decay(uses: f64, decayed_at: u64, now: u64, half_life_s: u64) -> f64 {
    let dt = now.saturating_sub(decayed_at);
    if dt == 0 {
        uses
    } else if half_life_s == 0 {
        0.0
    } else {
        uses * 0.5_f64.powf(dt as f64 / half_life_s as f64)
    }
}

/// A use of E at NOW: its uses decay to NOW, then count one more.
pub fn used(e: &mut Entry, now: u64, half_life_s: u64) {
    e.uses = decay(e.uses, e.decayed_at, now, half_life_s) + 1.0;
    e.decayed_at = now;
}

/// E's value at NOW under K. It counts the item's own bytes and its shared ones: what its removal frees with its family.
///
/// An item with no bytes frees nothing by going, so it has the highest value: it is never the cheap one to lose.
pub fn value(e: &Entry, now: u64, k: &KindPolicy) -> Value {
    let uses = decay(e.uses, e.decayed_at, now, k.half_life_s);
    let bytes = e.item.bytes + e.item.shared;
    let freed_gb = bytes as f64 / GB as f64;
    if bytes == 0 {
        return Value {
            per_gb: f64::MAX,
            prior: e.cost_s.is_none(),
        };
    }
    match e.cost_s {
        Some(cost_s) => Value {
            per_gb: cost_s * uses / freed_gb,
            prior: false,
        },
        // the prior is CPU-seconds per gigabyte of the item itself
        None => Value {
            per_gb: k.cost_prior * uses,
            prior: true,
        },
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
    pub fn record(&mut self, borrow: Borrow, cost_s: f64) {
        let list = match borrow {
            Borrow::Cold => &mut self.cold,
            Borrow::Warm => &mut self.warm,
            Borrow::Cloned => return,
        };
        list.push(cost_s);
        if list.len() > SAMPLES {
            list.remove(0);
        }
    }
}

/// How many of each kind of borrow a partition remembers.
const SAMPLES: usize = 5;

fn median(list: &[f64]) -> Option<f64> {
    if list.is_empty() {
        return None;
    }
    let mut sorted = list.to_vec();
    sorted.sort_by(f64::total_cmp);
    let mid = sorted.len() / 2;
    Some(if sorted.len() % 2 == 1 {
        sorted[mid]
    } else {
        (sorted[mid - 1] + sorted[mid]) / 2.0
    })
}

/// What a warm folder saves over a cold one: the median cold cost less the median warm cost, never below zero; none
/// while either list is empty.
pub fn saving(c: &PartitionCost) -> Option<f64> {
    Some((median(&c.cold)? - median(&c.warm)?).max(0.0))
}
