//! test-pattern: pure (A): the settle scheduler's rules, one test per rule of docs/develop/sleipnir.md "The settle
//! scheduler".

use super::*;

fn folder(id: &str, kind: Kind) -> FolderFact {
    FolderFact {
        id: id.into(),
        kind,
        depth: 1,
        entries: 100,
        rates: None,
    }
}

fn demand(folder: &str, priority: Priority, dependents: u32, waiting: u32) -> Demand {
    Demand {
        folder: folder.into(),
        priority,
        dependents,
        waiting,
    }
}

fn quiet(folders: Vec<FolderFact>, demand: Vec<Demand>) -> Facts {
    Facts {
        folders,
        demand,
        io_pct: Some(1.0),
        stack_probe: Some(8),
        undurable: 0,
        overdue: None,
    }
}

fn limit(n: u32) -> State {
    State {
        limit: n,
        reason: Reason::Start,
    }
}

/// The folders the decisions start, in order, with whether each is demanded.
fn merges(actions: &[Decision]) -> Vec<(String, bool)> {
    actions
        .iter()
        .filter_map(|d| match d.action() {
            Action::Merge { folder, demanded } => Some((folder.clone(), *demanded)),
            _ => None,
        })
        .collect()
}

/// The decision ACTION for REASON.
fn decided(action: Action, reason: Reason) -> Decision {
    Decision::new(action, reason)
}

fn tally(rename_n: u64, rename_s: f64) -> Tally {
    BTreeMap::from([(
        "rename".to_string(),
        CallTally {
            n: rename_n,
            s: rename_s,
        },
    )])
}

/// One merge of 100 entries: 200 renames of 0.01 s each.
fn rates() -> MergeRates {
    MergeRates::default().learned(&tally(200, 2.0), 100)
}

// [A] (rule 1) A folder that waiting jobs need is merged first: the highest priority, then the most dependents (the
// critical path), then the most waiting jobs.
#[test]
fn demand_orders_by_priority_then_dependents_then_count() {
    let f = quiet(
        ["a", "b", "c", "d"]
            .iter()
            .map(|id| folder(id, Kind::Waiting))
            .collect(),
        vec![
            demand("a", Priority::P4, 0, 1),
            demand("b", Priority::P2, 0, 1),
            demand("c", Priority::P4, 3, 1),
            demand("d", Priority::P4, 0, 5),
        ],
    );
    let (_, actions) = step(
        &limit(4),
        &f,
        &Event::Look,
        &Targets::default(),
        &Settings::default(),
    );
    assert_eq!(
        merges(&actions),
        [("b", true), ("c", true), ("d", true), ("a", true)].map(|(f, d)| (f.to_string(), d)),
        "{actions:?}"
    );
}

// [A] (rule 3) The budget grows by its step at a merge's end while the IO pressure is under its target and no call
// rose; it falls by one when the pressure reaches the target or a kind of call rose; never under 1, never over max.
#[test]
fn the_budget_grows_under_the_target_and_falls_on_a_rise() {
    let (t, s) = (Targets::default(), Settings::default());
    let ended = |tally: Tally| Event::MergeEnded {
        folder: "a".into(),
        tally,
        prior: Some(rates()),
    };
    let mut f = quiet(vec![], vec![]);
    let (st, actions) = step(&limit(1), &f, &ended(tally(200, 2.0)), &t, &s);
    assert_eq!(st.limit, 2, "under the target, no rise: it grows");
    assert!(
        actions.iter().any(|d| matches!(
            (d.action(), d.reason()),
            (Action::Limit { n: 2 }, Reason::Under { .. })
        )),
        "{actions:?}"
    );
    f.io_pct = Some(45.0);
    let (st, _) = step(&st, &f, &ended(tally(200, 2.0)), &t, &s);
    assert_eq!(st.limit, 1, "the pressure reached its target: it falls");
    assert_eq!(st.reason, Reason::Pressure { io_pct: 45.0 });
    let (st, _) = step(&st, &f, &ended(tally(200, 2.0)), &t, &s);
    assert_eq!(st.limit, 1, "never under 1");
    f.io_pct = Some(1.0);
    let (st, _) = step(&limit(3), &f, &ended(tally(200, 4.0)), &t, &s);
    assert_eq!(st.limit, 2, "the renames took twice their rate: it falls");
    assert_eq!(
        st.reason,
        Reason::CallRose {
            kind: "rename".into()
        }
    );
    let (st, _) = step(&limit(4), &f, &ended(tally(200, 2.0)), &t, &s);
    assert_eq!(st.limit, 4, "never over max");
    let learned = rates();
    assert_eq!(
        learned.kinds["rename"],
        KindRate {
            per_entry: 2.0,
            secs: 0.01
        }
    );
    assert!((learned.secs_per_entry() - 0.02).abs() < 1e-9);
}

// [A] (rule 4, the cost) A merge's sync is one commit for each layer of its chain, whatever its entries: a sync of 90 s
// in a merge of 76 entries (desktop, 2026-12-21: the other jobs' writes made it slow) does not become a rate per entry,
// so the next merge of 2669 entries costs its entries at the per-entry rates plus one sync for each of its layers.
#[test]
fn a_long_sync_does_not_inflate_the_cost_per_entry() {
    let mut t = tally(152, 0.19);
    t.insert("sync".into(), CallTally { n: 1, s: 90.0 });
    let learned = MergeRates::default().learned(&t, 76);
    assert!(
        (learned.secs_per_entry() - 0.0025).abs() < 1e-9,
        "the sync is not a cost per entry: {}",
        learned.secs_per_entry()
    );
    let mut next = folder("o1", Kind::Waiting);
    next.entries = 2669;
    next.rates = Some(learned.clone());
    assert!(
        (cost(&next) - (2669.0 * 0.0025 + 90.0)).abs() < 1e-6,
        "{}",
        cost(&next)
    );
    next.depth = 2;
    assert!(
        (cost(&next) - (2669.0 * 0.0025 + 180.0)).abs() < 1e-6,
        "{}",
        cost(&next)
    );
    // a sync that rose is still the budget's signal
    let mut slower = tally(152, 0.19);
    slower.insert("sync".into(), CallTally { n: 1, s: 200.0 });
    assert_eq!(learned.rose(&slower, 50.0), Some("sync".to_string()));
}

// [A] (rule 4) Among equal demand, the cheapest merge goes first: its entries times its learned seconds per entry (its
// entries alone where it has no rates).
#[test]
fn equal_demand_goes_cheapest_first() {
    let mut big = folder("big", Kind::Waiting);
    big.entries = 1000;
    big.rates = Some(rates());
    let small = folder("small", Kind::Waiting);
    assert!((cost(&big) - 20.0).abs() < 1e-9, "{}", cost(&big));
    assert!((cost(&small) - 100.0).abs() < 1e-9, "{}", cost(&small));
    let f = quiet(
        vec![small, big],
        vec![
            demand("small", Priority::P4, 0, 1),
            demand("big", Priority::P4, 0, 1),
        ],
    );
    let (_, actions) = step(
        &limit(1),
        &f,
        &Event::Look,
        &Targets::default(),
        &one_at_once(),
    );
    assert_eq!(merges(&actions), [("big".to_string(), true)], "{actions:?}");
}

/// The settings of a machine whose user allows one merge at once: the demanded merges go in their order, one by one.
fn one_at_once() -> Settings {
    Settings {
        max: 1,
        ..Settings::default()
    }
}

// [A] (rules 1 and 3; desktop, 2026-12-22 10:20Z: a build waited for a merge that the budget held at "IO full 32.7 %
// reached its target", with 40 % of the CPU idle) A merge a job waits for does not wait for the IO budget: with the
// pressure over its target, a budget of one and a merge that runs, a second demanded folder merges at once, up to `max`.
// A merge no job waits for, and a folder past its drain mark, still take the budget's slots only.
#[test]
fn a_demanded_merge_does_not_wait_for_the_io_budget() {
    let (t, s) = (Targets::default(), Settings::default());
    let mut marked = folder("m", Kind::Waiting);
    marked.depth = 5;
    let mut f = quiet(
        vec![
            folder("r", Kind::Running { demanded: true }),
            folder("d", Kind::Waiting),
            marked,
            folder("h", Kind::Waiting),
        ],
        vec![demand("d", Priority::P4, 0, 1)],
    );
    f.io_pct = Some(32.7);
    let (st, actions) = step(&limit(1), &f, &Event::Look, &t, &s);
    assert_eq!(st.limit, 1, "the budget itself stays down");
    assert_eq!(merges(&actions), [("d".to_string(), true)], "{actions:?}");
    // `max` is the user's bound for these too
    let mut full: Vec<FolderFact> = (0..4)
        .map(|i| folder(&format!("r{i}"), Kind::Running { demanded: true }))
        .collect();
    full.push(folder("d", Kind::Waiting));
    f.folders = full;
    let (_, actions) = step(&limit(1), &f, &Event::Look, &t, &s);
    assert!(merges(&actions).is_empty(), "at `max`: {actions:?}");
}

// [A] (rule 5) A demanded merge that starts over the budget takes the place of one that no job waits for: that one yields,
// so the merges come back to the budget.
#[test]
fn a_demanded_merge_over_the_budget_makes_housekeeping_yield() {
    let f = quiet(
        vec![
            folder("h", Kind::Running { demanded: false }),
            folder("d", Kind::Waiting),
        ],
        vec![demand("d", Priority::P4, 0, 1)],
    );
    let (_, actions) = step(
        &limit(1),
        &f,
        &Event::Look,
        &Targets::default(),
        &Settings::default(),
    );
    assert_eq!(merges(&actions), [("d".to_string(), true)], "{actions:?}");
    assert!(
        actions.contains(&decided(
            Action::Yield { folder: "h".into() },
            Reason::SlotNeeded { folder: "d".into() }
        )),
        "{actions:?}"
    );
}

// [A] (rule 5) A merge no job waits for starts only while the disk is quiet; a running one yields when a demanded merge
// needs its slot, and when the disk is no longer quiet.
#[test]
fn housekeeping_waits_for_quiet_and_yields_to_demand() {
    let (t, s) = (Targets::default(), Settings::default());
    let mut f = quiet(vec![folder("h", Kind::Waiting)], vec![]);
    f.io_pct = Some(20.0);
    let (_, actions) = step(&limit(2), &f, &Event::Look, &t, &s);
    assert!(merges(&actions).is_empty(), "not quiet: {actions:?}");
    f.io_pct = Some(5.0);
    let (_, actions) = step(&limit(2), &f, &Event::Look, &t, &s);
    assert_eq!(merges(&actions), [("h".to_string(), false)], "{actions:?}");
    let f = quiet(
        vec![
            folder("h", Kind::Running { demanded: false }),
            folder("d", Kind::Waiting),
        ],
        vec![demand("d", Priority::P4, 0, 1)],
    );
    let (_, actions) = step(&limit(1), &f, &Event::Look, &t, &s);
    assert!(
        actions.contains(&decided(
            Action::Yield { folder: "h".into() },
            Reason::SlotNeeded { folder: "d".into() }
        )),
        "{actions:?}"
    );
    let mut f = quiet(vec![folder("h", Kind::Running { demanded: false })], vec![]);
    f.io_pct = Some(20.0);
    let (_, actions) = step(&limit(2), &f, &Event::Look, &t, &s);
    assert!(
        actions.contains(&decided(
            Action::Yield { folder: "h".into() },
            Reason::NotQuiet { io_pct: 20.0 }
        )),
        "{actions:?}"
    );
}

// [A] (rule 4) A folder whose closed layers are all not good is dropped at once, also when the budget is full.
#[test]
fn a_folder_with_no_good_layer_drops_outside_the_budget() {
    let f = quiet(
        vec![
            folder("r", Kind::Running { demanded: true }),
            folder("bad", Kind::BadOnly),
        ],
        vec![],
    );
    let (_, actions) = step(
        &limit(1),
        &f,
        &Event::Look,
        &Targets::default(),
        &Settings::default(),
    );
    assert!(
        actions.contains(&decided(
            Action::Drop {
                folder: "bad".into()
            },
            Reason::NoGoodLayer
        )),
        "{actions:?}"
    );
}

// [A] (rule 5) A paused merge keeps every borrower off its folder: a demand for it resumes it ahead of other demand of
// the same priority, even one with more dependents and more waiting jobs.
#[test]
fn a_demand_for_a_paused_merge_resumes_it_first() {
    let (t, s) = (Targets::default(), one_at_once());
    let f = quiet(
        vec![folder("w", Kind::Waiting), folder("p", Kind::Paused)],
        vec![
            demand("w", Priority::P4, 5, 9),
            demand("p", Priority::P4, 0, 1),
        ],
    );
    let (_, actions) = step(&limit(1), &f, &Event::Look, &t, &s);
    assert_eq!(merges(&actions), [("p".to_string(), true)], "{actions:?}");
    // a higher priority still goes first
    let f = quiet(
        vec![folder("w", Kind::Waiting), folder("p", Kind::Paused)],
        vec![
            demand("w", Priority::P2, 0, 1),
            demand("p", Priority::P4, 0, 1),
        ],
    );
    let (_, actions) = step(&limit(1), &f, &Event::Look, &t, &s);
    assert_eq!(merges(&actions), [("w".to_string(), true)], "{actions:?}");
}

// [A] (the drain rule) The drain mark is half the stack bound, at least 2, and under the bound; the stack bound is the
// lower of what the file system mounts and `stack-max`. A busy folder never merges; when its open layers end, its merge
// runs as demanded work.
#[test]
fn a_busy_folder_merges_when_its_layers_end() {
    let (t, s) = (Targets::default(), Settings::default());
    assert_eq!(s.stack_bound(8), 8);
    assert_eq!(
        s.stack_bound(20),
        8,
        "stack-max bounds what the file system mounts"
    );
    assert_eq!(s.drain_mark(8), 4);
    assert_eq!(s.drain_mark(3), 2, "at least 2");
    let mut busy = folder("b", Kind::Busy);
    busy.depth = 4;
    let f = quiet(vec![busy], vec![demand("b", Priority::P4, 0, 1)]);
    let (_, actions) = step(&limit(1), &f, &Event::Look, &t, &s);
    assert!(merges(&actions).is_empty(), "a busy folder never merges");
    let mut ended = folder("b", Kind::Waiting);
    ended.depth = 4;
    let f = quiet(vec![ended], vec![demand("b", Priority::P4, 0, 1)]);
    let (_, actions) = step(&limit(1), &f, &Event::Look, &t, &s);
    assert_eq!(merges(&actions), [("b".to_string(), true)], "{actions:?}");
}

// [A] (the installed c51, 2026-12-22: the drain mark was 1 and every new job waited for every running job on the shared
// `target`; the approved rule "demand first, stack not wait") The drain mark is a merge trigger only: a busy folder past
// its mark still takes new stacked layers up to the stack bound, and says nothing; a waiting folder past its mark merges
// at once, demanded, also on a busy disk; only a busy folder at the stack bound takes no new layer, with the bound named.
#[test]
fn the_drain_mark_triggers_a_merge_and_only_the_bound_stops_a_stack() {
    let (t, s) = (Targets::default(), Settings::default());
    assert_eq!((s.drain_mark(8), s.stack_bound(8)), (4, 8));
    assert!(
        s.stacks(4, 8) && s.stacks(7, 8),
        "past the mark, under the bound: it stacks"
    );
    assert!(!s.stacks(8, 8), "at the bound: no stack");
    assert!(
        !s.stacks(0, 0),
        "no stacking on a file system that mounts none"
    );
    let mut busy = folder("b", Kind::Busy);
    busy.depth = 5;
    let f = quiet(vec![busy.clone()], vec![]);
    let (_, actions) = step(&limit(1), &f, &Event::Look, &t, &s);
    assert!(
        !actions
            .iter()
            .any(|d| matches!(d.action(), Action::Drain { .. })),
        "past the mark, under the bound: no drain: {actions:?}"
    );
    busy.depth = 8;
    let f = quiet(vec![busy], vec![]);
    let (_, actions) = step(&limit(1), &f, &Event::Look, &t, &s);
    assert!(
        actions.contains(&decided(
            Action::Drain { folder: "b".into() },
            Reason::StackBound { depth: 8, bound: 8 }
        )),
        "{actions:?}"
    );
    // [A] (desktop, 2026-12-22: 42 folders "at the stack bound 0" in one day, on a file system that stacks) A probe that
    // failed is not a file system that stacks nothing: a busy folder drains at the settings' own bound only
    let unknown = |depth: u32| {
        let mut b = folder("b", Kind::Busy);
        b.depth = depth;
        let mut f = quiet(vec![b], vec![]);
        f.stack_probe = None;
        step(&limit(1), &f, &Event::Look, &t, &s).1
    };
    assert!(
        !unknown(1)
            .iter()
            .any(|d| matches!(d.action(), Action::Drain { .. })),
        "nothing is known of the file system: no drain"
    );
    assert!(
        unknown(8).contains(&decided(
            Action::Drain { folder: "b".into() },
            Reason::StackBound { depth: 8, bound: 8 }
        )),
        "the settings' bound holds"
    );
    let mut ended = folder("w", Kind::Waiting);
    ended.depth = 5;
    let mut f = quiet(vec![ended], vec![]);
    f.io_pct = Some(90.0);
    let (_, actions) = step(&limit(1), &f, &Event::Look, &t, &s);
    assert_eq!(merges(&actions), [("w".to_string(), true)], "{actions:?}");
    assert!(
        actions.contains(&decided(
            Action::Merge {
                folder: "w".into(),
                demanded: true
            },
            Reason::DrainMark { depth: 5, mark: 4 }
        )),
        "{actions:?}"
    );
}

mod property {
    use super::*;
    use proptest::prelude::*;

    fn kind() -> impl Strategy<Value = Kind> {
        prop_oneof![
            Just(Kind::Idle),
            Just(Kind::Busy),
            Just(Kind::Waiting),
            Just(Kind::BadOnly),
            Just(Kind::Paused),
            any::<bool>().prop_map(|demanded| Kind::Running { demanded }),
        ]
    }

    fn event() -> impl Strategy<Value = Event> {
        prop_oneof![
            Just(Event::Look),
            Just(Event::Restart),
            (0u64..50, 0.0f64..5.0).prop_map(|(n, s)| Event::MergeEnded {
                folder: "f0".into(),
                tally: tally(n, s),
                prior: Some(rates()),
            }),
            Just(Event::MergeYielded {
                folder: "f0".into()
            }),
        ]
    }

    proptest! {
        // [D] property (the state rule): over random facts and events, restarts among them, the budget stays from 1 to
        // `max`, a restart puts it back at 1, every merge names a folder that may merge (waiting or paused) and no folder
        // twice, the merges a job waits for never pass `max`'s free slots and the others never the budget's, and every
        // yield names a merge no job waits for
        #[test]
        fn the_budget_and_the_merges_stay_in_their_bounds(
            kinds in proptest::collection::vec(kind(), 0..8),
            demanded in proptest::collection::vec(any::<bool>(), 8),
            io in proptest::option::of(0.0f64..100.0),
            events in proptest::collection::vec(event(), 1..12),
        ) {
            let (t, s) = (Targets::default(), Settings::default());
            let folders: Vec<FolderFact> = kinds
                .iter()
                .enumerate()
                .map(|(i, k)| folder(&format!("f{i}"), *k))
                .collect();
            let wanted: Vec<Demand> = folders
                .iter()
                .zip(&demanded)
                .filter(|(_, d)| **d)
                .map(|(f, _)| demand(&f.id, Priority::P3, 0, 1))
                .collect();
            let f = Facts { folders: folders.clone(), demand: wanted, io_pct: io, stack_probe: Some(8), undurable: 0, overdue: None };
            let mut st = State::start();
            for e in &events {
                let (next, out) = step(&st, &f, e, &t, &s);
                prop_assert!((1..=s.max).contains(&next.limit), "{next:?}");
                if *e == Event::Restart {
                    prop_assert_eq!(next.limit, 1);
                }
                let started = merges(&out);
                let running = folders.iter().filter(|x| matches!(x.kind, Kind::Running { .. })).count();
                prop_assert!(started.len() <= (s.max as usize).saturating_sub(running), "{out:?}");
                let owed: Vec<&(String, bool)> = started
                    .iter()
                    .filter(|(id, _)| !f.demand.iter().any(|d| d.folder == *id))
                    .collect();
                prop_assert!(
                    owed.is_empty() || started.len() <= (next.limit as usize).saturating_sub(running),
                    "a merge no job waits for passed the budget: {out:?}"
                );
                let mut seen = std::collections::BTreeSet::new();
                for (id, _) in &started {
                    let x = folders.iter().find(|x| x.id == *id).expect("a known folder");
                    prop_assert!(matches!(x.kind, Kind::Waiting | Kind::Paused), "{x:?}");
                    prop_assert!(seen.insert(id.clone()), "{id} twice");
                }
                for d in &out {
                    if let Action::Yield { folder } = d.action() {
                        let x = folders.iter().find(|x| x.id == *folder).expect("a known folder");
                        prop_assert_eq!(x.kind, Kind::Running { demanded: false });
                    }
                }
                st = next;
            }
        }
    }
}

// [A] (standard rule 5, the trace; manager 2026-12-22: bounded by the folders, never by the history) The view holds one
// line per folder that has layers or jobs that wait for it: the step's decision, or for a running merge the decision
// that started it, or else that it waits: a folder a job waits for because `max` merges run (the budget never holds it),
// any other with the budget's reason. An idle folder no job waits for has no line.
#[test]
fn the_view_holds_the_last_decision_of_each_open_or_demanded_folder() {
    let facts = quiet(
        vec![
            folder("a", Kind::Waiting),
            folder("b", Kind::Running { demanded: true }),
            folder("c", Kind::Waiting),
            folder("e", Kind::Waiting),
            folder("idle", Kind::Idle),
        ],
        vec![
            demand("a", Priority::P1, 2, 1),
            demand("c", Priority::P3, 0, 1),
        ],
    );
    let started = Why {
        folder: "b".into(),
        action: "merge".into(),
        reason: "demand".into(),
        words: "1 job(s) wait for it".into(),
    };
    let gone = Why {
        folder: "old".into(),
        action: "merge".into(),
        reason: "quiet".into(),
        words: "w".into(),
    };
    let decisions = vec![decided(
        Action::Merge {
            folder: "a".into(),
            demanded: true,
        },
        Reason::Demand {
            priority: Priority::P1,
            dependents: 2,
            waiting: 1,
        },
    )];
    let v = view(&[started.clone(), gone], &decisions, &facts, &limit(1));
    let folders: Vec<&str> = v.iter().map(|w| w.folder.as_str()).collect();
    assert_eq!(folders, ["a", "b", "c", "e"], "{v:?}");
    assert_eq!(
        (v[0].action.as_str(), v[0].reason.as_str()),
        ("merge", "demand")
    );
    assert_eq!(
        v[1], started,
        "a running merge keeps the decision that started it"
    );
    assert_eq!(
        (v[2].action.as_str(), v[2].reason.as_str()),
        ("wait", "at-max")
    );
    assert!(v[2].words.contains("2 merge(s) run"), "{}", v[2].words);
    assert_eq!(
        (v[3].action.as_str(), v[3].reason.as_str()),
        ("wait", "start")
    );
}

// [A] (rule 6, the reboot rule) What no sync covered is synced while the disk is quiet and no merge runs or starts: never
// on a merge's path, never on a busy disk, and with its typed reason.
#[test]
fn a_quiet_disk_with_no_merge_syncs_what_no_sync_covered() {
    let (t, s) = (Targets::default(), Settings::default());
    let sync = decided(
        Action::Sync { folder: None },
        Reason::Undurable { folders: 2 },
    );
    let mut f = quiet(vec![folder("i", Kind::Idle)], vec![]);
    f.undurable = 2;
    let (_, actions) = step(&limit(1), &f, &Event::Look, &t, &s);
    assert!(actions.contains(&sync), "quiet, no merge: {actions:?}");
    f.io_pct = Some(20.0);
    let (_, actions) = step(&limit(1), &f, &Event::Look, &t, &s);
    assert!(!actions.contains(&sync), "a busy disk: {actions:?}");
    let mut f = quiet(vec![folder("h", Kind::Waiting)], vec![]);
    f.undurable = 2;
    let (_, actions) = step(&limit(1), &f, &Event::Look, &t, &s);
    assert!(!actions.contains(&sync), "a merge starts: {actions:?}");
    let mut f = quiet(vec![folder("r", Kind::Running { demanded: true })], vec![]);
    f.undurable = 2;
    let (_, actions) = step(&limit(1), &f, &Event::Look, &t, &s);
    assert!(!actions.contains(&sync), "a merge runs: {actions:?}");
    f.undurable = 0;
    f.folders = vec![folder("i", Kind::Idle)];
    let (_, actions) = step(&limit(1), &f, &Event::Look, &t, &s);
    assert!(actions.is_empty(), "nothing to sync: {actions:?}");
}

// [A] (rule 6, its bound) A folder that waited too long for its sync gets it on a busy disk and beside a merge too, alone.
// A sync of all the folders holds it already, and a folder whose merge starts now is changed again: its sync waits.
#[test]
fn a_folder_that_waited_too_long_is_synced_on_a_busy_disk_and_beside_a_merge() {
    let (t, s) = (Targets::default(), Settings::default());
    let syncs = |f: &Facts| -> Vec<Decision> {
        let (_, out) = step(&limit(1), f, &Event::Look, &t, &s);
        out.into_iter()
            .filter(|d| matches!(d.action(), Action::Sync { .. }))
            .collect()
    };
    let one = decided(
        Action::Sync {
            folder: Some("i".into()),
        },
        Reason::Overdue { secs: 61 },
    );
    let overdue = |folder: FolderFact, demand: Vec<Demand>| {
        let mut f = quiet(vec![folder], demand);
        f.undurable = 2;
        f.overdue = Some(Overdue {
            folder: "i".into(),
            secs: 61,
        });
        f
    };
    let mut busy = overdue(folder("i", Kind::Idle), vec![]);
    busy.io_pct = Some(90.0);
    assert_eq!(syncs(&busy), std::slice::from_ref(&one), "a busy disk");
    let beside = overdue(folder("r", Kind::Running { demanded: true }), vec![]);
    assert_eq!(syncs(&beside), [one], "a merge of another folder runs");
    let all = overdue(folder("i", Kind::Idle), vec![]);
    let both = decided(
        Action::Sync { folder: None },
        Reason::Undurable { folders: 2 },
    );
    assert_eq!(syncs(&all), [both], "a quiet disk: one sync holds them all");
    let merged = overdue(
        folder("i", Kind::Waiting),
        vec![demand("i", Priority::P3, 0, 1)],
    );
    assert_eq!(syncs(&merged), [], "its merge starts in this step");
}
