//! The real bytes of the items: the one owner of the number that every limit reads (`total`, the quota, the budgets of kinds
//! and projects).
//!
//! The register counts an item by its extents ([`super::freed`]). On a file system that compresses, that is the size before
//! compression, and no call without root gives the size after it for one file. The file system says its used bytes as a
//! whole. Both are upper bounds of what drgnx holds there, so the smaller one is taken: held = min(count, used). The rate
//! of a file system is held / count, 1 at most, and an item's real size is its count times the rate of its file system. The
//! sum of the items is then what is held; the size of one item or one kind is an estimate, because kinds compress
//! differently ([`Rates::estimate`]).
//!
//! A file system that does not say its used bytes gives the count alone.

use std::collections::{BTreeMap, BTreeSet};

use super::DiskItem;
use super::freed::Freeing;
use super::value::Entry;

/// One file system under the runner folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Volume {
    /// Its name: the device, so two mounts or two subvolumes of one disk are one file system.
    pub key: String,
    /// Its used bytes as `statvfs` says; none: it did not say.
    pub used: Option<u64>,
    /// The items whose folder is on it.
    pub ids: BTreeSet<String>,
}

/// The rate of each item. It is read one time for a pass and stays for all of it: the used bytes fall late after a removal.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rates {
    /// The items whose rate is under 1.
    under: BTreeMap<String, f64>,
}

impl Rates {
    /// The rates of ITEMS (as the register counts them) on VOLUMES. An item on none of them keeps its count.
    pub fn of(items: &[DiskItem], volumes: &[Volume]) -> Rates {
        let mut under = BTreeMap::new();
        for v in volumes {
            let count = Freeing::new(items.iter().filter(|i| v.ids.contains(&i.id))).total();
            let Some(used) = v.used.filter(|u| *u < count) else {
                continue;
            };
            let rate = used as f64 / count as f64;
            under.extend(v.ids.iter().map(|id| (id.clone(), rate)));
        }
        Rates { under }
    }

    /// The sizes are an estimate: a file system holds less than the count says.
    pub fn estimate(&self) -> bool {
        !self.under.is_empty()
    }

    /// ITEM with its real size.
    pub fn item(&self, mut item: DiskItem) -> DiskItem {
        if let Some(rate) = self.under.get(&item.id) {
            let real = |bytes: u64| (bytes as f64 * rate) as u64;
            (item.bytes, item.shared) = (real(item.bytes), real(item.shared));
        }
        item
    }

    /// ITEMS with their real sizes.
    pub fn items(&self, items: Vec<DiskItem>) -> Vec<DiskItem> {
        items.into_iter().map(|i| self.item(i)).collect()
    }

    /// ENTRIES with their items' real sizes.
    pub fn entries(&self, entries: Vec<Entry>) -> Vec<Entry> {
        entries
            .into_iter()
            .map(|e| Entry {
                item: self.item(e.item),
                ..e
            })
            .collect()
    }
}

#[cfg(test)]
#[path = "real_tests.rs"]
mod tests;
