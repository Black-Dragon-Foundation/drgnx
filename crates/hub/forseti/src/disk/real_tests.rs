//! test-pattern: pure (D): the items, the used bytes of each disk and the policy are values the test gives.

use super::*;
use crate::disk::pass::why_due;
use crate::disk::plan::{Df, Pass, PlanPins, plan};
use crate::disk::policy::{DiskPolicy, defaults_kind};
use crate::disk::{GB, ItemKind, freed};
use crate::model::JobTrust;

const NOW: u64 = 10_000_000;

fn item(id: &str, kind: ItemKind, gb: u64) -> DiskItem {
    DiskItem {
        id: id.into(),
        kind,
        owner: "alpha".into(),
        machine: "m".into(),
        bytes: gb * GB,
        // over each `min-age`, under each `keep`
        last_used: NOW - 7200,
        created: NOW - 7200,
        name: None,
        budget_bytes: None,
        shared: 0,
        family: None,
        sizing: Default::default(),
        trust: JobTrust::Private,
    }
}

fn entry(item: DiskItem) -> Entry {
    Entry {
        item,
        cost_s: Some(600.0),
        uses: 1.0,
        decayed_at: NOW,
    }
}

/// A policy of TOTAL gigabytes, with no floor that matters.
fn policy(total: u64) -> DiskPolicy {
    let kinds = ItemKind::ALL.into_iter().map(|k| (k, defaults_kind(k)));
    DiskPolicy {
        stop_floor: GB,
        clean_below: 2 * GB,
        clean_to: 3 * GB,
        total: total * GB,
        reserve: 0,
        max_removals: 64,
        kinds: kinds.collect(),
        ..DiskPolicy::default()
    }
}

fn volume(key: &str, used: Option<u64>, ids: &[&str]) -> Volume {
    Volume {
        key: key.into(),
        used: used.map(|gb| gb * GB),
        ids: ids.iter().map(|i| i.to_string()).collect(),
    }
}

/// What a pass over ITEMS removes, with the sizes by RATES.
fn removed(items: &[DiskItem], rates: &Rates, pins: &PlanPins, p: &DiskPolicy) -> Vec<String> {
    let pass = Pass {
        df: Df {
            total: 500 * GB,
            avail: 100 * GB,
        },
        trash_pending: 0,
        idle: true,
        now: NOW,
    };
    let entries = rates.entries(items.iter().cloned().map(entry).collect());
    let pins = PlanPins {
        estimate: rates.estimate(),
        ..pins.clone()
    };
    let out = plan(&pass, &entries, &pins, p);
    out.into_iter().map(|e| e.id).collect()
}

/// A job folder, and the parts of three results (100 GB in the count before compression), two of them clones.
fn compressed() -> Vec<DiskItem> {
    let clone = |id: &str| DiskItem {
        shared: 20 * GB,
        family: Some("f".into()),
        ..item(id, ItemKind::Output, 10)
    };
    vec![
        item("jobs/x.1", ItemKind::JobFolder, 20),
        clone("part:old"),
        clone("part:older"),
        item("part:new", ItemKind::Output, 40),
    ]
}

const ALL: [&str; 4] = ["jobs/x.1", "part:old", "part:older", "part:new"];

/// The user: "make the limit count real bytes on disk". 100 GB in the count that take 30 GB on the disk are under a limit of
/// 50 GB, for `total` and for the quota: nothing starts a pass and a pass removes nothing. The count alone would remove.
#[test]
fn compressed_and_shared_items_under_the_limit_stay() {
    let items = compressed();
    let rates = Rates::of(&items, &[volume("a", Some(30), &ALL)]);
    let df = Df {
        total: 500 * GB,
        avail: 100 * GB,
    };
    for quota in [None, Some(50 * GB)] {
        let mut p = policy(if quota.is_some() { 1000 } else { 50 });
        p.quota = quota;
        let none = PlanPins::default();
        assert!(!removed(&items, &Rates::default(), &none, &p).is_empty());
        assert_eq!(removed(&items, &rates, &none, &p), Vec::<String>::new());
        let over = |items: &[DiskItem]| {
            matches!(
                why_due(items, &p, df, 0, &|_| true),
                Some(crate::disk::pass::Why::Quota { .. })
            )
        };
        assert!(over(&items));
        assert!(!over(&rates.items(items.clone())));
    }
    let held = freed::ours(&rates.items(items.clone()));
    assert!(held.abs_diff(30 * GB) < 10, "the used bytes: {held}");
}

/// The reverse: 100 GB in the count that take 60 GB are over 50 GB. The job folder and the older results go for it by
/// value, and the newest result stays.
#[test]
fn real_bytes_over_the_limit_go_in_the_order() {
    let items = compressed();
    let rates = Rates::of(&items, &[volume("a", Some(60), &ALL)]);
    let pins = PlanPins {
        latest: ["part:new".to_string()].into(),
        ..Default::default()
    };
    let mut p = policy(1000);
    p.quota = Some(50 * GB);
    let got = removed(&items, &rates, &pins, &p);
    assert!(!got.is_empty(), "60 GB are over 50 GB");
    assert!(!got.contains(&"part:new".to_string()), "{got:?}");
    p.quota = Some(30 * GB);
    let got = removed(&items, &rates, &pins, &p);
    assert_eq!(got.len(), 3, "{got:?}");
    assert!(!got.contains(&"part:new".to_string()), "{got:?}");
    // the newest goes too when the others are not enough
    p.quota = Some(20 * GB);
    assert_eq!(
        removed(&items, &rates, &pins, &p).last().unwrap(),
        "part:new"
    );
}

/// Each disk has its own rate: a compressed one lowers no size on another, the used bytes of a shared disk are over the count
/// and change nothing, and a disk that does not answer gives the count.
#[test]
fn each_disk_has_its_own_rate() {
    let items = [
        item("a", ItemKind::Output, 40),
        item("b", ItemKind::Cache, 10),
        item("c", ItemKind::Cache, 10),
        item("d", ItemKind::Image, 5),
    ];
    let volumes = [
        volume("one", Some(10), &["a"]),
        volume("two", Some(300), &["b"]),
        volume("three", None, &["c"]),
    ];
    let rates = Rates::of(&items, &volumes);
    let got: Vec<u64> = rates
        .items(items.to_vec())
        .iter()
        .map(|i| i.bytes / GB)
        .collect();
    assert_eq!(got, [10, 10, 10, 5]);
    assert!(rates.estimate());
    assert!(!Rates::of(&items, &volumes[1..]).estimate());
}

/// A kind's `max` takes no newest result while the sizes are an estimate and drgnx is under its limits. With exact sizes, or
/// over `total`, it does. What a running job holds counts for the limits.
#[test]
fn an_estimate_costs_no_newest_result() {
    let items = [item("part:new", ItemKind::Output, 40)];
    let mut pins = PlanPins {
        latest: ["part:new".to_string()].into(),
        ..Default::default()
    };
    let mut p = policy(100);
    p.kinds.get_mut(&ItemKind::Output).unwrap().max = Some(10 * GB);
    let rates = Rates::of(&items, &[volume("a", Some(20), &["part:new"])]);
    assert_eq!(removed(&items, &rates, &pins, &p), Vec::<String>::new());
    assert_eq!(removed(&items, &Rates::default(), &pins, &p), ["part:new"]);
    pins.held_bytes = 90 * GB;
    assert_eq!(removed(&items, &rates, &pins, &p), ["part:new"]);
}
