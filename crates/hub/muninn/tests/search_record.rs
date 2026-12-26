//! The record of each tree: an answer that names no lag is of the files as they are. The rows force the orders in which a
//! save can come at the start of a watch, during a listing, or when one proof is late, and a property test draws them.
//!
//! The project, its store and its passes are the real ones. What stands in is the watcher ([`Double`]): it keeps the
//! kernel's order (each event before a later cookie), and the test says what it loses.
//!
//! test-pattern: gated (B) for time: the hub's virtual clock, which no row moves unless it says so; handshake (C) for the
//! orders (a hold in the double or in the project). A wait bounds a failure only, on real time (`real_bound`).
#![cfg(feature = "test-hooks")]

use eykt::clock;
use hrafn::WatchEvent;
use muninn::search::project::{Project, ProjectSpec, ViewOf};
use norn::deny::SharedDeny;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tempfile::TempDir;

/// The longest a wait may take before the row fails (real time: it bounds a failure only).
const BOUND: Duration = Duration::from_secs(30);
const MAIN: &str = hrafn::MAIN_TREE;

/// F on the virtual clock, on the hub's runtime (two workers and the clock's park hooks), one F at a time.
fn on_hub_runtime<F: std::future::Future>(f: F) -> F::Output {
    static RT: OnceLock<saman::Executor> = OnceLock::new();
    static ONE: Mutex<()> = Mutex::new(());
    let _one = saman::lock(&ONE);
    clock::install_virtual();
    RT.get_or_init(|| {
        saman::Executor::tuned(2, |b| {
            b.on_thread_park(clock::worker_parks)
                .on_thread_unpark(clock::worker_unparks);
        })
        .unwrap()
    })
    .drive(f)
}

/// F, or the row fails once BOUND of real time has passed (the virtual clock does not move by itself).
async fn real_bound<F: std::future::Future>(what: &str, f: F) -> F::Output {
    let mut f = std::pin::pin!(f);
    let mut s = std::pin::pin!(stund::real::sleep(BOUND));
    let got = std::future::poll_fn(|cx| {
        if let std::task::Poll::Ready(v) = f.as_mut().poll(cx) {
            return std::task::Poll::Ready(Some(v));
        }
        if s.as_mut().poll(cx).is_ready() {
            return std::task::Poll::Ready(None);
        }
        std::task::Poll::Pending
    })
    .await;
    got.unwrap_or_else(|| panic!("never: {what}"))
}

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) {
    let st = stofn::proc::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .status(b)
        .unwrap();
    assert!(st.success(), "git {args:?}");
}

// ---- the watcher's double ----

/// A step of the double that waits for the test: it says that it is there, and goes on when the test says so.
struct Hold {
    there: Sender<()>,
    go: Receiver<()>,
}

/// A watcher with the kernel's order: what the test does to a file is an event in `kernel`, and a cookie comes back after
/// every event that was there before it.
struct Double {
    rx: Mutex<Option<Receiver<WatchEvent>>>,
    tx: Sender<WatchEvent>,
    ids: AtomicU64,
    /// The trees it watches.
    served: Mutex<BTreeSet<String>>,
    /// The events that happened and that nobody was told of yet.
    kernel: Mutex<Vec<WatchEvent>>,
    /// The trees that it can give no proof for now.
    late: Mutex<BTreeSet<String>>,
    /// The next join of a tree waits here before it watches anything.
    hold: Mutex<Option<Hold>>,
    /// Who hears of the next proof asked of the main checkout.
    asked: Mutex<Option<Sender<()>>>,
}

impl Double {
    fn new() -> Arc<Double> {
        let (tx, rx) = channel();
        Arc::new(Double {
            rx: Mutex::new(Some(rx)),
            tx,
            ids: 0.into(),
            served: Mutex::default(),
            kernel: Mutex::default(),
            late: Mutex::default(),
            hold: Mutex::default(),
            asked: Mutex::default(),
        })
    }

    /// EV happened. A tree that is not watched has no events.
    fn happened(&self, ev: WatchEvent) {
        let tree = match &ev {
            WatchEvent::File { tree, .. } | WatchEvent::Git { tree } => tree,
            other => panic!("the row does not send {other:?} this way"),
        };
        if saman::lock(&self.served).contains(tree) {
            saman::lock(&self.kernel).push(ev);
        }
    }

    /// Every event that happened is told.
    fn tell(&self) {
        for ev in saman::lock(&self.kernel).drain(..) {
            self.tx.send(ev).unwrap();
        }
    }

    /// The kernel's queue ran over: its events are gone.
    fn overflow(&self) {
        saman::lock(&self.kernel).clear();
        self.tx.send(WatchEvent::Overflow).unwrap();
    }

    /// The tree KEY's watches are gone, with the events of it that nobody was told of.
    fn lose(&self, key: &str) {
        self.tell();
        saman::lock(&self.served).remove(key);
        self.tx
            .send(WatchEvent::Lost {
                tree: key.into(),
                why: "the row".into(),
            })
            .unwrap();
    }

    /// Whether the watcher can prove the events of KEY.
    fn proves(&self, key: &str, proves: bool) {
        let mut late = saman::lock(&self.late);
        if proves {
            late.remove(key);
        } else {
            late.insert(key.into());
        }
    }

    /// Told when a query next asks for a proof of the main checkout.
    fn main_asked(&self) -> Receiver<()> {
        let (tx, rx) = channel();
        *saman::lock(&self.asked) = Some(tx);
        rx
    }

    /// The next join waits: until it is there (the first), and the word to go on (the second).
    fn hold_join(&self) -> (Receiver<()>, Sender<()>) {
        let (there, came) = channel();
        let (let_go, go) = channel();
        *saman::lock(&self.hold) = Some(Hold { there, go });
        (came, let_go)
    }
}

impl hrafn::Watch for Double {
    fn events(&self) -> Receiver<WatchEvent> {
        saman::lock(&self.rx).take().unwrap_or_else(|| channel().1)
    }

    fn add_tree(&self, b: &saman::Blocking, spec: hrafn::TreeSpec) -> Result<(), hrafn::AddError> {
        let hold = saman::lock(&self.hold).take();
        if let Some(h) = hold {
            h.there.send(()).unwrap();
            saman::recv(b, &h.go).unwrap();
        }
        saman::lock(&self.served).insert(spec.key);
        Ok(())
    }

    fn remove_tree(&self, key: &str) {
        saman::lock(&self.served).remove(key);
    }

    fn cookie(&self, _b: &saman::Blocking, key: &str) -> Option<u64> {
        if key == MAIN
            && let Some(asked) = saman::lock(&self.asked).take()
        {
            asked.send(()).unwrap();
        }
        if !saman::lock(&self.served).contains(key) || saman::lock(&self.late).contains(key) {
            return None;
        }
        self.tell();
        let id = self.ids.fetch_add(1, Ordering::SeqCst);
        self.tx
            .send(WatchEvent::Cookie {
                tree: key.into(),
                id,
            })
            .ok()?;
        Some(id)
    }
}

// ---- the project ----

/// A project of three files with one linked worktree beside it, and its watcher.
struct Fx {
    home: TempDir,
    state: TempDir,
    root: PathBuf,
    tree: PathBuf,
    p: Option<Arc<Project>>,
    w: Arc<Double>,
}

impl Fx {
    /// The project, its base built, watched when WATCHED.
    async fn new(b: &saman::Blocking, watched: bool) -> Fx {
        let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let root = home.path().join("src/p");
        eitri::fs::create_dir_all(b, root.join("core")).unwrap();
        git(b, &root, &["init", "-q", "-b", "main"]);
        for n in 0..3 {
            write(b, &root, &format!("core/f{n}.el"), "first");
        }
        git(b, &root, &["add", "-A"]);
        git(b, &root, &["commit", "-q", "-m", "three files"]);
        let tree = home.path().join("src/tree");
        let named = tree.to_str().unwrap();
        git(b, &root, &["worktree", "add", "-q", "-b", "w", named]);
        let mut fx = Fx {
            home,
            state,
            root,
            tree,
            p: None,
            w: Double::new(),
        };
        fx.open(b).await;
        fx.p().refresh_now().await.unwrap();
        if watched {
            fx.watch(b);
        }
        fx
    }

    fn p(&self) -> &Arc<Project> {
        self.p.as_ref().expect("the project is open")
    }

    async fn open(&mut self, b: &saman::Blocking) {
        let deny = SharedDeny::load(b, self.home.path(), &self.home.path().join(".config/drgnx"));
        let p = Project::open(ProjectSpec {
            door: Arc::new(norn::project::Door::in_dir(b, self.state.path())),
            root: self.root.clone(),
            caches: muninn::search::caches::Caches::new(self.state.path()),
            state: self.state.path().to_path_buf(),
            deny,
            parsers: muninn::parse_worker::test_parsers(b),
            config: hrafn::Config::default(),
            embedders: Vec::new(),
            power_root: PathBuf::from("/nonexistent"),
            base: None,
            test_permits: Some(Arc::new(tokio::sync::Semaphore::new(0))),
            test_pressure: Some(urdr::pressure::Limits::never_moved()),
        })
        .await
        .unwrap();
        // these tests judge a complete answer: a query waits for the passes and checks that it starts
        p.set_gate_wait(BOUND);
        self.p = Some(Arc::new(p));
    }

    /// The hub ends as a killed one: nothing of the project runs on.
    async fn close(&mut self) {
        if let Some(p) = self.p.take() {
            p.close().await;
        }
    }

    /// The project gets a new watcher, and the main checkout joins it.
    fn watch(&mut self, b: &saman::Blocking) {
        self.w = Double::new();
        let w2 = self.w.clone();
        let w = Arc::new(hrafn::ProjectWatch::new(move || {
            Ok(w2.clone() as Arc<dyn hrafn::Watch>)
        }));
        w.add_tree(b, hrafn::TreeSpec::main(&self.root)).unwrap();
        self.p().watch(b, w);
    }

    async fn ask(&self, root: &Path) -> ViewOf {
        real_bound("the query answers", self.p().view_for(root, false))
            .await
            .unwrap()
    }

    /// The first answers of both checkouts, exact; the worktree's key.
    async fn settled(&self) -> String {
        let v = self.ask(&self.root).await;
        assert!(v.fresh.exact(), "{:?}", v.fresh);
        let v = self.ask(&self.tree).await;
        assert!(v.fresh.exact(), "{:?}", v.fresh);
        v.worktree.expect("a linked worktree has a key")
    }

    /// What the view V says of the files: each path and its blob.
    async fn says(&self, v: &ViewOf) -> BTreeMap<String, String> {
        let tree = v.view.tree();
        let rows: Vec<(String, i64, Option<String>)> = self
            .p()
            .store()
            .handle()
            .read(move |c| {
                let mut st = c.prepare(
                    "select path, tree, blob from file where tree in (0, ?1) order by tree",
                )?;
                Ok(st
                    .query_map([tree], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<Result<_, _>>()?)
            })
            .await
            .unwrap();
        let mut out = BTreeMap::new();
        for (path, _, blob) in rows {
            match blob {
                Some(blob) => out.insert(path, blob),
                None => out.remove(&path),
            };
        }
        out
    }

    /// Whether the answer V is of the files as they are now, or says that it lags.
    async fn holds(&self, b: &saman::Blocking, root: &Path, v: &ViewOf, when: &str) {
        if v.fresh.exact() {
            assert_eq!(self.says(v).await, on_disk(b, root), "{when}");
        }
    }

    /// The answer about ROOT is exact, and it is of the files as they are now.
    async fn is_right(&self, b: &saman::Blocking, root: &Path, when: &str) {
        let v = self.ask(root).await;
        assert!(v.fresh.exact(), "{when}: {:?}", v.fresh);
        assert_eq!(self.says(&v).await, on_disk(b, root), "{when}");
    }
}

/// REL of the checkout at ROOT with a text of its own, TAG.
fn write(b: &saman::Blocking, root: &Path, rel: &str, tag: &str) {
    let text = format!(";;; {rel}\n(defun of-{tag} () \"The text {tag}.\" 1)\n");
    eitri::fs::write(b, root.join(rel), text).unwrap();
}

fn saved(tree: &str, rel: &str) -> WatchEvent {
    WatchEvent::File {
        tree: tree.into(),
        rel: rel.into(),
    }
}

/// The oracle: each file of the checkout at ROOT and its blob, by git and from the disk.
fn on_disk(b: &saman::Blocking, root: &Path) -> BTreeMap<String, String> {
    let out = |args: &[&str]| {
        let out = stofn::proc::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output(b)
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let named = out(&["ls-files", "--cached", "--others", "--exclude-standard"]);
    let paths: Vec<&str> = named
        .lines()
        .filter(|p| eitri::fs::present(b, root.join(p)))
        .collect();
    if paths.is_empty() {
        return BTreeMap::new();
    }
    let blobs = out(&[&["hash-object", "--"], paths.as_slice()].concat());
    paths
        .into_iter()
        .map(str::to_string)
        .zip(blobs.lines().map(str::to_string))
        .collect()
}

// ---- the start of a watch ----

/// An edit between the open and the join of the watch is in no event, and it is in the first answer: a proof counts only
/// when a listing began after the watch did (the open listed first, and the answer said that it is exact).
#[test]
fn an_edit_between_the_open_and_the_watch_is_in_the_first_answer() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let mut fx = Fx::new(b, false).await;
            fx.close().await;
            fx.open(b).await;
            write(b, &fx.root, "core/f0.el", "between");
            fx.watch(b);
            fx.is_right(b, &fx.root, "the first answer").await;
        })
    })
    .unwrap()
}

/// A save while a worktree joins the watch, after the seed of another query has read the file, is not lost: no event tells of
/// it, so the seed is too old for the watch.
///
/// The first query is one that waits for the join: the store's writer is held until that query has found no row of the tree
/// (it asks the main checkout for its proof only after that look). A query that finds the row does not wait, can answer
/// before the save, and is right to.
#[test]
fn a_save_while_a_worktree_joins_the_watch_is_not_lost() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let fx = Arc::new(Fx::new(b, true).await);
            let (came, let_go) = fx.w.hold_join();
            let asked = fx.w.main_asked();
            let (write_on, held) = channel::<()>();
            fx.p()
                .store()
                .handle()
                .post(move |_| {
                    // a sender that is gone lets the writer go too
                    drop(held.recv());
                    Ok(())
                })
                .unwrap();
            // the first query waits for the watch of the worktree
            let joins = {
                let fx = fx.clone();
                clock::spawn("test:joins", async move { fx.ask(&fx.tree).await })
            };
            clock::blocking(move |b| saman::recv(b, &asked).unwrap())
                .await
                .unwrap();
            write_on.send(()).unwrap();
            clock::blocking(move |b| saman::recv(b, &came).unwrap())
                .await
                .unwrap();
            // the second one seeds the tree meanwhile, and waits for that
            fx.ask(&fx.tree).await;
            write(b, &fx.tree, "core/f1.el", "meanwhile");
            let_go.send(()).unwrap();
            let v = real_bound("the first query answers", joins).await.unwrap();
            assert!(
                v.fresh.exact(),
                "the query that waited for the watch: {:?}",
                v.fresh
            );
            fx.holds(b, &fx.tree, &v, "the query that waited for the watch")
                .await;
            fx.is_right(b, &fx.tree, "the next one").await;
        })
    })
    .unwrap()
}

/// The main checkout that lost its watch is right at the next answer, and that query asks for the watch again (it ran
/// unwatched until the project opened again).
#[test]
fn a_main_checkout_that_lost_its_watch_gets_it_back() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let fx = Fx::new(b, true).await;
            fx.settled().await;
            let mut arrivals = fx.p().arrivals();
            fx.w.lose(MAIN);
            real_bound("the loss arrives", arrivals.changed())
                .await
                .unwrap();
            // no event tells of it
            write(b, &fx.root, "core/f0.el", "unwatched");
            fx.is_right(b, &fx.root, "the answer after the loss").await;
            assert!(saman::lock(&fx.w.served).contains(MAIN), "watched again");
        })
    })
    .unwrap()
}

// ---- the proofs and the step ----

/// The proof of the main checkout is late and the worktree's comes back. The worktree's proof says that its save is in the
/// project's queue, not that it is written: the answer has the save or a lag (nobody took the queue after that proof).
#[test]
fn a_worktrees_proof_is_followed_by_a_take_when_the_main_checkouts_is_late() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let fx = Fx::new(b, true).await;
            let key = fx.settled().await;
            fx.w.proves(MAIN, false);
            write(b, &fx.tree, "core/f1.el", "queued");
            fx.w.happened(saved(&key, "core/f1.el"));
            let v = fx.ask(&fx.tree).await;
            fx.holds(b, &fx.tree, &v, "the answer after one proof")
                .await;
            fx.is_right(b, &fx.tree, "the next one").await;
        })
    })
    .unwrap()
}

/// A query's listing waits for its turn, and a save that comes meanwhile is newer than it: its pass does not write the old
/// text over the save's row (it read the newest save when it began to write, as if its listing were newer).
#[test]
fn a_listing_that_waited_for_its_turn_does_not_undo_a_save() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let fx = Arc::new(Fx::new(b, true).await);
            // the worktree keeps the old text in the store when the main checkout's file moves on
            fx.settled().await;
            // a query with no proof lists, and the row holds it before its turn. A new file makes its pass necessary
            let hold = fx.p().hold_listing();
            fx.w.proves(MAIN, false);
            write(b, &fx.root, "core/new.el", "new");
            let asked = {
                let fx = fx.clone();
                clock::spawn("test:query", async move { fx.ask(&fx.root).await })
            };
            real_bound("the query has listed", hold.reached(1)).await;
            // the save, written by the step meanwhile
            write(b, &fx.root, "core/f0.el", "the-save");
            let mut arrivals = fx.p().arrivals();
            fx.w.happened(saved(MAIN, "core/f0.el"));
            fx.w.tell();
            real_bound("the save arrives", arrivals.changed())
                .await
                .unwrap();
            // the step writes it; it has not been quiet for its period, so no pass of its own starts
            fx.p().run_due().await.unwrap();
            hold.let_go();
            let v = real_bound("the query answers", asked).await.unwrap();
            assert!(
                fx.says(&v).await["core/f0.el"] == on_disk(b, &fx.root)["core/f0.el"],
                "the save's row is the save's"
            );
            fx.holds(b, &fx.root, &v, "the query that listed").await;
            fx.is_right(b, &fx.root, "the next one").await;
        })
    })
    .unwrap()
}

// ---- the files that cannot be read ----

/// A file that is there and cannot be read keeps its row, and it is a lag of its own checkout's answers with its path, with a
/// watcher and with none. No event tells that it can be read again: the next answer finds it.
#[test]
fn a_file_that_cannot_be_read_is_a_lag_until_it_can() {
    use std::os::unix::fs::PermissionsExt;
    saman::entry(|b| {
        on_hub_runtime(async {
            let mode = |path: &Path, bits| {
                eitri::fs::set_permissions(b, path, std::fs::Permissions::from_mode(bits)).unwrap()
            };
            for watched in [true, false] {
                let fx = Fx::new(b, watched).await;
                fx.settled().await;
                for (root, other, key) in [
                    (&fx.root, &fx.tree, MAIN.to_string()),
                    (&fx.tree, &fx.root, fx.settled().await),
                ] {
                    let file = root.join("core/f1.el");
                    write(b, root, "core/f1.el", "its-own");
                    fx.w.happened(saved(&key, "core/f1.el"));
                    fx.is_right(b, root, "before").await;
                    let rows = fx.says(&fx.ask(root).await).await;
                    mode(&file, 0o000);
                    if eitri::fs::read(b, &file).is_ok() {
                        tracing::warn!("this process reads every file: the row is skipped");
                        return;
                    }
                    fx.w.happened(saved(&key, "core/f1.el"));
                    // once by the event, and once more by a listing: neither takes the row away
                    for _ in 0..2 {
                        let v = fx.ask(root).await;
                        let lag = hrafn::Lagging {
                            why: hrafn::LagWhy::Unreadable,
                            files: vec!["core/f1.el".into()],
                            more: 0,
                        };
                        assert_eq!(v.fresh.lags, [lag], "watched: {watched}, {key}");
                        assert_eq!(fx.says(&v).await, rows, "watched: {watched}, {key}");
                        let v = fx.ask(other).await;
                        assert!(v.fresh.exact(), "the other checkout: {:?}", v.fresh);
                        if key == MAIN {
                            fx.p().refresh_now().await.unwrap();
                        }
                    }
                    mode(&file, 0o644);
                    fx.is_right(b, root, "it can be read again").await;
                }
            }
        })
    })
    .unwrap()
}

/// Many files that cannot be read do not make each query slow: it looks at the first ones, names them and counts all. One
/// past the bound that can be read again stays a lag, and one within it brings the listing that finds both.
#[test]
fn a_query_looks_at_a_bounded_number_of_the_files_that_cannot_be_read() {
    use std::os::unix::fs::PermissionsExt;
    saman::entry(|b| {
        on_hub_runtime(async {
            let fx = Fx::new(b, true).await;
            let all = hrafn::unread::LOOKED + 2;
            let names: Vec<String> = (0..all).map(|i| format!("core/g{i:03}.el")).collect();
            for n in &names {
                write(b, &fx.root, n, "closed-later");
            }
            fx.p().refresh_now().await.unwrap();
            fx.is_right(b, &fx.root, "before").await;
            let mode = |n: &str, bits| {
                let to = std::fs::Permissions::from_mode(bits);
                eitri::fs::set_permissions(b, fx.root.join(n), to).unwrap()
            };
            for n in &names {
                mode(n, 0o000);
            }
            if eitri::fs::read(b, fx.root.join(&names[0])).is_ok() {
                tracing::warn!("this process reads every file: the row is skipped");
                return;
            }
            fx.p().refresh_now().await.unwrap();
            let lag = async || {
                let v = fx.ask(&fx.root).await;
                match v.fresh.lags.as_slice() {
                    [l] if l.why == hrafn::LagWhy::Unreadable => l.files.len() + l.more as usize,
                    other => panic!("one lag, of the files that cannot be read: {other:?}"),
                }
            };
            assert_eq!(lag().await, all);
            mode(&names[all - 1], 0o644);
            assert_eq!(lag().await, all, "past the bound: not looked at");
            mode(&names[0], 0o644);
            assert_eq!(lag().await, all - 2, "the listing found both");
        })
    })
    .unwrap()
}

// ---- the driver's own listings ----

/// Queries on a project with no watcher list for themselves, and leave nothing for the driver: it would list everything once
/// more after each of them.
#[test]
fn queries_without_a_watcher_leave_the_driver_nothing_to_do() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let fx = Fx::new(b, false).await;
            for n in 0..10 {
                write(b, &fx.root, "core/f0.el", &format!("edit {n}"));
                fx.is_right(b, &fx.root, &format!("query {n}")).await;
                let ran = fx.p().run_due().await.unwrap();
                assert!(ran.is_none(), "after query {n}: {ran:?}");
            }
        })
    })
    .unwrap()
}

/// Git changes that never stop (a tool that writes in the git folder each second) put the pass off for a bounded time only:
/// a file that no event told of is in the index after it, with no query.
#[test]
fn git_changes_that_never_stop_do_not_put_the_pass_off_for_ever() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let fx = Fx::new(b, true).await;
            fx.settled().await;
            fx.p().start_driver();
            write(b, &fx.root, "core/late.el", "late");
            let has_late = async || {
                fx.p()
                    .store()
                    .handle()
                    .read(|c| {
                        Ok(c.query_row(
                            "select count(*) from file where tree = 0 and path = 'core/late.el'",
                            [],
                            |r| r.get::<_, i64>(0),
                        )? > 0)
                    })
                    .await
                    .unwrap()
            };
            for second in 0..40 {
                let mut arrivals = fx.p().arrivals();
                fx.w.happened(WatchEvent::Git { tree: MAIN.into() });
                fx.w.tell();
                real_bound("the change arrives", arrivals.changed())
                    .await
                    .unwrap();
                let left = clock::barrier().await;
                assert!(left.is_empty(), "every task parked: {left:?}");
                if second < 25 {
                    assert!(!has_late().await, "in the quiet period, second {second}");
                }
                clock::advance(Duration::from_secs(1)).await;
            }
            let left = clock::barrier().await;
            assert!(left.is_empty(), "every task parked: {left:?}");
            assert!(has_late().await, "the pass came though git never rested");
        })
    })
    .unwrap()
}

// ---- the property ----

/// A xorshift stream: the draws of a seed, the same on every machine.
struct Draw(u64);

impl Draw {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

/// After any sequence of saves, new and removed files, commits, overflows, losses, late proofs, failed steps, failed jobs,
/// restarts (with edits while the hub is away and before the watch is back) and queries: an answer that names no lag is of the
/// files as they are, and once nothing fails any more, the second answer of each checkout names none.
#[test]
fn an_answer_with_no_lag_is_of_the_files_as_they_are() {
    for seed in 1..=8u64 {
        saman::entry(|b| {
            on_hub_runtime(async {
                let mut d = Draw(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
                let mut fx = Fx::new(b, true).await;
                let key = fx.settled().await;
                let mut done: Vec<String> = Vec::new();
                for step in 0..24 {
                    let in_tree = d.below(2) == 1;
                    let (root, name) = if in_tree {
                        (fx.tree.clone(), key.clone())
                    } else {
                        (fx.root.clone(), MAIN.to_string())
                    };
                    let rel = format!("core/f{}.el", d.below(5));
                    let tag = format!("s{seed}-{step}");
                    let what = d.below(14);
                    match what {
                        0..=4 => {
                            write(b, &root, &rel, &tag);
                            fx.w.happened(saved(&name, &rel));
                        }
                        5 => {
                            let path = root.join(&rel);
                            if eitri::fs::present(b, &path) {
                                eitri::fs::remove_file(b, &path).unwrap();
                                fx.w.happened(saved(&name, &rel));
                            }
                        }
                        6 => {
                            git(b, &root, &["add", "-A"]);
                            git(b, &root, &["commit", "-q", "--allow-empty", "-m", &tag]);
                            fx.w.happened(WatchEvent::Git { tree: name.clone() });
                        }
                        7 => fx.w.overflow(),
                        8 => {
                            if saman::lock(&fx.w.served).contains(&key) {
                                fx.w.lose(&key);
                            }
                        }
                        9 => fx.w.proves(&name, d.below(2) == 1),
                        10 => fx.p().fail_events_once(),
                        11 => fx.p().fail_tree_job_once(),
                        12 => {
                            // the driver's turn; its step may be the one that fails
                            if let Err(e) = fx.p().run_due().await {
                                done.push(format!("the driver: {e}"));
                            }
                        }
                        _ => {
                            fx.close().await;
                            if d.below(2) == 1 {
                                write(b, &root, &rel, &format!("{tag}-away"));
                            }
                            fx.open(b).await;
                            if d.below(2) == 1 {
                                write(b, &root, &rel, &format!("{tag}-before-the-watch"));
                            }
                            fx.watch(b);
                        }
                    }
                    done.push(format!("{step}: {what} in {name} at {rel}"));
                    if d.below(3) > 0 {
                        let at = if d.below(2) == 1 { &fx.tree } else { &fx.root };
                        let v = fx.ask(at).await;
                        fx.holds(b, at, &v, &format!("seed {seed}: {done:#?}"))
                            .await;
                    }
                }
                // the faults that wait are used up by one query, and then nothing fails
                fx.w.proves(MAIN, true);
                fx.w.proves(&key, true);
                for at in [&fx.root, &fx.tree] {
                    fx.ask(at).await;
                    fx.ask(at).await;
                }
                for at in [&fx.root, &fx.tree] {
                    fx.is_right(b, at, &format!("the end of seed {seed}: {done:#?}"))
                        .await;
                }
                fx.close().await;
            })
        })
        .unwrap();
    }
}
