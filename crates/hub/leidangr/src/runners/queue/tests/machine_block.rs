//! The machine block and the graph the queue shows: guard lines, the pool, the ladder, the nodes.

use super::*;

/// [D] pure (Task 33): the guard's line of a local job shows under the local machine while the job is under it,
/// and is gone when the guard lets go
#[test]
fn the_machine_block_shows_the_guard_view_of_a_local_job() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let line = super::super::super::waits::guard_line("x1", 180, 25, 3600);
            assert_eq!(line, "guard x1: silent 3 min, cpu 25%, 60 min left");
            q.set_guard_line_on_owner("x1", Some(line.clone()));
            let notes = |q: &Queue| {
                q.machine_block_on_owner(100)
                    .into_iter()
                    .find(|l| l.name == LOCAL)
                    .unwrap()
                    .notes
            };
            assert!(notes(&q).contains(&line), "{:?}", notes(&q));
            q.set_guard_line_on_owner("x1", None);
            assert!(!notes(&q).contains(&line));
        })
    })
    .unwrap();
}

/// The machine block names this machine once, with the in-process runner (registered as `local`) linked: its jobs and
/// room join the local line, never a second `local` line (`jobs --once` showed two)
#[test]
fn the_machine_block_names_this_machine_once() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            local_runner(&q, &[]);
            let block = q.machine_block_on_owner(100);
            let names: Vec<&str> = block.iter().map(|l| l.name.as_str()).collect();
            assert_eq!(
                names.iter().filter(|n| **n == LOCAL).count(),
                1,
                "{names:?}"
            );
        })
    })
    .unwrap();
}

/// [D] pure (Task 33): the local machine's block shows the output pool under it
#[test]
fn the_machine_block_shows_the_pool() {
    saman::entry(|b| {
        saman::entry(|_| {
            use forseti::disk::{DiskItem, DiskReport, ItemKind};
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            let gb = 1_000_000_000u64;
            let item = DiskItem {
                id: "pool/p/private/author/tc/target/o1".into(),
                kind: ItemKind::Output,
                owner: "p".into(),
                machine: String::new(),
                bytes: 2 << 30,
                last_used: 100,
                created: 100,
                name: None,
                budget_bytes: None,
                shared: 0,
                family: None,
                sizing: Default::default(),
                trust: forseti::JobTrust::Private,
            };
            q.core(move |st| {
                st.disk.report(
                    LOCAL,
                    &DiskReport {
                        free: 500 * gb,
                        total: 1000 * gb,
                        ours: item.bytes,
                        quota: None,
                        btrfs_unallocated: None,
                        classes: vec![],
                        items: vec![item],
                        fs: vec![],
                        ephemeral: false,
                        hosted: false,
                        ..Default::default()
                    },
                    100,
                )
            });
            let block = q.machine_block_on_owner(100 + 3600);
            let local = block.iter().find(|l| l.name == LOCAL).unwrap();
            assert!(
                local
                    .notes
                    .iter()
                    .any(|n| n == "output pool/p/private/author/tc/target/o1: 2048 MiB, idle 1h"),
                "{:?}",
                local.notes
            );
        })
        .unwrap();
    })
    .unwrap();
}

/// [D] pure: the machine block says how much of a btrfs is unallocated, with no alarm and no wait: a btrfs with much free
/// space inside its chunks has little unallocated, and no job waits for it
#[test]
fn the_machine_block_says_what_btrfs_has_and_no_wait_that_is_not_there() {
    saman::entry(|b| {
        saman::entry(|_| {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            q.core(|st| {
                let report = forseti::disk::DiskReport {
                    free: 500_000_000_000,
                    total: 1_000_000_000_000,
                    btrfs_unallocated: Some(5 << 29),
                    ..Default::default()
                };
                st.disk.report(LOCAL, &report, 100)
            });
            let block = q.machine_block_on_owner(200);
            let local = block.iter().find(|l| l.name == LOCAL).unwrap();
            let said = local.notes.join("\n");
            assert!(said.contains("2.5 GiB unallocated"), "{said}");
            assert!(!said.contains("wait"), "{said}");
            // it is no shortage: `df` says what is free, and the disk guard reads that
            assert!(!said.contains("ALARM"), "{said}");
        })
        .unwrap();
    })
    .unwrap();
}

/// [D] pure (Task 39): a running job's graph has the caches and artifacts it uses and the output folders it holds,
/// and an eviction order not yet answered `evicts` each item it names
#[test]
fn the_graph_has_cache_artifact_lease_and_evicts_nodes() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        saman::block_on_current(async move { graph_nodes_body(b, dir) })
    })
    .unwrap();
}

fn graph_nodes_body(b: &saman::Blocking, dir: tempfile::TempDir) {
    use forseti::disk::{DiskItem, DiskReport, ItemKind};
    let (q, _rx) = test_queue(b, dir.path(), None, true);
    add(&q, "r1", 600);
    hello(&q, "r1", true, 100);
    ready(&q, "r1", 8000, &[], &[], 100);
    let mut s = job("x1", Priority::P3, 64);
    s.place.machine = Machine::Runner("r1".into());
    s.spec.derived.caches = vec![forseti::CacheSpec {
        name: "cargo-home".into(),
        inside: "/cache/cargo-home".into(),
        kind: None,
        sharing: Default::default(),
        budget_gib: None,
        env: vec![],
        readonly_env: vec![],
        size_env: None,
        stats: None,
    }];
    q.submit_on_owner(s, 100);
    q.tick(100);
    let r = current(&q, "x1");
    admitted(&q, "r1", &r, 64, 100);
    // an artifact nobody built would keep the job queued: it is set on the running job
    q.core(|st| {
        st.store
            .edit("x1", |j| {
                j.spec.artifacts = vec![forseti::ArtifactUse {
                    name: "hub-grammars".into(),
                    kind: "command".into(),
                    use_: "ro".into(),
                    at: None,
                    key: forseti::ArtifactKey("k".repeat(64)),
                    route: None,
                    build: None,
                }]
                .into();
                j.place.pack = Some(super::super::super::check::PackJob {
                    stage: "nextest".into(),
                    outputs: vec!["target".into()],
                    ..Default::default()
                });
            })
            .unwrap();
    });
    // an order the machine has not answered: below the floor, one old build folder goes
    let day = 24 * 3600;
    let gb = 1u64 << 30;
    let old = DiskItem {
        id: "build:old".into(),
        kind: ItemKind::BuildDir,
        owner: "p".into(),
        machine: String::new(),
        bytes: gb,
        last_used: 100,
        created: 100,
        name: None,
        budget_bytes: None,
        shared: 0,
        family: None,
        sizing: Default::default(),
        trust: forseti::JobTrust::Private,
    };
    let report = |free_gb: u64, changed: Vec<DiskItem>| DiskReport {
        free: free_gb * gb,
        total: 1000 * gb,
        ours: changed.iter().map(|i| i.bytes).sum(),
        quota: None,
        btrfs_unallocated: None,
        classes: vec![],
        items: changed,
        fs: vec![],
        ephemeral: false,
        hosted: false,
        ..Default::default()
    };
    let now = 100 + 3 * day;
    let (high, low) = (report(500, vec![old]), report(50, vec![]));
    // the runner planned the order itself and answered it with its plan
    q.core(move |st| {
        st.disk.report("r1", &high, now);
        st.disk.report("r1", &low, now);
        let (n, _rx) = st.disk.ask_reclaim("r1", false);
        st.disk.reclaimed(
            n,
            vec![forseti::disk::plan::Evict {
                id: "build:old".into(),
                step: 0,
                why: forseti::disk::plan::Why::Ordered("reclaim".into()),
                score: None,
                rule: "reclaim".into(),
            }],
        );
    });
    q.graph_tick_on_owner(now);
    let g = q.graph_on_owner();
    let edge = |from: &str, rel: super::super::super::graph::Rel, to: &str| {
        g.edges
            .iter()
            .any(|e| e.from == from && e.rel == rel && e.to == to)
    };
    use super::super::super::graph::Rel;
    assert!(edge("job:x1", Rel::Uses, "cache:cargo-home"), "{g:?}");
    assert!(edge("job:x1", Rel::Uses, "artifact:hub-grammars"), "{g:?}");
    assert!(edge("job:x1", Rel::Holds, "lease:target"), "{g:?}");
    assert!(
        edge("waiter:order:1", Rel::Evicts, "disk:build:old"),
        "{g:?}"
    );
}

// Proves: looks that find no change build no graph, however many there are; a job that comes is one more.
#[test]
fn looks_that_find_no_change_build_no_graph() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(b, dir.path(), None, false);
        q.adopt_on_owner("x1", Priority::P1, 100);
        q.graph_tick_on_owner(101);
        let disk = |items: u64| {
            use forseti::disk::{DiskItem, DiskReport, ItemKind};
            let item = |n: u64| DiskItem {
                id: format!("build:{n}"),
                kind: ItemKind::Output,
                owner: "p".into(),
                machine: String::new(),
                bytes: 1,
                last_used: 100,
                created: 100,
                name: None,
                budget_bytes: None,
                shared: 0,
                family: None,
                sizing: Default::default(),
                trust: forseti::JobTrust::Private,
            };
            let report = DiskReport {
                items: (0..items).map(item).collect(),
                ..Default::default()
            };
            q.core(move |st| st.disk.report("r1", &report, 101));
        };
        disk(5000);
        q.graph_tick_on_owner(200);
        let (built, looked, events) = q.graph_counts_on_owner();
        assert_eq!(looked, 5000);
        // no disk event: an hour on, no item is read
        for now in [201, 250, 3900] {
            q.graph_tick_on_owner(now);
        }
        assert_eq!(
            q.graph_counts_on_owner(),
            (built, looked, events),
            "nothing changed"
        );
        q.adopt_on_owner("x2", Priority::P1, 3900);
        q.graph_tick_on_owner(3900);
        let (built_now, looked_now, events_now) = q.graph_counts_on_owner();
        assert_eq!(
            (built_now, looked_now),
            (built + 1, looked),
            "a job looks at no disk item"
        );
        // one new item on one machine: only that machine's items are read
        let small = |n: u64| {
            let ids = (0..n).collect::<Vec<u64>>();
            let items: Vec<_> = ids
                .iter()
                .map(|n| forseti::disk::DiskItem {
                    id: format!("small:{n}"),
                    kind: forseti::disk::ItemKind::Output,
                    owner: "p".into(),
                    machine: String::new(),
                    bytes: 1,
                    last_used: 100,
                    created: 100,
                    name: None,
                    budget_bytes: None,
                    shared: 0,
                    family: None,
                    sizing: Default::default(),
                    trust: forseti::JobTrust::Private,
                })
                .collect();
            q.core(move |st| {
                let report = forseti::disk::DiskReport {
                    items,
                    ..Default::default()
                };
                st.disk.report("r2", &report, 101)
            });
        };
        small(3);
        q.graph_tick_on_owner(3901);
        let (built_last, looked_last, events_last) = q.graph_counts_on_owner();
        assert_eq!(
            (built_last, looked_last, events_last),
            (built_now, looked_now + 3, events_now + 3)
        );
    })
    .unwrap();
}

// [D] pure: one job that comes or goes writes the edges of that job only: the jobs that run on keep their slots, so no
// `runs_in` edge of theirs goes and comes again (836,238 such rows on 2026-12-20)
#[test]
fn a_job_that_ends_renumbers_no_other_job() {
    use super::super::super::graph::{Rel, diff};
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(b, dir.path(), None, false);
        for id in ["x1", "x2", "x3"] {
            q.adopt_on_owner(id, Priority::P1, 100);
        }
        q.graph_tick_on_owner(101);
        let before = q.graph_on_owner();
        assert_eq!(
            before.edges.iter().filter(|e| e.rel == Rel::RunsIn).count(),
            3,
            "{before:?}"
        );
        q.release_on_owner("x1");
        q.graph_tick_on_owner(102);
        let fewer = q.graph_on_owner();
        q.adopt_on_owner("x0", Priority::P1, 103);
        q.graph_tick_on_owner(103);
        let mut events = diff(&before, &fewer, 102);
        events.extend(diff(&fewer, &q.graph_on_owner(), 103));
        let others: Vec<_> = events
            .iter()
            .filter(|e| ["job:x2", "job:x3"].contains(&e.edge.from.as_str()))
            .collect();
        assert!(others.is_empty(), "{others:?}");
        assert!(
            events
                .iter()
                .any(|e| e.add && e.edge.from == "job:x0" && e.edge.to.ends_with("/1")),
            "the new job takes the slot that is free: {events:?}"
        );
    })
    .unwrap();
}
