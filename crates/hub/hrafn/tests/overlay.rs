//! The overlay core (H16 overlay design §2, §5.1 item 4, §5.3): seeds, re-diffs and re-checks of a worktree against
//! the base, the base's transitions applied to every tree in the base's own batch, and per-view admission. Each test
//! compares the store's rows with the invariant computed independently from the checkouts on disk:
//! `overlay(T) = { p ↦ adm_T(p) : adm_T(p) ≠ adm_base(p) }`, where `adm` is `files::list`'s answer.
//!
//! test-pattern: pure (D) but `overlay_matches_blob_diff_in_every_order` (E, `skuld`): the store thread answers in
//! order, git runs to completion, nothing here has a clock or a timeout.

use hrafn::overlay::{self, Cx};
use hrafn::{
    CodeStore, Config, DoorKind, GitCli, GixDoor, Listed, TreeGit, TreeId, TreeStage, list, refresh,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn git_out(b: &saman::Blocking, dir: &Path, args: &[&str]) -> String {
    let o = crate::gitfx::out(b, dir, args);
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        o.stderr_text().trim()
    );
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

fn write(b: &saman::Blocking, root: &Path, files: &[(&str, &str)]) {
    for (p, c) in files {
        let f = root.join(p);
        eitri::fs::create_dir_all(b, f.parent().unwrap()).unwrap();
        eitri::replace_file(b, &f, c.as_bytes()).unwrap();
    }
}

/// [`write`] from async code: on saman's `FS` class, never on the test's runtime.
async fn write_async(root: &Path, files: &[(&str, &str)]) {
    let root = root.to_path_buf();
    let files: Vec<(String, String)> = files
        .iter()
        .map(|(p, c)| (p.to_string(), c.to_string()))
        .collect();
    saman::blocking::FS
        .run("overlay-test-write", move |b| {
            let files: Vec<(&str, &str)> = files
                .iter()
                .map(|(p, c)| (p.as_str(), c.as_str()))
                .collect();
            write(b, &root, &files)
        })
        .await
        .unwrap();
}

/// The view stamp of ROOT, read on saman's `FS` class.
async fn stamp_of(root: &Path) -> hrafn::stamp::Stamp {
    let root = root.to_path_buf();
    saman::blocking::FS
        .run("overlay-test-stamp", move |b| {
            hrafn::stamp::of_root(b, &root)
        })
        .await
        .unwrap()
}

fn remove(b: &saman::Blocking, root: &Path, p: &str) {
    eitri::fs::remove_file(b, root.join(p)).unwrap();
}

fn commit(b: &saman::Blocking, root: &Path, msg: &str) -> String {
    git_out(b, root, &["add", "-A"]);
    git_out(b, root, &["commit", "-q", "--allow-empty", "-m", msg]);
    git_out(b, root, &["rev-parse", "HEAD"])
}

const ALLOW_ALL: fn(&saman::Blocking, &str) -> bool = |_, _| true;

/// A main checkout with FILES committed, and a linked worktree `t` on its own branch.
struct Fixture {
    _dir: tempfile::TempDir,
    main: PathBuf,
    t: PathBuf,
    store: Arc<CodeStore>,
    tree: TreeId,
    config: Config,
    /// The base's `.drgnx/search.toml` (none in these fixtures).
    repo: hrafn::rules::RuleSet,
    allow: fn(&saman::Blocking, &str) -> bool,
}

impl Fixture {
    async fn new(
        b: &saman::Blocking,
        files: &[(&str, &str)],
        config: Config,
        allow: fn(&saman::Blocking, &str) -> bool,
    ) -> Fixture {
        Fixture::build(b, files, config, allow, false).await
    }

    /// [`Fixture::new`] with the tree registered before the base's first rows exist (a failed or locked base pass lets a
    /// tree register against a partial base).
    async fn new_early(
        b: &saman::Blocking,
        files: &[(&str, &str)],
        config: Config,
        allow: fn(&saman::Blocking, &str) -> bool,
    ) -> Fixture {
        Fixture::build(b, files, config, allow, true).await
    }

    async fn build(
        b: &saman::Blocking,
        files: &[(&str, &str)],
        config: Config,
        allow: fn(&saman::Blocking, &str) -> bool,
        early: bool,
    ) -> Fixture {
        // under the temp dir's real path: a root with a link in its path is refused
        let dir = tempfile::tempdir_in(
            eitri::fs::canonicalize_async(&std::env::temp_dir())
                .await
                .unwrap(),
        )
        .unwrap();
        let main = dir.path().join("main");
        eitri::fs::create_dir_async(&main).await.unwrap();
        git_out(b, &main, &["init", "-q", "-b", "main"]);
        write_async(&main, files).await;
        commit(b, &main, "one");
        let t = dir.path().join("t");
        git_out(
            b,
            &main,
            &["worktree", "add", "-q", "-b", "t", t.to_str().unwrap()],
        );
        let store = Arc::new(
            crate::open_store_on(&dir.path().join("code.db"))
                .await
                .unwrap(),
        );
        // the base is built before the tree is registered, as the hub does it (the gate runs the base's pass first): a
        // tree registered earlier follows the base's first rows (a tombstone for each file it does not hold yet) until its
        // seed ends, as a tree being seeded must
        let mut f = Fixture {
            _dir: dir,
            main,
            t,
            store,
            tree: TreeId(0),
            config,
            repo: Default::default(),
            allow,
        };
        if !early {
            f.refresh_base(b).await;
        }
        let gitdir = git_out(b, &f.t, &["rev-parse", "--git-dir"]);
        f.tree = f
            .store
            .tree_open("wt-t", f.t.to_str().unwrap(), &gitdir, DoorKind::Cli)
            .await
            .unwrap();
        if early {
            f.refresh_base(b).await;
        }
        f
    }

    /// The listing of ROOT with the fixture's rules and allow-list, on the blocking class.
    async fn listed(&self, root: &Path) -> Vec<Listed> {
        let (root, config, allow) = (root.to_path_buf(), self.config.clone(), self.allow);
        crate::on_class(move |b| list(b, &root, &GitCli, &config, &allow))
            .await
            .unwrap()
    }

    /// Tier 1 over main's working tree, and the commit it was built from.
    async fn refresh_base(&self, b: &saman::Blocking) {
        let listed = self.listed(&self.main).await;
        let main = self.main.clone();
        refresh(
            &self.store,
            &listed,
            &hrafn::read_with(move |b, p| eitri::fs::read(b, main.join(p))),
            &[],
        )
        .await
        .unwrap();
        let head = git_out(b, &self.main, &["rev-parse", "HEAD"]);
        self.store
            .meta_set(hrafn::index::META_BUILT_FROM, &head)
            .await
            .unwrap();
    }

    /// What moves the base, owned, so a door can run it from the overlay's blocking thread.
    fn mover(&self) -> Arc<Mover> {
        Arc::new(Mover {
            store: self.store.clone(),
            main: self.main.clone(),
            config: self.config.clone(),
            allow: self.allow,
        })
    }

    fn cx(&self, door: Arc<dyn TreeGit + Send + Sync>) -> Cx<'_> {
        Cx {
            store: &self.store,
            tree: self.tree,
            root: &self.t,
            door,
            config: &self.config,
            repo: &self.repo,
            allow: Arc::new(self.allow),
        }
    }

    async fn rows(&self) -> BTreeMap<String, Option<String>> {
        let t = self.tree.0;
        self.store
            .handle()
            .read(move |c| {
                let mut st = c.prepare("select path, blob from file where tree = ?1")?;
                Ok(st
                    .query_map([t], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<_, _>>()?)
            })
            .await
            .unwrap()
    }

    /// The invariant, from the checkouts: T's admitted blob wherever it differs from the base's.
    async fn expected(&self) -> BTreeMap<String, Option<String>> {
        let blobs = |l: Vec<Listed>| -> BTreeMap<String, String> {
            l.into_iter().map(|l| (l.path, l.blob)).collect()
        };
        let base = blobs(self.listed(&self.main).await);
        let t = blobs(self.listed(&self.t).await);
        let mut out = BTreeMap::new();
        for p in base.keys().chain(t.keys()) {
            if base.get(p) != t.get(p) {
                out.insert(p.clone(), t.get(p).cloned());
            }
        }
        out
    }

    /// Every `(path, blob)` a parsed row names has its chunks (an unparsed row, a dot path or a big file, has none).
    async fn content_complete(&self) -> Result<(), String> {
        let missing: Vec<(i64, String, String)> = self
            .store
            .handle()
            .read(|c| {
                let mut st = c.prepare(
                    "select f.tree, f.path, f.blob from file f where f.blob is not null and f.parsed = 1 and not exists
                       (select 1 from chunk c where c.parse = f.parse)",
                )?;
                Ok(st
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<Result<_, _>>()?)
            })
            .await
            .unwrap();
        if missing.is_empty() {
            Ok(())
        } else {
            Err(format!("rows without content: {missing:?}"))
        }
    }

    async fn at_invariant(&self) -> Result<(), String> {
        let (rows, want) = (self.rows().await, self.expected().await);
        if rows != want {
            return Err(format!("rows {rows:?}\n want {want:?}"));
        }
        self.content_complete().await
    }

    async fn stage(&self) -> TreeStage {
        let t = self.tree;
        self.store
            .trees()
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.id == t)
            .unwrap()
            .stage
    }
}

const FILES: &[(&str, &str)] = &[
    ("a.txt", "alpha\n"),
    ("b.txt", "beta\n"),
    ("c.txt", "gamma\n"),
    ("d.txt", "delta\n"),
];

async fn fixture(b: &saman::Blocking) -> Fixture {
    Fixture::new(b, FILES, Config::default(), ALLOW_ALL).await
}

/// Pattern E. Base transitions (an edit and a deletion in main's working tree, then a commit there), tree versions (an
/// edit with its feed hints, a commit with its re-diff), and a seed and a re-diff, in every order: the end state is
/// the invariant, computed from the checkouts.
#[test]
fn overlay_matches_blob_diff_in_every_order() {
    saman::entry(|b2| {
        use skuld::{Core, Partial, events};

        #[derive(Clone, Debug)]
        enum Ev {
            BaseEdit,
            BaseCommit,
            TreeEdit,
            TreeCommit,
            Seed,
            Rediff,
            Hint(Vec<String>),
        }
        events!(Ev {
            BaseEdit,
            BaseCommit,
            TreeEdit,
            TreeCommit,
            Seed,
            Rediff,
            Hint
        });

        struct Probe {
            rt: saman::Executor,
            f: Fixture,
        }

        impl Core for Probe {
            type Event = Ev;
            fn step(&mut self, b: &saman::Blocking, ev: Ev) -> Vec<Ev> {
                let f = &self.f;
                // the pool's tasks run beside this future, which this thread drives and which holds the step's token
                self.rt.drive(async {
                    // the in-process door, which the hub also runs (`DoorKind::Gix`): the 90 orders start no git process
                    // for the tree's reads; the invariant is still computed from the checkouts by `GitCli`
                    let cx = f.cx(Arc::new(GixDoor));
                    match ev {
                        Ev::BaseEdit => {
                            write_async(&f.main, &[("b.txt", "beta-main\n")]).await;
                            remove(b, &f.main, "d.txt");
                            f.refresh_base(b).await;
                            vec![]
                        }
                        Ev::BaseCommit => {
                            write_async(&f.main, &[("c.txt", "gamma-main\n")]).await;
                            commit(b, &f.main, "base");
                            f.refresh_base(b).await;
                            vec![]
                        }
                        Ev::TreeEdit => {
                            write_async(&f.t, &[("b.txt", "beta-t\n"), ("d.txt", "delta-t\n")])
                                .await;
                            vec![Ev::Hint(vec!["b.txt".into(), "d.txt".into()])]
                        }
                        Ev::TreeCommit => {
                            write_async(&f.t, &[("c.txt", "gamma-main\n")]).await;
                            commit(b, &f.t, "tree");
                            vec![Ev::Rediff]
                        }
                        Ev::Seed => {
                            overlay::seed(&cx).await.unwrap();
                            vec![]
                        }
                        Ev::Rediff => {
                            overlay::rediff(&cx).await.unwrap();
                            vec![]
                        }
                        Ev::Hint(paths) => {
                            overlay::recheck(&cx, &paths).await.unwrap();
                            vec![]
                        }
                    }
                })
            }
        }

        let mut p = Partial::new();
        p.source("base", vec![Ev::BaseEdit, Ev::BaseCommit]);
        p.source("tree", vec![Ev::TreeEdit, Ev::TreeCommit]);
        p.source("overlay", vec![Ev::Seed, Ev::Rediff]);
        let report = skuld::every_order(
            b2,
            &p,
            skuld::Bound::default(),
            || {
                let rt = saman::Executor::new(1).unwrap();
                let f = rt.block_on(async {
                    let f = fixture(b2).await;
                    // T's own committed change and an untracked file, there before any event
                    write_async(&f.t, &[("a.txt", "alpha-t\n")]).await;
                    commit(b2, &f.t, "t");
                    write_async(&f.t, &[("u.txt", "untracked\n")]).await;
                    f
                });
                Probe { rt, f }
            },
            |probe, _| probe.rt.block_on(probe.f.at_invariant()),
        );
        assert_eq!(report.orders, 90);
    })
    .unwrap();
}

/// The files and chunks of the base tree, and every chunk row of the store.
/// A new worktree is there with its use in one write, so no reader sees it as one that nobody used. A drop is of the use
/// that it was judged by: after a later one it is refused, and the rows stay.
#[test]
fn a_worktree_is_opened_with_its_use_and_dropped_only_as_it_was_judged() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::open_store_on(&dir.path().join("a.db"))
            .await
            .unwrap();
        let open = async |key: &str| s.tree_open(key, "/w", "/g", DoorKind::Cli).await.unwrap();
        let row = async |t: TreeId| s.trees().await.unwrap().into_iter().find(|r| r.id == t);
        let before = stund::wall()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
            * 1000;
        let first = open("first").await;
        let judged = row(first).await.expect("it is registered");
        assert!(judged.last_used >= before, "{judged:?}");
        let second = open("second").await;
        assert!(row(second).await.unwrap().last_used > judged.last_used);

        assert_eq!(open("first").await, first, "used again");
        assert!(!s.tree_drop(&judged).await.unwrap());
        let now = row(first).await.expect("it stays");
        assert!(now.last_used > judged.last_used);
        assert!(s.tree_drop(&now).await.unwrap());
        assert!(row(first).await.is_none());
        assert!(!s.tree_drop(&now).await.unwrap(), "it is gone already");
        assert!(row(second).await.is_some());
    })
}

async fn sizes(s: &CodeStore) -> ((u64, u64), u64) {
    let counts = s
        .handle()
        .read(|c| Ok(hrafn::class_counts(c)?))
        .await
        .unwrap();
    let raw: i64 = s
        .handle()
        .read(|c| Ok(c.query_row("select count(*) from chunk", [], |r| r.get(0))?))
        .await
        .unwrap();
    (
        (
            counts.iter().map(|c| c.1).sum(),
            counts.iter().map(|c| c.2).sum(),
        ),
        raw as u64,
    )
}

/// Pattern D. The index's size is the base tree's: the chunks of a worktree's own content are not the project's, so
/// `search/status` and `search/list` (both read `class_counts`) do not count them.
#[test]
fn the_size_of_the_index_is_the_base_trees() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let f = fixture(b).await;
            let ((files, chunks), raw) = sizes(&f.store).await;
            assert_eq!(files, 4);
            assert!(chunks >= 4);
            assert_eq!(raw, chunks, "the base alone");
            write_async(&f.t, &[("b.txt", "beta-t\n"), ("d.txt", "delta-t\n")]).await;
            let cx = f.cx(Arc::new(GitCli));
            overlay::seed(&cx).await.unwrap();
            overlay::recheck(&cx, &["b.txt".to_string(), "d.txt".to_string()])
                .await
                .unwrap();
            let (counted, raw_now) = sizes(&f.store).await;
            assert!(
                raw_now > raw,
                "the worktree's content has chunks of its own"
            );
            assert_eq!(counted, (files, chunks), "and they are not the base's");
        })
    })
    .unwrap();
}

/// Pattern D. A base change of p under a tree with no row for p: the base's batch inserts T's row naming the old
/// content (one `file` insert, no read of T's file), and the old content's chunks stay as they were.
#[test]
fn transition_inserts_row_without_reading() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let f = fixture(b).await;
            overlay::seed(&f.cx(Arc::new(GitCli))).await.unwrap();
            assert!(f.rows().await.is_empty(), "T equals the base");
            let old = git_out(b, &f.main, &["rev-parse", "HEAD:b.txt"]);
            let ids_before = chunk_ids(&f.store, "b.txt", &old).await;
            assert!(!ids_before.is_empty());
            // T's copy can't be read: a transition must not try
            eitri::rename_file_async(&f.t.join("b.txt"), &f.t.join("b.moved"))
                .await
                .unwrap();
            write_async(&f.main, &[("b.txt", "beta-main\n")]).await;
            f.refresh_base(b).await;
            assert_eq!(
                f.rows().await,
                BTreeMap::from([("b.txt".to_string(), Some(old.clone()))])
            );
            assert_eq!(chunk_ids(&f.store, "b.txt", &old).await, ids_before);
            f.content_complete().await.unwrap();
        })
    })
    .unwrap();
}

async fn chunk_ids(s: &CodeStore, path: &str, blob: &str) -> Vec<i64> {
    let (p, b) = (path.to_string(), blob.to_string());
    s.handle()
        .read(move |c| {
            let mut st =
                c.prepare("select distinct c.id from file f join chunk c on c.parse = f.parse where f.path = ?1 and f.blob = ?2 order by c.id")?;
            Ok(st
                .query_map([p, b], |r| r.get(0))?
                .collect::<Result<_, _>>()?)
        })
        .await
        .unwrap()
}

/// Pattern D. Admission runs on each view's own bytes: p over 1 MiB in T but not in the base is an unparsed row naming
/// T's bytes; q over 1 MiB in the base but not in T is a parsed row.
#[test]
fn content_admission_per_view() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let big = "x\n".repeat(600 * 1024);
            let f = Fixture::new(
                b,
                &[("p.txt", "small p\n"), ("q.txt", &big)],
                Config::default(),
                ALLOW_ALL,
            )
            .await;
            write_async(&f.t, &[("p.txt", &big), ("q.txt", "small q\n")]).await;
            overlay::seed(&f.cx(Arc::new(GitCli))).await.unwrap();
            let rows = f.rows().await;
            let raw = git_out(b, &f.t, &["hash-object", "--no-filters", "p.txt"]);
            assert_eq!(rows.get("p.txt"), Some(&Some(raw)), "{rows:?}");
            assert!(matches!(rows.get("q.txt"), Some(Some(_))), "{rows:?}");
            f.at_invariant().await.unwrap();
            f.content_complete().await.unwrap();
        })
    })
    .unwrap();
}

/// Pattern D. p deleted in main's working tree (still in the commit the base was built from, and in T): T gets a row.
#[test]
fn main_working_tree_deletion_overlaid() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let f = fixture(b).await;
            remove(b, &f.main, "c.txt");
            f.refresh_base(b).await;
            overlay::seed(&f.cx(Arc::new(GitCli))).await.unwrap();
            let rows = f.rows().await;
            assert!(matches!(rows.get("c.txt"), Some(Some(_))), "{rows:?}");
            f.at_invariant().await.unwrap();
        })
    })
    .unwrap();
}

/// Pattern D. T edits p, then `git checkout -- p` (HEAD stays): after the re-diff, no row.
#[test]
fn clean_again_without_head_move() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let f = fixture(b).await;
            write_async(&f.t, &[("b.txt", "beta-t\n")]).await;
            overlay::seed(&f.cx(Arc::new(GitCli))).await.unwrap();
            assert!(f.rows().await.contains_key("b.txt"));
            git_out(b, &f.t, &["checkout", "--", "b.txt"]);
            overlay::rediff(&f.cx(Arc::new(GitCli))).await.unwrap();
            assert!(f.rows().await.is_empty(), "{:?}", f.rows().await);
            assert_eq!(f.stage().await, TreeStage::Seeded);
        })
    })
    .unwrap();
}

/// Pattern D. T edited back to the base's content: no row.
#[test]
fn equal_content_drops_the_row() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let f = fixture(b).await;
            write_async(&f.t, &[("b.txt", "beta-t\n")]).await;
            overlay::seed(&f.cx(Arc::new(GitCli))).await.unwrap();
            assert!(f.rows().await.contains_key("b.txt"));
            write_async(&f.t, &[("b.txt", "beta\n")]).await;
            overlay::recheck(&f.cx(Arc::new(GitCli)), &["b.txt".to_string()])
                .await
                .unwrap();
            assert!(f.rows().await.is_empty(), "{:?}", f.rows().await);
        })
    })
    .unwrap();
}

/// Pattern D. A path `.gitattributes` names a conversion for, in a touched tree (the gix door hashes raw bytes): its
/// row is written even where its content equals the base's, and it names the bytes T has.
#[test]
fn uncertain_blob_writes_the_row() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let f = Fixture::new(
                b,
                &[
                    (".gitattributes", "*.txt text eol=lf\n"),
                    ("a.txt", "alpha\n"),
                    ("b.txt", "beta\n"),
                ],
                Config::default(),
                ALLOW_ALL,
            )
            .await;
            // the checkout's index is racy (files as new as it): backdate them and refresh it, so b.txt is stat-clean
            let then =
                std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
            for p in ["a.txt", "b.txt"] {
                let file = eitri::open_lock_async(&f.t.join(p), 0o600).await.unwrap();
                file.set_modified(then).unwrap();
            }
            git_out(b, &f.t, &["update-index", "-q", "--refresh"]);
            write_async(&f.t, &[("a.txt", "alpha-t\n")]).await;
            overlay::seed(&f.cx(Arc::new(GixDoor))).await.unwrap();
            let rows = f.rows().await;
            assert!(rows.contains_key("a.txt"), "{rows:?}");
            // b.txt is stat-clean and committed: its blob is the index's, certain
            assert!(!rows.contains_key("b.txt"), "{rows:?}");
            let raw = git_out(b, &f.t, &["hash-object", "--no-filters", "a.txt"]);
            assert_eq!(rows["a.txt"].as_deref(), Some(raw.as_str()));
            // b.txt edited back to the base's content, read through the gix door: uncertain, so a row
            write_async(&f.t, &[("b.txt", "beta-t\n")]).await;
            write_async(&f.t, &[("b.txt", "beta\n")]).await;
            overlay::recheck(&f.cx(Arc::new(GixDoor)), &["b.txt".to_string()])
                .await
                .unwrap();
            assert!(f.rows().await.contains_key("b.txt"));
            f.content_complete().await.unwrap();
        })
    })
    .unwrap();
}

/// Pattern D. A seed stopped after its first batch (its rows written, its final transaction not, one of them stale by
/// the time it resumes): on open the tree is `seeding`; the seed runs again and ends at the invariant.
#[test]
fn crash_mid_seed_reseeds() {
    saman::entry(|b2| {
        saman::block_on_current(async {
            let f = fixture(b2).await;
            write_async(&f.t, &[("b.txt", "beta-t\n"), ("c.txt", "gamma-t\n")]).await;
            // the first batch's rows as a seed wrote them: b.txt right, c.txt from an older edit
            overlay::recheck(
                &f.cx(Arc::new(GitCli)),
                &["b.txt".to_string(), "c.txt".to_string()],
            )
            .await
            .unwrap();
            assert_eq!(f.rows().await.len(), 2);
            write_async(&f.t, &[("c.txt", "gamma-t2\n")]).await;
            // a restart: the registry and the rows persist
            let Fixture {
                _dir,
                main,
                t,
                store,
                tree,
                config,
                repo,
                allow,
            } = f;
            let path = _dir.path().join("code.db");
            let store = Arc::into_inner(store).expect("the fixture holds the store's one handle");
            saman::join(
                b2,
                saman::spawn_thread("hrafn-test-shutdown", move |_b| store.shutdown()).unwrap(),
            )
            .unwrap();
            let store = Arc::new(crate::open_store_on(&path).await.unwrap());
            let f = Fixture {
                _dir,
                main,
                t,
                store,
                tree,
                config,
                repo,
                allow,
            };
            assert_eq!(f.stage().await, TreeStage::Seeding(hrafn::SeedWhy::New));
            overlay::seed(&f.cx(Arc::new(GitCli))).await.unwrap();
            assert_eq!(f.stage().await, TreeStage::Seeded);
            f.at_invariant().await.unwrap();
        })
    })
    .unwrap();
}

/// Pattern D. A deny-listed file and a `Config`-excluded file that differ in T get no row in any view; a plain file
/// that differs does.
#[test]
fn excluded_file_absent_in_every_view() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let f = Fixture::new(
                b,
                &[
                    ("ok.txt", "ok\n"),
                    ("deny.txt", "deny\n"),
                    ("skip/x.txt", "skip\n"),
                ],
                Config {
                    user: hrafn::rules::RuleSet {
                        ignore: vec!["skip/**".into()],
                        ..Default::default()
                    },
                    ..Config::default()
                },
                |_, p| p != "deny.txt",
            )
            .await;
            write_async(
                &f.t,
                &[
                    ("ok.txt", "ok-t\n"),
                    ("deny.txt", "deny-t\n"),
                    ("skip/x.txt", "skip-t\n"),
                    ("skip/new.txt", "new\n"),
                ],
            )
            .await;
            overlay::seed(&f.cx(Arc::new(GitCli))).await.unwrap();
            let rows = f.rows().await;
            assert_eq!(rows.keys().collect::<Vec<_>>(), ["ok.txt"], "{rows:?}");
            let base: Vec<String> = f
                .store
                .handle()
                .read(|c| {
                    let mut st = c.prepare("select path from file where tree = 0 order by path")?;
                    Ok(st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
                })
                .await
                .unwrap();
            assert_eq!(base, ["ok.txt"]);
            f.at_invariant().await.unwrap();
        })
    })
    .unwrap();
}

/// Pattern D. A link is never admitted, in any view, through either door (the CLI's `hash-object` would hash the
/// target's content, gix the target's name): the rule is decided from the entry's mode or `lstat` before any hash. A
/// file T turned into a link is a tombstone; a new link is no row; a committed link is no row.
#[test]
fn links_are_never_admitted_by_either_door() {
    saman::entry(|b| {
        saman::block_on_current(async {
            for (name, door) in [
                ("cli", Arc::new(GitCli) as Arc<dyn TreeGit + Send + Sync>),
                ("gix", Arc::new(GixDoor)),
            ] {
                let f = fixture(b).await;
                eitri::fs::symlink_async("a.txt", f.main.join("l1"))
                    .await
                    .unwrap();
                commit(b, &f.main, "a link");
                f.refresh_base(b).await;
                git_out(b, &f.t, &["merge", "-q", "--ff-only", "main"]);
                remove(b, &f.t, "b.txt");
                eitri::fs::symlink_async("a.txt", f.t.join("b.txt"))
                    .await
                    .unwrap();
                eitri::fs::symlink_async("c.txt", f.t.join("l2"))
                    .await
                    .unwrap();
                write_async(&f.t, &[("d.txt", "delta-t\n")]).await;
                overlay::seed(&f.cx(door)).await.unwrap();
                let rows = f.rows().await;
                assert_eq!(rows.get("b.txt"), Some(&None), "{name}: {rows:?}");
                assert!(!rows.contains_key("l1"), "{name}: {rows:?}");
                assert!(!rows.contains_key("l2"), "{name}: {rows:?}");
                assert!(rows.contains_key("d.txt"), "{name}: {rows:?}");
                f.at_invariant().await.unwrap();
            }
        })
    })
    .unwrap();
}

/// Pattern D. The base moves p to content a tree already stores: tier 1 neither reads p nor chunks it again (the
/// tree's chunk ids stay), and the tree's row, now equal to the base, goes.
#[test]
fn base_refresh_reuses_tree_content() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let f = fixture(b).await;
            write_async(&f.t, &[("b.txt", "beta-shared\n")]).await;
            overlay::seed(&f.cx(Arc::new(GitCli))).await.unwrap();
            let rows = f.rows().await;
            let Some(Some(blob)) = rows.get("b.txt").cloned() else {
                panic!("T's row of b.txt: {rows:?}");
            };
            let ids = chunk_ids(&f.store, "b.txt", &blob).await;
            assert!(!ids.is_empty());
            write_async(&f.main, &[("b.txt", "beta-shared\n")]).await;
            let listed = f.listed(&f.main).await;
            let main = f.main.clone();
            let reads = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let heard = std::sync::Arc::clone(&reads);
            refresh(
                &f.store,
                &listed,
                &hrafn::read_with(move |b, p| {
                    saman::lock(&heard).push(p.to_string());
                    eitri::fs::read(b, main.join(p))
                }),
                &[],
            )
            .await
            .unwrap();
            assert!(
                !saman::lock(&reads).contains(&"b.txt".to_string()),
                "{:?}",
                saman::lock(&reads)
            );
            assert_eq!(chunk_ids(&f.store, "b.txt", &blob).await, ids);
            assert!(f.rows().await.is_empty(), "{:?}", f.rows().await);
        })
    })
    .unwrap();
}

/// A door that rewrites PATH (once) at its first question about conversions or its first hash: the file changes after
/// the overlay's read. Owned (the overlay's git work runs on a blocking class); DONE is shared, so the test sees that the
/// rewrite ran.
struct Racing {
    inner: Arc<dyn TreeGit + Send + Sync>,
    file: PathBuf,
    text: &'static str,
    done: Arc<std::sync::atomic::AtomicBool>,
}

impl Racing {
    fn race(&self, b: &saman::Blocking) {
        if !self.done.swap(true, std::sync::atomic::Ordering::SeqCst) {
            eitri::replace_file(b, &self.file, self.text.as_bytes()).unwrap();
        }
    }
}

impl TreeGit for Racing {
    fn kind(&self) -> DoorKind {
        self.inner.kind()
    }
    fn head(&self, b: &saman::Blocking, root: &Path) -> std::io::Result<hrafn::Head> {
        self.inner.head(b, root)
    }
    fn tree_diff(
        &self,
        b2: &saman::Blocking,
        root: &Path,
        a: &str,
        b: &str,
    ) -> std::io::Result<Vec<hrafn::TreeChange>> {
        self.inner.tree_diff(b2, root, a, b)
    }
    fn stat_status(&self, b: &saman::Blocking, root: &Path) -> std::io::Result<hrafn::Status> {
        self.inner.stat_status(b, root)
    }
    fn ls_tree(
        &self,
        b: &saman::Blocking,
        root: &Path,
        commit: &str,
    ) -> std::io::Result<Vec<hrafn::TreeEntry>> {
        self.inner.ls_tree(b, root, commit)
    }
    fn blobs(
        &self,
        b: &saman::Blocking,
        root: &Path,
        paths: &[String],
    ) -> std::io::Result<Vec<hrafn::Blob>> {
        self.race(b);
        self.inner.blobs(b, root, paths)
    }
    fn filtered(
        &self,
        b: &saman::Blocking,
        root: &Path,
        paths: &[String],
    ) -> std::io::Result<Vec<String>> {
        self.race(b);
        self.inner.filtered(b, root, paths)
    }
    fn as_git(&self) -> &dyn hrafn::Git {
        self.inner.as_git()
    }
}

/// Pattern D. A file written after the overlay's read: the row's blob and its chunks are of the same bytes (the ones
/// read), never a blob of new bytes over chunks of old ones. The newer bytes are the next event's.
#[test]
fn row_blob_matches_the_bytes_chunked() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let f = fixture(b).await;
            write_async(&f.t, &[("b.txt", "beta-before\n")]).await;
            let before = git_out(b, &f.t, &["hash-object", "b.txt"]);
            let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let door = Racing {
                inner: Arc::new(GitCli),
                file: f.t.join("b.txt"),
                text: "beta-after\n",
                done: done.clone(),
            };
            overlay::seed(&f.cx(Arc::new(door))).await.unwrap();
            // the file was rewritten after the read: the race this row is about happened
            assert!(done.load(std::sync::atomic::Ordering::SeqCst));
            let rows = f.rows().await;
            let Some(Some(blob)) = rows.get("b.txt").cloned() else {
                panic!("T's row of b.txt: {rows:?}");
            };
            assert_eq!(blob, before, "the blob of the bytes that were read");
            let text: String = f
                .store
                .handle()
                .read(move |c| {
                    Ok(c.query_row(
                    "select group_concat(embed_text, '') from chunk where parse like ?1 || ':%'",
                    [blob],
                    |r| r.get(0),
                )?)
                })
                .await
                .unwrap();
            assert!(text.contains("beta-before"), "{text:?}");
            assert!(!text.contains("beta-after"), "{text:?}");
        })
    })
    .unwrap();
}

/// A door that renames FROM to TO (once) at its first question about conversions or its first hash: an editor's atomic
/// write finishing after the overlay probed the temporary name.
struct Renaming {
    inner: Arc<dyn TreeGit + Send + Sync>,
    from: PathBuf,
    to: PathBuf,
    done: std::sync::atomic::AtomicBool,
}

impl Renaming {
    fn rename(&self, b: &saman::Blocking) {
        if !self.done.swap(true, std::sync::atomic::Ordering::SeqCst) {
            // the rename's effect: the target has the bytes, the temporary name is gone
            let bytes = eitri::fs::read(b, &self.from).unwrap();
            eitri::replace_file(b, &self.to, &bytes).unwrap();
            eitri::fs::remove_file(b, &self.from).unwrap();
        }
    }
}

impl TreeGit for Renaming {
    fn kind(&self) -> DoorKind {
        self.inner.kind()
    }
    fn head(&self, b: &saman::Blocking, root: &Path) -> std::io::Result<hrafn::Head> {
        self.inner.head(b, root)
    }
    fn tree_diff(
        &self,
        b2: &saman::Blocking,
        root: &Path,
        a: &str,
        b: &str,
    ) -> std::io::Result<Vec<hrafn::TreeChange>> {
        self.inner.tree_diff(b2, root, a, b)
    }
    fn stat_status(&self, b: &saman::Blocking, root: &Path) -> std::io::Result<hrafn::Status> {
        self.inner.stat_status(b, root)
    }
    fn ls_tree(
        &self,
        b: &saman::Blocking,
        root: &Path,
        commit: &str,
    ) -> std::io::Result<Vec<hrafn::TreeEntry>> {
        self.inner.ls_tree(b, root, commit)
    }
    fn blobs(
        &self,
        b: &saman::Blocking,
        root: &Path,
        paths: &[String],
    ) -> std::io::Result<Vec<hrafn::Blob>> {
        self.rename(b);
        self.inner.blobs(b, root, paths)
    }
    fn filtered(
        &self,
        b: &saman::Blocking,
        root: &Path,
        paths: &[String],
    ) -> std::io::Result<Vec<String>> {
        self.rename(b);
        self.inner.filtered(b, root, paths)
    }
    fn as_git(&self) -> &dyn hrafn::Git {
        self.inner.as_git()
    }
}

/// Pattern D. A path that vanishes between the overlay's probe and its hash (an editor's `X.tmp.N` renamed to `X`) is a
/// gone path, not a failed batch: the re-check ends without an error, and the next re-check of the target writes its row
/// and drops the temporary name's.
#[test]
fn a_vanished_temporary_name_is_a_gone_path_not_a_failed_batch() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let f = fixture(b).await;
            write_async(&f.t, &[("x.tmp.1", "gamma-new\n")]).await;
            let door = Renaming {
                inner: Arc::new(GitCli),
                from: f.t.join("x.tmp.1"),
                to: f.t.join("x.txt"),
                done: false.into(),
            };
            let paths = ["x.tmp.1".to_string(), "x.txt".to_string()];
            let r = overlay::recheck(&f.cx(Arc::new(door)), &paths).await;
            assert!(r.is_ok(), "the vanished name fails no batch: {r:?}");
            overlay::recheck(&f.cx(Arc::new(GitCli)), &paths)
                .await
                .unwrap();
            let rows = f.rows().await;
            assert!(rows.get("x.txt").is_some_and(Option::is_some), "{rows:?}");
            assert!(!rows.contains_key("x.tmp.1"), "{rows:?}");
            f.at_invariant().await.unwrap();
        })
    })
    .unwrap();
}

/// A door that runs HOOK at its first question about HEAD (at each one when ONCE is false): after the seed read the
/// base's rows and before it writes its own (the one fixed point of the seed between them).
/// Owned (the overlay's git work runs on a blocking class): HOOK is given that class's token.
struct Between {
    inner: Arc<dyn TreeGit + Send + Sync>,
    hook: Box<dyn Fn(&saman::Blocking) + Send + Sync>,
    once: bool,
    done: std::sync::atomic::AtomicBool,
}

impl TreeGit for Between {
    fn kind(&self) -> DoorKind {
        self.inner.kind()
    }
    fn head(&self, b: &saman::Blocking, root: &Path) -> std::io::Result<hrafn::Head> {
        if !self.done.swap(true, std::sync::atomic::Ordering::SeqCst) || !self.once {
            (self.hook)(b);
        }
        self.inner.head(b, root)
    }
    fn tree_diff(
        &self,
        b2: &saman::Blocking,
        root: &Path,
        a: &str,
        b: &str,
    ) -> std::io::Result<Vec<hrafn::TreeChange>> {
        self.inner.tree_diff(b2, root, a, b)
    }
    fn stat_status(&self, b: &saman::Blocking, root: &Path) -> std::io::Result<hrafn::Status> {
        self.inner.stat_status(b, root)
    }
    fn ls_tree(
        &self,
        b: &saman::Blocking,
        root: &Path,
        commit: &str,
    ) -> std::io::Result<Vec<hrafn::TreeEntry>> {
        self.inner.ls_tree(b, root, commit)
    }
    fn blobs(
        &self,
        b: &saman::Blocking,
        root: &Path,
        paths: &[String],
    ) -> std::io::Result<Vec<hrafn::Blob>> {
        self.inner.blobs(b, root, paths)
    }
    fn filtered(
        &self,
        b: &saman::Blocking,
        root: &Path,
        paths: &[String],
    ) -> std::io::Result<Vec<String>> {
        self.inner.filtered(b, root, paths)
    }
    fn as_git(&self) -> &dyn hrafn::Git {
        self.inner.as_git()
    }
}

/// What moves the base, owned, so a hook can run it from the overlay's blocking thread: FILES written in main and
/// tier 1 over main's working tree, with the commit it was built from.
struct Mover {
    store: Arc<CodeStore>,
    main: PathBuf,
    config: Config,
    allow: fn(&saman::Blocking, &str) -> bool,
}

impl Mover {
    fn write_and_refresh(&self, b: &saman::Blocking, files: &[(&str, &str)]) {
        write(b, &self.main, files);
        let listed = list(b, &self.main, &GitCli, &self.config, &self.allow).unwrap();
        let main = self.main.clone();
        let head = git_out(b, &self.main, &["rev-parse", "HEAD"]);
        saman::apart(b, "overlay-refresh", async {
            refresh(
                &self.store,
                &listed,
                &hrafn::read_with(move |b, p| eitri::fs::read(b, main.join(p))),
                &[],
            )
            .await
            .unwrap();
            self.store
                .meta_set(hrafn::index::META_BUILT_FROM, &head)
                .await
                .unwrap();
        })
        .unwrap();
    }
}

/// Pattern D. The seeding race with a base save: the base moves a path (tier 1 writes its new blob) after the seed read the
/// base's rows and before the seed writes. The tree equals the base's old blob there, so it needs a row for that path: a
/// seed that wrote none leaves the tree seeing the base's new bytes as its own. The order is forced by the door (it
/// runs the base's write at the seed's first question about HEAD), not by time.
#[test]
fn a_base_save_between_the_seeds_read_and_write_leaves_the_tree_its_own_bytes() {
    saman::entry(|b2| {
        saman::block_on_current(async {
            let f = fixture(b2).await;
            let mover = f.mover();
            let door = Between {
                inner: Arc::new(GitCli),
                hook: Box::new(move |b| {
                    mover.write_and_refresh(b, &[("b.txt", "beta-moved-in-the-base\n")]);
                }),
                once: true,
                done: false.into(),
            };
            overlay::seed(&f.cx(Arc::new(door))).await.unwrap();
            let rows = f.rows().await;
            assert!(
                rows.get("b.txt").is_some_and(Option::is_some),
                "the tree keeps its own b.txt: {rows:?}"
            );
            f.at_invariant().await.unwrap();
        })
    })
    .unwrap();
}

/// A tree whose row of b.txt is stale: T differed from the base once, and equals it again.
async fn stale_row_fixture(b: &saman::Blocking) -> Fixture {
    let f = fixture(b).await;
    let base_bytes = eitri::fs::read_async(f.main.join("b.txt")).await.unwrap();
    write_async(&f.t, &[("b.txt", "beta-of-the-tree\n")]).await;
    overlay::seed(&f.cx(Arc::new(GitCli))).await.unwrap();
    assert!(f.rows().await.contains_key("b.txt"));
    eitri::replace_file_async(&f.t.join("b.txt"), &base_bytes)
        .await
        .unwrap();
    f
}

/// Pattern D. The tree equals the base's old b.txt and its stale row would be dropped as equal, but the base moves b.txt
/// between the diff's read and its write: the writer refuses the drop (the base is not the blob the diff read), and the
/// diff runs again, so the tree keeps a row naming the content it still has.
#[test]
fn a_base_moving_a_path_the_diff_found_equal_makes_the_diff_run_again() {
    saman::entry(|b2| {
        saman::block_on_current(async {
            let f = stale_row_fixture(b2).await;
            let mover = f.mover();
            let door = Between {
                inner: Arc::new(GitCli),
                hook: Box::new(move |b| {
                    mover.write_and_refresh(b, &[("b.txt", "beta-moved-in-the-base\n")]);
                }),
                once: true,
                done: false.into(),
            };
            overlay::rediff(&f.cx(Arc::new(door))).await.unwrap();
            f.at_invariant().await.unwrap();
        })
    })
    .unwrap();
}

/// Pattern D. A base that moves b.txt under every round of the diff never lets it finish: the seed stops at its own bound
/// (`overlay::BASE_ROUNDS` rounds, no more), fails, and the tree is `seeding` with the typed reason `BaseMoved`, so its
/// answers say why the base answers.
#[test]
fn a_base_that_never_rests_ends_the_seed_at_its_bound_with_a_reason() {
    saman::entry(|b2| {
        saman::block_on_current(async {
            let f = stale_row_fixture(b2).await;
            let rounds = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let first =
                String::from_utf8(eitri::fs::read_async(f.t.join("b.txt")).await.unwrap()).unwrap();
            // in round R the base moves from what the diff read (the content of round R - 1) to the content of round R, and the
            // tree's file keeps the content the diff read: each round finds the path equal and finds it moved at the write
            let content = move |r: usize| match r {
                0 => first.clone(),
                r => format!("beta-moved-{r}\n"),
            };
            let (mover, tree_file, counted) = (f.mover(), f.t.join("b.txt"), rounds.clone());
            let door = Between {
                inner: Arc::new(GitCli),
                hook: Box::new(move |b| {
                    let r = counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                    // a seed with no bound would never end: the test fails at the first round past it
                    assert!(r <= overlay::BASE_ROUNDS, "round {r} is past the bound");
                    eitri::replace_file(b, &tree_file, content(r - 1).as_bytes()).unwrap();
                    mover.write_and_refresh(b, &[("b.txt", content(r).as_str())]);
                }),
                once: false,
                done: false.into(),
            };
            let r = overlay::seed(&f.cx(Arc::new(door))).await;
            assert!(r.is_err(), "the seed gives up: {r:?}");
            assert_eq!(
                rounds.load(std::sync::atomic::Ordering::SeqCst),
                overlay::BASE_ROUNDS
            );
            let rows = f.store.trees().await.unwrap();
            let stage = rows.iter().find(|r| r.id == f.tree).unwrap().stage;
            assert_eq!(stage, TreeStage::Seeding(hrafn::SeedWhy::BaseMoved));
        })
    })
    .unwrap();
}

/// Pattern D. The view stamp: a seed and a re-diff store the commit HEAD named and the status of the tree's index file
/// as they were when the diff began, so a query that reads them again knows whether the rows are the tree's.
#[test]
fn a_seed_and_a_rediff_store_the_view_stamp() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let f = fixture(b).await;
            write_async(&f.t, &[("b.txt", "beta-one\n")]).await;
            overlay::seed(&f.cx(Arc::new(GitCli))).await.unwrap();
            async fn row(f: &Fixture) -> hrafn::TreeRow {
                let all = f.store.trees().await.unwrap();
                all.into_iter().find(|r| r.id == f.tree).unwrap()
            }
            let stamp = stamp_of(&f.t).await;
            let r = row(&f).await;
            assert_eq!(r.head, stamp.head, "the commit");
            assert!(stamp.index.is_some(), "a checkout has an index file");
            assert_eq!(r.index_stat, stamp.index, "the index's status");
            write_async(&f.t, &[("c.txt", "gamma\n")]).await;
            commit(b, &f.t, "two");
            let moved = stamp_of(&f.t).await;
            assert_ne!(moved, stamp, "a commit moves the stamp");
            overlay::rediff(&f.cx(Arc::new(GitCli))).await.unwrap();
            let r = row(&f).await;
            assert_eq!((r.head, r.index_stat), (moved.head, moved.index));
        })
    })
    .unwrap();
}

/// Pattern D. A tree registered before the base's first rows exist (a failed or locked base pass) follows the base as it
/// is built: it is still `seeding` (so the view answers from the base), it holds a tombstone for each file it has not
/// decided yet, and its seed ends at the invariant, with the tombstones of the files it has gone.
#[test]
fn a_tree_registered_before_the_base_has_its_rows_ends_its_seed_at_the_invariant() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let f = Fixture::new_early(b, FILES, Config::default(), ALLOW_ALL).await;
            write_async(&f.t, &[("b.txt", "beta-t\n")]).await;
            remove(b, &f.t, "d.txt");
            assert_eq!(f.stage().await, TreeStage::Seeding(hrafn::SeedWhy::New));
            let rows = f.rows().await;
            assert_eq!(rows.len(), 4, "a tombstone for each base file: {rows:?}");
            assert!(rows.values().all(Option::is_none), "{rows:?}");
            overlay::seed(&f.cx(Arc::new(GitCli))).await.unwrap();
            assert_eq!(f.stage().await, TreeStage::Seeded);
            f.at_invariant().await.unwrap();
            let rows = f.rows().await;
            assert!(rows["b.txt"].is_some(), "the tree's own b.txt: {rows:?}");
            assert_eq!(rows["d.txt"], None, "d.txt is gone from the tree: {rows:?}");
            assert_eq!(rows.len(), 2, "{rows:?}");
        })
    })
    .unwrap();
}

// ---- the index's merges after overlay writes: no answer changes (the owner runs `maintain` after an overlay job) ----

/// The paths that hold PATTERN in VIEW (its checkout ROOT), through the index and no other way, sorted.
async fn hits_in(f: &Fixture, view: hrafn::View, root: &Path, pattern: &str) -> Vec<String> {
    use hrafn::exact::{ExactQuery, need};
    let query = ExactQuery {
        pattern: pattern.into(),
        ..ExactQuery::default()
    };
    let n = f.store.snapshot_planned(view, need(&query)).await.unwrap();
    let a = crate::scan_on(&n.snap, root, ALLOW_ALL, &query, n.narrow.as_ref())
        .await
        .unwrap();
    let mut paths: Vec<String> = a.hits.iter().map(|h| h.path.clone()).collect();
    paths.sort();
    paths
}

/// Live segments of size tier 0.
async fn live_tier_0(f: &Fixture) -> usize {
    use hrafn::ngram::merge::SegState;
    f.store
        .ngram_segments()
        .await
        .unwrap()
        .iter()
        .filter(|s| s.state == SegState::Live && s.level == 0)
        .count()
}

/// T seeded, then NINE new files `o0.txt`… each written by its own re-check: with the base's segment, ten live tier-0
/// segments (an overlay write adds one segment and merges nothing).
async fn nine_overlay_writes(f: &Fixture) {
    overlay::seed(&f.cx(Arc::new(GitCli))).await.unwrap();
    crate::settle(&f.store).await;
    for i in 0..9 {
        let name = format!("o{i}.txt");
        write_async(
            &f.t,
            &[(
                &name,
                &format!("overlay file {i} word{i} with a few more words to make grams\n"),
            )],
        )
        .await;
        overlay::recheck(&f.cx(Arc::new(GitCli)), &[name])
            .await
            .unwrap();
        crate::settle(&f.store).await;
    }
    assert!(live_tier_0(f).await >= 9, "a write merges nothing");
}

/// Steps of the merge until it has begun and written one chunk (a small chunk, so the merge takes many steps).
async fn begun(f: &Fixture) {
    use hrafn::ngram::merge::{MergeStep, step};
    f.store.set_merge_chunk(16);
    assert_eq!(step(&f.store).await.unwrap(), MergeStep::Began);
    assert_eq!(step(&f.store).await.unwrap(), MergeStep::Chunk);
}

/// Steps to idle; the steps are returned.
async fn to_idle(f: &Fixture) -> Vec<hrafn::ngram::merge::MergeStep> {
    use hrafn::ngram::merge::{MergeStep, step};
    let mut out = Vec::new();
    for _ in 0..2000 {
        let s = step(&f.store).await.unwrap();
        out.push(s);
        if s == MergeStep::Idle {
            return out;
        }
    }
    panic!("the merge does not end: {out:?}");
}

/// Pattern D. A merge that the overlay's writes made due changes no answer, step by step: between the steps the tree's
/// queries return the hits they returned before the merge, and no epoch moves.
#[test]
fn a_query_between_the_steps_of_a_merge_the_overlay_made_due_has_the_same_hits() {
    saman::entry(|b| {
        saman::block_on_current(async {
            use hrafn::ngram::merge::{MergeStep, step};
            let f = fixture(b).await;
            nine_overlay_writes(&f).await;
            let view = hrafn::View::Tree(f.tree);
            let asked = ["word0", "word4", "word8", "alpha"];
            let mut before = Vec::new();
            for w in asked {
                before.push(hits_in(&f, view, &f.t, w).await);
            }
            assert_eq!(before[0], ["o0.txt"], "{before:?}");
            assert_eq!(before[3], ["a.txt"], "{before:?}");
            let epoch = f.store.epoch().await.unwrap();
            f.store.set_merge_chunk(16);
            let mut steps = Vec::new();
            for _ in 0..2000 {
                let s = step(&f.store).await.unwrap();
                steps.push(s);
                for (w, want) in asked.iter().zip(&before) {
                    assert_eq!(
                        &hits_in(&f, view, &f.t, w).await,
                        want,
                        "{w} after {steps:?}"
                    );
                }
                if s == MergeStep::Idle {
                    break;
                }
            }
            assert!(steps.contains(&MergeStep::Began), "{steps:?}");
            assert!(steps.contains(&MergeStep::Swapped), "{steps:?}");
            assert_eq!(
                f.store.epoch().await.unwrap(),
                epoch,
                "a merge moves no epoch"
            );
            assert!(live_tier_0(&f).await < 8);
        })
    })
    .unwrap();
}

/// Pattern D. A blob a worktree removes and writes again while a merge runs is found by exact search after the merge: the
/// merge deleted the dead blob's row with the ids it dropped, so the second write is indexed afresh (or read as a blob
/// the index does not hold), never lost.
#[test]
fn a_blob_a_worktree_removes_and_writes_again_during_a_merge_is_found_after_it() {
    saman::entry(|b| {
        saman::block_on_current(async {
            use hrafn::ngram::merge::{MergeStep, step};
            let f = fixture(b).await;
            nine_overlay_writes(&f).await;
            let view = hrafn::View::Tree(f.tree);
            let original = eitri::fs::read_async(f.t.join("o0.txt")).await.unwrap();
            begun(&f).await;
            remove(b, &f.t, "o0.txt");
            overlay::recheck(&f.cx(Arc::new(GitCli)), &["o0.txt".to_string()])
                .await
                .unwrap();
            assert!(hits_in(&f, view, &f.t, "word0").await.is_empty());
            // the merge goes on over the dead blob: its row goes with the ids the merge leaves out
            for _ in 0..3 {
                step(&f.store).await.unwrap();
            }
            write_async(&f.t, &[("o0.txt", std::str::from_utf8(&original).unwrap())]).await;
            overlay::recheck(&f.cx(Arc::new(GitCli)), &["o0.txt".to_string()])
                .await
                .unwrap();
            let steps = to_idle(&f).await;
            assert!(steps.contains(&MergeStep::Swapped), "{steps:?}");
            assert_eq!(hits_in(&f, view, &f.t, "word0").await, ["o0.txt"]);
            assert_eq!(hits_in(&f, view, &f.t, "word5").await, ["o5.txt"]);
        })
    })
    .unwrap();
}

/// Pattern D. The same in the base: a file of the main checkout removed and written again while a merge runs is found
/// after it.
#[test]
fn a_blob_the_base_removes_and_writes_again_during_a_merge_is_found_after_it() {
    saman::entry(|b| {
        saman::block_on_current(async {
            use hrafn::ngram::merge::MergeStep;
            let f = fixture(b).await;
            for i in 0..9 {
                write_async(
                    &f.main,
                    &[(
                        &format!("g{i}.txt"),
                        &format!("base file {i} word{i} with a few more words to make grams\n"),
                    )],
                )
                .await;
                f.refresh_base(b).await;
                crate::settle(&f.store).await;
            }
            let original = eitri::fs::read_async(f.main.join("g0.txt")).await.unwrap();
            begun(&f).await;
            remove(b, &f.main, "g0.txt");
            f.refresh_base(b).await;
            assert!(
                hits_in(&f, hrafn::View::Base, &f.main, "word0")
                    .await
                    .is_empty()
            );
            for _ in 0..3 {
                hrafn::ngram::merge::step(&f.store).await.unwrap();
            }
            write_async(
                &f.main,
                &[("g0.txt", std::str::from_utf8(&original).unwrap())],
            )
            .await;
            f.refresh_base(b).await;
            let steps = to_idle(&f).await;
            assert!(steps.contains(&MergeStep::Swapped), "{steps:?}");
            assert_eq!(
                hits_in(&f, hrafn::View::Base, &f.main, "word0").await,
                ["g0.txt"]
            );
            assert_eq!(
                hits_in(&f, hrafn::View::Base, &f.main, "word7").await,
                ["g7.txt"]
            );
        })
    })
    .unwrap();
}
