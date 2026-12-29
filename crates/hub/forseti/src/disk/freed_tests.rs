//! test-pattern: pure (D) property: files hold extents, a clone family holds one common set of them, and the bytes a
//! removal frees are the extents that no file outside the removal holds (the model). The rule of [`super::freed`] and
//! the quota step of the plan must agree with the model for any family shape, subset and order.

use std::collections::BTreeSet;

use proptest::prelude::*;

use super::freed::{Freeing, Sizing, freed, ours};
use super::plan::{Df, Pass, PlanPins, Why, plan_noted};
use super::policy::{DiskPolicy, defaults_kind};
use super::value::Entry;
use super::{DiskItem, GB, ItemKind};
use crate::model::JobTrust;

const NOW: u64 = 10_000_000;
const OLD: u64 = NOW - 5 * 86_400;
const MB: u64 = 1_000_000;

/// A family: how many members, the sizes (MB) of the extents all members hold, and each member's own extents.
#[derive(Clone, Debug)]
struct Fam {
    common: Vec<u64>,
    own: Vec<Vec<u64>>,
}

fn fams() -> impl Strategy<Value = Vec<Fam>> {
    prop::collection::vec(
        (
            prop::collection::vec(1u64..400, 1..4),
            prop::collection::vec(prop::collection::vec(1u64..400, 0..3), 1..4),
        )
            .prop_map(|(common, own)| Fam { common, own }),
        1..5,
    )
}

/// The model: each extent's size and the files that hold it; and the items as the register would report them.
struct World {
    extents: Vec<(u64, BTreeSet<usize>)>,
    items: Vec<DiskItem>,
}

fn item(id: String, bytes: u64, shared: u64, family: Option<String>) -> DiskItem {
    DiskItem {
        id,
        kind: ItemKind::Output,
        owner: "alpha".into(),
        machine: "m".into(),
        bytes,
        shared,
        family,
        sizing: Sizing::default(),
        last_used: OLD,
        created: OLD,
        name: None,
        budget_bytes: None,
        trust: JobTrust::Private,
    }
}

fn world(fams: &[Fam]) -> World {
    let mut w = World {
        extents: vec![],
        items: vec![],
    };
    for (f, fam) in fams.iter().enumerate() {
        let k = fam.own.len();
        let first = w.items.len();
        let files: BTreeSet<usize> = (first..first + k).collect();
        // a family of one holds nothing shared: its common extents are its own
        let shared_set = k >= 2;
        let common: u64 = fam.common.iter().map(|s| s * MB).sum();
        for s in &fam.common {
            w.extents.push((s * MB, files.clone()));
        }
        for (m, own) in fam.own.iter().enumerate() {
            let mut bytes: u64 = own.iter().map(|s| s * MB).sum();
            for s in own {
                w.extents.push((s * MB, BTreeSet::from([first + m])));
            }
            if !shared_set {
                bytes += common;
            }
            w.items.push(item(
                format!("f{f}m{m}"),
                bytes,
                if shared_set { common } else { 0 },
                shared_set.then(|| format!("f{f}")),
            ));
        }
    }
    w
}

/// What removing the files GOING really frees: the extents none of whose holders stays.
fn model(w: &World, going: &BTreeSet<usize>) -> u64 {
    w.extents
        .iter()
        .filter(|(_, holders)| holders.is_subset(going) && !holders.is_empty())
        .map(|(size, _)| size)
        .sum()
}

proptest! {
    // freed(S) is what an extent-set model frees, for any subset; ours is freed(everything); the order of the removals
    // never changes the sum
    #[test]
    fn freed_equals_the_extent_model(
        f in fams(),
        pick in prop::collection::vec(any::<bool>(), 16),
        seed in any::<u64>(),
    ) {
        let w = world(&f);
        let going: BTreeSet<usize> = (0..w.items.len()).filter(|i| pick[i % pick.len()]).collect();
        let ids: BTreeSet<&str> = going.iter().map(|i| w.items[*i].id.as_str()).collect();
        prop_assert_eq!(freed(&w.items, &ids), model(&w, &going));
        let all: BTreeSet<usize> = (0..w.items.len()).collect();
        prop_assert_eq!(ours(&w.items), model(&w, &all));
        // another order frees the same
        let mut order: Vec<&str> = ids.iter().copied().collect();
        order.sort_by_key(|id| (id.len() as u64).wrapping_mul(seed) ^ id.bytes().map(u64::from).sum::<u64>().wrapping_mul(seed | 1));
        let mut fr = Freeing::new(&w.items);
        let sum: u64 = order.iter().map(|id| fr.take(id)).sum();
        prop_assert_eq!(sum, model(&w, &going));
        // a second removal of an item frees nothing
        for id in &order {
            prop_assert_eq!(fr.take(id), 0);
        }
    }
}

fn entry(i: &DiskItem) -> Entry {
    Entry {
        item: i.clone(),
        cost_s: Some(1.0),
        uses: 1.0,
        decayed_at: NOW,
    }
}

fn policy(quota: u64, max_removals: u32) -> DiskPolicy {
    let mut p = DiskPolicy {
        stop_floor: 2 * GB,
        clean_below: 8 * GB,
        clean_to: 12 * GB,
        total: 5_000 * GB,
        reserve: 0,
        share_copy_cap: crate::share::COPY_CAP_BYTES,
        max_removals,
        max_pass_s: 60,
        quota: Some(quota),
        ..DiskPolicy::default()
    };
    for k in ItemKind::ALL {
        p.kinds.insert(k, defaults_kind(k));
    }
    p
}

proptest! {
    // The quota pass takes a family whole or not at all, never a pinned one, never an item whose size is not read, and it
    // either meets the quota by what it counts or takes nothing and says why.
    #[test]
    fn the_quota_pass_removes_only_whole_families_and_counts_what_it_frees(
        f in fams(),
        pin in prop::collection::vec(0u8..6, 16),
        quota_mb in 0u64..3000,
        max_removals in 1u32..8,
    ) {
        let mut w = world(&f);
        // a pin or an unread size on some items: 0 free, 1 user pin, 2 running, 3 size not read yet
        let mut pins = PlanPins::default();
        let mut stays: BTreeSet<String> = BTreeSet::new();
        for (n, it) in w.items.iter_mut().enumerate() {
            match pin[n % pin.len()] {
                1 => { pins.user.insert(it.id.clone()); stays.insert(it.id.clone()); }
                2 => { pins.active.insert(it.id.clone()); stays.insert(it.id.clone()); }
                3 => { it.sizing = Sizing::Measuring; it.bytes = 0; stays.insert(it.id.clone()); }
                _ => {}
            }
        }
        let entries: Vec<Entry> = w.items.iter().map(entry).collect();
        let p = policy(quota_mb * MB, max_removals);
        let pass = Pass { df: Df { total: 100_000 * GB, avail: 90_000 * GB }, trash_pending: 0, idle: true, now: NOW };
        let (out, short) = plan_noted(&pass, &entries, &pins, &p);
        let removed: BTreeSet<&str> = out.iter().map(|e| e.id.as_str()).collect();
        prop_assert!(out.iter().all(|e| e.why == Why::Quota), "{out:?}");
        // never a pinned, running or unread item, and never half a family
        for id in &removed {
            prop_assert!(!stays.contains(*id), "{id} stays");
            let fam = w.items.iter().find(|i| i.id == *id).and_then(|i| i.family.clone());
            if let Some(fam) = fam {
                for m in w.items.iter().filter(|i| i.family.as_ref() == Some(&fam)) {
                    prop_assert!(removed.contains(m.id.as_str()), "half of {fam}: {} stays", m.id);
                }
            }
        }
        prop_assert!(out.len() <= max_removals as usize);
        let now_ours = ours(&w.items);
        let counted = freed(&w.items, &removed);
        let unread = w.items.iter().any(|i| !i.sizing.settled());
        match short.into_iter().next() {
            // a quota the plan could not meet takes no live item and tells the shortfall
            Some(s) => {
                prop_assert!(!unread, "a total that is not known has no shortfall: {s:?}");
                prop_assert!(out.is_empty(), "{out:?} went for a quota that stays unmet");
                prop_assert!(s.over > 0);
                prop_assert!(s.holder.is_some() || w.items.iter().all(|i| i.bytes + i.shared == 0));
            }
            None if unread => prop_assert!(out.is_empty(), "{out:?} went for a total that is not known"),
            None => {
                // what it removed brings the owner's own bytes to the quota, by what it counted
                prop_assert!(
                    now_ours.saturating_sub(counted) <= quota_mb * MB || out.len() as u32 + 3 > max_removals,
                    "ours {now_ours} counted {counted} quota {}", quota_mb * MB
                );
            }
        }
    }
}

// A shortfall names the pinned member of a family and its family.
#[test]
fn a_family_with_a_pinned_member_stays_whole_and_the_shortfall_names_it() {
    let seed = item("seed".into(), 100 * MB, 3000 * MB, Some("fam".into()));
    let clone = item("clone".into(), 5 * MB, 3000 * MB, Some("fam".into()));
    let other = item("other".into(), 50 * MB, 0, None);
    let entries: Vec<Entry> = [&seed, &clone, &other].into_iter().map(entry).collect();
    let mut pins = PlanPins::default();
    pins.user.insert("clone".into());
    let p = policy(1000 * MB, 64);
    let pass = Pass {
        df: Df {
            total: 100_000 * GB,
            avail: 90_000 * GB,
        },
        trash_pending: 0,
        idle: true,
        now: NOW,
    };
    let (out, short) = plan_noted(&pass, &entries, &pins, &p);
    // the quota stays unmet: the free item stays too (the disk plan review of 2026-12-20); the family stays whole
    assert!(out.is_empty(), "{out:?}");
    let holder = short
        .into_iter()
        .next()
        .and_then(|s| s.holder)
        .expect("a holder");
    assert_eq!(holder.id, "clone");
    assert_eq!(holder.family.as_deref(), Some("fam"));
    assert_eq!(holder.by, super::plan::HeldBy::UserPin);
    assert_eq!(holder.bytes, 3105 * MB);
}

// A seed and its clone count their shared bytes once, so a quota that the pair meets by one copy's bytes is met.
#[test]
fn a_clone_pair_counts_its_shared_bytes_once() {
    let a = item("a".into(), 0, 4000 * MB, Some("fam".into()));
    let b = item("b".into(), 0, 4000 * MB, Some("fam".into()));
    assert_eq!(ours(&[a.clone(), b.clone()]), 4000 * MB);
    let both: BTreeSet<&str> = ["a", "b"].into();
    let one: BTreeSet<&str> = ["a"].into();
    assert_eq!(freed(&[a.clone(), b.clone()], &both), 4000 * MB);
    assert_eq!(freed(&[a, b], &one), 0);
}

// A size that is not read is not a size: the item is never planned for any step.
#[test]
fn an_item_whose_size_is_not_read_is_never_planned() {
    let mut a = item("a".into(), 0, 0, None);
    a.sizing = Sizing::Measuring;
    let entries = [entry(&a)];
    let mut p = policy(0, 64);
    p.quota = Some(0);
    let pass = Pass {
        df: Df {
            total: 100 * GB,
            avail: GB,
        },
        trash_pending: 0,
        idle: true,
        now: NOW,
    };
    let (out, _) = plan_noted(&pass, &entries, &PlanPins::default(), &p);
    assert!(out.is_empty(), "{out:?}");
    // the same item, read, may go
    let mut read = a.clone();
    read.sizing = Sizing::default();
    read.bytes = 10 * MB;
    let (out, _) = plan_noted(&pass, &[entry(&read)], &PlanPins::default(), &p);
    assert_eq!(out.len(), 1);
    // a read that failed still ends the wait: the item counts its blocks and may go
    let mut failed = read;
    failed.sizing = Sizing::Unreadable {
        why: "too many extents".into(),
    };
    let (out, _) = plan_noted(&pass, &[entry(&failed)], &PlanPins::default(), &p);
    assert_eq!(out.len(), 1);
}

// [D] (review of the flat folder, 2026-12-28) No budget is judged by a total that is not known, whether the item that is not
// read is at rest or not. The floors go by the free space, so they take what was read.
#[test]
fn a_total_that_is_not_known_is_judged_by_no_budget_and_the_floors_act() {
    let big = item("big".into(), 10 * GB, 0, None);
    let mut late = item("late".into(), 0, 0, None);
    late.sizing = Sizing::Measuring;
    let mut p = policy(GB, 64);
    p.total = GB;
    p.reserve = 0;
    if let Some(k) = p.kinds.get_mut(&big.kind) {
        k.max = Some(GB);
    }
    let pass = |avail: u64| Pass {
        df: Df {
            total: 100_000 * GB,
            avail,
        },
        trash_pending: 0,
        idle: true,
        now: NOW,
    };
    let free = 90_000 * GB;
    let known = PlanPins::default();
    let held = PlanPins {
        unread: true,
        ..PlanPins::default()
    };
    let (out, _) = plan_noted(&pass(free), &[entry(&big)], &known, &p);
    assert_eq!(out.len(), 1, "the row can fail");
    for (items, pins) in [
        (vec![entry(&big), entry(&late)], &known),
        (vec![entry(&big)], &held),
    ] {
        let (out, short) = plan_noted(&pass(free), &items, pins, &p);
        let for_a_budget = |e: &&super::plan::Evict| (2..=5).contains(&e.step);
        assert_eq!(out.iter().filter(for_a_budget).count(), 0, "{out:?}");
        assert!(short.is_empty(), "{short:?}");
        let (out, _) = plan_noted(&pass(0), &items, pins, &p);
        assert_eq!((out.len(), out[0].step), (1, 1), "{out:?}");
    }
}
