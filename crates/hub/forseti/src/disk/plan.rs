//! The plan of one disk pass (spec §5.3): which items go, in which order, and why. Pure: free space, the trash not yet
//! emptied, the items, the pins and the time are arguments; the runner's host carries the plan out.
//!
//! Six steps, each only while it is needed, and none ever names an active item or a `Unknown` one:
//!
//! 1. below the stop floor `S`: everything not active or user-pinned, lowest value first, `never` last, no `min-age`;
//! 2. over the owner's quota: everything not active, lowest value first (pins too);
//! 3. below `F_low`: the classes over their share first, then every kind in its style's order, until `F_high`, never
//!    under the reserve; `never` items are skipped;
//! 4. a kind over its hard `max`: that kind, in its style's order, until under;
//! 5. `total` over: the classes over their share first, until under, never under the reserve;
//! 6. `max-age` and `keep` items that are due, at any free space.
//!
//! Steps 4 to 6 wait for an idle machine. Steps 2 to 6 skip an item used within its `min-age`. The newest `keep-newest`
//! items per name wait last in step 3 and are never taken by steps 4 to 6. Names the old plan of `sleipnir`'s guard
//! also has (`Df`, `Ratios`, `Evict`, `Why`) are separate types here; the old ones go when the guard moves onto this.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::ItemKind;
use super::policy::DiskPolicy;
use super::value::Entry;

/// What `statvfs` says of the runner folder's filesystem, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Df {
    pub total: u64,
    pub avail: u64,
}

/// How much of an item's measured size an eviction really gave back, per kind: on btrfs `st_blocks` overcounts shared
/// extents, so the `df` delta is the truth and the plan counts with the observed share.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Ratios(BTreeMap<ItemKind, (u64, u64)>);

impl Ratios {
    /// An eviction of an item MEASURED bytes gave back FREED.
    pub fn observe(&mut self, kind: ItemKind, measured: u64, freed: u64) {
        let seen = self.0.entry(kind).or_default();
        seen.0 = seen.0.saturating_add(freed);
        seen.1 = seen.1.saturating_add(measured);
    }

    /// What an item of KIND measured at MEASURED bytes is expected to give back (all of it before any observation).
    pub fn expected(&self, kind: ItemKind, measured: u64) -> u64 {
        match self.0.get(&kind) {
            Some(&(freed, seen)) if seen > 0 => {
                (u128::from(measured) * u128::from(freed) / u128::from(seen)) as u64
            }
            _ => measured,
        }
    }
}

/// What holds items: the ids a running job uses (never planned), what a queued job will need (yields only to the
/// stop floor and the owner's quota) and what the user pinned (yields only to the quota). A `slot:F` id names its
/// instances (`slot:F-0`), as [`super::names`] reads it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlanPins {
    pub active: BTreeSet<String>,
    pub queued: BTreeSet<String>,
    pub user: BTreeSet<String>,
}

/// Why an item goes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Why {
    /// Free space is below the stop floor (step 1) or `F_low` (step 3).
    Step(u8),
    /// What drgnx keeps is over the owner's quota.
    Quota,
    /// The kind's class is over its share (step 3) or the kind is over its hard `max` (step 4).
    Budget(ItemKind),
    /// What drgnx keeps is over `total`.
    Total,
    /// Unused longer than the kind's `max-age`.
    Age,
    /// Past the kind's `keep` after its owner ended it.
    Keep,
}

impl Why {
    /// The reason in words, as a record keeps it.
    pub fn text(&self) -> String {
        match self {
            Why::Step(n) => format!("free space, step {n}"),
            Why::Quota => "over the quota".into(),
            Why::Budget(k) => format!("{} over its budget", k.name()),
            Why::Total => "over total".into(),
            Why::Age => "past max-age".into(),
            Why::Keep => "past keep".into(),
        }
    }
}

/// One planned removal: the item, the step of §5.3 that took it, the reason, the value it had (none at step 6) and the
/// name of the setting behind the rule (`disk.clean-below`, `disk.kinds.cache.max-age`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Evict {
    pub id: String,
    pub step: u8,
    pub why: Why,
    pub score: Option<f64>,
    pub rule: String,
}

/// What a pass reads of the machine: the free space now, the bytes in trash not yet emptied (they count as free), whether
/// the machine is idle (no job started within `idle-delay`, so steps 4 to 6 may run) and the time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pass {
    pub df: Df,
    pub trash_pending: u64,
    pub idle: bool,
    pub now: u64,
}

/// The plan of one pass over ITEMS: the removals in order, at most `max_removals` of them.
pub fn plan(
    _pass: &Pass,
    _items: &[Entry],
    _pins: &PlanPins,
    _p: &DiskPolicy,
    _ratios: &Ratios,
) -> Vec<Evict> {
    Vec::new()
}

/// One installed version of a bundle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    pub name: String,
    /// When it was installed, epoch seconds.
    pub mtime: u64,
    /// A process runs from it, or a running attempt of any hub started from it.
    pub held: bool,
}

/// The versions in LIST to remove, oldest first: the RUNNING one, every newer one and every held one stay; of the
/// older ones the newest KEEP_NEWEST stay (spec §12). A RUNNING name not in LIST removes nothing.
pub fn versions_to_drop(_list: &[Version], _running: &str, _keep_newest: u32) -> Vec<String> {
    Vec::new()
}
