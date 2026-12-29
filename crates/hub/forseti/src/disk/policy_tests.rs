//! test-pattern: pure (D): sizes, settings and disk totals are values the test gives; nothing reads a disk or a clock.

use std::collections::BTreeMap;

use super::policy::*;
use super::{DAY_S, GB, ItemKind};
use crate::model::MachineRole;

fn near(got: u64, want_gb: f64) -> bool {
    (got as f64 / GB as f64 - want_gb).abs() < 0.1
}

fn raw() -> RawPolicy {
    RawPolicy::default()
}

/// [D] pure (spec §5.2): the defaults are the table's numbers for a 256 GB laptop (workstation), a 475 GB desktop and a
/// 4 TB server (dedicated), to a tenth of a gigabyte, and the kind shares of `total` follow.
#[test]
fn the_defaults_scale_for_256_475_and_4000_gb() {
    let rows = [
        (256, MachineRole::Shared, [5.1, 20.5, 30.7, 64.0]),
        (475, MachineRole::Dedicated, [9.5, 38.0, 57.0, 237.5]),
        (4000, MachineRole::Dedicated, [20.0, 80.0, 120.0, 2000.0]),
    ];
    for (gb, profile, [s, f_low, f_high, total]) in rows {
        let (p, notices) = resolve(gb * GB, profile, &raw(), OwnerCaps::default());
        assert!(notices.is_empty(), "{gb} GB: {notices:?}");
        assert!(near(p.stop_floor, s), "{gb} GB: S {}", p.stop_floor);
        assert!(
            near(p.clean_below, f_low),
            "{gb} GB: F_low {}",
            p.clean_below
        );
        assert!(near(p.clean_to, f_high), "{gb} GB: F_high {}", p.clean_to);
        assert!(near(p.total, total), "{gb} GB: total {}", p.total);
        assert!(!p.hash.is_empty(), "{gb} GB: the policy has a hash");
    }
    let (p, _) = resolve(
        475 * GB,
        MachineRole::Dedicated,
        &raw(),
        OwnerCaps::default(),
    );
    assert!(near(p.budget(ItemKind::Output), 106.9), "pool 45 %");
    assert!(near(p.budget(ItemKind::Artifact), 47.5), "artifact 20 %");
    assert!(
        near(p.budget(ItemKind::Slot), 11.9),
        "work 5 %, a slot is in it"
    );
    assert!(
        near(p.reserve, 23.75),
        "5 % of the disk is under 25 % of total"
    );
}

/// [D] pure (Review Focus 2): a 14 GB hosted disk keeps the floors it has today (stop 2 GB, evict 4 GB), the chain
/// `S < F_low < F_high < T` holds, and `total` fits the disk. A change in one floor changes the hash.
#[test]
fn a_tiny_disk_gets_a_consistent_policy() {
    let (p, notices) = resolve(14 * GB, MachineRole::Shared, &raw(), OwnerCaps::default());
    assert!(notices.is_empty(), "{notices:?}");
    assert_eq!(p.stop_floor, 2 * GB);
    assert_eq!(p.clean_below, 4 * GB);
    assert!(p.stop_floor < p.clean_below && p.clean_below < p.clean_to && p.clean_to < 14 * GB);
    assert!(p.total <= 14 * GB && p.total > 0);
    assert!(p.reserve <= p.total);
    let (q, _) = resolve(
        14 * GB,
        MachineRole::Shared,
        &RawPolicy {
            stop_floor: Some(Size::Bytes(GB)),
            ..raw()
        },
        OwnerCaps::default(),
    );
    assert_ne!(p.hash, q.hash);
}

/// [D] pure (spec §5.2): the owner's quota only lowers `total`, and the owner's floor only raises `S` and the floors
/// above it. A cap that would give less free space changes nothing.
#[test]
fn the_owners_caps_only_add_free_space() {
    let at = |caps| resolve(475 * GB, MachineRole::Dedicated, &raw(), caps).0;
    let base = at(OwnerCaps::default());
    let low_quota = at(OwnerCaps {
        quota: Some(100 * GB),
        floor: None,
    });
    assert_eq!(low_quota.total, 100 * GB);
    assert_eq!(low_quota.quota, Some(100 * GB));
    assert!(low_quota.reserve <= 25 * GB, "the reserve follows total");
    let high_quota = at(OwnerCaps {
        quota: Some(400 * GB),
        floor: None,
    });
    assert_eq!(
        high_quota.total, base.total,
        "a quota above total raises nothing"
    );
    let high_floor = at(OwnerCaps {
        quota: None,
        floor: Some(30 * GB),
    });
    assert_eq!(high_floor.stop_floor, 30 * GB);
    assert!(high_floor.clean_below > 30 * GB && high_floor.clean_to > high_floor.clean_below);
    assert_eq!(
        high_floor.clean_below - high_floor.stop_floor,
        base.clean_below - base.stop_floor
    );
    let low_floor = at(OwnerCaps {
        quota: None,
        floor: Some(GB),
    });
    assert_eq!(
        low_floor.stop_floor, base.stop_floor,
        "a floor under S changes nothing"
    );
}

/// [D] pure (spec §5.4): sizes are `N%`, `+N%`, `NGB` or `NGiB`, times `Ns`, `Nm`, `Nh`, `Nd`; anything else is
/// refused, with a sentence.
#[test]
fn sizes_and_times_parse_or_refuse() {
    assert_eq!(parse_size("2%").unwrap(), Size::Pct(2.0));
    assert_eq!(parse_size("+4%").unwrap(), Size::PlusPct(4.0));
    assert_eq!(parse_size("20GB").unwrap(), Size::Bytes(20 * GB));
    assert_eq!(parse_size("20GiB").unwrap(), Size::Bytes(20 << 30));
    assert_eq!(parse_size("1.5GB").unwrap(), Size::Bytes(GB + GB / 2));
    for bad in ["", "abc", "-1GB", "101%", "5", "10XB", "+4GB", "%", "2 %"] {
        let e = parse_size(bad).expect_err(bad);
        assert!(
            !e.message().is_empty(),
            "{bad:?} is refused with a sentence"
        );
    }
    assert_eq!(parse_duration("30s").unwrap(), 30);
    assert_eq!(parse_duration("15m").unwrap(), 900);
    assert_eq!(parse_duration("2h").unwrap(), 7200);
    assert_eq!(parse_duration("3d").unwrap(), 3 * DAY_S);
    for bad in ["", "3", "3w", "-1d", "1.5h", "d", "3 d"] {
        assert!(parse_duration(bad).is_err(), "{bad:?}");
    }
}

/// A project's budget; zero when the project has none (so a missing entry fails an assertion, not an index).
fn at(m: &BTreeMap<String, u64>, project: &str) -> u64 {
    m.get(project).copied().unwrap_or(0)
}

fn claims(v: &[(&str, f64)]) -> BTreeMap<String, f64> {
    v.iter().map(|(k, s)| (k.to_string(), *s)).collect()
}

/// [D] pure (Review Focus 4): two projects that each claim 80 % scale by one half, so each has 40 % of the budget;
/// a third with no share still competes in the 20 % left (the floor), by value.
#[test]
fn claims_over_100_percent_scale_and_an_unset_project_still_competes() {
    let (each, rest) = child_budgets(100 * GB, &claims(&[("a", 0.8), ("b", 0.8)]), true, 0.2);
    assert!(
        near(at(&each, "a"), 40.0) && near(at(&each, "b"), 40.0),
        "{each:?}"
    );
    assert!(near(rest, 20.0), "{rest}");
    let (each, rest) = child_budgets(100 * GB, &claims(&[("a", 0.3), ("b", 0.2)]), true, 0.2);
    assert!(
        near(at(&each, "a"), 30.0) && near(at(&each, "b"), 20.0),
        "claims under the cap stand: {each:?}"
    );
    assert!(
        near(rest, 50.0),
        "the unset projects get what no claim took: {rest}"
    );
}

/// [D] pure (spec §5.4.1 step 2): a claim of 100 % leaves the unset floor to the projects with no share; with no such
/// project it takes the whole budget, and claims over 100 % scale to 100 %.
#[test]
fn a_claim_of_100_percent_leaves_the_unset_floor() {
    let (each, rest) = child_budgets(100 * GB, &claims(&[("a", 1.0)]), true, 0.2);
    assert!(near(at(&each, "a"), 80.0), "{each:?}");
    assert!(near(rest, 20.0), "{rest}");
    let (each, rest) = child_budgets(100 * GB, &claims(&[("a", 1.0)]), false, 0.2);
    assert!(near(at(&each, "a"), 100.0), "{each:?}");
    assert_eq!(rest, 0);
    let (each, _) = child_budgets(100 * GB, &claims(&[("a", 0.9), ("b", 0.9)]), false, 0.2);
    assert!(
        near(at(&each, "a"), 50.0) && near(at(&each, "b"), 50.0),
        "{each:?}"
    );
}

/// [D] pure (spec §5.4.1): a child `max-age` of 30 days under a parent's 14 days becomes 14 days and is named once; a
/// lower value stands; `keep-newest` above the parent's, a `max` above the parent's and the style `never` are clamped.
#[test]
fn a_child_value_above_its_parent_is_clamped_and_named() {
    let parent = KindPolicy {
        max_age_s: Some(14 * DAY_S),
        keep_newest: Some(2),
        max: Some(50 * GB),
        style: Style::Value,
        ..defaults_kind(ItemKind::Cache)
    };
    let child = KindPolicy {
        max_age_s: Some(30 * DAY_S),
        ..parent.clone()
    };
    let (got, clamped) = clamp_child(&parent, &child);
    assert_eq!(got.max_age_s, Some(14 * DAY_S));
    assert_eq!(clamped.len(), 1, "{clamped:?}");
    assert_eq!(clamped[0].key, "max-age");

    let lower = KindPolicy {
        max_age_s: Some(7 * DAY_S),
        ..parent.clone()
    };
    let (got, clamped) = clamp_child(&parent, &lower);
    assert_eq!(got.max_age_s, Some(7 * DAY_S));
    assert!(clamped.is_empty(), "{clamped:?}");

    let greedy = KindPolicy {
        keep_newest: Some(5),
        max: Some(80 * GB),
        style: Style::Never,
        ..parent.clone()
    };
    let (got, clamped) = clamp_child(&parent, &greedy);
    assert_eq!(got.keep_newest, Some(2));
    assert_eq!(got.max, Some(50 * GB));
    assert_eq!(got.style, Style::Value, "never is the user's to give");
    let keys: Vec<_> = clamped.iter().map(|c| c.key).collect();
    assert_eq!(keys, ["max", "keep-newest", "style"]);
}

/// [D] pure (spec §5.4 "Validation"): a floor chain out of order falls back to the built-in three together, with one
/// notice per key that names where it was set; kind shares over 100 % scale to 100 %, with a notice.
#[test]
fn a_floor_chain_out_of_order_falls_back_with_a_notice() {
    let mut from = BTreeMap::new();
    from.insert(
        "disk.stop-floor".to_string(),
        "user settings.toml:3".to_string(),
    );
    from.insert(
        "disk.clean-below".to_string(),
        "machine settings.toml:9".to_string(),
    );
    let bad = RawPolicy {
        stop_floor: Some(Size::Bytes(100 * GB)),
        clean_below: Some(Size::Bytes(50 * GB)),
        from,
        ..raw()
    };
    let (p, notices) = resolve(475 * GB, MachineRole::Dedicated, &bad, OwnerCaps::default());
    let (built_in, _) = resolve(
        475 * GB,
        MachineRole::Dedicated,
        &raw(),
        OwnerCaps::default(),
    );
    assert_eq!(p.stop_floor, built_in.stop_floor);
    assert_eq!(p.clean_below, built_in.clean_below);
    assert_eq!(p.clean_to, built_in.clean_to);
    assert_eq!(notices.len(), 1, "{notices:?}");
    let text = format!("{} {}", notices[0].key, notices[0].text);
    assert!(
        text.contains("user settings.toml:3") && text.contains("machine settings.toml:9"),
        "{text}"
    );
}

/// [D] pure (spec §5.4): shares that add up to more than 100 % scale to 100 %, and a notice says so.
#[test]
fn kind_shares_over_100_percent_scale_to_100() {
    let mut kinds = BTreeMap::new();
    for k in [ItemKind::Output, ItemKind::Artifact] {
        kinds.insert(
            k,
            RawKind {
                share: Some(0.9),
                ..RawKind::default()
            },
        );
    }
    let (p, notices) = resolve(
        475 * GB,
        MachineRole::Dedicated,
        &RawPolicy { kinds, ..raw() },
        OwnerCaps::default(),
    );
    let sum: f64 = [
        ItemKind::Output,
        ItemKind::Artifact,
        ItemKind::Cache,
        ItemKind::Image,
        ItemKind::JobFolder,
    ]
    .iter()
    .map(|k| p.kind(*k).share)
    .sum();
    assert!((sum - 1.0).abs() < 1e-9, "{sum}");
    assert_eq!(notices.len(), 1, "{notices:?}");
}

/// [D] pure (spec §12): the one backup rotation is the `store-backup` kind's: 7 daily, 4 Sundays, 3 update sets and 5 GiB
/// when nothing is set, and each set key changes its own number.
#[test]
fn the_backup_rotation_follows_the_store_backup_keys() {
    assert_eq!(
        rotation(&raw()),
        Rotation {
            daily: 7,
            weekly: 4,
            sets: 3,
            max_bytes: 5 << 30
        }
    );
    let mut kinds = BTreeMap::new();
    kinds.insert(
        ItemKind::StoreBackup,
        RawKind {
            keep_newest: Some(10),
            max: Some(Size::Bytes(GB)),
            ..RawKind::default()
        },
    );
    let set = RawPolicy {
        kinds,
        keep_weekly: Some(2),
        keep_sets: Some(1),
        ..raw()
    };
    assert_eq!(
        rotation(&set),
        Rotation {
            daily: 10,
            weekly: 2,
            sets: 1,
            max_bytes: GB
        }
    );
}

/// [D] pure (disk budget, option B, 2026-12-14): the blob store's bytes are in the artifact class, so the class budget
/// sees the largest bytes of the runner; the store keeps no share of its own.
#[test]
fn the_blob_store_is_in_the_artifact_class() {
    use super::policy::class_of;
    assert_eq!(class_of(ItemKind::Blobs), ItemKind::Artifact);
    assert_eq!(class_of(ItemKind::Artifact), ItemKind::Artifact);
    assert_eq!(defaults_kind(ItemKind::Blobs).share, 0.0);
}

/// [D] pure (runner content store): the blob store is one item that the engine reports and never plans: its kind is a
/// named kind of the report, never by age (any idle time), never by value or budget (`Style::Never`, no share).
#[test]
fn the_blob_store_never_goes_by_age_or_budget() {
    use super::{DiskItem, ItemState, state_of};
    use crate::model::JobTrust;
    use std::collections::BTreeSet;

    assert!(ItemKind::ALL.contains(&ItemKind::Blobs));
    assert_eq!(ItemKind::Blobs.name(), "blobs");
    let k = defaults_kind(ItemKind::Blobs);
    assert_eq!(k.idle_s, None);
    assert_eq!(k.style, Style::Never);
    assert_eq!(k.share, 0.0);
    assert_eq!((k.max, k.max_age_s, k.keep_s), (None, None, None));
    let item = DiskItem {
        id: "blobs".into(),
        kind: ItemKind::Blobs,
        owner: String::new(),
        machine: String::new(),
        bytes: 1 << 30,
        last_used: 0,
        created: 0,
        name: None,
        budget_bytes: None,
        shared: 0,
        family: None,
        sizing: Default::default(),
        trust: JobTrust::PrivateKeys,
    };
    let none = BTreeSet::new();
    let r = DiskPolicy::default();
    for now in [0, 10 * DAY_S, 1000 * DAY_S] {
        assert_eq!(
            state_of(&item, now, &none, &none, &r),
            ItemState::Pinned,
            "idle for {now} s"
        );
    }
}

/// [D] pure (audit C8, 2026-12-17: a `disk-policy` frame and a stored policy of an older hub lacked `share_copy_cap`, and
/// every job of the new runner was refused): a policy that lacks a field a later build added reads with its default.
#[test]
fn a_policy_of_an_older_hub_reads_with_the_default_share_copy_cap() {
    let (p, _) = resolve(
        475 * GB,
        MachineRole::Dedicated,
        &raw(),
        OwnerCaps::default(),
    );
    let mut doc = serde_json::to_value(&p).unwrap();
    let gone = doc.as_object_mut().unwrap().remove("share_copy_cap");
    assert!(gone.is_some(), "the policy has the field to remove");
    let old: DiskPolicy = serde_json::from_value(doc).expect("an older policy reads");
    assert_eq!(old.share_copy_cap, crate::share::COPY_CAP_BYTES);
}

/// [D] pure: the depth of a build's result is 8, or what `disk.stack-max` says; a policy of an older hub has the default.
#[test]
fn the_depth_of_a_result_is_a_setting_with_the_default_8() {
    let depth = |raw: &RawPolicy| {
        let role = MachineRole::Dedicated;
        resolve(475 * GB, role, raw, OwnerCaps::default()).0
    };
    assert_eq!(depth(&raw()).stack_max, 8);
    let set = RawPolicy {
        stack_max: Some(4),
        ..raw()
    };
    assert_eq!(depth(&set).stack_max, 4);
    let mut doc = serde_json::to_value(depth(&set)).unwrap();
    let gone = doc.as_object_mut().unwrap().remove("stack_max");
    assert!(gone.is_some(), "the policy has the field to remove");
    let old: DiskPolicy = serde_json::from_value(doc).expect("an older policy reads");
    assert_eq!(old.stack_max, 8);
}

/// [D] pure (the wire): a policy of a hub that has no `idle_s` reads a kind with none (the kind never ages), and a
/// policy that has it reads it back.
#[test]
fn a_policy_of_an_older_hub_reads_a_kind_with_no_idle_age() {
    let p = builtin(900 * GB, MachineRole::Dedicated);
    let mut doc = serde_json::to_value(&p).unwrap();
    let kinds = doc["kinds"].as_object_mut().unwrap();
    for k in kinds.values_mut() {
        assert!(k.as_object_mut().unwrap().remove("idle_s").is_some());
    }
    let old: DiskPolicy = serde_json::from_value(doc).expect("an older policy reads");
    assert_eq!(old.kind(ItemKind::Output).idle_s, None);
    let new: DiskPolicy = serde_json::from_value(serde_json::to_value(&p).unwrap()).unwrap();
    assert_eq!(new.kind(ItemKind::Output).idle_s, Some(DAY_S));
}

/// [D] pure: a resolved policy carries each kind's idle age, so a runner that took its policy from the hub reports the
/// ages the policy says; a kind with no age stays pinned in it.
#[test]
fn a_built_in_policy_carries_the_idle_ages() {
    let p = builtin(900 * GB, MachineRole::Dedicated);
    assert_eq!(p.kind(ItemKind::Output).idle_s, Some(DAY_S));
    assert_eq!(p.kind(ItemKind::Recording).idle_s, Some(30 * DAY_S));
    assert_eq!(p.kind(ItemKind::Cache).idle_s, Some(3 * DAY_S));
    assert_eq!(p.kind(ItemKind::Blobs).idle_s, None);
}
