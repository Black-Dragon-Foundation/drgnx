//! test-pattern: pure (D): every time is a number the test gives; nothing reads a clock.

use super::policy::{KindPolicy, defaults_kind};
use super::value::*;
use super::{DiskItem, GB, ItemKind};
use crate::model::JobTrust;

const HL: u64 = 3 * 86_400;
const NOW: u64 = 10_000_000;

fn entry(bytes: u64, cost_s: Option<f64>, uses: f64, decayed_at: u64) -> Entry {
    Entry {
        item: DiskItem {
            id: "i".into(),
            kind: ItemKind::Cache,
            owner: "alpha".into(),
            machine: "m".into(),
            bytes,
            last_used: decayed_at,
            created: decayed_at,
            name: None,
            budget_bytes: None,
            shared: 0,
            family: None,
            sizing: Default::default(),
            trust: JobTrust::Private,
        },
        cost_s,
        uses,
        decayed_at,
    }
}

fn kind() -> KindPolicy {
    KindPolicy {
        cost_prior: 600.0,
        half_life_s: HL,
        ..defaults_kind(ItemKind::Cache)
    }
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9 * b.abs().max(1.0)
}

/// [D] pure (spec §5.1): the use count halves each half-life, and a use adds one to the decayed count.
#[test]
fn uses_halve_each_half_life() {
    assert!(close(decay(8.0, NOW, NOW, HL), 8.0));
    assert!(close(decay(8.0, NOW, NOW + HL, HL), 4.0));
    assert!(close(decay(8.0, NOW, NOW + 2 * HL, HL), 2.0));
    assert!(close(decay(8.0, NOW, NOW + HL / 2, HL), 8.0 / 2f64.sqrt()));
    let mut e = entry(GB, Some(100.0), 8.0, NOW);
    used(&mut e, NOW + HL, HL);
    assert!(close(e.uses, 5.0), "{}", e.uses);
    assert_eq!(e.decayed_at, NOW + HL);
}

/// [D] pure (spec §5.1): an item nobody uses falls toward zero by itself, and so does its value.
#[test]
fn an_unused_item_falls_toward_zero() {
    let e = entry(GB, Some(1000.0), 4.0, NOW);
    let fresh = value(&e, NOW, &kind()).per_gb;
    let old = value(&e, NOW + 30 * HL, &kind()).per_gb;
    assert!(fresh > 0.0 && old > 0.0);
    assert!(old < fresh * 1e-8, "{old} against {fresh}");
}

/// [D] pure (Review Focus 5): a `decayed_at` in the future counts as now: the count is not decayed and not raised, so
/// the item has no more value than at its last use, and a use then restarts the clock at now.
#[test]
fn a_last_use_in_the_future_counts_as_now() {
    assert!(close(decay(4.0, NOW + 5_000_000, NOW, HL), 4.0));
    let future = entry(GB, Some(1000.0), 4.0, NOW + 5_000_000);
    let present = entry(GB, Some(1000.0), 4.0, NOW);
    let (f, p) = (value(&future, NOW, &kind()), value(&present, NOW, &kind()));
    assert!(close(f.per_gb, p.per_gb) && f.per_gb <= 4000.0 + 1e-6);
    let mut e = future;
    used(&mut e, NOW, HL);
    assert!(close(e.uses, 5.0));
    assert_eq!(e.decayed_at, NOW);
}

/// [D] pure (spec §5.1): without a measured cost the kind's prior stands in (CPU-seconds per GB of the item) and the
/// value says so; a measured cost is divided by the gigabytes the eviction frees.
#[test]
fn the_prior_is_used_and_marked_until_measured() {
    let unmeasured = entry(2 * GB, None, 1.0, NOW);
    let v = value(&unmeasured, NOW, &kind());
    assert!(v.prior);
    assert!(close(v.per_gb, 600.0), "{}", v.per_gb);
    let measured = entry(2 * GB, Some(3000.0), 1.0, NOW);
    let v = value(&measured, NOW, &kind());
    assert!(!v.prior);
    assert!(close(v.per_gb, 1500.0), "{}", v.per_gb);
    // an item that frees half the bytes saves the cost per freed gigabyte: twice as valuable to keep
    let half = entry(GB, Some(3000.0), 1.0, NOW);
    let v = value(&half, NOW, &kind());
    assert!(close(v.per_gb, 3000.0), "{}", v.per_gb);
    // an empty item frees nothing: it is never the cheap one to lose
    let empty = entry(0, Some(1.0), 1.0, NOW);
    assert!(value(&empty, NOW, &kind()).per_gb >= 1e18);
}

/// [D] pure (spec §5.1): a pool folder's cost is the median cold cost less the median warm one, over the last five of
/// each, and never below zero; none until both exist.
#[test]
fn a_pool_folder_cost_is_cold_less_warm() {
    let mut c = PartitionCost::default();
    assert_eq!(saving(&c), None);
    c.record(Borrow::Cold, 3420.0);
    assert_eq!(saving(&c), None, "no warm sample yet");
    c.record(Borrow::Warm, 310.0);
    assert!(close(saving(&c).unwrap(), 3110.0));
    for cost in [10.0, 30.0, 20.0, 1.0, 2.0, 3.0] {
        c.record(Borrow::Cold, cost);
        c.record(Borrow::Warm, cost / 10.0);
    }
    assert_eq!(c.cold.len(), 5, "only the last five stay");
    assert_eq!(c.cold, [10.0, 30.0, 20.0, 1.0, 2.0, 3.0][1..].to_vec());
    // cold 30 20 1 2 3: median 3; warm 3 2 .1 .2 .3: median .3
    assert!(close(saving(&c).unwrap(), 2.7), "{:?}", saving(&c));
    let mut worse = PartitionCost::default();
    worse.record(Borrow::Cold, 100.0);
    worse.record(Borrow::Warm, 300.0);
    assert_eq!(saving(&worse), Some(0.0));
}

/// [D] pure (spec §5.1, §7): a borrow of a clone counts as neither cold nor warm.
#[test]
fn a_cloned_borrow_counts_as_neither() {
    let mut c = PartitionCost::default();
    c.record(Borrow::Cloned, 99.0);
    assert!(c.cold.is_empty() && c.warm.is_empty());
    c.record(Borrow::Cold, 500.0);
    c.record(Borrow::Warm, 100.0);
    c.record(Borrow::Cloned, 1.0);
    assert_eq!((c.cold.clone(), c.warm.clone()), (vec![500.0], vec![100.0]));
    assert!(close(saving(&c).unwrap(), 400.0));
}

/// [D] pure (spec §5.5): a report carries each item's value per gigabyte, its measured cost and its decayed uses; an item
/// with no measured cost shows the kind's prior and says so.
#[test]
fn a_report_carries_each_items_value_cost_and_uses() {
    use super::policy::{OwnerCaps, RawPolicy, resolve};
    let (policy, _) = resolve(
        1000 * GB,
        crate::model::MachineRole::Dedicated,
        &RawPolicy::default(),
        OwnerCaps::default(),
    );
    let mut measured = entry(GB, Some(100.0), 2.0, NOW);
    measured.item.id = "cache:measured".into();
    let mut unknown = entry(GB, None, 1.0, NOW);
    unknown.item.id = "cache:unknown".into();
    let got = item_values(&[measured, unknown], NOW, &policy);
    assert_eq!(got.len(), 2, "{got:?}");
    let m = got["cache:measured"];
    assert!(close(m.per_gb, 200.0) && !m.prior, "{m:?}");
    assert_eq!(m.cost_s, Some(100.0));
    assert!(close(m.uses, 2.0));
    let u = got["cache:unknown"];
    assert!(close(u.per_gb, 600.0) && u.prior, "{u:?}");
    assert_eq!(u.cost_s, None);
}

// cache audit A4: the guard also takes a stage's newest folder at the stop floor, so its word never says "not the newest"
#[test]
fn the_not_newest_rule_does_not_claim_the_folder_is_not_the_newest() {
    assert!(
        !super::FolderRule::NotNewest
            .text()
            .contains("not its stage's newest")
    );
}
