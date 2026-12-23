//! Tier 1's state as one owner (Hrafn batch 5), over random event sequences: saves, deletes, git changes, the clock, a
//! pass cut midway (a kill between two of its transactions) and a restart. The store is the real one; the tree is a map
//! the test owns.
//!
//! After every sequence, once the events stop and the clock passes every settle: the base is the tree (every file's
//! row at its version, nothing of a deleted file), nothing is dirty, the pass is `Idle`, and a catch-up finds nothing.
//! At every step: a pass that a cut left `Building` is the only `Building` state, and it ends at the next pass.
//!
//! test-pattern: property (P) over the pure store API: every time is an argument, nothing sleeps; a cut is a future
//! dropped after a counted number of polls.

use hrafn::state::{self, Cause, Due, IndexState, Pass, Settle};
use hrafn::{Class, CodeStore, Lang, Listed};
use proptest::prelude::*;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::task::Poll;
use std::time::Duration;

const SETTLE: Settle = Settle {
    save: Duration::from_millis(100),
    git: Duration::from_secs(2),
};
const T0: i64 = 1_800_000_000_000;
const NAMES: [&str; 6] = ["a.el", "b.el", "d/c.el", "d/e.el", "d/x/f.el", "g.el"];

#[derive(Clone, Debug)]
enum Ev {
    /// File I saved at its next version.
    Edit(usize),
    /// File I deleted.
    Delete(usize),
    /// A checkout: every file at its next version, then git's event.
    Git,
    /// The clock moves this many ms, and what is due runs.
    Tick(u16),
    /// A pass over everything, cut after this many polls; then the store opened again.
    Cut(u8),
    /// The hub ends and opens again: the catch-up.
    Restart,
}

fn ev() -> impl Strategy<Value = Ev> {
    prop_oneof![
        3 => (0..NAMES.len()).prop_map(Ev::Edit),
        1 => (0..NAMES.len()).prop_map(Ev::Delete),
        1 => Just(Ev::Git),
        4 => (0u16..3000).prop_map(Ev::Tick),
        1 => (1u8..40).prop_map(Ev::Cut),
        1 => Just(Ev::Restart),
    ]
}

struct Model {
    /// The tree: path to version.
    tree: BTreeMap<String, u32>,
    next: u32,
    now: i64,
}

impl Model {
    fn text(path: &str, v: u32) -> String {
        let name = path.trim_end_matches(".el").replace('/', "-");
        format!(";;; {path}\n(defun {name}-run () \"Run {name}, version {v}.\" {v})\n")
    }

    fn listed(&self) -> Vec<Listed> {
        self.tree
            .iter()
            .map(|(p, v)| Listed {
                path: p.clone(),
                blob: format!("{p}@{v}"),
                class: Class::Code,
                lang: Lang::Elisp,
                generated: false,
                embed: true,
                size: 1,
                digest: None,
                parsed: true,
            })
            .collect()
    }

    /// The pass's reader of the tree as it is now (a pass runs with no event in between).
    fn reader(&self) -> hrafn::ReadFile {
        let tree = self.tree.clone();
        hrafn::read_with(move |_, path| {
            tree.get(path)
                .map(|v| Model::text(path, *v).into_bytes())
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
        })
    }

    fn bump(&mut self, path: &str) {
        self.next += 1;
        self.tree.insert(path.to_string(), self.next);
    }
}

async fn apply(s: &CodeStore, m: &Model, cause: Cause) {
    let p = Pass {
        cause,
        head: Some("head".into()),
        at: m.now,
        mark: u64::MAX,
        served: state::ticket(s).await.unwrap(),
    };
    state::apply(s, Ok(m.listed()), &m.reader(), &[], &p)
        .await
        .unwrap();
}

/// What is due at the model's clock, run.
async fn run_due(s: &CodeStore, m: &Model) {
    match state::due(s, m.now, &SETTLE, false).await.unwrap() {
        Some(Due::All(c)) => apply(s, m, c).await,
        Some(Due::Files(_)) => apply(s, m, Cause::Edit).await,
        None => {}
    }
}

/// The base's file rows: path to blob.
async fn rows(s: &CodeStore) -> BTreeMap<String, String> {
    s.handle()
        .read(|c| {
            let mut st = c.prepare("select path, blob from file where tree = 0")?;
            let rows = st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?;
            Ok(rows)
        })
        .await
        .unwrap()
}

/// TREE's own rows: path to blob, None a tombstone.
async fn tree_rows(s: &CodeStore, t: hrafn::TreeId) -> BTreeMap<String, Option<String>> {
    s.handle()
        .read(move |c| {
            let mut st = c.prepare("select path, blob from file where tree = ?1")?;
            let rows = st
                .query_map([t.0], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?;
            Ok(rows)
        })
        .await
        .unwrap()
}

fn open(b: &saman::Blocking, path: &Path) -> CodeStore {
    CodeStore::open(b, path).unwrap()
}

/// The hub ends and opens again: S is shut down (its thread ended, its connections closed, on a blocking thread as a
/// worker must not wait for it), then the file is opened. A plain drop leaves the old connection open for a moment, and
/// the open then meets it (`database is locked`) when the machine is loaded.
async fn reopen(b: &saman::Blocking, s: CodeStore, path: &Path) -> CodeStore {
    saman::spawn_blocking("search-state-test", move |_b| s.shutdown())
        .await
        .unwrap();
    open(b, path)
}

async fn run(b: &saman::Blocking, events: Vec<Ev>) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("a.db");
    let mut s = open(b, &db);
    let mut m = Model {
        tree: BTreeMap::new(),
        next: 0,
        now: T0,
    };
    for n in NAMES {
        m.bump(n);
    }
    apply(&s, &m, Cause::Startup).await;
    let mut cut = false;
    for e in events {
        match e {
            Ev::Edit(i) => {
                m.bump(NAMES[i]);
                state::mark_dirty(&s, &[NAMES[i].to_string()], Cause::Edit, m.now)
                    .await
                    .unwrap();
            }
            Ev::Delete(i) => {
                m.tree.remove(NAMES[i]);
                state::mark_dirty(&s, &[NAMES[i].to_string()], Cause::Edit, m.now)
                    .await
                    .unwrap();
            }
            Ev::Git => {
                let present: Vec<String> = m.tree.keys().cloned().collect();
                for p in present {
                    m.bump(&p);
                }
                state::mark_due(&s, Cause::Git, m.now).await.unwrap();
            }
            Ev::Tick(ms) => {
                m.now += i64::from(ms);
                run_due(&s, &m).await;
                cut = false;
            }
            Ev::Cut(polls) => {
                {
                    let p = Pass {
                        cause: Cause::Startup,
                        head: Some("head".into()),
                        at: m.now,
                        mark: u64::MAX,
                        served: state::ticket(&s).await.unwrap(),
                    };
                    let read = m.reader();
                    let fut = state::apply(&s, Ok(m.listed()), &read, &[], &p);
                    let mut fut = std::pin::pin!(fut);
                    let mut n = 0u8;
                    let ended = std::future::poll_fn(|cx| {
                        n += 1;
                        if n > polls {
                            return Poll::Ready(false);
                        }
                        fut.as_mut().poll(cx).map(|r| {
                            r.unwrap();
                            true
                        })
                    })
                    .await;
                    cut = !ended;
                }
                s = reopen(b, s, &db).await;
            }
            Ev::Restart => {
                s = reopen(b, s, &db).await;
                state::catch_up(&s, &m.listed(), m.now).await.unwrap();
                let again = state::catch_up(&s, &m.listed(), m.now).await.unwrap();
                assert_eq!(again, 0, "a second catch-up marks nothing");
            }
        }
        let st = state::index_state(&s).await.unwrap();
        if matches!(st, IndexState::Building { .. }) {
            assert!(cut, "Building with no pass cut: {st:?}");
        }
    }
    // the events stop: the hub opens again and the clock passes every settle
    let s = reopen(b, s, &db).await;
    state::catch_up(&s, &m.listed(), m.now).await.unwrap();
    for _ in 0..4 {
        m.now += 10_000;
        run_due(&s, &m).await;
    }
    let want: BTreeMap<String, String> = m
        .tree
        .iter()
        .map(|(p, v)| (p.clone(), format!("{p}@{v}")))
        .collect();
    assert_eq!(rows(&s).await, want, "the base is the tree");
    assert!(state::dirty(&s).await.unwrap().is_empty(), "nothing dirty");
    assert_eq!(state::index_state(&s).await.unwrap(), IndexState::Idle);
    assert_eq!(state::catch_up(&s, &m.listed(), m.now).await.unwrap(), 0);
}

/// One event for the snapshot owner (Hrafn h6 T1): the base's events above, a worktree's own writes, and restarts.
#[derive(Clone, Debug)]
enum Sev {
    Base(Ev),
    /// The worktree writes file I at its next version.
    TreePut(usize),
    /// The worktree deletes file I (a tombstone hides the base's).
    TreeHide(usize),
    /// The worktree's row of file I goes (the base's shows again).
    TreeUnput(usize),
    /// The worktree is dropped, then registered again (seeding, no rows).
    TreeDrop,
    /// The watcher lost events: the tree is stale.
    TreeLost,
}

fn sev() -> impl Strategy<Value = Sev> {
    prop_oneof![
        6 => ev().prop_map(Sev::Base),
        3 => (0..NAMES.len()).prop_map(Sev::TreePut),
        1 => (0..NAMES.len()).prop_map(Sev::TreeHide),
        1 => (0..NAMES.len()).prop_map(Sev::TreeUnput),
        1 => Just(Sev::TreeDrop),
        1 => Just(Sev::TreeLost),
    ]
}

fn tree_row(path: &str, blob: Option<String>) -> hrafn::FileRow {
    hrafn::FileRow {
        path: path.into(),
        blob,
        class: "code".into(),
        lang: "elisp".into(),
        generated: false,
        size: 1,
        indexed_at: 1,
        parsed: true,
    }
}

async fn open_tree(s: &CodeStore) -> hrafn::TreeId {
    s.tree_open("wt", "/wt", "/wt/.git", hrafn::DoorKind::Cli)
        .await
        .unwrap()
}

/// What a view's snapshot must hold: path to blob.
fn of(snap: &hrafn::Snapshot) -> BTreeMap<String, String> {
    snap.files()
        .map(|(p, e)| (p.to_string(), e.blob.clone()))
        .collect()
}

async fn run_snapshots(b: &saman::Blocking, events: Vec<Sev>) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("a.db");
    let mut s = open(b, &db);
    let mut m = Model {
        tree: BTreeMap::new(),
        next: 0,
        now: T0,
    };
    for n in NAMES {
        m.bump(n);
    }
    apply(&s, &m, Cause::Startup).await;
    let mut t = open_tree(&s).await;
    // the worktree's own rows: path to blob, None a tombstone
    let mut own: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut last = s.epoch().await.unwrap();
    assert!(last > 0, "the first pass published");
    for e in events {
        let (before_base, before_tree) = (
            of(&s.snapshot(hrafn::View::Base).await.unwrap()),
            of(&s.snapshot(hrafn::View::Tree(t)).await.unwrap()),
        );
        match e {
            Sev::Base(Ev::Restart) | Sev::Base(Ev::Cut(_)) => {
                // a restart of either kind: the trees are reopened (the hub's open does it), the base caught up
                s = reopen(b, s, &db).await;
                s.trees_reopened().await.unwrap();
                state::catch_up(&s, &m.listed(), m.now).await.unwrap();
            }
            Sev::Base(Ev::Edit(i)) => {
                m.bump(NAMES[i]);
                state::mark_dirty(&s, &[NAMES[i].to_string()], Cause::Edit, m.now)
                    .await
                    .unwrap();
            }
            Sev::Base(Ev::Delete(i)) => {
                m.tree.remove(NAMES[i]);
                state::mark_dirty(&s, &[NAMES[i].to_string()], Cause::Edit, m.now)
                    .await
                    .unwrap();
            }
            Sev::Base(Ev::Git) => {
                let present: Vec<String> = m.tree.keys().cloned().collect();
                for p in present {
                    m.bump(&p);
                }
                state::mark_due(&s, Cause::Git, m.now).await.unwrap();
            }
            Sev::Base(Ev::Tick(ms)) => {
                m.now += i64::from(ms);
                run_due(&s, &m).await;
            }
            Sev::TreePut(i) => {
                m.next += 1;
                let blob = format!("wt:{}@{}", NAMES[i], m.next);
                s.write_file(
                    hrafn::View::Tree(t),
                    tree_row(NAMES[i], Some(blob.clone())),
                    vec![],
                    vec![],
                )
                .await
                .unwrap();
                own.insert(NAMES[i].to_string(), Some(blob));
            }
            Sev::TreeHide(i) => {
                s.write_file(
                    hrafn::View::Tree(t),
                    hrafn::FileRow::tombstone(NAMES[i]),
                    vec![],
                    vec![],
                )
                .await
                .unwrap();
                own.insert(NAMES[i].to_string(), None);
            }
            Sev::TreeUnput(i) => {
                s.remove_file(hrafn::View::Tree(t), NAMES[i]).await.unwrap();
                own.remove(NAMES[i]);
            }
            Sev::TreeDrop => {
                s.tree_drop(t).await.unwrap();
                t = open_tree(&s).await;
                own.clear();
            }
            Sev::TreeLost => {
                s.tree_mark(t, hrafn::TreeState::Stale(hrafn::StaleWhy::LostEvents))
                    .await
                    .unwrap();
            }
        }
        // the epoch is durable and monotonic, and is the snapshot's
        let epoch = s.epoch().await.unwrap();
        assert!(epoch >= last, "the epoch went back: {last} -> {epoch}");
        let base = s.snapshot(hrafn::View::Base).await.unwrap();
        let tree = s.snapshot(hrafn::View::Tree(t)).await.unwrap();
        assert_eq!(base.epoch, epoch);
        assert_eq!(tree.epoch, epoch);
        // the base's snapshot is its rows; the tree's is the base under the tree's own rows
        let rows = rows(&s).await;
        assert_eq!(of(&base), rows, "the base's snapshot is the store");
        // the tree's rows: its own writes, and the old content a base move left it (the base transition)
        let mut want = rows.clone();
        for (p, b) in tree_rows(&s, t).await {
            match b {
                Some(b) => want.insert(p, b),
                None => want.remove(&p),
            };
        }
        assert_eq!(of(&tree), want, "the tree's snapshot is base + its rows");
        for (p, b) in &own {
            assert_eq!(
                of(&tree).get(p),
                b.as_ref(),
                "the worktree's own write of {p}"
            );
        }
        if of(&base) != before_base || of(&tree) != before_tree {
            assert!(epoch > last, "a published change moves the epoch");
        }
        // every state but live carries its reason, and a reopened tree is never live
        for r in s.trees().await.unwrap() {
            assert!(
                r.state == hrafn::TreeState::Live || r.state.why().is_some(),
                "{:?} has no reason",
                r.state
            );
        }
        last = epoch;
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Property: tier 1 ends where the tree is, whatever the order of saves, deletes, git, cuts and restarts.
    #[test]
    fn tier1_ends_where_the_tree_is(events in proptest::collection::vec(ev(), 1..40)) {
        saman::entry(|b| saman::block_on_current(run(b, events))).unwrap();
    }

    /// Property (h6 T1): whatever the order of base and worktree writes, drops and restarts, each view's snapshot is
    /// the store at the store's epoch, the epoch never goes back (a restart included) and moves with every published
    /// change, and no tree is in a state without its reason.
    #[test]
    fn snapshots_are_the_store_at_its_epoch(events in proptest::collection::vec(sev(), 1..40)) {
        saman::entry(|b| saman::block_on_current(run_snapshots(b, events))).unwrap();
    }
}
