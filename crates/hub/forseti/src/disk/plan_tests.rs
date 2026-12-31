//! test-pattern: pure (D): the free space, the trash, the pins and the time are values the test gives; the policy is
//! written out, not resolved, so a plan row never depends on the resolver.

use super::plan::*;
use super::policy::{DiskPolicy, Style, defaults_kind};
use super::value::Entry;
use super::{DAY_S, DiskItem, GB, ItemKind};
use crate::model::JobTrust;

const NOW: u64 = 10_000_000;
const OLD: u64 = NOW - 5 * DAY_S;
const MB: u64 = 1_000_000;

/// An item of MB megabytes whose total cost to make again is COST_S seconds, last used at LAST_USED.
fn e(id: &str, kind: ItemKind, mb: u64, last_used: u64, cost_s: f64) -> Entry {
    Entry {
        item: DiskItem {
            id: id.into(),
            kind,
            owner: "alpha".into(),
            machine: "m".into(),
            bytes: mb * MB,
            last_used,
            created: last_used,
            name: None,
            budget_bytes: None,
            shared: 0,
            family: None,
            sizing: Default::default(),
            trust: JobTrust::Private,
        },
        cost_s: Some(cost_s),
        uses: 1.0,
        decayed_at: NOW,
    }
}

fn named(mut x: Entry, name: &str) -> Entry {
    x.item.name = Some(name.into());
    x
}

/// A cache its owner sized (a declared budget): what costs the most to fill again, whatever the pack calls it.
fn budgeted(mut x: Entry) -> Entry {
    x.item.budget_bytes = Some(15 * GB);
    x
}

/// A policy on a 100 GB disk: S 2, F_low 8, F_high 12, total 50, reserve 5; shares output 45 %, artifact 20 %,
/// cache 15 %, image 15 %, work 5 % (22.5, 10, 7.5, 7.5 and 2.5 GB).
fn pol() -> DiskPolicy {
    let mut p = DiskPolicy {
        stop_floor: 2 * GB,
        clean_below: 8 * GB,
        clean_to: 12 * GB,
        total: 50 * GB,
        reserve: 5 * GB,
        share_copy_cap: crate::share::COPY_CAP_BYTES,
        max_removals: 64,
        max_pass_s: 60,
        ..DiskPolicy::default()
    };
    for k in ItemKind::ALL {
        p.kinds.insert(k, defaults_kind(k));
    }
    p
}

fn pass(avail_gb: u64, idle: bool) -> Pass {
    Pass {
        df: Df {
            total: 100 * GB,
            avail: avail_gb * GB,
        },
        trash_pending: 0,
        idle,
        now: NOW,
    }
}

fn pins(active: &[&str], queued: &[&str], user: &[&str]) -> PlanPins {
    let set = |v: &[&str]| v.iter().map(|s| s.to_string()).collect();
    PlanPins {
        active: set(active),
        queued: set(queued),
        user: set(user),
        ..Default::default()
    }
}

fn run(p: &Pass, items: &[Entry], pn: &PlanPins, pol: &DiskPolicy) -> Vec<Evict> {
    plan(p, items, pn, pol)
}

fn ids(plan: &[Evict]) -> Vec<&str> {
    plan.iter().map(|x| x.id.as_str()).collect()
}

/// [D] pure (spec §5.3 step 1): below the stop floor everything that is not active or pinned by the user goes, the
/// lowest value first, `never` items last, the `min-age` ignored; a queued job's pin yields, after every unpinned item.
#[test]
fn below_s_everything_but_active_and_user_pins_goes_never_last() {
    let mut p = pol();
    p.kinds.get_mut(&ItemKind::Recording).unwrap().style = Style::Never;
    let items = [
        e("a", ItemKind::Cache, 250, OLD, 0.1),
        e("u", ItemKind::Cache, 250, OLD, 0.1),
        e("q", ItemKind::Cache, 250, OLD, 3.0),
        e("v1", ItemKind::Cache, 250, OLD, 1.0),
        e("y", ItemKind::Cache, 250, NOW - 10, 2.0),
        e("v2", ItemKind::Cache, 250, OLD, 4.0),
        e("n", ItemKind::Recording, 250, OLD, 0.1),
    ];
    let got = run(&pass(0, true), &items, &pins(&["a"], &["q"], &["u"]), &p);
    assert_eq!(ids(&got), ["v1", "y", "v2", "q", "n"]);
    for x in &got {
        assert_eq!((x.step, &x.why), (1, &Why::Step(1)), "{x:?}");
        assert_eq!(x.rule, "disk.stop-floor");
    }
    assert!(got[0].score.is_some_and(|s| s > 0.0));
}

/// [D] pure: the job folders past their `keep` are due while other jobs run, all of them; what runs, what a queued job or the
/// user holds, a folder within its `keep` and an item of another kind are not.
#[test]
fn the_job_folders_past_their_keep_are_due_on_a_busy_machine() {
    let mut p = pol();
    p.max_removals = 1;
    let kind = ItemKind::JobFolder;
    let items = [
        e("run", kind, 1, OLD, 1.0),
        e("queued", kind, 1, OLD, 1.0),
        e("user", kind, 1, OLD, 1.0),
        e("today", kind, 1, NOW - DAY_S + 1, 1.0),
        e("cache", ItemKind::Cache, 1, OLD, 1.0),
        e("a", kind, 1, OLD, 1.0),
        e("b", kind, 1, NOW - DAY_S, 2.0),
    ];
    let held = pins(&["run"], &["queued"], &["user"]);
    let got = aged(&pass(90, false), &items, &held, &p, kind);
    let mut due = ids(&got);
    due.sort_unstable();
    assert_eq!(due, ["a", "b"]);
    assert!(got.iter().all(|x| (x.step, &x.why) == (6, &Why::Keep)));
    assert!(run(&pass(90, false), &items, &held, &p).is_empty());
}

/// [D] pure (runner content store): the blob store is never a candidate, at any step, even below the stop floor: it goes
/// only by the removal event of the artifact copies that hold its files, and trashing it would free nothing (each blob
/// is a link of a file of a copy) while the plan counted its bytes as freed.
#[test]
fn the_blob_store_is_never_planned_out_even_below_the_stop_floor() {
    let p = pol();
    let items = [
        e("blobs", ItemKind::Blobs, 900, OLD, 0.1),
        e("c", ItemKind::Cache, 250, OLD, 1.0),
    ];
    for avail in [0, 5, 50] {
        let got = run(&pass(avail, true), &items, &pins(&[], &[], &[]), &p);
        assert!(!ids(&got).contains(&"blobs"), "{avail} GB free: {got:?}");
    }
    let got = run(&pass(0, true), &items, &pins(&[], &[], &[]), &p);
    assert_eq!(ids(&got), ["c"]);
}

/// [D] pure (spec §5.3 step 2; placement spec §7.2): over the owner's quota the unpinned items go, lowest value
/// first; an active item, a user's pin and a queued job's pin stay; the plan stops when what drgnx keeps is back at
/// the quota.
#[test]
fn over_the_quota_user_and_queued_pins_stay() {
    let mut p = pol();
    p.quota = Some(3 * GB);
    let items = [
        e("a", ItemKind::Cache, 1000, OLD, 0.1),
        e("u", ItemKind::Cache, 1000, OLD, 0.2),
        e("q", ItemKind::Cache, 1000, OLD, 0.3),
        e("c1", ItemKind::Cache, 1000, OLD, 2.0),
        e("c2", ItemKind::Cache, 1000, OLD, 1.0),
    ];
    let got = run(&pass(90, true), &items, &pins(&["a"], &["q"], &["u"]), &p);
    assert_eq!(ids(&got), ["c2", "c1"]);
    for x in &got {
        assert_eq!((x.step, &x.why), (2, &Why::Quota), "{x:?}");
        assert!(x.rule.contains("quota"), "{}", x.rule);
    }
}

/// [D] pure (the proof run 10g of 2026-12-13: a 109 GB folder a pin held sat over a 100 GB quota; the disk plan review of
/// 2026-12-20: the free items that went were what the next check needed): a quota that the items that may go cannot meet
/// takes none of them, and the plan says what holds the rest. The folder here is a user's pin: only a running job's
/// folder, a queued job's pin, a stage's newest folder, a folder within its `min-age` and a user's pin hold over the
/// quota.
#[test]
fn a_quota_that_cannot_be_met_takes_no_live_item_and_names_its_biggest_holder() {
    let mut p = pol();
    p.quota = Some(10 * GB);
    let items = [
        e("big", ItemKind::Output, 109_000, OLD, 500.0),
        e("jobs/x.1", ItemKind::JobFolder, 1000, OLD, 1.0),
        e("cache:cargo-home", ItemKind::Cache, 2000, OLD, 30.0),
        e("artifact:gate:p:k", ItemKind::Artifact, 500, OLD, 5.0),
        e("running", ItemKind::JobFolder, 300, OLD, 1.0),
    ];
    let live = pins(&["running"], &[], &["big"]);
    let (got, short) = plan_noted(&pass(90, false), &items, &live, &p);
    assert!(
        got.is_empty(),
        "no free item goes for nothing: {:?}",
        ids(&got)
    );
    let short = short.into_iter().next().expect("the shortfall is told");
    assert_eq!(short.budget, Budget::Quota);
    assert_eq!(
        short.holder,
        Some(Holder {
            id: "big".to_string(),
            bytes: 109_000 * MB,
            by: HeldBy::UserPin,
            family: None,
            role: None,
        })
    );
    // 112.8 GB kept, 10 GB quota, 3.5 GB may go
    assert_eq!(short.over, 112_800 * MB - 10 * GB - 3_500 * MB);
    // a holder that is no pool folder has no role
    assert_eq!(short.holder.map(|h| h.role), Some(None));
}

/// [D] pure (install proof of 2026-12-15: twelve target folders, 344 GB, against a 100 GB quota; cache design P2, 2026-12-17:
/// the quota took the gate's newest folders, and the next gate run built cold) Over the quota, a pool folder that only a keep
/// reason holds (the newest of a stage, a queued job's pin, the `min-age`) stays, like a running job's folder and a user's
/// pin: the quota takes free items only. The plan then says that the quota is below the working set.
#[test]
fn over_the_quota_a_stages_newest_folder_and_a_young_one_stay_and_the_shortfall_says_so() {
    let mut p = pol();
    p.quota = Some(17 * GB);
    let items = [
        e("run", ItemKind::Output, 5000, OLD, 1.0),
        e("usr", ItemKind::Output, 5000, OLD, 1.0),
        e("n2", ItemKind::Output, 5000, OLD + DAY_S, 1.0),
        e("n1", ItemKind::Output, 5000, OLD, 1.0),
        e("young", ItemKind::Output, 5000, NOW - 10, 1.0),
    ];
    let mut pn = pins(&["run"], &[], &["usr"]);
    pn.queued.insert("n1".into());
    pn.queued.insert("n2".into());
    let (got, short) = plan_noted(&pass(90, true), &items, &pn, &p);
    assert!(got.is_empty(), "no free item: {:?}", ids(&got));
    let short = short
        .into_iter()
        .next()
        .expect("the quota is below the working set: the plan says so");
    assert_eq!(short.over, 8 * GB, "25 GB kept, 17 GB quota");
    assert!(short.holder.is_some(), "a holder is named");
}

/// [D] pure (the case of 2026-12-17: the gate's newest folders went first, being the least recently used; the disk plan
/// review of 2026-12-20) Over a quota that is below what the newest folders hold, no stage's newest folder goes and no free
/// item goes for nothing; the shortfall names the biggest newest folder with its role, as holder and as pool folder.
#[test]
fn an_unmet_quota_takes_no_free_item_and_never_a_stages_newest_folder() {
    use crate::model::Role;
    let gate = "output:pool/p/private/gate/tc/target/o1";
    let author = "output:pool/p/private/author/tc/target/o1";
    let clippy = "output:pool/p/private/author/tc/metadata/o1";
    let mut p = pol();
    p.quota = Some(40 * GB);
    let items = [
        // the gate's folder was used least recently: the old order took it first
        e(gate, ItemKind::Output, 25_000, OLD - DAY_S, 600.0),
        e(author, ItemKind::Output, 24_000, OLD + DAY_S, 600.0),
        e(clippy, ItemKind::Output, 20_000, OLD + DAY_S, 300.0),
        e("jobs/x.1", ItemKind::JobFolder, 5_000, OLD, 1.0),
        e("artifact:gate:p:k", ItemKind::Artifact, 13_000, OLD, 5.0),
    ];
    let mut pn = pins(&[], &[], &[]);
    pn.queued
        .extend([gate.into(), author.into(), clippy.into()]);
    pn.roles.extend([
        (gate.to_string(), Role::Gate),
        (author.to_string(), Role::Author),
        (clippy.to_string(), Role::Author),
    ]);
    // not idle: the quota alone acts
    let (got, short) = plan_noted(&pass(90, false), &items, &pn, &p);
    assert!(got.is_empty(), "{:?}", ids(&got));
    let short = short
        .into_iter()
        .next()
        .expect("69 GB of newest folders stay over a 40 GB quota");
    assert_eq!(short.over, 29 * GB);
    let holder = short.holder.expect("a holder");
    assert_eq!(
        (holder.id.as_str(), holder.by, holder.role),
        (gate, HeldBy::QueuedJob, Some(Role::Gate))
    );
    assert_eq!(
        short.pool.map(|f| (f.id, f.bytes, f.role)),
        Some((gate.to_string(), 25 * GB, Some(Role::Gate)))
    );
}

/// [D] pure (cache design P1) The role that is most over its budget gives first: two old folders of equal value, one of each
/// role; the gate's role uses more than its budget (its share of the quota by the demand of its newest folders), so its old
/// folder goes, though the author's old folder sorts first by id.
#[test]
fn the_free_items_of_the_role_over_its_budget_go_first() {
    use crate::model::Role;
    let (a_new, g_new) = (
        "output:pool/p/private/author/tc/target/o1",
        "output:pool/p/private/gate/tc/target/o1",
    );
    let (a_old, g_old) = (
        "output:pool/p/private/author/tc/target/o2",
        "output:pool/p/private/gate/tc/target/o2",
    );
    let mut p = pol();
    // demands 30 and 10 GB: budgets 41.25 and 13.75 GB; the author uses 40, the gate 20
    p.quota = Some(55 * GB);
    let items = [
        e(a_new, ItemKind::Output, 30_000, OLD + DAY_S, 100.0),
        e(g_new, ItemKind::Output, 10_000, OLD + DAY_S, 100.0),
        e(a_old, ItemKind::Output, 10_000, OLD, 100.0),
        e(g_old, ItemKind::Output, 10_000, OLD, 100.0),
    ];
    let mut pn = pins(&[], &[], &[]);
    pn.queued.extend([a_new.into(), g_new.into()]);
    pn.roles.extend([
        (a_new.to_string(), Role::Author),
        (a_old.to_string(), Role::Author),
        (g_new.to_string(), Role::Gate),
        (g_old.to_string(), Role::Gate),
    ]);
    let got = run(&pass(90, true), &items, &pn, &p);
    assert_eq!(ids(&got), [g_old], "{got:?}");
}

/// [D] pure: the newest result of each stage is the last output to go, in the quota's step, at the stop floor, below `F_low`
/// and over `total`: after the ended job folders, the idle slots and the older results, whatever their value, their age and
/// the share of their class. It is an order and no protection: when the others are not enough, it goes too, before the caches.
#[test]
fn the_newest_result_of_each_stage_goes_last_of_the_outputs() {
    // the newest result has the lowest value of all (big, old, cheap), and its class is far over its share
    let items = [
        e("part:new", ItemKind::Output, 40_000, OLD - DAY_S, 1.0),
        e("part:old", ItemKind::Output, 5_000, OLD, 900.0),
        e("part:gone-tree", ItemKind::Output, 5_000, OLD, 900.0),
        e("jobs/x.1", ItemKind::JobFolder, 5_000, OLD, 900.0),
        e("slot:s", ItemKind::Slot, 5_000, OLD, 900.0),
        e("cache:cargo-home", ItemKind::Cache, 1_000, OLD, 1.0),
    ];
    let mut pn = pins(&[], &[], &[]);
    pn.latest.insert("part:new".into());
    let policy = |f: &dyn Fn(&mut DiskPolicy)| {
        let mut p = pol();
        (p.reserve, p.quota, p.total) = (0, None, 1_000 * GB);
        f(&mut p);
        p
    };
    // what the others free alone (20 GB), and 1 GB more than that
    for (more, last) in [(0, false), (GB, true)] {
        let need = 20 * GB + more;
        let cases = [
            ("quota", 90, policy(&|p| p.quota = Some(61 * GB - need))),
            ("total", 90, policy(&|p| p.total = 61 * GB - need)),
            ("stop floor", 0, policy(&|p| p.stop_floor = need)),
            (
                "clean-below",
                0,
                policy(&|p| (p.stop_floor, p.clean_below, p.clean_to) = (0, need, need)),
            ),
        ];
        for (step, free, p) in cases {
            let got = run(&pass(free, true), &items, &pn, &p);
            let got = ids(&got);
            let mut first: Vec<&str> = got.iter().take(4).copied().collect();
            first.sort_unstable();
            assert_eq!(
                first,
                ["jobs/x.1", "part:gone-tree", "part:old", "slot:s"],
                "{step}: {got:?}"
            );
            assert_eq!(
                got.get(4).copied(),
                last.then_some("part:new"),
                "{step}: {got:?}"
            );
            assert_eq!(got.len(), if last { 5 } else { 4 }, "{step}: {got:?}");
        }
    }
}

/// [D] pure (cache design P1) A quota is split in the ratio of the roles' demands, never below a role's demand while the
/// demands fit it; a role with no demand has none.
#[test]
fn the_quota_is_split_by_demand_and_never_below_a_demand_that_fits() {
    use crate::disk::roles::role_budgets;
    use crate::model::Role;
    use std::collections::BTreeMap;
    let d = BTreeMap::from([(Role::Author, 60 * GB), (Role::Gate, 30 * GB)]);
    let b = role_budgets(120 * GB, &d);
    assert_eq!(
        b,
        BTreeMap::from([(Role::Author, 80 * GB), (Role::Gate, 40 * GB)])
    );
    for quota in [90, 100, 150] {
        let b = role_budgets(quota * GB, &d);
        assert!(
            b[&Role::Author] >= 60 * GB && b[&Role::Gate] >= 30 * GB,
            "{quota}: {b:?}"
        );
    }
    // the demands do not fit: the ratio holds
    assert_eq!(
        role_budgets(45 * GB, &d),
        BTreeMap::from([(Role::Author, 30 * GB), (Role::Gate, 15 * GB)])
    );
    // no demand: no budget; no demands at all: none
    let one = BTreeMap::from([(Role::Author, 10 * GB), (Role::Gate, 0)]);
    assert_eq!(
        role_budgets(100 * GB, &one),
        BTreeMap::from([(Role::Author, 100 * GB), (Role::Gate, 0)])
    );
    assert!(role_budgets(100 * GB, &BTreeMap::new()).is_empty());
}

mod props {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(128))]

        // [P] Whatever the items, the pins and the quota: step 2 never names an item that is active, user-pinned, queued or a
        // stage's newest folder, and after its removals what is kept is at most the quota or the plan says why it is not.
        #[test]
        fn step_2_never_names_a_held_item_and_the_quota_is_met_or_told(
            sizes in proptest::collection::vec(1u64..30, 1..10),
            held in proptest::collection::vec(0u8..4, 10),
            quota_gb in 1u64..150,
        ) {
            let mut p = pol();
            p.quota = Some(quota_gb * GB);
            let items: Vec<Entry> = sizes
                .iter()
                .enumerate()
                .map(|(i, mb)| e(&format!("o{i}"), if i % 2 == 0 { ItemKind::Output } else { ItemKind::Cache }, mb * 1000, OLD, 1.0 + i as f64))
                .collect();
            let mut pn = PlanPins::default();
            for (i, h) in held.iter().take(items.len()).enumerate() {
                let id = format!("o{i}");
                match h {
                    1 => _ = pn.active.insert(id),
                    2 => _ = pn.user.insert(id),
                    3 => _ = pn.queued.insert(id),
                    _ => {}
                }
            }
            let (got, short) = plan_noted(&pass(90, true), &items, &pn, &p);
            for x in got.iter().filter(|x| x.step == 2) {
                for set in [&pn.active, &pn.user, &pn.queued] {
                    prop_assert!(!set.contains(&x.id), "{} is held", x.id);
                }
            }
            let gone: std::collections::BTreeSet<&str> = got.iter().map(|x| x.id.as_str()).collect();
            let kept: u64 = items.iter().filter(|i| !gone.contains(i.item.id.as_str())).map(|i| i.item.bytes).sum();
            prop_assert!(kept <= quota_gb * GB || !short.is_empty(), "kept {kept} over the quota with no shortfall");
        }

        // [P] (the disk plan review of 2026-12-20, option A) Whatever the items, the dead ones, the pins and the budgets: a
        // budget step (2, 4, 5) whose budget the plan reports unmet named no live item for it, and one it names no shortfall
        // for is met after the pass.
        #[test]
        fn no_budget_step_takes_a_live_item_for_a_budget_it_cannot_meet(
            sizes in proptest::collection::vec(1u64..30, 1..10),
            held in proptest::collection::vec(0u8..6, 10),
            quota_gb in 1u64..150,
            total_gb in 1u64..150,
            max_gb in proptest::option::of(1u64..100),
        ) {
            let mut p = pol();
            p.quota = Some(quota_gb * GB);
            p.total = total_gb * GB;
            p.reserve = 0;
            p.kinds.get_mut(&ItemKind::Output).unwrap().max = max_gb.map(|g| g * GB);
            let items: Vec<Entry> = sizes
                .iter()
                .enumerate()
                .map(|(i, mb)| e(&format!("o{i}"), if i % 2 == 0 { ItemKind::Output } else { ItemKind::Artifact }, mb * 1000, OLD, 1.0 + i as f64))
                .collect();
            let mut pn = PlanPins::default();
            for (i, h) in held.iter().take(items.len()).enumerate() {
                let id = format!("o{i}");
                match h {
                    1 => _ = pn.active.insert(id),
                    2 => _ = pn.user.insert(id),
                    3 => _ = pn.queued.insert(id),
                    4 => _ = pn.dead.insert(id),
                    _ => {}
                }
            }
            let (got, short) = plan_noted(&pass(90, true), &items, &pn, &p);
            let unmet = |b: Budget| short.iter().any(|s| s.budget == b);
            for x in &got {
                let live = !pn.dead.contains(&x.id);
                let budget = match (x.step, &x.why) {
                    (2, _) => Some(Budget::Quota),
                    (4, Why::Budget(k)) => Some(Budget::Max(*k)),
                    (5, _) => Some(Budget::Total),
                    _ => None,
                };
                if let Some(b) = budget {
                    prop_assert!(!(live && unmet(b)), "{} is live and went for {b:?}, which stays unmet", x.id);
                }
            }
            let gone: std::collections::BTreeSet<&str> = got.iter().map(|x| x.id.as_str()).collect();
            let kept: u64 = items.iter().filter(|i| !gone.contains(i.item.id.as_str())).map(|i| i.item.bytes).sum();
            prop_assert!(kept <= quota_gb * GB || unmet(Budget::Quota), "kept {kept} over the quota with no shortfall");
            prop_assert!(kept <= total_gb * GB || unmet(Budget::Total) || unmet(Budget::Quota), "kept {kept} over total with no shortfall");
        }
    }
}

/// [D] pure: items that may go freely meet the quota alone: the held pool folders stay.
#[test]
fn a_quota_the_free_items_meet_leaves_the_held_pool_folders() {
    let mut p = pol();
    p.quota = Some(5 * GB);
    let items = [
        e("newest", ItemKind::Output, 5000, OLD, 1.0),
        e("c", ItemKind::Cache, 5000, OLD, 1.0),
    ];
    let mut pn = pins(&[], &[], &[]);
    pn.queued.insert("newest".into());
    let got = run(&pass(90, true), &items, &pn, &p);
    assert_eq!(ids(&got), ["c"]);
}

/// [D] pure (R-G open item 3: the message said "held by a job or a pin" for a pool folder that was only the newest of its
/// stage): the holder of an unmet quota names what holds it, one reason per kind of hold.
#[test]
fn the_holder_of_an_unmet_quota_names_what_holds_it() {
    let mut p = pol();
    p.quota = Some(10 * GB);
    let held_by = |pn: &PlanPins, last_used: u64| {
        let items = [
            e("big", ItemKind::Output, 109_000, last_used, 500.0),
            e("jobs/x.1", ItemKind::JobFolder, 1000, OLD, 1.0),
        ];
        let (_, short) = plan_noted(&pass(90, false), &items, pn, &p);
        short
            .into_iter()
            .next()
            .expect("the shortfall is told")
            .holder
            .map(|h| h.by)
    };
    let with = |f: fn(&mut PlanPins)| {
        let mut pn = PlanPins::default();
        f(&mut pn);
        pn
    };
    let old = held_by(&with(|pn| _ = pn.active.insert("big".into())), OLD);
    assert_eq!(old, Some(HeldBy::Running));
    let user = held_by(&with(|pn| _ = pn.user.insert("big".into())), OLD);
    assert_eq!(user, Some(HeldBy::UserPin));
    // a newest folder yields as a queued job's pin does: below the stop floor it goes after every unpinned item
    let items = [
        e("big", ItemKind::Cache, 100, OLD, 0.1),
        e("other", ItemKind::Cache, 100, OLD, 500.0),
    ];
    let pn = with(|pn| _ = pn.queued.insert("big".into()));
    let got = run(&pass(0, true), &items, &pn, &pol());
    assert_eq!(ids(&got), ["other", "big"]);
}

/// [D] pure: the same items with the big folder not held by a pin (a dead pool key): it goes first, and the quota is met
/// by it alone, so no job folder, cache or artifact is named.
#[test]
fn a_dead_folder_over_the_quota_goes_first_and_alone() {
    let mut p = pol();
    p.quota = Some(100 * GB);
    let items = [
        e(
            "output:pool/p/private/author/sha256:old/target/o1",
            ItemKind::Output,
            109_000,
            OLD,
            500.0,
        ),
        e("jobs/x.1", ItemKind::JobFolder, 1000, OLD, 1.0),
        e("cache:cargo-home", ItemKind::Cache, 2000, OLD, 30.0),
        e("artifact:gate:p:k", ItemKind::Artifact, 500, OLD, 5.0),
    ];
    let live = pins(
        &[],
        &["jobs/x.1", "cache:cargo-home", "artifact:gate:p:k"],
        &[],
    );
    let (got, short) = plan_noted(&pass(90, true), &items, &live, &p);
    assert_eq!(
        ids(&got),
        ["output:pool/p/private/author/sha256:old/target/o1"]
    );
    assert!(short.is_empty(), "{short:?}");
}

/// [D] pure (proof run 10j: a new image key made the old image's folders dead; the plan ordered them by value with the
/// live ones): a dead item is taken before any live one, whatever its value. An old dead folder that cost a lot to make
/// goes before a cheap live one; the live ones keep the value order. This holds at every step that names items (the quota,
/// the stop floor, F_low) and for a dead item of any kind, and a pin still holds a dead item.
#[test]
fn a_dead_item_goes_before_any_live_one_whatever_its_value() {
    let dead = "output:pool/p/private/author/sha256:old/target/o1";
    let items = [
        e(dead, ItemKind::Output, 1000, OLD, 900.0),
        e(
            "output:pool/p/private/author/sha256:new/target/o1",
            ItemKind::Output,
            1000,
            OLD,
            1.0,
        ),
        e(
            "output:pool/p/private/author/sha256:new/target/o2",
            ItemKind::Output,
            1000,
            OLD,
            2.0,
        ),
    ];
    let live = "output:pool/p/private/author/sha256:new/target/o1";
    let with_dead = PlanPins {
        dead: [dead.to_string()].into(),
        ..pins(&[], &[], &[])
    };
    // 3 GB kept, the quota 2 GB: one removal. By value the cheap live folder goes; with the dead one named, it goes
    let mut p2 = pol();
    p2.quota = Some(2 * GB);
    let got = run(&pass(90, true), &items, &pins(&[], &[], &[]), &p2);
    assert_eq!(ids(&got).first().copied(), Some(live), "by value: {got:?}");
    let got = run(&pass(90, true), &items, &with_dead, &p2);
    assert_eq!(ids(&got), [dead], "{got:?}");
    // two removals needed: the dead one, then the live ones by value
    p2.quota = Some(GB);
    let got = run(&pass(90, true), &items, &with_dead, &p2);
    assert_eq!(
        ids(&got),
        [dead, live],
        "the dead first, the live by value: {got:?}"
    );
    // below the stop floor too: the dead one first, whatever its value
    let got = run(&pass(1, false), &items, &with_dead, &pol());
    assert_eq!(ids(&got).first().copied(), Some(dead), "{got:?}");
    // a pin holds a dead item as it holds any: the quota leaves it
    let pinned = PlanPins {
        queued: [dead.to_string()].into(),
        ..with_dead.clone()
    };
    p2.quota = Some(2 * GB);
    let got = run(&pass(90, true), &items, &pinned, &p2);
    assert!(!ids(&got).contains(&dead), "{got:?}");
}

/// [D] pure: of the dead items the oldest goes first, whatever its value. A flat folder counts the files that it has with the
/// parts under it: when it goes before them, they still hold these files, and the pass counts bytes that did not come free.
#[test]
fn of_the_dead_items_the_oldest_goes_first() {
    let made = |mut x: Entry, at: u64| {
        x.item.created = at;
        x
    };
    let items = [
        made(e("flat", ItemKind::Output, 4000, OLD, 1.0), 3),
        made(e("part-b", ItemKind::Output, 10, OLD, 900.0), 2),
        made(e("part-a", ItemKind::Output, 10, OLD, 950.0), 1),
        e("live", ItemKind::Output, 1000, OLD, 1.0),
    ];
    let dead = PlanPins {
        dead: ["flat", "part-a", "part-b"].map(String::from).into(),
        ..pins(&[], &[], &[])
    };
    let mut p = pol();
    p.quota = Some(2 * GB);
    let got = run(&pass(90, false), &items, &dead, &p);
    assert_eq!(ids(&got), ["part-a", "part-b", "flat"], "over the quota");
    let got = run(&pass(1, false), &items, &dead, &pol());
    assert_eq!(ids(&got)[..3], ["part-a", "part-b", "flat"], "a full disk");
}

/// [D] pure (runner disk guard): over the quota the items go by what they cost to make again, the cheapest first: idle
/// outputs before an image artifact, an image artifact before the image-build cache, whatever their value
/// says (a build cache that was cheap in seconds but is slow to fill again must not go before 1 GB of idle outputs).
#[test]
fn over_the_quota_what_is_cheap_to_make_again_goes_first() {
    let mut p = pol();
    p.quota = Some(GB);
    let items = [
        budgeted(named(
            e("cache:image-build", ItemKind::Cache, 1000, OLD, 0.1),
            "image-build",
        )),
        e("artifact:gate:p:k", ItemKind::Artifact, 1000, OLD, 0.2),
        e("out1", ItemKind::Output, 1000, OLD, 50.0),
        e("out2", ItemKind::Output, 1000, OLD, 60.0),
    ];
    let got = run(&pass(90, true), &items, &pins(&[], &[], &[]), &p);
    assert_eq!(ids(&got), ["out1", "out2", "artifact:gate:p:k"]);
    assert!(got.iter().all(|x| x.why == Why::Quota), "{got:?}");
}

/// [D] pure (the user, 2026-12-12: the guard took sccache, 7.3 GB, and the image-build cache and kept 155 GiB of idle
/// outputs): a cache with a declared budget is a cache its owner sized, and it goes after every other cache and every
/// image, whatever its name and whatever its value says. The plan knows no cache by name.
#[test]
fn a_cache_with_a_budget_goes_last_over_the_quota_whatever_it_is_called() {
    let mut p = pol();
    p.quota = Some(GB);
    let items = [
        budgeted(named(
            e("cache:objects", ItemKind::Cache, 1000, OLD, 0.1),
            "objects",
        )),
        named(e("cache:pkgs", ItemKind::Cache, 1000, OLD, 5.0), "pkgs"),
        e("artifact:gate:p:k", ItemKind::Artifact, 1000, OLD, 0.2),
        e("out1", ItemKind::Output, 1000, OLD, 50.0),
    ];
    let got = run(&pass(90, true), &items, &pins(&[], &[], &[]), &p);
    assert_eq!(
        ids(&got),
        ["out1", "cache:pkgs", "artifact:gate:p:k"],
        "the budgeted cache stays; it is the last of four"
    );
}

/// [D] pure (runner disk guard, step 1): below the stop floor the order is the cost to make again as well: outputs, then
/// other caches, then the cache with a budget, whatever the value of each says.
#[test]
fn below_s_what_is_cheap_to_make_again_goes_first_too() {
    let items = [
        budgeted(named(
            e("cache:objects", ItemKind::Cache, 250, OLD, 0.1),
            "objects",
        )),
        named(e("cache:pkgs", ItemKind::Cache, 250, OLD, 5.0), "pkgs"),
        e("out1", ItemKind::Output, 250, OLD, 500.0),
    ];
    let got = run(&pass(0, true), &items, &pins(&[], &[], &[]), &pol());
    assert_eq!(ids(&got), ["out1", "cache:pkgs", "cache:objects"]);
    assert!(got.iter().all(|x| x.step == 1), "{got:?}");
}

/// [D] pure (runner disk guard, step 3): below `F_low` with the cache class over its share, the cache without a budget
/// goes before the one with a budget, though the value of the second is lower.
#[test]
fn below_f_low_the_budgeted_cache_stays_when_another_one_is_enough() {
    // the caches hold 10 GB of a 7.5 GB share; `keep` holds the reserve, so only the caches can go
    let items = [
        budgeted(named(
            e("cache:objects", ItemKind::Cache, 4000, OLD, 0.1),
            "objects",
        )),
        named(e("cache:pkgs", ItemKind::Cache, 6000, OLD, 4.0), "pkgs"),
        e("keep", ItemKind::Output, 5000, OLD, 1e9),
    ];
    let got = run(&pass(6, true), &items, &PlanPins::default(), &pol());
    assert_eq!(ids(&got), ["cache:pkgs"], "{got:?}");
    assert_eq!(
        (got[0].step, &got[0].why),
        (3, &Why::Budget(ItemKind::Cache))
    );
}

/// [D] pure (runner disk guard, step 3): below `F_low` with every class in budget, what is cheap to make again goes
/// first: an output before a cache, though the cache is the cheaper by value.
#[test]
fn below_f_low_in_budget_the_cheap_class_goes_first() {
    // `keep` holds the reserve: it is the item of the highest value, and it never leaves drgnx under 5 GB
    let items = [
        e("o1", ItemKind::Output, 4000, OLD, 900.0),
        named(e("cache:pkgs", ItemKind::Cache, 1000, OLD, 0.1), "pkgs"),
        e("keep", ItemKind::Output, 6000, OLD, 1e9),
    ];
    let got = run(&pass(6, true), &items, &PlanPins::default(), &pol());
    assert_eq!(ids(&got), ["o1", "cache:pkgs"], "{got:?}");
    assert!(got.iter().all(|x| x.step == 3), "{got:?}");
}

/// [D] pure (runner disk guard): a quota that could not be read is none, not zero: step 2 does not run, and the steps
/// for free space still do.
#[test]
fn an_unknown_quota_takes_nothing_and_free_space_still_acts() {
    let p = pol();
    assert_eq!(p.quota, None);
    let items = [
        e("c1", ItemKind::Cache, 4000, OLD, 1.0),
        e("c2", ItemKind::Cache, 4000, OLD, 2.0),
        e("c3", ItemKind::Cache, 4000, OLD, 3.0),
    ];
    // plenty free: nothing goes
    assert!(run(&pass(90, false), &items, &pins(&[], &[], &[]), &p).is_empty());
    // below F_low: step 3 acts, no step 2 among them
    let got = run(&pass(5, false), &items, &pins(&[], &[], &[]), &p);
    assert!(!got.is_empty());
    assert!(got.iter().all(|x| x.step == 3), "{got:?}");
}

/// [D] pure (placement spec §7.2, switch-rel10): what drgnx keeps is twice the quota, and one queued job's artifact,
/// the item of the lowest value, is pinned among caches: the quota names only caches, never the queued pin; with no
/// cache beside it, the quota names nothing.
#[test]
fn the_quota_never_takes_a_queued_pin() {
    let mut p = pol();
    p.quota = Some(10 * GB);
    let mut items = vec![e("artifact:gate:p:k", ItemKind::Artifact, 10_000, OLD, 0.1)];
    for n in 0..10 {
        items.push(e(&format!("c{n}"), ItemKind::Cache, 1000, OLD, 50.0));
    }
    let queued = pins(&[], &["artifact:gate:p:k"], &[]);
    let got = run(&pass(90, true), &items, &queued, &p);
    assert_eq!(got.len(), 10, "{:?}", ids(&got));
    assert!(
        got.iter().all(|x| x.id.starts_with('c')),
        "the quota took a queued pin: {:?}",
        ids(&got)
    );
    let mut tight = pol();
    tight.quota = Some(GB);
    assert!(run(&pass(90, true), &items[..1], &queued, &tight).is_empty());
}

/// [D] pure (placement spec §7.2, decision 4): below the stop floor the unpinned items go first (lowest value
/// first), then the queued jobs' pins (lowest value first), and the `never` items last of all.
#[test]
fn step_1_takes_queued_pins_last_before_never() {
    let mut p = pol();
    p.kinds.get_mut(&ItemKind::Recording).unwrap().style = Style::Never;
    let items = [
        e("q1", ItemKind::Cache, 250, OLD, 0.1),
        e("q2", ItemKind::Cache, 250, OLD, 0.2),
        e("c1", ItemKind::Cache, 250, OLD, 5.0),
        e("c2", ItemKind::Cache, 250, OLD, 9.0),
        e("n", ItemKind::Recording, 250, OLD, 0.01),
    ];
    let got = run(&pass(0, true), &items, &pins(&[], &["q2", "q1"], &[]), &p);
    assert_eq!(ids(&got), ["c1", "c2", "q1", "q2", "n"]);
    assert!(got.iter().all(|x| x.step == 1), "{got:?}");
}

/// [D] pure (spec §5.3 step 3): below `F_low` the plan cleans up to `F_high`; a class over its share goes first even
/// when another kind holds a cheaper item; with every class in budget the lowest value goes; no removal takes drgnx
/// under the reserve.
#[test]
fn below_f_low_cleans_to_f_high_over_shares_first_never_under_reserve() {
    // the pool is over its share (30 of 22.5 GB); the cache item is cheaper but the cache is in budget
    let items = [
        e("p1", ItemKind::Output, 10_000, OLD, 100.0),
        e("p2", ItemKind::Output, 10_000, OLD, 200.0),
        e("p3", ItemKind::Output, 10_000, OLD, 300.0),
        e("c1", ItemKind::Cache, 1000, OLD, 1.0),
    ];
    let got = run(&pass(6, true), &items, &PlanPins::default(), &pol());
    assert_eq!(ids(&got), ["p1"], "6 + 10 GB is over F_high");
    assert_eq!(
        (got[0].step, &got[0].why),
        (3, &Why::Budget(ItemKind::Output))
    );
    assert_eq!(got[0].rule, "disk.kinds.output.share");

    // every class in budget: lowest value first, and the pool folder would leave 0 GB, under the 5 GB reserve
    let items = [
        e("p", ItemKind::Output, 10_000, OLD, 100.0),
        e("c1", ItemKind::Cache, 4000, OLD, 4.0),
    ];
    let got = run(&pass(6, true), &items, &PlanPins::default(), &pol());
    assert_eq!(ids(&got), ["c1"]);
    assert_eq!((got[0].step, &got[0].why), (3, &Why::Step(3)));
    assert_eq!(got[0].rule, "disk.clean-below");
}

/// [D] pure (spec §5.3 step 4): a kind over its hard `max` loses items in its own style's order until it is under;
/// `lru` takes the oldest even when it is the most valuable.
#[test]
fn a_kind_over_its_max_goes_in_its_style() {
    let mut p = pol();
    let cache = p.kinds.get_mut(&ItemKind::Cache).unwrap();
    cache.max = Some(3 * GB);
    cache.style = Style::Lru;
    let items = [
        e("c1", ItemKind::Cache, 1500, NOW - 3 * DAY_S, 50.0),
        e("c2", ItemKind::Cache, 1500, NOW - 2 * DAY_S, 40.0),
        e("c3", ItemKind::Cache, 1500, NOW - DAY_S, 1.0),
    ];
    let got = run(&pass(90, true), &items, &PlanPins::default(), &p);
    assert_eq!(ids(&got), ["c1"], "4.5 GB less the oldest is the cap");
    assert_eq!(
        (got[0].step, &got[0].why),
        (4, &Why::Budget(ItemKind::Cache))
    );
    assert_eq!(got[0].rule, "disk.kinds.cache.max");
}

/// [D] pure (spec §5.3 step 5): with `total` over, the classes over their share lose items first, the one with the
/// largest excess first, even when an in-budget kind holds the cheapest item; the plan stops at `total`.
#[test]
fn total_over_takes_kinds_over_their_share() {
    let items = [
        e("p1", ItemKind::Output, 10_000, OLD, 100.0),
        e("p2", ItemKind::Output, 10_000, OLD, 200.0),
        e("p3", ItemKind::Output, 10_000, OLD, 300.0),
        e("a1", ItemKind::Artifact, 5000, OLD, 1.0),
        e("c1", ItemKind::Cache, 5000, OLD, 500.0),
        e("c2", ItemKind::Cache, 5000, OLD, 600.0),
        e("c3", ItemKind::Cache, 5000, OLD, 700.0),
        e("c4", ItemKind::Cache, 5000, OLD, 800.0),
    ];
    let got = run(&pass(90, true), &items, &PlanPins::default(), &pol());
    assert_eq!(
        ids(&got),
        ["c1"],
        "55 GB against 50: the cache is 12.5 over its share, the pool 7.5"
    );
    assert_eq!((got[0].step, &got[0].why), (5, &Why::Total));
    assert_eq!(got[0].rule, "disk.total");
}

/// [D] pure (disk budget, option B): the blob store's bytes count in the artifact class, so with `total` over the artifact
/// copies go first, the cheapest first, although the store itself is never planned; before, the class held only the
/// copies' own bytes and sat at its share, so the cheap cache went in the artifact's place.
#[test]
fn total_over_takes_artifact_copies_for_the_blob_bytes() {
    let items = [
        e("blobs", ItemKind::Blobs, 42_000, OLD, 0.1),
        e("a1", ItemKind::Artifact, 5000, OLD, 1.0),
        e("a2", ItemKind::Artifact, 5000, OLD, 500.0),
        e("c1", ItemKind::Cache, 2000, OLD, 10.0),
        e("o1", ItemKind::Output, 2000, OLD, 1000.0),
    ];
    let got = run(&pass(90, true), &items, &PlanPins::default(), &pol());
    assert_eq!(
        ids(&got),
        ["a1", "a2"],
        "56 GB against 50: the artifact class (52 GB with the store) is the one over its 10 GB share"
    );
    assert!(got.iter().all(|x| x.why == Why::Total));
}

/// [D] pure (spec §5.3 step 6): an item unused past its `max-age`, or past its `keep` once its owner ended it, goes at
/// any free space; a `never` kind, an active item, a pinned item and a younger one stay.
#[test]
fn max_age_and_keep_go_at_any_free_space() {
    let mut p = pol();
    p.kinds.get_mut(&ItemKind::Cache).unwrap().max_age_s = Some(14 * DAY_S);
    let items = [
        e("old", ItemKind::Cache, 100, NOW - 20 * DAY_S, 1000.0),
        e("fresh", ItemKind::Cache, 100, NOW - 10 * DAY_S, 1.0),
        e("pinned", ItemKind::Cache, 100, NOW - 20 * DAY_S, 1.0),
        e("jf-done", ItemKind::JobFolder, 100, NOW - 2 * DAY_S, 1.0),
        e("jf-recent", ItemKind::JobFolder, 100, NOW - 3600, 1.0),
        e("jf-active", ItemKind::JobFolder, 100, NOW - 20 * DAY_S, 1.0),
        e("rec", ItemKind::Recording, 100, NOW - 40 * DAY_S, 1.0),
    ];
    p.kinds.get_mut(&ItemKind::Recording).unwrap().style = Style::Never;
    let got = run(
        &pass(90, true),
        &items,
        &pins(&["jf-active"], &[], &["pinned"]),
        &p,
    );
    let mut by_id: Vec<_> = got
        .iter()
        .map(|x| (x.id.as_str(), x.step, x.why.clone(), x.rule.as_str()))
        .collect();
    by_id.sort_by_key(|x| x.0);
    assert_eq!(
        by_id,
        [
            ("jf-done", 6, Why::Keep, "disk.kinds.job-folder.keep"),
            ("old", 6, Why::Age, "disk.kinds.cache.max-age"),
        ]
    );
}

/// [D] pure (spec §5.2 `keep-newest`): the newest N of a name never go by budget or value (step 5 skips them), and
/// the free-space step takes them last, so a disk that needs the space still gets it.
#[test]
fn keep_newest_holds_against_budgets_not_against_step_3() {
    let img = |id: &str, age_d: u64, mb: u64, cost: f64| {
        named(e(id, ItemKind::Image, mb, NOW - age_d * DAY_S, cost), "px")
    };
    // total over (60 GB of 50): only the oldest of three goes, the newest two are held
    let items = [
        img("i1", 3, 20_000, 100.0),
        img("i2", 2, 20_000, 200.0),
        img("i3", 1, 20_000, 300.0),
    ];
    let got = run(&pass(90, true), &items, &PlanPins::default(), &pol());
    assert_eq!(ids(&got), ["i1"]);
    // only the two held ones, still over total: step 5 cannot take them
    let items = [img("i2", 2, 30_000, 200.0), img("i3", 1, 30_000, 300.0)];
    assert!(run(&pass(90, true), &items, &PlanPins::default(), &pol()).is_empty());
    // below F_low: the unheld one first
    let items = [
        img("i1", 3, 10_000, 100.0),
        img("i2", 2, 10_000, 200.0),
        img("i3", 1, 10_000, 300.0),
    ];
    let got = run(&pass(6, true), &items, &PlanPins::default(), &pol());
    assert_eq!(ids(&got), ["i1"]);
    // below F_low with only held ones: step 3 takes the cheaper one
    let items = [img("i2", 2, 10_000, 200.0), img("i3", 1, 10_000, 300.0)];
    let got = run(&pass(6, true), &items, &PlanPins::default(), &pol());
    assert_eq!(ids(&got), ["i2"]);
    assert_eq!(got[0].step, 3);
}

/// [D] pure (spec §5.3): an item used within its `min-age` stays at every step but the first.
#[test]
fn min_age_protects_except_at_step_1() {
    let items = [
        e("z", ItemKind::Output, 40_000, OLD, 1.0),
        e("y", ItemKind::Cache, 4000, NOW - 60, 1.0),
        e("o", ItemKind::Cache, 1000, OLD, 1000.0),
    ];
    let got = run(&pass(6, true), &items, &pins(&["z"], &[], &[]), &pol());
    assert_eq!(ids(&got), ["o"], "step 3 leaves the young one");
    let got = run(&pass(1, true), &items, &pins(&["z"], &[], &[]), &pol());
    assert_eq!(
        got.first().map(|x| (x.id.as_str(), x.step)),
        Some(("y", 1)),
        "{got:?}"
    );
}

/// [D] pure (2026-12-31: the disk stood 36 GB over its limit for hours while jobs ran) Over `total` a busy machine plans
/// down to the limit and no lower, and at the limit nothing. What is in use, queued, pinned or used in the last minutes
/// stays; a limit that the rest cannot meet takes no live item and is said.
#[test]
fn over_total_a_busy_machine_plans_down_to_the_limit() {
    let mut p = pol();
    (p.total, p.reserve) = (20 * GB, 0);
    let items = [
        e("jobs/run.1", ItemKind::JobFolder, 5_000, OLD, 1.0),
        e("jobs/queued.1", ItemKind::JobFolder, 5_000, OLD, 1.0),
        e("jobs/pinned.1", ItemKind::JobFolder, 5_000, OLD, 1.0),
        e("jobs/young.1", ItemKind::JobFolder, 5_000, NOW - 10, 1.0),
        e("jobs/old.1", ItemKind::JobFolder, 5_000, OLD, 1.0),
        e("jobs/old.2", ItemKind::JobFolder, 5_000, OLD, 1.0),
        e("jobs/old.3", ItemKind::JobFolder, 5_000, OLD, 1.0),
    ];
    let pn = pins(&["jobs/run.1"], &["jobs/queued.1"], &["jobs/pinned.1"]);
    // 35 GB kept: three removals of 5 GB reach 20 GB, and there are three that may go
    let got = run(&pass(90, false), &items, &pn, &p);
    let mut went = ids(&got);
    went.sort_unstable();
    assert_eq!(went, ["jobs/old.1", "jobs/old.2", "jobs/old.3"]);
    p.total = 30 * GB;
    assert_eq!(
        run(&pass(90, false), &items, &pn, &p).len(),
        1,
        "not lower than the limit"
    );
    p.total = 35 * GB;
    assert!(
        run(&pass(90, false), &items, &pn, &p).is_empty(),
        "at the limit"
    );
    p.total = 5 * GB;
    let (got, short) = plan_noted(&pass(90, false), &items, &pn, &p);
    assert!(got.is_empty(), "nothing is dead: {:?}", ids(&got));
    assert!(!short.is_empty(), "what holds the rest is said");
}

/// [D] pure (spec §5.3): steps 4 and 6 wait for an idle machine; the free-space step and the limit of `total` do not.
#[test]
fn non_urgent_steps_wait_for_idle() {
    let mut p = pol();
    let cache = p.kinds.get_mut(&ItemKind::Cache).unwrap();
    cache.max = Some(3 * GB);
    cache.max_age_s = Some(DAY_S);
    let items = [
        e("c1", ItemKind::Cache, 1500, NOW - 3 * DAY_S, 50.0),
        e("c2", ItemKind::Cache, 1500, NOW - 2 * DAY_S, 40.0),
        e("c3", ItemKind::Cache, 1500, NOW - 2 * DAY_S, 1.0),
    ];
    assert!(run(&pass(90, false), &items, &PlanPins::default(), &p).is_empty());
    assert!(!run(&pass(90, true), &items, &PlanPins::default(), &p).is_empty());
    let hurt = [
        e("z", ItemKind::Output, 40_000, OLD, 1.0),
        e("c", ItemKind::Cache, 4000, OLD, 4.0),
    ];
    let got = run(&pass(6, false), &hurt, &pins(&["z"], &[], &[]), &pol());
    assert_eq!(ids(&got), ["c"], "step 3 does not wait");
}

/// [D] pure (spec §5.3 "Counting"): bytes in trash not yet emptied count as free, so a pass neither stops early nor
/// removes more than it needs while the trash empties.
#[test]
fn trashed_bytes_count_as_freed() {
    let items = [
        e("z", ItemKind::Output, 40_000, OLD, 1.0),
        e("x", ItemKind::Cache, 5000, OLD, 5.0),
        e("y", ItemKind::Cache, 5000, OLD, 10.0),
    ];
    let act = pins(&["z"], &[], &[]);
    let with_trash = |gb: u64| Pass {
        trash_pending: gb * GB,
        ..pass(6, true)
    };
    assert_eq!(ids(&run(&with_trash(0), &items, &act, &pol())), ["x", "y"]);
    assert_eq!(ids(&run(&with_trash(1), &items, &act, &pol())), ["x"]);
    assert!(
        run(&with_trash(6), &items, &act, &pol()).is_empty(),
        "12 GB is over F_low: nothing starts"
    );
}

/// [D] pure (Review Focus 3): a policy whose `total` is under what is in use while a job runs, and that the free items
/// can meet: the active item is never in the plan, and the plan holds at most `max_removals` items. (A `total` that only
/// the active item could meet takes no live item at all: `an_unmet_total_takes_only_the_dead_and_says_so`.)
#[test]
fn lowering_total_never_dooms_an_active_item() {
    let mut p = pol();
    p.total = 31 * GB;
    p.reserve = GB;
    p.max_removals = 1;
    let items = [
        e("act", ItemKind::Output, 30_000, OLD, 1.0),
        e("i1", ItemKind::Cache, 2000, OLD, 1.0),
        e("i2", ItemKind::Cache, 2000, OLD, 2.0),
    ];
    let got = run(&pass(90, true), &items, &pins(&["act"], &[], &[]), &p);
    assert_eq!(ids(&got), ["i1"]);
    p.max_removals = 2;
    let many: Vec<Entry> = (0..5)
        .map(|n| {
            e(
                &format!("c{n}"),
                ItemKind::Cache,
                2000,
                OLD,
                1.0 + f64::from(n),
            )
        })
        .collect();
    let all: Vec<Entry> = many.into_iter().chain([items[0].clone()]).collect();
    let got = run(&pass(90, true), &all, &pins(&["act"], &[], &[]), &p);
    assert_eq!(got.len(), 2);
    assert!(got.iter().all(|x| x.id != "act"));
}

/// [D] pure (spec §5.2, §5.3 step 5): with `total` over, step 5 stops at the reserve: an item whose removal would leave
/// drgnx under it stays, and the same item goes when the reserve is lower.
#[test]
fn step_5_never_goes_under_the_reserve() {
    let mut p = pol();
    p.total = 44 * GB;
    p.reserve = 43 * GB;
    let items = [
        e("z", ItemKind::Output, 40_000, OLD, 1.0),
        e("c1", ItemKind::Cache, 5000, OLD, 5.0),
    ];
    let act = pins(&["z"], &[], &[]);
    assert!(
        run(&pass(90, true), &items, &act, &p).is_empty(),
        "45 - 5 = 40 GB is under the reserve"
    );
    p.reserve = 5 * GB;
    assert_eq!(ids(&run(&pass(90, true), &items, &act, &p)), ["c1"]);
}

/// `x` owned by project OWNER.
fn owned(mut x: Entry, owner: &str) -> Entry {
    x.item.owner = owner.into();
    x
}

/// [D] pure (spec §5.4.1, item 4): when a kind must give space (step 3), the projects over their child budget lose
/// items first, in their style's order, even when another project's item is cheaper. Project `alpha` holds 10 GB of
/// the pool against a child budget of 2.25 GB (10 % of 22.5); `beta` is inside its own.
#[test]
fn projects_over_their_child_budget_lose_items_first() {
    use super::policy::ChildPolicy;
    let mut p = pol();
    p.projects.insert(
        "alpha".into(),
        ChildPolicy {
            share: [(ItemKind::Output, 0.1)].into(),
            kinds: Default::default(),
        },
    );
    p.projects.insert(
        "beta".into(),
        ChildPolicy {
            share: [(ItemKind::Output, 0.9)].into(),
            kinds: Default::default(),
        },
    );
    let items = [
        owned(e("pa", ItemKind::Output, 10_000, OLD, 500.0), "alpha"),
        owned(e("pb", ItemKind::Output, 10_000, OLD, 1.0), "beta"),
    ];
    // 6 GB free is under F_low: one 10 GB removal reaches F_high
    let got = run(&pass(6, true), &items, &PlanPins::default(), &p);
    assert_eq!(
        ids(&got),
        ["pa"],
        "the cheaper item of the project inside its budget stays"
    );
    assert_eq!(got[0].step, 3);
}

/// [D] pure (spec §5.4.1, item 5): a project's `max` for a kind is a hard cap that binds always: at any free space its
/// items of that kind go, in the kind's style's order, until it is under; another project's items stay.
#[test]
fn a_projects_max_binds_always() {
    use super::policy::ChildPolicy;
    let mut p = pol();
    let mut capped = defaults_kind(ItemKind::Output);
    capped.max = Some(2 * GB);
    p.projects.insert(
        "alpha".into(),
        ChildPolicy {
            share: Default::default(),
            kinds: [(ItemKind::Output, capped)].into(),
        },
    );
    let items = [
        owned(e("a1", ItemKind::Output, 1500, OLD, 100.0), "alpha"),
        owned(e("a2", ItemKind::Output, 1500, OLD, 200.0), "alpha"),
        owned(e("b1", ItemKind::Output, 1500, OLD, 1.0), "beta"),
    ];
    let got = run(&pass(90, true), &items, &PlanPins::default(), &p);
    assert_eq!(ids(&got), ["a1"], "3 GB of alpha's against its 2 GB cap");
    assert_eq!(got[0].step, 4);
    assert!(got[0].rule.contains("max"), "{}", got[0].rule);
}

/// [D] pure (spec §5.4.1): a project's own `keep-newest` for a kind holds the newest N of its items of a name, in place
/// of the kind's. Total is over (60 GB of 50). The kind's rule holds the newest two images of a name (each project's own
/// name here); project `alpha` holds one, so its older image goes at step 5 and project `beta`'s two stay.
#[test]
fn a_projects_keep_newest_holds_its_own_items() {
    use super::policy::ChildPolicy;
    let img = |id: &str, age_d: u64, owner: &str| {
        owned(
            named(
                e(id, ItemKind::Image, 15_000, NOW - age_d * DAY_S, 100.0),
                &format!("px-{owner}"),
            ),
            owner,
        )
    };
    let items = [
        img("a2", 2, "alpha"),
        img("a3", 1, "alpha"),
        img("b2", 4, "beta"),
        img("b3", 3, "beta"),
    ];
    let got = run(&pass(90, true), &items, &PlanPins::default(), &pol());
    assert!(
        got.is_empty(),
        "the kind's rule holds the newest two: {got:?}"
    );
    let mut p = pol();
    let mut own = defaults_kind(ItemKind::Image);
    own.keep_newest = Some(1);
    p.projects.insert(
        "alpha".into(),
        ChildPolicy {
            share: Default::default(),
            kinds: [(ItemKind::Image, own)].into(),
        },
    );
    let got = run(&pass(90, true), &items, &PlanPins::default(), &p);
    assert_eq!(ids(&got), ["a2"], "{got:?}");
}

fn v(name: &str, mtime: u64, held: bool) -> Version {
    Version {
        name: name.into(),
        mtime,
        held,
    }
}

/// [D] pure (spec §12): the running version, every newer one and every held one stay; of the older ones the newest
/// `keep_newest` stay and the rest go, the oldest first. A running name that is not installed removes nothing.
#[test]
fn versions_keep_the_running_every_newer_and_every_held() {
    let list = [
        v("a", 100, false),
        v("b", 200, false),
        v("c", 300, true),
        v("d", 400, false),
        v("e", 500, false),
        v("f", 150, true),
    ];
    assert_eq!(versions_to_drop(&list, "d", 1), ["a"]);
    assert_eq!(versions_to_drop(&list, "d", 0), ["a", "b"]);
    assert!(versions_to_drop(&list, "d", 2).is_empty());
    assert!(versions_to_drop(&list, "gone", 0).is_empty());
}

/// [D] pure (the log of 2026-12-18: the disk guard removed the compiler cache five times, 19 GB of it once, while the gate and
/// the author ran jobs) Over the quota, the cache with a declared budget of a role that a running job holds a pool folder
/// for is never taken; the cache of a role with no job goes.
#[test]
fn over_the_quota_the_budgeted_cache_of_a_role_in_use_stays() {
    use crate::model::Role;
    let folder = "output:pool/p/private/gate/tc/target/o1";
    let gate_cache = "cache:cache/p/private/gate/sccache";
    let author_cache = "cache:cache/p/private/author/sccache";
    let mut p = pol();
    // 20 GB kept: the 9 GB that may go meet the quota exactly
    p.quota = Some(11 * GB);
    let items = [
        e(folder, ItemKind::Output, 6_000, OLD, 600.0),
        budgeted(e(gate_cache, ItemKind::Cache, 5_000, OLD, 900.0)),
        budgeted(e(author_cache, ItemKind::Cache, 5_000, OLD, 900.0)),
        e("jobs/x.1", ItemKind::JobFolder, 4_000, OLD, 1.0),
    ];
    let mut pn = pins(&[folder], &[], &[]);
    pn.roles.insert(folder.into(), Role::Gate);
    pn.cache_roles.extend([
        (gate_cache.to_string(), Role::Gate),
        (author_cache.to_string(), Role::Author),
    ]);
    let (got, short) = plan_noted(&pass(90, true), &items, &pn, &p);
    assert_eq!(ids(&got), ["jobs/x.1", author_cache], "{got:?}");
    assert!(short.is_empty(), "{short:?}");
}

/// The dead and the live items of a pool over a budget it cannot meet: a 30 GB newest folder of the gate, a 20 GB one of the
/// author (both held), a free 6 GB folder, a free 1 GB artifact and a dead 2 GB folder (nothing can use it again).
fn unmet_items() -> (Vec<Entry>, PlanPins) {
    use crate::model::Role;
    let gate = "output:pool/p/private/gate/tc/target/o1";
    let author = "output:pool/p/private/author/tc/target/o1";
    let items = vec![
        e(gate, ItemKind::Output, 30_000, OLD, 600.0),
        e(author, ItemKind::Output, 20_000, OLD, 600.0),
        e(
            "output:pool/p/private/author/tc/target/o2",
            ItemKind::Output,
            6_000,
            OLD,
            600.0,
        ),
        e(
            "artifact:gate:p:deps",
            ItemKind::Artifact,
            1_000,
            OLD,
            120.0,
        ),
        e(
            "output:pool/p/private/author/old/target/o1",
            ItemKind::Output,
            2_000,
            OLD,
            600.0,
        ),
    ];
    let mut pn = pins(&[], &[], &[]);
    pn.queued.extend([gate.into(), author.into()]);
    pn.roles.extend([
        (gate.to_string(), Role::Gate),
        (author.to_string(), Role::Author),
    ]);
    pn.dead
        .insert("output:pool/p/private/author/old/target/o1".into());
    (items, pn)
}

/// [D] pure (the disk plan review of 2026-12-20, option A; the user: "remove nothing live"): a quota that the items that may
/// go cannot meet takes the dead items and no live one, and the shortfall names the biggest pool folder that stays.
#[test]
fn an_unmet_quota_takes_only_the_dead_and_names_the_biggest_pool_folder() {
    use crate::model::Role;
    let (items, pn) = unmet_items();
    let mut p = pol();
    // 59 GB kept, the newest folders alone hold 50. The quota is the limit of this test: `total` is over what is kept (it
    // holds on a busy machine too, and it can be met by the free items: `over_total_a_busy_machine_plans_down_to_the_limit`)
    p.quota = Some(40 * GB);
    p.total = 100 * GB;
    let (got, short) = plan_noted(&pass(90, false), &items, &pn, &p);
    assert_eq!(
        ids(&got),
        ["output:pool/p/private/author/old/target/o1"],
        "only the dead go"
    );
    let s = short.first().expect("the shortfall is told");
    assert_eq!(s.budget, Budget::Quota);
    assert_eq!(s.over, 59 * GB - 40 * GB - 9 * GB);
    assert_eq!(
        s.pool,
        Some(PoolFolder {
            id: "output:pool/p/private/gate/tc/target/o1".into(),
            bytes: 30 * GB,
            role: Some(Role::Gate),
        })
    );
}

/// [D] pure (the disk plan review of 2026-12-20: the desktop's pass took deps-cargo, the image and the grammars for a 120 GB
/// total that 150 GB of held pool folders kept unmet): `total` that the items that may go cannot meet takes the dead items
/// and no live one, and says so with the biggest pool folder; a total that they meet takes them as before.
#[test]
fn an_unmet_total_takes_only_the_dead_and_says_so() {
    let (items, pn) = unmet_items();
    let mut p = pol();
    p.total = 40 * GB;
    p.reserve = GB;
    let (got, short) = plan_noted(&pass(90, true), &items, &pn, &p);
    assert_eq!(
        ids(&got),
        ["output:pool/p/private/author/old/target/o1"],
        "only the dead go"
    );
    let s = short
        .iter()
        .find(|s| s.budget == Budget::Total)
        .expect("the total's shortfall");
    assert_eq!(s.over, 59 * GB - 40 * GB - 9 * GB);
    assert_eq!(
        s.pool.as_ref().map(|f| f.id.as_str()),
        Some("output:pool/p/private/gate/tc/target/o1")
    );
    // a total that the free items meet: they go, and nothing is told
    p.total = 52 * GB;
    let (got, short) = plan_noted(&pass(90, true), &items, &pn, &p);
    assert!(got.len() >= 2, "{got:?}");
    assert!(short.is_empty(), "{short:?}");
}

/// [D] pure (option A): a kind over its hard `max` that the items of the kind that may go cannot bring under takes its dead
/// items and no live one, and says so.
#[test]
fn an_unmet_kind_max_takes_only_the_dead_and_says_so() {
    let (items, pn) = unmet_items();
    let mut p = pol();
    p.kinds.get_mut(&ItemKind::Output).unwrap().max = Some(40 * GB);
    p.total = 100 * GB;
    let (got, short) = plan_noted(&pass(90, true), &items, &pn, &p);
    assert_eq!(
        ids(&got),
        ["output:pool/p/private/author/old/target/o1"],
        "only the dead go"
    );
    let s = short
        .iter()
        .find(|s| s.budget == Budget::Max(ItemKind::Output))
        .expect("the max's shortfall");
    assert_eq!(s.over, 58 * GB - 40 * GB - 8 * GB);
}

/// [D] pure (the disk plan review of 2026-12-20, option B: every artifact on the desktop was valued by the prior, 600 per GB,
/// while the hub held its measured cost): an item the hub names a measured cost for is valued by it in place of the
/// prior, so of two 1 GB artifacts with no cost of their own, the one that cost 1200 s to build goes after the other.
#[test]
fn the_hubs_measured_cost_replaces_the_prior() {
    let unmeasured = |id: &str| {
        let mut x = e(id, ItemKind::Artifact, 1000, OLD, 0.0);
        x.cost_s = None;
        x
    };
    let items = [
        unmeasured("artifact:gate:p:a"),
        unmeasured("artifact:gate:p:b"),
    ];
    let mut p = pol();
    p.reserve = 0;
    let mut pn = pins(&[], &[], &[]);
    pn.costs.insert("artifact:gate:p:a".into(), 1200);
    // below F_low: both go, the lower value first
    let got = run(&pass(6, false), &items, &pn, &p);
    assert_eq!(
        ids(&got),
        ["artifact:gate:p:b", "artifact:gate:p:a"],
        "{got:?}"
    );
    let score = got[1].score.expect("a value");
    assert!(
        (score - 1200.0).abs() < 1.0,
        "the measured cost per GB: {score}"
    );
}
