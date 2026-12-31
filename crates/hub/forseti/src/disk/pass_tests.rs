//! test-pattern: pure (D) property: the pass entity reaches `Idle` from every state and says why while it runs; the
//! admission test reads the free space only, so no pass holds a job above the floor.

use proptest::prelude::*;

use super::hold::disk_hold;
use super::pass::{Event, PassState, Why, may_go, step, why_due};
use super::plan::Df;
use super::policy::{DiskPolicy, defaults_kind};
use super::{DiskItem, GB, ItemKind};
use crate::model::{JobTrust, WaitReason};
use std::collections::BTreeSet;

fn why() -> impl Strategy<Value = Why> {
    prop_oneof![
        (0u64..100, 0u64..100).prop_map(|(free, stop)| Why::Floor { free, stop }),
        (0u64..100, 0u64..100).prop_map(|(free, clean)| Why::Clean { free, clean }),
        (0u64..100, 0u64..100).prop_map(|(counted, quota)| Why::Quota { counted, quota }),
        any::<u64>().prop_map(|number| Why::Order { number }),
        Just(Why::Upkeep),
        Just(Why::Aged),
    ]
}

fn event() -> impl Strategy<Value = Event> {
    prop_oneof![
        why().prop_map(Event::Start),
        (0u8..7, 0u64..1000).prop_map(|(step, bytes)| Event::Planned { step, bytes }),
        Just(Event::Nothing),
        Just(Event::Ended),
    ]
}

proptest! {
    // any sequence of events: a refused event leaves the state, a running state always has its reason, and `Ended`
    // brings every state to `Idle` (stop works from every state); a restart is `Idle`
    #[test]
    fn a_pass_always_ends_and_always_says_why(events in prop::collection::vec(event(), 0..24)) {
        let mut s = PassState::default();
        for e in &events {
            if let Ok(next) = step(&s, e) {
                s = next;
            }
            prop_assert_eq!(s.running(), s.why().is_some(), "{:?}", s);
        }
        prop_assert_eq!(step(&s, &Event::Ended).ok().unwrap_or(PassState::Idle), PassState::Idle);
        prop_assert_eq!(PassState::default(), PassState::Idle);
    }

    // admission reads the free space only: a job that fits above the floor is never held, and a hold names its numbers; one
    // that knows its need names it under the floor too, because the floor alone does not let it start
    #[test]
    fn a_job_that_fits_above_the_floor_is_never_held(
        free in 0u64..1_000_000,
        need in 0u64..500_000,
        reserved in 0u64..500_000,
        stop in 0u64..100_000,
    ) {
        let hold = disk_hold(free, need, reserved, stop);
        let fits = free >= stop && free as i128 - need as i128 - reserved as i128 >= stop as i128;
        prop_assert_eq!(hold.is_none(), fits);
        match hold {
            Some(WaitReason::DiskFloorStop { free_mib, stop_mib }) => {
                prop_assert!(free_mib < stop_mib && need == 0);
            }
            Some(WaitReason::DiskNeed { free_mib, need_mib, reserved_mib, stop_mib }) => {
                prop_assert_eq!((free_mib, need_mib, reserved_mib, stop_mib), (free, need, reserved, stop));
            }
            Some(other) => prop_assert!(false, "{other:?}"),
            None => {}
        }
    }
}

fn policy() -> DiskPolicy {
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

fn item(id: &str, bytes: u64) -> DiskItem {
    DiskItem {
        id: id.into(),
        kind: ItemKind::Cache,
        owner: "alpha".into(),
        machine: "m".into(),
        bytes,
        shared: 0,
        family: None,
        sizing: Default::default(),
        last_used: 0,
        created: 0,
        name: None,
        budget_bytes: None,
        trust: JobTrust::Private,
    }
}

// What starts a pass: the floor and the clean line by free space, the quota by drgnx's own bytes (a clone pair counts its
// shared bytes once), and nothing else on a quiet disk.
#[test]
fn the_triggers_name_their_reason() {
    let df = |gb: u64| Df {
        total: 100 * GB,
        avail: gb * GB,
    };
    let items = [item("a", GB)];
    let p = policy();
    assert_eq!(why_due(&items, &p, df(50), 0, &|_| true), None);
    assert!(matches!(
        why_due(&items, &p, df(1), 0, &|_| true),
        Some(Why::Floor { .. })
    ));
    assert!(matches!(
        why_due(&items, &p, df(5), 0, &|_| true),
        Some(Why::Clean { .. })
    ));
    // an admission's need moves the clean line up
    assert!(matches!(
        why_due(&items, &p, df(10), 3 * GB, &|_| true),
        Some(Why::Clean { .. })
    ));
    let mut q = p.clone();
    q.quota = Some(GB / 2);
    assert!(matches!(
        why_due(&items, &q, df(50), 0, &|_| true),
        Some(Why::Quota { .. })
    ));
    // two clones of one family count their shared bytes once: under a quota of 5 GB
    let mut a = item("a", 0);
    let mut b = item("b", 0);
    (a.shared, b.shared) = (4 * GB, 4 * GB);
    (a.family, b.family) = (Some("f".into()), Some("f".into()));
    q.quota = Some(5 * GB);
    assert_eq!(why_due(&[a, b], &q, df(50), 0, &|_| true), None);
}

// [D] (2026-12-31: unread sizes kept a disk over its quota) A size that is not read hides no budget: the known sum, with
// the last size of an item that is read again, gives its reason; a size never read adds nothing. The free space gives its
// own as before.
#[test]
fn a_size_that_is_not_read_hides_no_reason() {
    let df = |gb: u64| Df {
        total: 100 * GB,
        avail: gb * GB,
    };
    let mut q = policy();
    q.quota = Some(GB);
    let all = [item("a", 60 * GB), item("b", GB)];
    assert!(why_due(&all, &q, df(50), 0, &|_| true).is_some());
    let mut some = all;
    some[0].sizing = super::Sizing::Measuring;
    assert!(
        why_due(&some, &q, df(50), 0, &|_| true).is_some(),
        "the last size of the one that is read again counts"
    );
    some[0].bytes = 0;
    some[1].sizing = super::Sizing::Measuring;
    some[1].bytes = 0;
    for p in [&q, &policy()] {
        assert_eq!(why_due(&some, p, df(50), 0, &|_| true), None);
        assert!(matches!(
            why_due(&some, p, df(1), 0, &|_| true),
            Some(Why::Floor { .. })
        ));
        assert!(matches!(
            why_due(&some, p, df(5), 0, &|_| true),
            Some(Why::Clean { .. })
        ));
    }
    // an unknown folder counts for no limit
    some[0].bytes = 60 * GB;
    some[1].kind = ItemKind::Unknown;
    assert!(why_due(&some, &q, df(50), 0, &|_| true).is_some());
}

#[test]
fn the_use_of_a_kind_says_how_many_sizes_are_not_read() {
    let mut items = [item("a", GB), item("b", GB)];
    items[1].sizing = super::Sizing::Measuring;
    let of = super::classes(&items, 0, &Default::default(), &policy());
    assert_eq!(of.len(), 1);
    assert_eq!((of[0].items, of[0].measuring), (2, 1));
}

// A share starts a pass only when a pass can take something of its class: what is in use, kept or new stays.
#[test]
fn a_share_of_which_nothing_may_go_starts_no_pass() {
    let p = policy();
    let free = Df {
        total: 100 * GB,
        avail: 50 * GB,
    };
    let over = p.budget(ItemKind::Cache) + GB;
    let now = 10 * 86_400;
    let due = |i: DiskItem, active: &[&str], pinned: &[&str]| {
        let set = |ids: &[&str]| ids.iter().map(|s| s.to_string()).collect();
        let (active, pinned): (BTreeSet<String>, BTreeSet<String>) = (set(active), set(pinned));
        why_due(std::slice::from_ref(&i), &p, free, 0, &|i| {
            may_go(i, now, &active, &pinned, &p)
        })
    };
    let used = |at: u64| DiskItem {
        last_used: at,
        ..item("c", over)
    };
    assert_eq!(due(used(now), &[], &[]), None, "new");
    assert!(due(used(0), &[], &[]).is_some(), "idle");
    assert_eq!(due(used(0), &["c"], &[]), None, "in use");
    assert_eq!(due(used(0), &[], &["c"]), None, "kept");
    // a job folder goes after its `keep`, before it is idle
    let folder = DiskItem {
        kind: ItemKind::JobFolder,
        last_used: now - 2 * 86_400,
        ..item("j", p.budget(ItemKind::JobFolder) + GB)
    };
    assert!(due(folder, &[], &[]).is_some(), "past its keep");
}
