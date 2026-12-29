//! What a producer on the hub's side gives the disk register (2026-11-23-parallel-lines.md §2.1): its items, which of
//! them are in use, and the one way to remove one. The register is in the jobs' crate; the producers need only this.

use std::collections::BTreeSet;

use super::DiskItem;

/// The machine name the hub's own sources' items are on.
pub const HUB_MACHINE: &str = "hub";

/// The one way a hub-side producer reports the bytes it owns (2026-11-23-parallel-lines.md §2.1). Its items are
/// planned with the rest; the register asks `live` before ordering a removal and removes only through `remove`.
pub trait DiskSource: Send + Sync {
    /// `streams`, `records`, `recordings`.
    fn name(&self) -> &'static str;
    /// Its items now, sized lazily (an `st_blocks` walk).
    fn items(&self, b: &saman::Blocking, now: u64) -> villa::Result<Vec<DiskItem>>;
    /// True: keep it (a pin of the source's own).
    fn live(&self, b: &saman::Blocking, id: &str) -> bool;
    /// Removes item ID under the source's own root (`eitri`, no link followed): the bytes freed; `Kind::Refused` when
    /// it won't.
    fn remove(&self, b: &saman::Blocking, id: &str) -> villa::Result<u64>;
    /// True: the source only reports the size of what it owns (its owner removes inside it, or the item is a restore
    /// point): the engine lists its items and never plans one.
    fn reports_only(&self) -> bool {
        false
    }
    /// The ids of its items that are in use now (a recording, a pinned run, a run of an open task): active pins of the
    /// pass, so the plan never names them. Asked once a pass, before the plan.
    fn active(&self, _b: &saman::Blocking) -> BTreeSet<String> {
        BTreeSet::new()
    }
}
