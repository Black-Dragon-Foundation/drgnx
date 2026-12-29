//! What a removal frees: the one bytes rule of the disk (runners repair, batch 4, decision D3).
//!
//! On a filesystem with reflinks a seed and its clone hold the same extents. Counting the blocks of each (`st_blocks`)
//! counts the shared extents twice, and a removal of one of them frees none of them. So an item has two numbers:
//!
//! - `bytes`: its exclusive bytes, the extents that no other file holds (no `FIEMAP_EXTENT_SHARED`). Its removal frees
//!   them at once.
//! - `shared`: the bytes of its shared extents. They come free only when every file that holds them is gone.
//!
//! A *family* is the items that hold the same shared extents: a seed and the clones made from it (the register knows the
//! lineage). A family frees its shared bytes (the largest `shared` of its members: exact when the members hold one
//! common set, a lower bound otherwise) when its last member goes. A removal of a set `S` so frees
//! `Σ exclusive(S)` plus the shared bytes of each family that lies wholly in `S` ([`freed`]). That is the number the
//! quota, the budgets, the plan's steps and the report use, so a pass counts what it frees, never more.
//!
//! A filesystem with no reflinks (ext4, APFS) has no shared extents: `bytes` is the allocated blocks and `shared` is 0
//! ([`Measure::Blocks`]).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::{DiskItem, ItemKind};

/// How an item's bytes were read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Measure {
    /// The extents of its files (FIEMAP): exclusive and shared apart.
    Extents,
    /// The allocated blocks: no sharing is known.
    #[default]
    Blocks,
}

/// Whether an item's size is known. A size is read at the item's own events, never on a timer, and a read always ends
/// in one of the last two states: no item stays `Measuring` for ever.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Sizing {
    /// Made and not read yet: its bytes are 0 and not a size. It is never removed.
    Measuring,
    /// Read, or given by its owner (an image's size).
    Known { measure: Measure },
    /// The read hit its bound or failed (`why`): its bytes are its allocated blocks. A pass may remove it.
    Unreadable { why: String },
}

impl Default for Sizing {
    fn default() -> Sizing {
        Sizing::Known {
            measure: Measure::Blocks,
        }
    }
}

impl Sizing {
    /// The size is a number a pass may count (not `Measuring`).
    pub fn settled(&self) -> bool {
        !matches!(self, Sizing::Measuring)
    }
}

/// The families of a set of items and what each frees when it goes whole.
#[derive(Clone, Debug, Default)]
pub struct Freeing {
    /// Each family: how many of its members stay, and the shared bytes the last member's removal frees.
    families: BTreeMap<String, (usize, u64)>,
    /// Each item: its family, its exclusive bytes.
    items: BTreeMap<String, (Option<String>, u64)>,
    /// The family's first member (by id): its report weight carries the family's shared bytes.
    first: BTreeMap<String, String>,
}

impl Freeing {
    /// The accounting of ITEMS (every one that drgnx holds).
    pub fn new<'a>(items: impl IntoIterator<Item = &'a DiskItem>) -> Freeing {
        let mut f = Freeing::default();
        for i in items {
            f.items.insert(i.id.clone(), (i.family.clone(), i.bytes));
            let Some(fam) = &i.family else { continue };
            let seen = f.families.entry(fam.clone()).or_default();
            seen.0 += 1;
            seen.1 = seen.1.max(i.shared);
            let first = f.first.entry(fam.clone()).or_insert_with(|| i.id.clone());
            if i.id < *first {
                *first = i.id.clone();
            }
        }
        f
    }

    /// What drgnx holds that its removal could free: Σ exclusive and the shared bytes of every family.
    pub fn total(&self) -> u64 {
        let own: u64 = self.items.values().map(|(_, b)| *b).sum();
        own + self.families.values().map(|(_, s)| *s).sum::<u64>()
    }

    /// Item ID's share of [`Freeing::total`]: its exclusive bytes, and its family's shared bytes when it is the family's
    /// first member. A class, a kind and an owner count by this (a family is one kind of one owner).
    pub fn weight(&self, id: &str) -> u64 {
        let Some((family, bytes)) = self.items.get(id) else {
            return 0;
        };
        let carries = family
            .as_ref()
            .filter(|f| self.first.get(*f).is_some_and(|first| first == id))
            .and_then(|f| self.families.get(f))
            .map_or(0, |(_, shared)| *shared);
        bytes + carries
    }

    /// Item ID goes: the bytes its removal frees now, after the removals before it. Its exclusive bytes, and the
    /// family's shared bytes when it was the last member left. An id that is not known frees nothing; a second removal of
    /// one id frees nothing.
    pub fn take(&mut self, id: &str) -> u64 {
        let Some((family, bytes)) = self.items.remove(id) else {
            return 0;
        };
        let shared = match family.and_then(|f| self.families.get_mut(&f)) {
            Some((left, shared)) => {
                *left = left.saturating_sub(1);
                if *left == 0 {
                    std::mem::take(shared)
                } else {
                    0
                }
            }
            None => 0,
        };
        bytes + shared
    }

    /// What [`Freeing::take`] of item ID would free now, and takes nothing.
    pub fn would_free(&self, id: &str) -> u64 {
        let Some((family, bytes)) = self.items.get(id) else {
            return 0;
        };
        let last = family
            .as_ref()
            .and_then(|f| self.families.get(f))
            .map_or(0, |(left, shared)| if *left == 1 { *shared } else { 0 });
        bytes + last
    }

    /// What removing IDS together frees, from now (a clone of the accounting: nothing is taken).
    pub fn freed_of<S: AsRef<str>>(&self, ids: impl IntoIterator<Item = S>) -> u64 {
        let mut f = self.clone();
        ids.into_iter().map(|id| f.take(id.as_ref())).sum()
    }

    /// The members of item ID's family (itself included); just the item when it has none.
    pub fn family_of(&self, id: &str) -> Vec<String> {
        match self.items.get(id) {
            Some((Some(fam), _)) => self
                .items
                .iter()
                .filter(|(_, (f, _))| f.as_ref() == Some(fam))
                .map(|(i, _)| i.clone())
                .collect(),
            Some(_) => vec![id.to_string()],
            None => vec![],
        }
    }
}

/// The bytes that removing GOING (ids) from ITEMS frees: the one rule of the module doc.
pub fn freed(items: &[DiskItem], going: &BTreeSet<&str>) -> u64 {
    let mut f = Freeing::new(items);
    items
        .iter()
        .filter(|i| going.contains(i.id.as_str()))
        .map(|i| f.take(&i.id))
        .sum()
}

/// What drgnx holds that a removal of everything would free: every item but an unknown folder, which no pass takes. The
/// limits read it of items with their real sizes ([`super::real`]).
pub fn ours(items: &[DiskItem]) -> u64 {
    Freeing::new(items.iter().filter(|i| i.kind != ItemKind::Unknown)).total()
}

/// Whether the size of each item that [`ours`] counts is read. While one is not, that total is not known, and nothing may be
/// judged by it.
pub fn all_read<'a>(items: impl IntoIterator<Item = &'a DiskItem>) -> bool {
    let mut counted = items.into_iter().filter(|i| i.kind != ItemKind::Unknown);
    counted.all(|i| i.sizing.settled())
}
