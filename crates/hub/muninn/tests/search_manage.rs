//! Managing indexing (Hrafn redesign Task 23b, §11A): pause, resume, stop and delete of a root's index, its state, and
//! why it waits.
//!
//! The project, its store, the cache and tier 2 are the real ones. What stands in is a remote (`Gated`: a source the
//! test steers, which can hold a request open) and the power supply (a stand-in sysfs).
//!
//! test-pattern: handshake (C): tier 2 takes one permit per pass (test-hooks), and a held request is let go by the
//! test; each wait is on the published status, never a sleep.
#![cfg(feature = "test-hooks")]

use eykt::clock;
use hrafn::{KeyKind, QuantRow, VectorCache};
use hrafn_embed::fingerprint::{Identity, builtin_record};
use muninn::search::caches::Caches;
use norn::deny::SharedDeny;
/// A test process's vector caches by state directory: `Caches::shared(state)` is the one [`Caches`] of a state while
/// any test holds it (the hub holds its own, [`Caches::new`]).
mod shared_caches {
    use muninn::search::caches::{CacheSet, Caches};
    use std::path::Path;
    use std::sync::{Arc, LazyLock};

    static SET: LazyLock<CacheSet> = LazyLock::new(CacheSet::default);

    pub trait Shared {
        fn shared(state: &Path) -> Arc<Caches>;
    }

    impl Shared for Caches {
        fn shared(state: &Path) -> Arc<Caches> {
            SET.of(state)
        }
    }
}
use muninn::search::engine_owner::{EngineState, EngineView, OffWhy, Snapshot, WaitWhy};
use muninn::search::engine_pick::WaitCause;
use muninn::search::engine_pool::EnginePool;
use muninn::search::manage::{self, PauseWhy, RootState};
use muninn::search::project::tier2::PROBE_BACKOFF;
use muninn::search::project::{Project, ProjectSpec, Slow, Tier2, Wait};
use muninn::search::sources::{Item, Source, SourceKind};
use muninn::search::{EMBED_TEXT_VERSION, TEST_TINY};
use shared_caches::Shared as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Semaphore;
use urdr::graph::search::{BoxFuture, EmbedError};

mod end;

const DIMS: usize = 8;
/// The longest any wait on tier 2 may take before the row fails.
const LIMIT: Duration = Duration::from_secs(60);
/// What an event takes, with room for a loaded machine, and less than the 10 s of the poll it replaced.
const SOON: Duration = Duration::from_secs(5);

fn ident(model: &str) -> Identity {
    let mut r = builtin_record(&TEST_TINY, EMBED_TEXT_VERSION);
    r.model_id = model.into();
    Identity::new(r, model)
}

/// A source the test steers: every text it was sent is recorded, and while HOLD has no permit a request waits.
struct Gated {
    id: &'static str,
    kind: SourceKind,
    ident: Identity,
    texts: Mutex<Vec<String>>,
    /// Requests begun.
    calls: tokio::sync::watch::Sender<usize>,
    hold: Option<Arc<Semaphore>>,
    /// Whether the probe answers (a source that is down fails it).
    up: std::sync::atomic::AtomicBool,
    /// Whether it fails the texts it is sent, though its probe answers.
    refuses: std::sync::atomic::AtomicBool,
    /// Probes begun; and while there is a gate, each probe comes to it.
    probes: tokio::sync::watch::Sender<usize>,
    probe_gate: Mutex<Option<Arc<ProbeGate>>>,
    /// The next probe holds its thread until this has a word ([`Gated::hold_a_step`]).
    step: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

/// Where the probes of a source wait: each one takes one permit. It counts those that came to it. The count of the probes
/// begun does not tell that: a look of an earlier wake can begin its probe beside the row, which then does not know whether
/// its own count has that probe.
struct ProbeGate {
    came: tokio::sync::watch::Sender<usize>,
    permits: Semaphore,
}

impl ProbeGate {
    fn add_permits(&self, n: usize) {
        self.permits.add_permits(n);
    }
    async fn pass(&self) {
        self.came.send_modify(|n| *n += 1);
        self.permits.acquire().await.unwrap().forget();
    }
    /// Until N probes came. With N - 1 permits given, the last of them waits, and what asked with the others went on.
    async fn until_came(&self, n: usize) {
        let mut rx = self.came.subscribe();
        stund::real::timeout(SOON, rx.wait_for(|c| *c >= n))
            .await
            .unwrap_or_else(|_| panic!("{} probes came to the gate, not {n}", *self.came.borrow()))
            .unwrap();
    }
}

impl Gated {
    fn new(kind: SourceKind, ident: &Identity, hold: Option<Arc<Semaphore>>) -> Arc<Gated> {
        Gated::named("e", kind, ident, hold)
    }
    /// [`Gated::new`] with an ID of its own: two sources of one project need two (a source's backoff is kept by its id).
    fn named(
        id: &'static str,
        kind: SourceKind,
        ident: &Identity,
        hold: Option<Arc<Semaphore>>,
    ) -> Arc<Gated> {
        Arc::new(Gated {
            id,
            kind,
            ident: ident.clone(),
            texts: Mutex::new(Vec::new()),
            calls: tokio::sync::watch::channel(0).0,
            hold,
            up: std::sync::atomic::AtomicBool::new(true),
            refuses: std::sync::atomic::AtomicBool::new(false),
            probes: tokio::sync::watch::channel(0).0,
            probe_gate: Mutex::new(None),
            step: Mutex::new(None),
        })
    }
    /// The next probe holds the thread that runs it until the sender given back is used: a task that is asked to end there
    /// ends only after its step.
    fn hold_a_step(&self) -> std::sync::mpsc::Sender<()> {
        let (go, held) = std::sync::mpsc::channel();
        *saman::lock(&self.step) = Some(held);
        go
    }
    /// Until N probes began.
    async fn until_probes(&self, n: usize) {
        let mut rx = self.probes.subscribe();
        stund::real::timeout(SOON, rx.wait_for(|p| *p >= n))
            .await
            .unwrap_or_else(|_| panic!("{} probes began, not {n}", self.probes()))
            .unwrap();
    }
    /// The probes wait at the gate given back, from now on.
    fn gate_probes(&self) -> Arc<ProbeGate> {
        let gate = Arc::new(ProbeGate {
            came: tokio::sync::watch::channel(0).0,
            permits: Semaphore::new(0),
        });
        *saman::lock(&self.probe_gate) = Some(gate.clone());
        gate
    }
    fn probes(&self) -> usize {
        *self.probes.borrow()
    }
    fn set_up(&self, up: bool) {
        self.up.store(up, std::sync::atomic::Ordering::SeqCst);
    }
    fn refuse(&self, on: bool) {
        self.refuses.store(on, std::sync::atomic::Ordering::SeqCst);
    }
    fn texts(&self) -> Vec<String> {
        saman::lock(&self.texts).clone()
    }
    fn calls(&self) -> usize {
        *self.calls.borrow()
    }
}

impl Source for Gated {
    fn id(&self) -> &str {
        self.id
    }
    fn kind(&self) -> SourceKind {
        self.kind
    }
    fn identity(&self) -> Option<Identity> {
        Some(self.ident.clone())
    }
    fn may_send_text(&self) -> bool {
        true
    }
    fn max_batch(&self) -> usize {
        8
    }
    fn lookup<'a>(
        &'a self,
        _kind: KeyKind,
        keys: &'a [[u8; 32]],
    ) -> BoxFuture<'a, Result<Vec<Option<QuantRow>>, EmbedError>> {
        Box::pin(async move { Ok(vec![None; keys.len()]) })
    }
    fn embed<'a>(
        &'a self,
        items: &'a [Item],
        _overriding: bool,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        self.calls.send_modify(|n| *n += 1);
        Box::pin(async move {
            if let Some(h) = &self.hold {
                h.acquire().await.unwrap().forget();
            }
            // a source that went down (an engine that died) fails what it was asked
            let refuses = self.refuses.load(std::sync::atomic::Ordering::SeqCst);
            if refuses || !self.up.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(EmbedError("down".into()));
            }
            saman::lock(&self.texts).extend(items.iter().map(|(_, _, t)| t.clone()));
            Ok(vec![vec![0.5; DIMS]; items.len()])
        })
    }
    fn probe(&self) -> BoxFuture<'_, Result<Identity, EmbedError>> {
        self.probes.send_modify(|n| *n += 1);
        let step = saman::lock(&self.step).take();
        if let Some(held) = step {
            saman::recv_held(&held).expect("the test lets the step go");
        }
        let gate = saman::lock(&self.probe_gate).clone();
        Box::pin(async move {
            if let Some(g) = gate {
                g.pass().await;
            }
            if self.up.load(std::sync::atomic::Ordering::SeqCst) {
                Ok(self.ident.clone())
            } else {
                Err(EmbedError("down".into()))
            }
        })
    }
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

/// A repo of N one-chunk Lisp files (and SHARED, the same in every repo), committed, under HOME/src/NAME.
fn repo(b: &saman::Blocking, home: &Path, name: &str, n: usize, shared: bool) -> PathBuf {
    let root = home.join("src").join(name);
    eitri::fs::create_dir_all(b, root.join("core")).unwrap();
    git(b, &root, &["init", "-q"]);
    for i in 0..n {
        eitri::fs::write(
            b,
            root.join(format!("core/{name}{i}.el")),
            format!(";;; {name}{i}.el\n(defun {name}{i}-run () \"Run {name} number {i}.\" {i})\n"),
        )
        .unwrap();
    }
    if shared {
        eitri::fs::write(
            b,
            root.join("core/shared.el"),
            ";;; shared.el\n(defun shared-run () \"The same in every repo.\" 0)\n",
        )
        .unwrap();
    }
    git(b, &root, &["add", "-A"]);
    git(b, &root, &["commit", "-q", "-m", "one"]);
    root
}

/// ROOT's project in STATE, tier 1 done, with SOURCES, POWER the sysfs root, tier 2 taking one of PERMITS per pass
/// (not started).
async fn open(
    b: &saman::Blocking,
    home: &Path,
    state: &Path,
    root: &Path,
    sources: Vec<Arc<dyn Source>>,
    power: &Path,
    permits: &Arc<Semaphore>,
) -> Project {
    // these tests wait for tier 2's work: the speed of the machine's disk must not hold it (`StoreSlow`)
    let never = Some(urdr::pressure::Limits::never_moved());
    open_judged(b, home, state, root, (sources, power, permits), never).await
}

/// [`open`] with the store's pressure judged by LIMITS (none: the real gauge, as a hub has it); WIRING is the sources,
/// the power root and the permits.
async fn open_judged(
    b: &saman::Blocking,
    home: &Path,
    state: &Path,
    root: &Path,
    wiring: (Vec<Arc<dyn Source>>, &Path, &Arc<Semaphore>),
    limits: Option<urdr::pressure::Limits>,
) -> Project {
    let (sources, power, permits) = wiring;
    let p = unread(b, home, state, root, (power, permits), limits).await;
    p.refresh_now().await.unwrap();
    p.add_sources(sources);
    p
}

/// [`open_judged`] before its first pass, with no source.
async fn unread(
    b: &saman::Blocking,
    home: &Path,
    state: &Path,
    root: &Path,
    (power, permits): (&Path, &Arc<Semaphore>),
    limits: Option<urdr::pressure::Limits>,
) -> Project {
    Project::open(ProjectSpec {
        door: Arc::new(norn::project::Door::in_dir(b, state)),
        root: root.to_path_buf(),
        caches: Caches::shared(state),
        state: state.to_path_buf(),
        deny: SharedDeny::load(b, home, &home.join(".config/drgnx")),
        parsers: muninn::parse_worker::test_parsers(b),
        config: hrafn::Config::default(),
        embedders: Vec::new(),
        power_root: power.to_path_buf(),
        base: None,
        test_permits: Some(permits.clone()),
        test_pressure: limits,
    })
    .await
    .unwrap()
}

/// Until P's store keeps the user's state as WANT.
async fn until_kept(p: &Project, want: &str) {
    skuld::wait_until_async(&format!("the store keeps {want:?}"), 10, || async {
        (kept(p).await.as_deref() == Some(want)).then_some(())
    })
    .await;
}

/// Until tier 2 publishes a state F accepts.
async fn until(p: &Project, what: &str, f: impl Fn(&Tier2) -> bool) {
    let mut rx = p.status();
    stund::real::timeout(LIMIT, rx.wait_for(|s| f(&s.tier2)))
        .await
        .unwrap_or_else(|_| panic!("tier 2 never {what}: {:?}", p.status().borrow().tier2))
        .unwrap();
}

/// [`until`] within a few real seconds: an event ends the wait, a clock does not (the old poll was 10 s).
async fn until_soon(p: &Project, what: &str, f: impl Fn(&Tier2) -> bool) {
    let mut rx = p.status();
    stund::real::timeout(SOON, rx.wait_for(|s| f(&s.tier2)))
        .await
        .unwrap_or_else(|_| {
            panic!(
                "tier 2 never {what} within {SOON:?}: {:?}",
                p.status().borrow().tier2
            )
        })
        .unwrap();
}

/// Until the source has begun N requests.
async fn until_calls(s: &Gated, n: usize) {
    let mut rx = s.calls.subscribe();
    stund::real::timeout(LIMIT, rx.wait_for(|c| *c >= n))
        .await
        .unwrap_or_else(|_| panic!("the source got {} requests, not {n}", s.calls()))
        .unwrap();
}

async fn missing(p: &Project, id: &Identity) -> usize {
    let cache = p.cache(id).await.unwrap();
    hrafn::missing(p.store(), &cache, 10_000)
        .await
        .unwrap()
        .len()
}

fn no_power() -> PathBuf {
    PathBuf::from("/nonexistent")
}

/// Pattern C. A pause during a request lets that batch finish and be written, then tier 2 holds: it says so, and no
/// other request goes.
#[test]
fn pause_finishes_the_batch_then_holds() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let root = repo(b, home.path(), "a", 20, false);
            let id = ident("main");
            let hold = Arc::new(Semaphore::new(0));
            let e = Gated::new(SourceKind::Embed, &id, Some(hold.clone()));
            let permits = Arc::new(Semaphore::new(100));
            let p = open(
                b,
                home.path(),
                state.path(),
                &root,
                vec![e.clone()],
                &no_power(),
                &permits,
            )
            .await;
            let before = missing(&p, &id).await;
            p.start_tier2();
            until_calls(&e, 1).await;
            p.pause().await.unwrap();
            assert_eq!(p.state(), RootState::Paused(PauseWhy::User));
            // tier 2's state says the pause at once (it is the user's); the loop finishes its batch, then holds
            assert_eq!(p.status().borrow().tier2, Tier2::Waiting(Wait::User));
            hold.add_permits(1000);
            skuld::wait_until_async("the batch in flight was written", 30, || async {
                (missing(&p, &id).await == before - 8).then_some(())
            })
            .await;
            assert_eq!(e.calls(), 1, "no request after the pause");
            assert_eq!(e.texts().len(), 8, "the batch in flight finished");
        })
    })
    .unwrap()
}

/// Pattern C. The pause is kept in the store: a new hub (the project opened again) starts paused, and a change to the
/// files does not lift it.
#[test]
fn pause_survives_a_hub_restart() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let root = repo(b, home.path(), "a", 5, false);
            let id = ident("main");
            let permits = Arc::new(Semaphore::new(100));
            {
                let p = open(
                    b,
                    home.path(),
                    state.path(),
                    &root,
                    Vec::new(),
                    &no_power(),
                    &permits,
                )
                .await;
                p.pause().await.unwrap();
                // the hub's stop: the project ends, then the vector caches
                p.close().await;
                Caches::shared(state.path()).close().await;
            }
            let e = Gated::new(SourceKind::Embed, &id, None);
            let p = open(
                b,
                home.path(),
                state.path(),
                &root,
                vec![e.clone()],
                &no_power(),
                &permits,
            )
            .await;
            assert_eq!(
                p.state(),
                RootState::Paused(PauseWhy::User),
                "kept across the restart"
            );
            p.start_tier2();
            until(&p, "held", |t| *t == Tier2::Waiting(Wait::User)).await;
            eitri::fs::write_async(
                root.join("core/new.el"),
                ";;; new.el\n(defun new-run () 1)\n",
            )
            .await
            .unwrap();
            let r = p.refresh_now().await.unwrap();
            assert!(r.files_changed > 0);
            until(&p, "held after the change", |t| {
                *t == Tier2::Waiting(Wait::User)
            })
            .await;
            assert_eq!(
                p.state(),
                RootState::Paused(PauseWhy::User),
                "a change does not lift it"
            );
            assert!(
                e.texts().is_empty(),
                "embedded while paused: {:?}",
                e.texts()
            );
        })
    })
    .unwrap()
}

/// The files of DIR this process holds open (a connection of a store, its WAL or its shared-memory file).
#[cfg(target_os = "linux")]
fn open_files_under(b: &saman::Blocking, dir: &Path) -> Vec<PathBuf> {
    let dir = eitri::fs::canonicalize(b, dir).unwrap();
    let mut held: Vec<PathBuf> = eitri::fs::read_dir(b, "/proc/self/fd")
        .unwrap()
        .filter_map(|e| eitri::fs::read_link(b, e.ok()?.path()).ok())
        .filter(|p| p.starts_with(&dir))
        .collect();
    held.sort();
    held
}

/// Pattern C. When `Project::close` returns, no connection of the project is open: its read pool is closed with its store
/// thread, so the next hub (a project opened on the file) never waits for a file an old connection still holds. A read
/// that begins after the close is refused (`Closed`), and opens none.
#[cfg(target_os = "linux")]
#[test]
fn a_closed_project_holds_no_connection_on_its_file() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let root = repo(b, home.path(), "a", 5, false);
            let id = ident("main");
            let e = Gated::new(SourceKind::Embed, &id, None);
            let permits = Arc::new(Semaphore::new(100));
            let p = open(
                b,
                home.path(),
                state.path(),
                &root,
                vec![e.clone()],
                &no_power(),
                &permits,
            )
            .await;
            p.start_tier2();
            until(&p, "done", |t| *t == Tier2::Idle).await;
            assert_eq!(missing(&p, &id).await, 0);
            assert!(
                !open_files_under(b, &state.path().join("code")).is_empty(),
                "a project in use holds its store's connections"
            );
            p.close().await;
            assert_eq!(
                open_files_under(b, &state.path().join("code")),
                Vec::<PathBuf>::new(),
                "a closed project holds a connection on its file"
            );
            // the project is still held by this test: a read after the close is refused and opens no connection
            assert!(
                p.store()
                    .snapshot_planned(hrafn::View::Base, hrafn::ngram::Need::Any)
                    .await
                    .is_err(),
                "a read after the close was answered"
            );
            assert_eq!(
                open_files_under(b, &state.path().join("code")),
                Vec::<PathBuf>::new(),
                "a read after the close opened a connection"
            );
        })
    })
    .unwrap()
}

/// Pattern C. After a pause, resume sends exactly the keys still missing: nothing done is sent again.
#[test]
fn resume_redoes_nothing() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let root = repo(b, home.path(), "a", 20, false);
            let id = ident("main");
            let e = Gated::new(SourceKind::Embed, &id, None);
            // two passes, then tier 2 waits for a permit
            let permits = Arc::new(Semaphore::new(2));
            let p = open(
                b,
                home.path(),
                state.path(),
                &root,
                vec![e.clone()],
                &no_power(),
                &permits,
            )
            .await;
            p.start_tier2();
            until_calls(&e, 2).await;
            p.pause().await.unwrap();
            permits.add_permits(1000);
            until(&p, "held", |t| *t == Tier2::Waiting(Wait::User)).await;
            // the status says the pause at once; count only when the loop itself holds, its batch in flight written
            skuld::wait_until_async("the loop holds", 30, || async {
                (p.tier2_loop() == Tier2::Waiting(Wait::User)).then_some(())
            })
            .await;
            let done = e.texts().len();
            let left = missing(&p, &id).await;
            assert!(done > 0 && left > 0, "{done} done, {left} left");
            p.resume().await.unwrap();
            until(&p, "done", |t| *t == Tier2::Idle).await;
            assert_eq!(missing(&p, &id).await, 0);
            assert_eq!(
                e.texts().len() - done,
                left,
                "resume sent only the keys left"
            );
            let mut all = e.texts();
            all.sort();
            all.dedup();
            assert_eq!(all.len(), e.texts().len(), "no text was sent twice");
        })
    })
    .unwrap()
}

/// Pattern C. Stop cancels the request in flight at once and keeps what was written before it; the watcher's next
/// change (a refresh) goes on from there.
#[test]
fn stop_keeps_the_done_part_and_the_watcher() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let root = repo(b, home.path(), "a", 20, false);
            let id = ident("main");
            // the first request answers, the second waits
            let hold = Arc::new(Semaphore::new(1));
            let e = Gated::new(SourceKind::Embed, &id, Some(hold.clone()));
            let permits = Arc::new(Semaphore::new(100));
            let p = open(
                b,
                home.path(),
                state.path(),
                &root,
                vec![e.clone()],
                &no_power(),
                &permits,
            )
            .await;
            let before = missing(&p, &id).await;
            p.start_tier2();
            until_calls(&e, 2).await;
            p.stop().await.unwrap();
            assert_eq!(p.state(), RootState::Stopped);
            until(&p, "stopped", |t| *t == Tier2::Waiting(Wait::User)).await;
            hold.add_permits(1000);
            tokio::task::yield_now().await;
            assert_eq!(e.texts().len(), 8, "the request in flight was cancelled");
            assert_eq!(
                missing(&p, &id).await,
                before - 8,
                "the first batch is kept"
            );
            // a change: tier 2 goes on from the keys left
            eitri::fs::write_async(
                root.join("core/new.el"),
                ";;; new.el\n(defun new-run () 1)\n",
            )
            .await
            .unwrap();
            p.refresh_now().await.unwrap();
            assert_ne!(p.state(), RootState::Stopped);
            until(&p, "done", |t| *t == Tier2::Idle).await;
            assert_eq!(missing(&p, &id).await, 0);
            let mut all = e.texts();
            all.sort();
            all.dedup();
            assert_eq!(
                all.len(),
                e.texts().len(),
                "the kept part was not sent again"
            );
        })
    })
    .unwrap()
}

/// A tier 1 pass that began before the user's stop does not end it, whatever it found. The order is fixed by the test, not
/// by timing: the pass starts (its future is polled once, and then not polled), the user stops, the pass ends having
/// found a changed file. The root stays stopped. (The race that failed conformance `search/managing-an-index` step 15:
/// the first build of a root ended after the user's stop and resumed the root.)
#[test]
fn a_pass_that_began_before_the_stop_leaves_the_root_stopped() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let root = repo(b, home.path(), "a", 5, false);
            let permits = Arc::new(Semaphore::new(100));
            let p = open(
                b,
                home.path(),
                state.path(),
                &root,
                vec![],
                &no_power(),
                &permits,
            )
            .await;
            eitri::fs::write_async(
                root.join("core/new.el"),
                ";;; new.el\n(defun new-run () 1)\n",
            )
            .await
            .unwrap();
            let mut pass = Box::pin(p.refresh_now());
            // the pass has begun: it is polled once, and the test does not poll it again until the stop is done
            std::future::poll_fn(|cx| {
                assert!(
                    std::future::Future::poll(pass.as_mut(), cx).is_pending(),
                    "the pass is still running"
                );
                std::task::Poll::Ready(())
            })
            .await;
            p.stop().await.unwrap();
            assert_eq!(p.state(), RootState::Stopped);
            let r = pass.await.unwrap();
            assert!(r.files_changed > 0, "the pass found the new file");
            assert_eq!(
                p.state(),
                RootState::Stopped,
                "a stop that came while the pass ran is the user's latest word"
            );
        })
    })
    .unwrap()
}

/// Pattern C. Deleting a root removes its store, its packs and the vectors only it held; a vector another root's store
/// holds stays, as does the other root's own.
#[test]
fn delete_frees_the_root_and_keeps_shared_vectors() {
    saman::entry(|b| saman::Executor::new(2).unwrap().drive(async move {
        let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (ra, rb) = (
            repo(b, home.path(), "a", 3, true),
            repo(b, home.path(), "b", 3, true),
        );
        let id = ident("main");
        let permits = Arc::new(Semaphore::new(1000));
        let e = Gated::new(SourceKind::Embed, &id, None);
        let a = open(b,
            home.path(),
            state.path(),
            &ra,
            vec![e.clone()],
            &no_power(),
            &permits,
        )
        .await;
        let b = open(b,
            home.path(),
            state.path(),
            &rb,
            vec![e.clone()],
            &no_power(),
            &permits,
        )
        .await;
        for p in [&a, &b] {
            p.start_tier2();
            until(p, "done", |t| *t == Tier2::Idle).await;
            assert_eq!(missing(p, &id).await, 0);
        }
        let cache: Arc<VectorCache> = a.cache(&id).await.unwrap();
        // a file's one chunk key, from its store
        async fn key(p: &Project, rel: &str) -> [u8; 32] {
            let rel = rel.to_owned();
            let k: Vec<u8> = p
                .store()
                .handle()
                .read(move |c| {
                    Ok(c.query_row(
                        "select c.key from file f join chunk c on c.parse = f.parse where f.path = ?1",
                        [rel],
                        |r| r.get(0),
                    )?)
                })
                .await
                .unwrap();
            k.try_into().unwrap()
        }
        let (only_a, shared, only_b) = (
            key(&a, "core/a0.el").await,
            key(&a, "core/shared.el").await,
            key(&b, "core/b0.el").await,
        );
        assert_eq!(
            shared,
            key(&b, "core/shared.el").await,
            "the same text, the same key"
        );
        let packs = ra.join(".drgnx/packs");
        eitri::fs::create_dir_all_async(&packs).await.unwrap();
        eitri::fs::write_async(packs.join("0123456789abcdef.vpack"), b"pack").await.unwrap();
        let a_id = a.id().to_owned();
        drop(a);
        // the change history of a: its file, and its hold of a's vector
        let history = muninn::search::history::history_path(state.path(), &a_id);
        eitri::fs::create_dir_all_async(history.parent().unwrap()).await.unwrap();
        eitri::fs::write_async(&history, b"history").await.unwrap();
        let holder = muninn::search::history::holder_id(&a_id);
        cache.hold(&holder, &ra, KeyKind::Chunk, &[only_a], &[], 1).await.unwrap();
        let caches = Caches::shared(state.path());
        let gone = manage::delete_root(&caches, &a_id, Some(&ra))
            .await
            .unwrap();
        assert!(
            !eitri::fs::present_async(&hrafn::CodeStore::path_of(state.path(), &a_id)).await,
            "the store is gone"
        );
        assert!(!eitri::fs::present_async(&history).await, "the history is gone");
        assert!(!eitri::fs::present_async(&packs).await, "the packs are gone");
        assert_eq!(gone.packs, 1);
        assert!(gone.bytes > 0);
        assert_eq!(
            cache
                .has(KeyKind::Chunk, &[only_a, shared, only_b])
                .await
                .unwrap(),
            [false, true, true],
            "only a's own vectors went"
        );
        assert_eq!(
            cache
                .has(KeyKind::Path, &[hrafn::path_key("core/shared.el")])
                .await
                .unwrap(),
            [true],
            "a path both repos have stays"
        );
        // a's three files: three chunks and three paths, none shared
        assert_eq!(gone.vectors, 6, "{gone:?}");
        assert_eq!(missing(&b, &id).await, 0, "b lost nothing");
        assert!(
            !Caches::shared(state.path())
                .stores_async()
                .await
                .unwrap()
                .contains(&a_id)
        );
    })).unwrap()
}

/// Pattern C. A project that opens with a list that names files of it takes their rows out of its index and their vectors
/// out of the cache; a vector that another project's allowed file has stays, as do the project's other files.
#[test]
fn an_open_takes_the_denied_files_and_only_their_vectors_out() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let (ra, rb) = (
                repo(b, home.path(), "a", 3, true),
                repo(b, home.path(), "b", 3, true),
            );
            let id = ident("main");
            let permits = Arc::new(Semaphore::new(1000));
            let e = Gated::new(SourceKind::Embed, &id, None);
            let mains = no_power();
            let open_a = || {
                open(
                    b,
                    home.path(),
                    state.path(),
                    &ra,
                    vec![e.clone()],
                    &mains,
                    &permits,
                )
            };
            let a = open_a().await;
            let other = open(
                b,
                home.path(),
                state.path(),
                &rb,
                vec![e.clone()],
                &no_power(),
                &permits,
            )
            .await;
            for p in [&a, &other] {
                p.start_tier2();
                until(p, "done", |t| *t == Tier2::Idle).await;
            }
            /// The paths of P's files, each with its one chunk key.
            async fn files(p: &Project) -> std::collections::BTreeMap<String, [u8; 32]> {
                let rows: Vec<(String, Vec<u8>)> = p
                    .store()
                    .handle()
                    .read(|c| {
                        let mut st = c.prepare(
                            "select f.path, c.key from file f join chunk c on c.parse = f.parse",
                        )?;
                        let rows = st
                            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                            .collect::<Result<_, _>>()?;
                        Ok(rows)
                    })
                    .await
                    .unwrap();
                rows.into_iter()
                    .map(|(path, key)| (path, key.try_into().unwrap()))
                    .collect()
            }
            let before = files(&a).await;
            let keys = ["core/a0.el", "core/shared.el", "core/a1.el"].map(|p| before[p]);
            let paths = ["core/a0.el", "core/shared.el", "core/a1.el"].map(hrafn::path_key);
            let cache: Arc<VectorCache> = other.cache(&id).await.unwrap();
            assert_eq!(
                cache.has(KeyKind::Chunk, &keys).await.unwrap(),
                [true, true, true]
            );
            assert_eq!(
                cache.has(KeyKind::Path, &paths).await.unwrap(),
                [true, true, true]
            );
            a.close().await;

            let config = home.path().join(".config/drgnx");
            eitri::fs::create_dir_all(b, &config).unwrap();
            let list = serde_json::json!({"version": 1, "entries": [
                {"kind": "file", "path": ra.join("core/a0.el")},
                {"kind": "file", "path": ra.join("core/shared.el")},
            ]});
            eitri::fs::write(b, config.join(norn::deny::DENY_FILE), list.to_string()).unwrap();
            let a = open_a().await;
            assert_eq!(
                files(&a).await.into_keys().collect::<Vec<_>>(),
                ["core/a1.el", "core/a2.el"]
            );
            assert_eq!(
                cache.has(KeyKind::Chunk, &keys).await.unwrap(),
                [false, true, true],
                "the other project's file has the shared text"
            );
            assert_eq!(
                cache.has(KeyKind::Path, &paths).await.unwrap(),
                [false, true, true]
            );
            assert_eq!(missing(&other, &id).await, 0, "the other lost nothing");
            a.close().await;
        })
    })
    .unwrap()
}

/// A stand-in sysfs: one mains supply, ONLINE or not.
fn power(b: &saman::Blocking, dir: &Path, online: bool) -> PathBuf {
    let ac = dir.join("class/power_supply/AC");
    eitri::fs::create_dir_all(b, &ac).unwrap();
    eitri::fs::write(b, ac.join("type"), "Mains\n").unwrap();
    eitri::fs::write(b, ac.join("online"), if online { "1\n" } else { "0\n" }).unwrap();
    dir.to_path_buf()
}

/// Pattern C. A project with no source whose `embed` chain names the local engine, and the engine waits (the hub
/// hands its reason over), says that reason, not "no embedder answers"; with the reason gone it says the latter.
#[test]
fn a_waiting_engine_is_the_pause_reason() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state, sys) = (
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
            );
            let root = repo(b, home.path(), "a", 2, false);
            let permits = Arc::new(Semaphore::new(1000));
            let sysfs = power(b, sys.path(), false);
            let p = open(
                b,
                home.path(),
                state.path(),
                &root,
                Vec::new(),
                &sysfs,
                &permits,
            )
            .await;
            assert_eq!(p.state(), RootState::Paused(PauseWhy::NoEmbedder));
            let why = "on battery: bulk indexing waits for AC".to_string();
            let (owner, view) = engine_view(waiting(WaitCause::OnBattery, &why), 1);
            p.set_engine_view(view);
            p.set_sources(Vec::new(), true);
            let st = p.state();
            assert_eq!(st, RootState::Paused(PauseWhy::Engine(why.clone())));
            let w = st.why().unwrap();
            assert_eq!(w.name(), "engine");
            assert_eq!(w.text(), format!("waits for the engine: {why}"));
            // the chain stops naming the engine: it is no reason any more
            p.set_sources(Vec::new(), false);
            assert_eq!(p.state(), RootState::Paused(PauseWhy::NoEmbedder));
            drop(owner);
        })
    })
    .unwrap()
}

/// B2-c. A snapshot of the engine's owner, as the project's view of it.
fn engine_view(
    state: EngineState<Arc<EnginePool>>,
    version: u64,
) -> (
    tokio::sync::watch::Sender<Arc<Snapshot<Arc<EnginePool>>>>,
    EngineView,
) {
    let (tx, rx) = tokio::sync::watch::channel(Arc::new(Snapshot {
        version,
        machine: None,
        state,
        extra: Vec::new(),
        bulk_hold: None,
    }));
    (tx, rx)
}

fn waiting(cause: WaitCause, text: &str) -> EngineState<Arc<EnginePool>> {
    let why = WaitWhy {
        cause,
        text: text.into(),
    };
    EngineState::Waiting {
        ends: why.ends(),
        why,
    }
}

/// B2-c. A project learns that the engine moved with no new call: its reason follows the owner's snapshots, and the
/// reason is read from the view when the state is derived, never kept. The chain that does not name the engine never
/// says "engine", whatever the view holds.
#[test]
fn a_project_follows_the_engines_snapshots_with_no_new_open() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let root = repo(b, home.path(), "a", 2, false);
            let permits = Arc::new(Semaphore::new(1000));
            let p = open(
                b,
                home.path(),
                state.path(),
                &root,
                Vec::new(),
                &no_power(),
                &permits,
            )
            .await;
            p.start_tier2();
            let (owner, view) = engine_view(waiting(WaitCause::Listing, "the driver is busy"), 1);
            p.set_engine_view(view);
            p.set_sources(Vec::new(), true);
            until(&p, "named the first reason", |t| {
                *t == Tier2::Waiting(Wait::NoSource(Some("the driver is busy".into())))
            })
            .await;
            // the owner moves: another reason, then a state with the engine off. No call to the project in between.
            owner
                .send(Arc::new(Snapshot {
                    version: 2,
                    machine: None,
                    state: waiting(WaitCause::OnBattery, "on battery"),
                    extra: Vec::new(),
                    bulk_hold: None,
                }))
                .unwrap();
            until(&p, "followed the second reason", |t| {
                *t == Tier2::Waiting(Wait::NoSource(Some("on battery".into())))
            })
            .await;
            owner
                .send(Arc::new(Snapshot {
                    version: 3,
                    machine: None,
                    state: EngineState::Off {
                        why: OffWhy::NotInstalled,
                    },
                    extra: Vec::new(),
                    bulk_hold: None,
                }))
                .unwrap();
            until(&p, "followed the engine off", |t| {
                *t == Tier2::Waiting(Wait::NoSource(Some("the engine is not installed".into())))
            })
            .await;
            // a chain without the engine says no engine, whatever the view says
            p.set_sources(Vec::new(), false);
            until(&p, "dropped the engine's reason", |t| {
                *t == Tier2::Waiting(Wait::NoSource(None))
            })
            .await;
        })
    })
    .unwrap()
}

/// Pattern D. The query's "vectors: not used" notice names the engine's wait when the chain names the engine; without
/// the engine it says the built-in model's state. The servers that did not answer are notices of their own, each with
/// the reason of its probe.
#[test]
fn the_no_vectors_notice_names_the_engine_wait() {
    use muninn::search::engine_owner::{Reason, WaitWhy};
    use muninn::search::engine_pick::WaitCause;
    use muninn::search::methods::no_vectors_reason;
    let why = "on battery: bulk indexing waits for AC";
    let engine = Reason::Wait(WaitWhy {
        cause: WaitCause::OnBattery,
        text: why.into(),
    });
    let said = no_vectors_reason(Some(&engine), || "built-in model not downloaded".into());
    assert_eq!(said, hrafn::NoModelWhy::EngineWaits(why.into()));
    let said = hrafn::VectorsWhy::NoModel(said).detail();
    assert_eq!(said, format!("the engine waits: {why}"));
    assert!(!said.contains("built-in"), "{said}");
    let none = no_vectors_reason(None, || "built-in model not downloaded".into());
    assert_eq!(
        none,
        hrafn::NoModelWhy::Builtin("built-in model not downloaded".into())
    );
}

/// Pattern C. The battery pauses by itself, and the user's pause comes first; when the battery's reason clears, the
/// user's pause still holds and nothing is embedded until resume.
#[test]
fn an_auto_pause_never_clears_a_user_pause() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state, sys) = (
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
            );
            let root = repo(b, home.path(), "a", 5, false);
            let id = ident("builtin");
            let local = Gated::new(SourceKind::Builtin, &id, None);
            let permits = Arc::new(Semaphore::new(1000));
            let sysfs = power(b, sys.path(), false);
            let p = open(
                b,
                home.path(),
                state.path(),
                &root,
                vec![local.clone()],
                &sysfs,
                &permits,
            )
            .await;
            p.start_tier2();
            until(&p, "on battery", |t| *t == Tier2::Waiting(Wait::Battery)).await;
            assert_eq!(p.state(), RootState::Paused(PauseWhy::Battery));
            p.pause().await.unwrap();
            assert_eq!(
                p.state(),
                RootState::Paused(PauseWhy::User),
                "the user's reason first"
            );
            // the battery's reason clears: AC, and the setting that lets local sources run on battery (it wakes tier 2)
            power(b, sys.path(), true);
            p.set_battery_engine(true);
            until(&p, "held by the user", |t| *t == Tier2::Waiting(Wait::User)).await;
            assert_eq!(p.state(), RootState::Paused(PauseWhy::User));
            assert!(
                local.texts().is_empty(),
                "the auto pause's end lifted the user's"
            );
            p.resume().await.unwrap();
            until(&p, "done", |t| *t == Tier2::Idle).await;
            assert!(!local.texts().is_empty());
        })
    })
    .unwrap()
}

/// The stand-in machine beside a stand-in sysfs (`search::host`): a load average of LOAD over CPUS online, and AVAIL
/// free of TOTAL bytes under the state directory.
fn machine(
    b: &saman::Blocking,
    dir: &Path,
    load: f64,
    cpus: u32,
    avail: u64,
    total: u64,
) -> PathBuf {
    let cpu = dir.join("devices/system/cpu");
    eitri::fs::create_dir_all(b, &cpu).unwrap();
    eitri::fs::write(b, cpu.join("online"), format!("0-{}\n", cpus - 1)).unwrap();
    eitri::fs::write(
        b,
        dir.join("loadavg"),
        format!("{load:.2} 1.00 1.00 2/300 42\n"),
    )
    .unwrap();
    eitri::fs::write(b, dir.join("statvfs"), format!("{avail} {total}\n")).unwrap();
    dir.to_path_buf()
}

const GB: u64 = 1 << 30;

/// Pattern C. A busy machine pauses tier 2 by itself (a load of 9 on 4 CPUs): it says so, and nothing is asked of the
/// source; `index now` goes through the load; quiet again, a root that was not overridden goes on by itself (woken by
/// the next change; here `resume`, which changes nothing else for a root the user never paused).
#[test]
fn load_pauses_until_the_machine_is_quiet() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state, sys) = (
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
            );
            let root = repo(b, home.path(), "a", 5, false);
            let id = ident("builtin");
            let local = Gated::new(SourceKind::Builtin, &id, None);
            let permits = Arc::new(Semaphore::new(1000));
            let host = machine(b, sys.path(), 9.0, 4, 500 * GB, 1000 * GB);
            let p = open(
                b,
                home.path(),
                state.path(),
                &root,
                vec![local.clone()],
                &host,
                &permits,
            )
            .await;
            p.start_tier2();
            until(&p, "held by the load", |t| *t == Tier2::Waiting(Wait::Load)).await;
            assert_eq!(p.state(), RootState::Paused(PauseWhy::Load));
            assert!(local.texts().is_empty(), "a busy machine embedded");
            machine(b, sys.path(), 7.9, 4, 500 * GB, 1000 * GB);
            p.resume().await.unwrap();
            until(&p, "done", |t| *t == Tier2::Idle).await;
            assert!(!local.texts().is_empty());
            until(&p, "idle", |t| *t == Tier2::Idle).await;
            assert_eq!(p.state(), RootState::Idle);
        })
    })
    .unwrap()
}

/// Pattern C. `index now` overrides the load: a busy machine embeds when asked to now.
#[test]
fn index_now_goes_through_the_load() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state, sys) = (
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
            );
            let root = repo(b, home.path(), "a", 5, false);
            let id = ident("builtin");
            let local = Gated::new(SourceKind::Builtin, &id, None);
            let permits = Arc::new(Semaphore::new(1000));
            let host = machine(b, sys.path(), 9.0, 4, 500 * GB, 1000 * GB);
            let p = open(
                b,
                home.path(),
                state.path(),
                &root,
                vec![local.clone()],
                &host,
                &permits,
            )
            .await;
            p.start_tier2();
            until(&p, "held by the load", |t| *t == Tier2::Waiting(Wait::Load)).await;
            p.index_now().await.unwrap();
            until(&p, "done", |t| *t == Tier2::Idle).await;
            assert!(!local.texts().is_empty());
        })
    })
    .unwrap()
}

/// Pattern C. Below the disk floor (1 GB free of 10: under the 2 GB floor) tier 2 waits, even for `index now`, since it
/// writes vectors; with space again it goes on.
#[test]
fn the_disk_floor_pauses_even_index_now() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state, sys) = (
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
            );
            let root = repo(b, home.path(), "a", 5, false);
            let id = ident("builtin");
            let local = Gated::new(SourceKind::Builtin, &id, None);
            let permits = Arc::new(Semaphore::new(1000));
            let host = machine(b, sys.path(), 0.5, 4, GB, 10 * GB);
            let p = open(
                b,
                home.path(),
                state.path(),
                &root,
                vec![local.clone()],
                &host,
                &permits,
            )
            .await;
            // asked to go now before tier 2 starts: its first gates already see the override, and the floor still holds
            p.index_now().await.unwrap();
            p.start_tier2();
            until(&p, "held by the disk floor", |t| {
                *t == Tier2::Waiting(Wait::DiskFloor)
            })
            .await;
            assert_eq!(p.state(), RootState::Paused(PauseWhy::DiskFloor));
            assert!(
                local.texts().is_empty(),
                "below the floor, index now embedded"
            );
            machine(b, sys.path(), 0.5, 4, 3 * GB, 10 * GB);
            p.resume().await.unwrap();
            until(&p, "done", |t| *t == Tier2::Idle).await;
            assert!(!local.texts().is_empty());
        })
    })
    .unwrap()
}

/// Pattern C. The host's event ends a hold with no wake from the user and no clock: tier 2 waits on the battery, the
/// charger is plugged (the stand-in supply moves, the host's event comes), and tier 2 goes on. The hub's clock never
/// moves in the test, so no timer ended the hold.
#[test]
fn a_power_event_ends_the_battery_hold_with_no_clock() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state, sys) = (
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
            );
            let root = repo(b, home.path(), "a", 5, false);
            let id = ident("builtin");
            let local = Gated::new(SourceKind::Builtin, &id, None);
            let permits = Arc::new(Semaphore::new(1000));
            power(b, sys.path(), false);
            let host = machine(b, sys.path(), 0.5, 4, 500 * GB, 1000 * GB);
            let p = open(
                b,
                home.path(),
                state.path(),
                &root,
                vec![local.clone()],
                &host,
                &permits,
            )
            .await;
            p.start_tier2();
            until(&p, "held by the battery", |t| {
                *t == Tier2::Waiting(Wait::Battery)
            })
            .await;
            assert!(
                local.texts().is_empty(),
                "on battery, the local source embedded"
            );
            power(b, sys.path(), true);
            p.host_changed();
            until_soon(&p, "done after the power event", |t| *t == Tier2::Idle).await;
            assert!(!local.texts().is_empty());
        })
    })
    .unwrap()
}

/// Pattern C. Space that the state frees itself is an event: below the floor tier 2 waits, the state frees space (the
/// project is told), and tier 2 goes on with no wake from the user and no clock.
#[test]
fn freed_space_ends_the_disk_floor_hold_with_no_clock() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state, sys) = (
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
            );
            let root = repo(b, home.path(), "a", 5, false);
            let id = ident("builtin");
            let local = Gated::new(SourceKind::Builtin, &id, None);
            let permits = Arc::new(Semaphore::new(1000));
            let host = machine(b, sys.path(), 0.5, 4, GB, 10 * GB);
            let p = open(
                b,
                home.path(),
                state.path(),
                &root,
                vec![local.clone()],
                &host,
                &permits,
            )
            .await;
            p.start_tier2();
            until(&p, "held by the disk floor", |t| {
                *t == Tier2::Waiting(Wait::DiskFloor)
            })
            .await;
            machine(b, sys.path(), 0.5, 4, 3 * GB, 10 * GB);
            p.space_freed();
            until_soon(&p, "done after the space was freed", |t| *t == Tier2::Idle).await;
            assert!(!local.texts().is_empty());
        })
    })
    .unwrap()
}

/// Puts the project's code store under the pressure of EVENT (its thread takes it as a measurement of its own).
async fn press(p: &Project, event: urdr::pressure::Event) {
    p.store().observe_pressure(event).await.unwrap();
}

/// The store judges by its own limits again (`open` took the disk's speed out of the judgement): for a test that puts
/// the store under pressure by the events of [`press`].
async fn senses_the_store(p: &Project) {
    // no hold: these tests end the pressure by `calm`'s fast commits at once (the hold's own tests are urdr's, on a clock
    // the test moves); a hold of 10 s real would make each of them wait for it
    press(
        p,
        urdr::pressure::Event::JudgeBy(urdr::pressure::Limits {
            hold: std::time::Duration::ZERO,
            ..urdr::pressure::Limits::DEFAULT
        }),
    )
    .await;
}

/// Fast commits as the store thread measures them: enough of them end any pressure.
async fn calm(p: &Project) {
    for _ in 0..80 {
        press(
            p,
            urdr::pressure::Event::Commit(std::time::Duration::from_millis(1)),
        )
        .await;
    }
}

/// Until the code store's thread says its pressure is not `normal`.
async fn pressed(p: &Project) {
    let mut h = p.store().pressure_watch();
    stund::real::timeout(LIMIT, async {
        loop {
            if h.borrow_and_update().pressure != urdr::pressure::Pressure::Normal {
                return;
            }
            if h.changed().await.is_err() {
                return;
            }
        }
    })
    .await
    .expect("the store thread took the measurement");
}

/// Pattern C. A store whose disk is slow holds tier 2 with the reason the thread gave; nothing is asked of the source;
/// when the thread's pressure clears, tier 2 goes on by itself (no resume, no poll).
#[test]
fn a_slow_store_holds_tier_2_until_its_pressure_clears() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state, sys) = (
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
            );
            let root = repo(b, home.path(), "a", 5, false);
            let id = ident("builtin");
            let local = Gated::new(SourceKind::Builtin, &id, None);
            let permits = Arc::new(Semaphore::new(1000));
            let host = machine(b, sys.path(), 0.5, 4, 500 * GB, 1000 * GB);
            let p = open(
                b,
                home.path(),
                state.path(),
                &root,
                vec![local.clone()],
                &host,
                &permits,
            )
            .await;
            senses_the_store(&p).await;
            press(
                &p,
                urdr::pressure::Event::QueueAge(std::time::Duration::from_secs(5)),
            )
            .await;
            pressed(&p).await;
            p.start_tier2();
            until(&p, "held by the store", |t| {
                matches!(
                    t,
                    Tier2::Waiting(Wait::StoreSlow(Slow {
                        why: urdr::pressure::PressureWhy::QueueAge { ms: 5000 },
                        held_by: Some(store),
                    })) if store.contains("code/")
                )
            })
            .await;
            assert!(matches!(
                p.state(),
                RootState::Paused(PauseWhy::StoreSlow(_))
            ));
            assert!(local.texts().is_empty(), "a slow store embedded");
            let stores = p.store_pressures().await;
            let code = stores
                .iter()
                .find(|s| s.store.starts_with("code/"))
                .unwrap();
            assert_eq!(code.state, "elevated");
            assert!(code.why.as_deref().is_some_and(|w| w.contains("5000 ms")));
            assert!(
                code.seen_ago_s.is_some(),
                "the status says how old the reading is"
            );
            calm(&p).await;
            until(&p, "done", |t| *t == Tier2::Idle).await;
            assert!(!local.texts().is_empty());
        })
    })
    .unwrap()
}

/// Pattern C (audit C6, 2026-12-18: every hub test turns the disk's speed out of the pressure, so none could fail on a
/// pressure bug). A slow COMMIT, the cause of the loaded gate's `store-slow` (12-17: "commits take 1258 ms"), through the
/// real path: the store thread's gauge takes the commit's time, the stores' readings carry it, tier 2 holds with the
/// words of that reason and asks the source nothing, and the commits that are fast again end it with no other event
/// (the gauge smooths the commit time, so the way down is several commits: the test feeds as many as a pass has).
#[test]
fn a_slow_commit_holds_tier_2_and_fast_commits_end_it() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state, sys) = (
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
            );
            let root = repo(b, home.path(), "a", 5, false);
            let id = ident("builtin");
            let local = Gated::new(SourceKind::Builtin, &id, None);
            let permits = Arc::new(Semaphore::new(1000));
            let host = machine(b, sys.path(), 0.5, 4, 500 * GB, 1000 * GB);
            let p = open(
                b,
                home.path(),
                state.path(),
                &root,
                vec![local.clone()],
                &host,
                &permits,
            )
            .await;
            senses_the_store(&p).await;
            press(
                &p,
                // a minute: the real commits that the store makes meanwhile (the gauge smooths their times in) leave it
                // far over the stall limit, so the state does not depend on how many of them there are
                urdr::pressure::Event::Commit(std::time::Duration::from_secs(60)),
            )
            .await;
            pressed(&p).await;
            p.start_tier2();
            until(&p, "held by the slow commit", |t| {
                matches!(
                    t,
                    Tier2::Waiting(Wait::StoreSlow(Slow {
                        why: urdr::pressure::PressureWhy::CommitSlow { .. },
                        ..
                    }))
                )
            })
            .await;
            assert!(local.texts().is_empty(), "a slow commit did not hold");
            let stores = p.store_pressures().await;
            let code = stores
                .iter()
                .find(|s| s.store.starts_with("code/"))
                .unwrap();
            assert_eq!(
                code.state, "saturated",
                "a minute a commit is over the stall"
            );
            assert!(
                code.why
                    .as_deref()
                    .is_some_and(|w| w.contains("commits take")),
                "{:?}",
                code.why
            );
            calm(&p).await;
            until(&p, "done", |t| *t == Tier2::Idle).await;
            assert!(!local.texts().is_empty());
        })
    })
    .unwrap()
}

/// Pattern C. `index now` goes through an `elevated` store, as it goes through the load.
#[test]
fn index_now_goes_through_an_elevated_store() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state, sys) = (
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
            );
            let root = repo(b, home.path(), "a", 5, false);
            let id = ident("builtin");
            let local = Gated::new(SourceKind::Builtin, &id, None);
            let permits = Arc::new(Semaphore::new(1000));
            let host = machine(b, sys.path(), 0.5, 4, 500 * GB, 1000 * GB);
            let p = open(
                b,
                home.path(),
                state.path(),
                &root,
                vec![local.clone()],
                &host,
                &permits,
            )
            .await;
            senses_the_store(&p).await;
            press(
                &p,
                urdr::pressure::Event::QueueAge(std::time::Duration::from_secs(5)),
            )
            .await;
            pressed(&p).await;
            p.index_now().await.unwrap();
            p.start_tier2();
            until(&p, "done", |t| *t == Tier2::Idle).await;
            assert!(
                !local.texts().is_empty(),
                "index now waited for an elevated store"
            );
        })
    })
    .unwrap()
}

/// Pattern C. `index now` stops at a `saturated` store, as it stops at the disk floor: the disk cannot take more. When the
/// thread's pressure clears it goes on.
#[test]
fn index_now_stops_at_a_saturated_store() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state, sys) = (
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
            );
            let root = repo(b, home.path(), "a", 5, false);
            let id = ident("builtin");
            let local = Gated::new(SourceKind::Builtin, &id, None);
            let permits = Arc::new(Semaphore::new(1000));
            let host = machine(b, sys.path(), 0.5, 4, 500 * GB, 1000 * GB);
            let p = open(
                b,
                home.path(),
                state.path(),
                &root,
                vec![local.clone()],
                &host,
                &permits,
            )
            .await;
            // saturated: `index now` waits too
            senses_the_store(&p).await;
            press(&p, urdr::pressure::Event::Wal(80 << 20)).await;
            pressed(&p).await;
            p.index_now().await.unwrap();
            p.start_tier2();
            until(&p, "held by the saturated store", |t| {
                matches!(
                    t,
                    Tier2::Waiting(Wait::StoreSlow(Slow {
                        why: urdr::pressure::PressureWhy::CheckpointBehind { .. },
                        ..
                    }))
                )
            })
            .await;
            assert!(
                local.texts().is_empty(),
                "index now embedded on a saturated store"
            );
            // the commits are fast again: the pressure clears, and tier 2 goes on by itself
            calm(&p).await;
            until(&p, "done", |t| *t == Tier2::Idle).await;
            assert!(!local.texts().is_empty());
        })
    })
    .unwrap()
}

/// Pattern D and C. Each reason has its words, and a root says which one holds: no embedder at all, an embedder that
/// is down, the battery (above), the user.
#[test]
fn status_names_why_it_waits() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            for (why, words) in [
                (PauseWhy::User, "paused by the user"),
                (PauseWhy::Battery, "on battery"),
                (PauseWhy::Load, "busy"),
                (PauseWhy::DiskFloor, "disk"),
                (PauseWhy::NoEmbedder, "no embedder"),
            ] {
                assert!(why.text().contains(words), "{why:?}: {}", why.text());
            }
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let root = repo(b, home.path(), "a", 3, false);
            let permits = Arc::new(Semaphore::new(1000));
            let p = open(
                b,
                home.path(),
                state.path(),
                &root,
                Vec::new(),
                &no_power(),
                &permits,
            )
            .await;
            p.start_tier2();
            until(&p, "settled", |t| *t != Tier2::Waiting(Wait::User)).await;
            assert_eq!(
                p.state(),
                RootState::Paused(PauseWhy::NoEmbedder),
                "keys missing, nothing to fill them"
            );
            p.pause().await.unwrap();
            assert_eq!(p.state().why(), Some(PauseWhy::User));
            p.resume().await.unwrap();
            assert_eq!(p.state(), RootState::Paused(PauseWhy::NoEmbedder));
        })
    })
    .unwrap()
}

/// What happens to a root's tier 2 in the proptest.
#[derive(Clone, Debug)]
enum T2Ev {
    /// A file is added and tier 1 sees it (a change: it lifts a stop).
    Edit,
    /// `index now`.
    IndexNow,
    /// The source's requests wait (a busy engine), or go again.
    Hold,
    Release,
    /// The source dies (its probe and its requests fail), or answers again.
    Down,
    Up,
    Pause,
    Resume,
    Stop,
    /// The hub ends and the project opens again over the same state.
    Restart,
    /// A second model is installed: the sources change (`set_sources`).
    Install,
    /// `index now` while the source is down.
    NowWhileDown,
    /// A stop that comes while an `index now` waits for the store.
    StopDuringNow,
}

fn t2_ev() -> impl proptest::strategy::Strategy<Value = T2Ev> {
    use proptest::strategy::Just;
    proptest::prop_oneof![
        Just(T2Ev::Edit),
        Just(T2Ev::IndexNow),
        Just(T2Ev::Hold),
        Just(T2Ev::Release),
        Just(T2Ev::Down),
        Just(T2Ev::Up),
        Just(T2Ev::Pause),
        Just(T2Ev::Resume),
        Just(T2Ev::Stop),
        Just(T2Ev::Restart),
        Just(T2Ev::Install),
        Just(T2Ev::NowWhileDown),
        Just(T2Ev::StopDuringNow),
    ]
}

/// Tier 2 has settled: the user's pause or stop holds it (it waits on the user), or it is idle, or it waits with its
/// reason and a bound (a failure with its retry, no source answering until the next probe, a store whose disk is slow:
/// the wait ends when the reading of that disk goes stale, so a slow commit on a loaded machine is a settled state too).
fn settled(p: &Project) -> bool {
    let t = p.status().borrow().tier2.clone();
    match p.state() {
        RootState::Stopped | RootState::Paused(PauseWhy::User) => t == Tier2::Waiting(Wait::User),
        _ => matches!(
            t,
            Tier2::Idle
                | Tier2::Failed {
                    retry_at: Some(_),
                    ..
                }
                | Tier2::Waiting(Wait::NoSource(_) | Wait::StoreSlow(_))
        ),
    }
}

async fn until_settled(p: &Project) {
    let mut rx = p.status();
    let got = stund::real::timeout(LIMIT, async {
        loop {
            if settled(p) {
                return;
            }
            if rx.changed().await.is_err() {
                return;
            }
        }
    })
    .await;
    assert!(
        got.is_ok() && settled(p),
        "tier 2 never settled: {:?} ({:?})",
        p.status().borrow().tier2,
        p.state()
    );
}

/// The hub's stop for one project: the project ends (its tasks awaited, its store's thread joined: `Project::close`),
/// then the vector caches, so the next project over the same state has the only connection and finds the writer lock
/// free. A project that is only dropped keeps its store's thread for a while, and the next open finds the file busy
/// (`DatabaseBusy`, "the cache is written by hub PID": the 17 failures of this property, 2026-12-10 to 2026-12-18).
async fn end(p: Project, state: &Path) {
    p.close().await;
    Caches::shared(state).close().await;
}

/// The property's row (below): a project and its tier 2 through EVS, and what must hold on the way and after it.
fn tier2_over(evs: Vec<T2Ev>) {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let root = repo(b, home.path(), "a", 12, false);
            let id = ident("main");
            let hold = Arc::new(Semaphore::new(1 << 20));
            let e = Gated::new(SourceKind::Embed, &id, Some(hold.clone()));
            let second = Gated::named("second", SourceKind::Builtin, &ident("second"), None);
            let permits = Arc::new(Semaphore::new(1 << 20));
            let mut sources: Vec<Arc<dyn Source>> = vec![e.clone()];
            let reopen = |sources: Vec<Arc<dyn Source>>| {
                let (home, state, root, permits) =
                    (home.path(), state.path(), root.clone(), permits.clone());
                async move { open(b, home, state, &root, sources, &no_power(), &permits).await }
            };
            let mut p = reopen(sources.clone()).await;
            p.start_tier2();
            let mut edits = 0;
            // the user asked for `index now` and no end of it was seen; the ask came while the source was down
            let (mut asked, mut asked_down, mut down) = (false, false, false);
            for ev in evs {
                if asked && !now_is_kept(&p).await {
                    assert_eq!(
                        missing(&p, &id).await,
                        0,
                        "`index now` ended with keys missing"
                    );
                    asked = false;
                }
                match ev {
                    T2Ev::Edit => {
                        // an end from here on may be older than the edit or newer: not known here which
                        asked = false;
                        edits += 1;
                        eitri::fs::write(
                            b,
                            root.join(format!("core/e{edits}.el")),
                            format!(";;; e{edits}.el\n(defun e{edits}-run () {edits})\n"),
                        )
                        .unwrap();
                        p.refresh_now().await.unwrap();
                    }
                    T2Ev::IndexNow => {
                        p.index_now().await.unwrap();
                        (asked, asked_down) = (true, down);
                    }
                    T2Ev::NowWhileDown => {
                        e.set_up(false);
                        p.index_now().await.unwrap();
                        (asked, asked_down, down) = (true, true, true);
                    }
                    T2Ev::StopDuringNow => {
                        // only an ask turns it on, so an ask that finds it off writes, and waits for the store; one that finds
                        // it on writes nothing, and may end before the store is free
                        let on = now_is_kept(&p).await;
                        let store = HeldStore::of(&p).await;
                        {
                            let mut now = Box::pin(p.index_now());
                            let ended = polled_once(now.as_mut()).await;
                            assert!(on || ended.is_none(), "index now waits");
                            let mut stop = Box::pin(p.stop());
                            begin(stop.as_mut(), "the stop").await;
                            store.release().await;
                            match ended {
                                Some(ended) => ended.unwrap(),
                                None => now.await.unwrap(),
                            }
                            stop.await.unwrap();
                        }
                        assert_eq!(p.state(), RootState::Stopped, "the stop was lost");
                        (asked, asked_down) = (true, down);
                    }
                    T2Ev::Hold => {
                        hold.forget_permits(usize::MAX);
                    }
                    T2Ev::Release => hold.add_permits(1 << 20),
                    T2Ev::Down => {
                        e.set_up(false);
                        down = true;
                    }
                    T2Ev::Up => {
                        (down, asked_down) = (false, false);
                        e.set_up(true);
                        p.set_sources(sources.clone(), false);
                    }
                    T2Ev::Pause => {
                        p.pause().await.unwrap();
                        assert_eq!(p.state(), RootState::Paused(PauseWhy::User));
                    }
                    T2Ev::Resume => {
                        p.resume().await.unwrap();
                        assert!(!matches!(
                            p.state(),
                            RootState::Stopped | RootState::Paused(PauseWhy::User)
                        ));
                    }
                    T2Ev::Stop => {
                        p.stop().await.unwrap();
                        assert_eq!(p.state(), RootState::Stopped, "stop works from every state");
                    }
                    T2Ev::Restart => {
                        end(p, state.path()).await;
                        p = reopen(sources.clone()).await;
                        p.start_tier2();
                    }
                    T2Ev::Install => {
                        if sources.len() == 1 {
                            sources.push(second.clone());
                        }
                        p.set_sources(sources.clone(), false);
                    }
                }
                if asked_down {
                    assert!(
                        now_is_kept(&p).await,
                        "`index now` ended while the source is down"
                    );
                }
                // every state has its reason: a failure its fault's words, a root's pause its why
                if let Tier2::Failed { reason, .. } = &p.status().borrow().tier2 {
                    assert!(!reason.detail().is_empty(), "{reason:?}");
                }
                if let Some(why) = p.state().why() {
                    assert!(!why.text().is_empty(), "{why:?}");
                }
            }
            // the source answers again and nothing is held: tier 2 settles
            e.set_up(true);
            hold.add_permits(1 << 20);
            p.set_sources(sources.clone(), false);
            until_settled(&p).await;
            // an index that is complete ends `index now`
            skuld::wait_until_async("the end of `index now`", 30, || async {
                (!now_is_kept(&p).await || p.status().borrow().tier2 != Tier2::Idle).then_some(())
            })
            .await;
            // a restart is idempotent: opened twice over the same state, the same state and keys missing
            end(p, state.path()).await;
            let once = reopen(sources.clone()).await;
            let (s1, m1) = (once.state(), missing(&once, &id).await);
            end(once, state.path()).await;
            let twice = reopen(sources.clone()).await;
            assert_eq!(
                (twice.state(), missing(&twice, &id).await),
                (s1, m1),
                "a restart is idempotent"
            );
            // stop works, and nothing is asked of the source after it
            twice.start_tier2();
            twice.stop().await.unwrap();
            assert_eq!(twice.state(), RootState::Stopped);
            let calls = e.calls();
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
            assert_eq!(e.calls(), calls, "a request after the stop");
            until(&twice, "held by the stop", |t| {
                *t == Tier2::Waiting(Wait::User)
            })
            .await;
        })
    })
    .unwrap();
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig { cases: 16, ..Default::default() })]

    /// Tier 2 over random events (the State rule's property): requests, holds, the source dying and coming back,
    /// pause, resume, stop, restarts and an install that changes the sources. Every state it publishes has its reason
    /// (a failure its typed fault; a wait its kind); once the source answers again it settles (ends, or waits on the
    /// user, or waits with a bound); stop works from wherever it is, and nothing is asked of the source after it; a
    /// restart is idempotent (opened twice, the same state and the same keys missing).
    #[test]
    fn tier2_ends_or_waits_and_stop_and_restart_hold(evs in proptest::collection::vec(t2_ev(), 1..12)) {
        tier2_over(evs);
    }
}

/// The two inputs whose stop was lost in a gate and in a check (2026-12-22, 2026-12-23): tier 2 ended an `index now` while
/// the user stopped the root. The order of the two is the machine's here; the rows below force it.
#[test]
fn a_stop_right_after_index_now_holds_in_the_cases_that_lost_it() {
    use T2Ev::{Down, Edit, IndexNow, Release, Restart, Resume, Stop, Up};
    tier2_over(vec![Down, Release, Release, Edit, IndexNow, Stop]);
    tier2_over(vec![
        IndexNow, Up, Restart, Resume, Resume, Down, Edit, IndexNow, Stop,
    ]);
}

/// A stop during an `index now` that is on already, and the input that failed a gate there (2026-12-23): the ask had
/// nothing to write, so it ended in its first poll while the store was held.
#[test]
fn a_stop_during_an_index_now_that_is_on_already_holds() {
    use T2Ev::{Edit, Hold, IndexNow, Install, NowWhileDown, Pause, StopDuringNow, Up};
    tier2_over(vec![NowWhileDown, StopDuringNow]);
    tier2_over(vec![
        Install,
        IndexNow,
        NowWhileDown,
        Install,
        Up,
        Hold,
        StopDuringNow,
        NowWhileDown,
        Edit,
        Pause,
        IndexNow,
    ]);
}

/// The input that failed when tier 2 was slow to end (2026-12-24): the close of the project came back before tier 2 had
/// ended, so the next open got the vector caches that had been closed. The rows of `search_manage/end.rs` force that order.
#[test]
fn a_restart_after_a_stop_during_index_now_has_open_caches() {
    use T2Ev::{Hold, IndexNow, Install, Pause, Release, Restart, Resume, StopDuringNow, Up};
    tier2_over(vec![
        Up,
        Hold,
        Resume,
        Restart,
        Hold,
        Release,
        Pause,
        IndexNow,
        StopDuringNow,
        Install,
    ]);
}

/// A project's store thread, held until [`HeldStore::release`]: each write that is asked meanwhile waits, in the order it
/// was asked. The questions' reads have threads of their own and do not wait.
struct HeldStore {
    release: std::sync::mpsc::Sender<()>,
    done: saman::Task<urdr::Result<()>>,
}

impl HeldStore {
    async fn of(p: &Project) -> HeldStore {
        let (held_tx, held) = tokio::sync::oneshot::channel();
        let (release, release_rx) = std::sync::mpsc::channel::<()>();
        let writer = p.store().store_thread();
        let done = saman::spawn("test-hold-store", async move {
            writer
                .read(move |_| {
                    held_tx.send(()).unwrap();
                    // the store thread is no runtime's: it takes its own token
                    saman::entry(|b| saman::recv(b, &release_rx).unwrap())
                        .expect("the store thread takes the token");
                    Ok(())
                })
                .await
        });
        held.await.unwrap();
        HeldStore { release, done }
    }

    async fn release(self) {
        self.release.send(()).unwrap();
        self.done.await.unwrap().unwrap();
    }
}

/// FUT polled once: its output when it ended there (it is not polled again then).
async fn polled_once<F: std::future::Future>(mut fut: std::pin::Pin<&mut F>) -> Option<F::Output> {
    std::future::poll_fn(|cx| {
        std::task::Poll::Ready(match fut.as_mut().poll(cx) {
            std::task::Poll::Ready(out) => Some(out),
            std::task::Poll::Pending => None,
        })
    })
    .await
}

/// FUT begins: it is polled once, waits, and is not polled again until the test awaits it.
async fn begin<F: std::future::Future>(fut: std::pin::Pin<&mut F>, what: &str) {
    assert!(polled_once(fut).await.is_none(), "{what} waits");
}

/// What P's store keeps of the user's state.
async fn kept(p: &Project) -> Option<String> {
    p.store().meta_get(manage::META_STATE).await.unwrap()
}

/// Whether P's store keeps `index now`.
async fn now_is_kept(p: &Project) -> bool {
    kept(p).await.is_some_and(|k| k.ends_with(" now"))
}

/// F with a project of no source and its root; tier 2 is not started, so every change of the user's state is F's.
fn with_a_quiet_project(f: impl AsyncFnOnce(&Project, &Path)) {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let root = repo(b, home.path(), "a", 3, false);
            let permits = Arc::new(Semaphore::new(100));
            let p = open(
                b,
                home.path(),
                state.path(),
                &root,
                vec![],
                &no_power(),
                &permits,
            )
            .await;
            f(&p, &root).await;
        })
    })
    .unwrap()
}

/// A stop that comes while a change of `index now` waits for the store holds, also when the stop's caller hears of its
/// end first: the value in memory ends as the store's. (How the property above lost its stop: the change of `index now`
/// wrote the state that it had read before the stop.)
#[test]
fn a_stop_during_a_change_of_index_now_holds() {
    with_a_quiet_project(async |p, _| {
        let store = HeldStore::of(p).await;
        let mut now = Box::pin(p.index_now());
        begin(now.as_mut(), "index now").await;
        let mut stop = Box::pin(p.stop());
        begin(stop.as_mut(), "the stop").await;
        store.release().await;
        stop.await.unwrap();
        now.await.unwrap();
        assert_eq!(p.state(), RootState::Stopped, "the stop was lost");
        assert_eq!(kept(p).await.as_deref(), Some("stopped now"));
    });
}

/// An `index now` that is on already has nothing to write: the ask ends while the store is held, and says nothing that the
/// store does not have.
#[test]
fn index_now_that_is_on_already_does_not_wait_for_the_store() {
    with_a_quiet_project(async |p, _| {
        p.index_now().await.unwrap();
        assert_eq!(kept(p).await.as_deref(), Some("on now"));
        let store = HeldStore::of(p).await;
        let again = stund::real::timeout(LIMIT, p.index_now()).await;
        store.release().await;
        again.expect("the ask waits for the store").unwrap();
        assert_eq!(kept(p).await.as_deref(), Some("on now"));
    });
}

/// The same two changes in the other order: an `index now` that comes while the stop waits for the store changes only its
/// own part, in the store too.
#[test]
fn index_now_during_a_stop_keeps_the_stop() {
    with_a_quiet_project(async |p, _| {
        let store = HeldStore::of(p).await;
        let mut stop = Box::pin(p.stop());
        begin(stop.as_mut(), "the stop").await;
        let mut now = Box::pin(p.index_now());
        begin(now.as_mut(), "index now").await;
        store.release().await;
        stop.await.unwrap();
        now.await.unwrap();
        assert_eq!(kept(p).await.as_deref(), Some("stopped now"));
        assert_eq!(p.state(), RootState::Stopped, "the stop was lost");
    });
}

/// A pause that comes while `index now` waits for the store keeps `index now`, in the store and in memory (the resume
/// writes what memory holds).
#[test]
fn a_pause_during_index_now_keeps_index_now() {
    with_a_quiet_project(async |p, _| {
        let store = HeldStore::of(p).await;
        let mut now = Box::pin(p.index_now());
        begin(now.as_mut(), "index now").await;
        let mut pause = Box::pin(p.pause());
        begin(pause.as_mut(), "the pause").await;
        store.release().await;
        now.await.unwrap();
        pause.await.unwrap();
        assert_eq!(kept(p).await.as_deref(), Some("paused now"));
        assert_eq!(p.state(), RootState::Paused(PauseWhy::User));
        p.resume().await.unwrap();
        assert_eq!(kept(p).await.as_deref(), Some("on now"));
    });
}

/// A tier 1 pass that found a change ends a stop, and only a stop: a pause that came before the pass's end is the user's
/// latest word, also while the pause is on its way to the store.
#[test]
fn a_pass_that_ends_a_stop_keeps_a_pause_that_came_first() {
    with_a_quiet_project(async |p, root| {
        p.stop().await.unwrap();
        eitri::fs::write_async(
            root.join("core/new.el"),
            ";;; new.el\n(defun new-run () 1)\n",
        )
        .await
        .unwrap();
        let store = HeldStore::of(p).await;
        let mut pause = Box::pin(p.pause());
        begin(pause.as_mut(), "the pause").await;
        store.release().await;
        let r = p.refresh_now().await.unwrap();
        assert!(r.files_changed > 0, "the pass found the new file");
        pause.await.unwrap();
        assert_eq!(kept(p).await.as_deref(), Some("paused"));
        assert_eq!(p.state(), RootState::Paused(PauseWhy::User));
    });
}

/// `search/index` goes on from a stop, and only from a stop: a pause that came after its look is the user's latest word,
/// also while the pause is on its way to the store.
#[test]
fn an_index_request_keeps_a_pause_that_came_first() {
    with_a_quiet_project(async |p, _| {
        p.stop().await.unwrap();
        let store = HeldStore::of(p).await;
        let mut pause = Box::pin(p.pause());
        begin(pause.as_mut(), "the pause").await;
        let mut index = Box::pin(p.go_on());
        begin(index.as_mut(), "the index request").await;
        store.release().await;
        pause.await.unwrap();
        index.await.unwrap();
        assert_eq!(kept(p).await.as_deref(), Some("paused"));
        assert_eq!(p.state(), RootState::Paused(PauseWhy::User));
    });
}

/// The other side: from a stop alone, `search/index` goes on, and `index now` is kept.
#[test]
fn an_index_request_ends_a_stop() {
    with_a_quiet_project(async |p, _| {
        p.index_now().await.unwrap();
        p.stop().await.unwrap();
        p.go_on().await.unwrap();
        assert_ne!(p.state(), RootState::Stopped);
        assert!(
            kept(p)
                .await
                .is_some_and(|kept| !kept.starts_with("stopped"))
        );
    });
}

/// F with a project of SOURCES on battery (tier 2 not started), and its sources' first identity.
fn on_battery_with(sources: Vec<Arc<Gated>>, f: impl AsyncFnOnce(&Project, &Path)) {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state, sys) = (
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
            );
            let root = repo(b, home.path(), "a", 5, false);
            let permits = Arc::new(Semaphore::new(1000));
            let p = open(
                b,
                home.path(),
                state.path(),
                &root,
                as_sources(&sources),
                &power(b, sys.path(), false),
                &permits,
            )
            .await;
            f(&p, &root).await;
        })
    })
    .unwrap()
}

fn as_sources(gated: &[Arc<Gated>]) -> Vec<Arc<dyn Source>> {
    gated.iter().map(|s| s.clone() as Arc<dyn Source>).collect()
}

/// A pass that found its source down says nothing of what is missing: `index now` stays on, so the source that is on this
/// machine works on battery, and it ends when each source answered and nothing is missing.
#[test]
fn a_source_that_is_down_keeps_index_now() {
    let (far, near) = (ident("far"), ident("near"));
    let e = Gated::named("far", SourceKind::Embed, &far, None);
    let local = Gated::named("near", SourceKind::LocalEngine, &near, None);
    e.set_up(false);
    on_battery_with(vec![e.clone()], async |p, _| {
        p.index_now().await.unwrap();
        p.start_tier2();
        until(p, "without a source", |t| {
            *t == Tier2::Waiting(Wait::NoSource(None))
        })
        .await;
        assert_eq!(kept(p).await.as_deref(), Some("on now"), "nobody looked");
        // the engine on this machine becomes a source: `index now` lets it work on battery
        p.set_sources(as_sources(&[e.clone(), local.clone()]), false);
        until(p, "done with the engine", |t| *t == Tier2::Idle).await;
        assert_eq!(missing(p, &near).await, 0, "the engine waited for AC");
        assert_eq!(
            kept(p).await.as_deref(),
            Some("on now"),
            "the far source did not answer"
        );
        // the far source answers: the index is complete
        e.set_up(true);
        p.set_sources(as_sources(&[e.clone(), local.clone()]), false);
        until_kept(p, "on").await;
        assert_eq!(
            missing(p, &far).await,
            0,
            "`index now` ended with keys missing"
        );
    });
}

/// The same for the look that a wake makes when tier 2 is idle: a probe that fails there ends nothing. No loop comes of it:
/// the source is asked again at its deadline or at an event, not before.
#[test]
fn a_probe_that_fails_on_a_wake_keeps_index_now() {
    let id = ident("main");
    let e = Gated::new(SourceKind::Embed, &id, None);
    on_battery_with(vec![e.clone()], async |p, _| {
        p.start_tier2();
        until(p, "idle", |t| *t == Tier2::Idle).await;
        assert_eq!(missing(p, &id).await, 0);
        e.set_up(false);
        p.index_now().await.unwrap();
        until_soon(p, "without a source", |t| {
            *t == Tier2::Waiting(Wait::NoSource(None))
        })
        .await;
        assert_eq!(
            kept(p).await.as_deref(),
            Some("on now"),
            "a failed probe ended it"
        );
        let probes = e.probes();
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            e.probes(),
            probes,
            "the source is asked with no event and no pause"
        );
        // it answers again (an event: the sources are set)
        e.set_up(true);
        p.set_sources(as_sources(std::slice::from_ref(&e)), false);
        until_kept(p, "on").await;
    });
}

/// An `index now` that comes while a look is on its way is newer than the look: the look does not end it. The next look does.
#[test]
fn an_index_now_during_a_look_outlives_the_look() {
    let e = Gated::new(SourceKind::Embed, &ident("main"), None);
    on_battery_with(vec![e.clone()], async |p, _| {
        p.start_tier2();
        until(p, "idle", |t| *t == Tier2::Idle).await;
        let gate = e.gate_probes();
        p.index_now().await.unwrap();
        gate.until_came(1).await;
        // the look waits in its probe; the user asks again
        p.index_now().await.unwrap();
        gate.add_permits(1);
        // the second ask's look waits in its probe: the first look has ended
        gate.until_came(2).await;
        assert_eq!(
            kept(p).await.as_deref(),
            Some("on now"),
            "an older look ended it"
        );
        gate.add_permits(1000);
        until_kept(p, "on").await;
    });
}

/// `index now` on an index that tier 1 has not built, or builds again, does not end: no key is missing only because no
/// chunk is there yet. It ends after the pass, also when the vectors were there already.
#[test]
fn index_now_waits_for_tier_1() {
    let id = ident("main");
    let e = Gated::new(SourceKind::Embed, &id, None);
    on_battery_with(vec![e.clone()], async |p, _| {
        p.start_tier2();
        until(p, "idle", |t| *t == Tier2::Idle).await;
        hrafn::reset(p.store()).await.unwrap();
        let gate = e.gate_probes();
        p.index_now().await.unwrap();
        gate.until_came(1).await;
        gate.add_permits(1);
        // the next probe comes after the look has ended; the wake gives one also when that look ended `index now`
        p.set_battery_engine(true);
        gate.until_came(2).await;
        assert_eq!(
            kept(p).await.as_deref(),
            Some("on now"),
            "an empty index is not complete"
        );
        gate.add_permits(1000);
        p.refresh_now().await.unwrap();
        until_kept(p, "on").await;
        assert_eq!(missing(p, &id).await, 0);
        // a file that waits for its pass is the same, and the pass that finds it unchanged ends the wait
        hrafn::state::mark_dirty(
            p.store(),
            &["core/a0.el".to_owned()],
            hrafn::state::Cause::Edit,
            1,
        )
        .await
        .unwrap();
        // the pass before left a wake: its look may be the first at the gate, and it finds the same
        let gate = e.gate_probes();
        p.index_now().await.unwrap();
        gate.until_came(1).await;
        gate.add_permits(1);
        gate.until_came(2).await;
        assert_eq!(
            kept(p).await.as_deref(),
            Some("on now"),
            "a file waits for tier 1"
        );
        gate.add_permits(1000);
        let r = p.refresh_now().await.unwrap();
        assert_eq!((r.files_changed, r.keys_missing), (0, 0));
        until_kept(p, "on").await;
    });
}

/// With a source that answers beside one that does not, `index now` waits for the second one, and that one is asked again at
/// its deadline: a remote source that comes back sends no event. The hub clock moves only by `advance`.
#[test]
fn index_now_asks_a_silent_source_again_at_its_deadline() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let root = repo(b, home.path(), "a", 5, false);
            let (far, near) = (ident("far"), ident("near"));
            let e = Gated::named("far", SourceKind::Embed, &far, None);
            let other = Gated::named("near", SourceKind::Embed, &near, None);
            e.set_up(false);
            let permits = Arc::new(Semaphore::new(1000));
            let p = open(
                b,
                home.path(),
                state.path(),
                &root,
                as_sources(&[e.clone(), other.clone()]),
                &no_power(),
                &permits,
            )
            .await;
            p.index_now().await.unwrap();
            p.start_tier2();
            until(&p, "idle", |t| *t == Tier2::Idle).await;
            assert_eq!(kept(&p).await.as_deref(), Some("on now"));
            e.set_up(true);
            let probes = e.probes();
            clock::advance(Duration::from_secs(1)).await;
            assert_eq!(e.probes(), probes, "asked before its deadline");
            clock::advance(PROBE_BACKOFF.first).await;
            until_kept(&p, "on").await;
            assert_eq!(missing(&p, &far).await, 0);
        })
    })
    .unwrap()
}

/// The row above in the order that a loaded machine gave (2026-12-23): the clock passes the source's deadline after tier 2
/// said its state and before it waits. The deadline is an instant, so the wait is over at once; a time left that became a
/// deadline there ended one advance late, and no later advance came to end it.
#[test]
fn a_clock_that_moves_before_the_wait_does_not_move_a_silent_sources_deadline() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let root = repo(b, home.path(), "a", 5, false);
            let (far, near) = (ident("far"), ident("near"));
            let e = Gated::named("far", SourceKind::Embed, &far, None);
            let other = Gated::named("near", SourceKind::Embed, &near, None);
            e.set_up(false);
            let permits = Arc::new(Semaphore::new(1000));
            let p = open(
                b,
                home.path(),
                state.path(),
                &root,
                as_sources(&[e.clone(), other.clone()]),
                &no_power(),
                &permits,
            )
            .await;
            p.index_now().await.unwrap();
            let hold = p.hold_rounds();
            p.start_tier2();
            // the first round's wait ends at once: the wake of `index_now` is stored from before the start. The second
            // round's wait has only the deadline to end it
            hold.reached(1).await;
            hold.let_go();
            hold.reached(2).await;
            assert_eq!(
                e.probes(),
                1,
                "asked once, and not again before its deadline"
            );
            e.set_up(true);
            clock::advance(PROBE_BACKOFF.first).await;
            assert_eq!(e.probes(), 1, "tier 2 is still at the hold");
            // this round, and each one after it
            for _ in 0..100 {
                hold.let_go();
            }
            until_kept(&p, "on").await;
            assert_eq!(missing(&p, &far).await, 0);
        })
    })
    .unwrap()
}

/// The other order that a loaded machine gave: the deadline passes in the middle of a round. The round did not ask the
/// source, which was in its backoff at the round's start; the look at the round's end finds that it answers and that its
/// keys are missing. That is the next round's work, so the next round comes at once: no event and no other clock starts it.
#[test]
fn a_source_whose_deadline_passes_in_a_round_is_the_next_rounds() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let root = repo(b, home.path(), "a", 5, false);
            let (far, near) = (ident("far"), ident("near"));
            let e = Gated::named("far", SourceKind::Embed, &far, None);
            let other = Gated::named("near", SourceKind::Embed, &near, None);
            e.set_up(false);
            let permits = Arc::new(Semaphore::new(1000));
            let p = open(
                b,
                home.path(),
                state.path(),
                &root,
                as_sources(&[e.clone(), other.clone()]),
                &no_power(),
                &permits,
            )
            .await;
            p.index_now().await.unwrap();
            let hold = p.hold_rounds();
            p.start_tier2();
            hold.reached(1).await;
            // the wake of `index_now`, stored from before the start, ends the first wait: its look probes `near` once, then
            // the second round passes `far` by and stops at its own probe of `near`
            let gate = other.gate_probes();
            gate.add_permits(1);
            hold.let_go();
            gate.until_came(2).await;
            assert_eq!(e.probes(), 1, "in its backoff: the round did not ask it");
            e.set_up(true);
            clock::advance(PROBE_BACKOFF.first).await;
            gate.add_permits(1000);
            for _ in 0..100 {
                hold.let_go();
            }
            until_kept(&p, "on").await;
            assert_eq!(missing(&p, &far).await, 0);
        })
    })
    .unwrap()
}

/// Work that a round could not do is no reason for another round: a source that answers its probe and refuses the texts
/// leaves its keys missing, and tier 2 waits for the retry's deadline. A round before it would stop at the hold, which
/// lets only the two rounds go that the ask and its wake give, and `index now` would not end.
#[test]
fn work_that_a_round_could_not_do_waits_for_its_deadline() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let root = repo(b, home.path(), "a", 5, false);
            let id = ident("main");
            let e = Gated::named("e", SourceKind::Embed, &id, None);
            e.refuse(true);
            let permits = Arc::new(Semaphore::new(1000));
            let p = open(
                b,
                home.path(),
                state.path(),
                &root,
                as_sources(std::slice::from_ref(&e)),
                &no_power(),
                &permits,
            )
            .await;
            p.index_now().await.unwrap();
            let hold = p.hold_rounds();
            p.start_tier2();
            hold.reached(1).await;
            hold.let_go();
            hold.reached(2).await;
            let Tier2::Failed {
                retry_at: Some(at), ..
            } = p.status().borrow().tier2.clone()
            else {
                panic!("a failure with its retry: {:?}", p.status().borrow().tier2);
            };
            hold.let_go();
            clock::barrier().await;
            e.refuse(false);
            clock::advance(at.saturating_duration_since(clock::now())).await;
            until_kept(&p, "on").await;
            assert_eq!(missing(&p, &id).await, 0);
        })
    })
    .unwrap()
}

/// A pause or a stop by hand ends the work of an `index now` at once, also while the source is down: nothing is asked of the
/// source after it. The ask is kept for the resume.
#[test]
fn a_pause_and_a_stop_hold_an_index_now_that_waits_for_its_source() {
    let e = Gated::new(SourceKind::Embed, &ident("main"), None);
    e.set_up(false);
    on_battery_with(vec![e.clone()], async |p, _| {
        p.index_now().await.unwrap();
        p.start_tier2();
        until(p, "without a source", |t| {
            *t == Tier2::Waiting(Wait::NoSource(None))
        })
        .await;
        p.pause().await.unwrap();
        assert_eq!(p.state(), RootState::Paused(PauseWhy::User));
        skuld::wait_until_async("the loop holds", 10, || async {
            (p.tier2_loop() == Tier2::Waiting(Wait::User)).then_some(())
        })
        .await;
        assert_eq!(kept(p).await.as_deref(), Some("paused now"));
        let probes = e.probes();
        e.set_up(true);
        p.set_sources(as_sources(std::slice::from_ref(&e)), false);
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            (e.probes(), e.calls()),
            (probes, 0),
            "asked after the pause"
        );
        p.stop().await.unwrap();
        assert_eq!(p.state(), RootState::Stopped);
        assert_eq!(kept(p).await.as_deref(), Some("stopped now"));
        assert_eq!((e.probes(), e.calls()), (probes, 0), "asked after the stop");
        p.resume().await.unwrap();
        until_kept(p, "on").await;
        assert!(e.calls() > 0, "the ask goes on after the resume");
    });
}

/// F on the hub's virtual clock and runtime (as `search_index.rs`'s), one F at a time; this process's clock is virtual
/// from here on.
fn on_hub_runtime<F: std::future::Future>(f: F) -> F::Output {
    use std::sync::OnceLock;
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

/// Pattern C (the first real run, Wave 10). An index that waits because no source answers its probe goes on when one
/// answers again, with no call to wake it: a remote source can come back unannounced and sends no event, so tier 2 asks
/// that source again at its probe deadline ([`PROBE_BACKOFF`]; the events of an install or the engine wake it at once
/// instead). The hub clock moves only by `advance`: before the deadline the index still waits, after it the vectors are
/// written.
#[test]
fn no_embedder_waits_then_resumes_when_one_answers() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let root = repo(b, home.path(), "a", 5, false);
            let id = ident("main");
            let e = Gated::new(SourceKind::Embed, &id, None);
            e.set_up(false);
            let permits = Arc::new(Semaphore::new(1000));
            let p = open(
                b,
                home.path(),
                state.path(),
                &root,
                vec![e.clone()],
                &no_power(),
                &permits,
            )
            .await;
            p.start_tier2();
            until(&p, "settled", |t| *t != Tier2::Waiting(Wait::User)).await;
            assert_eq!(p.state(), RootState::Paused(PauseWhy::NoEmbedder));
            assert!(missing(&p, &id).await > 0);
            e.set_up(true);
            clock::advance(Duration::from_secs(1)).await;
            assert!(
                missing(&p, &id).await > 0,
                "it went on before the probe was due"
            );
            clock::advance(PROBE_BACKOFF.first).await;
            until(&p, "idle", |t| *t == Tier2::Idle).await;
            assert_eq!(missing(&p, &id).await, 0);
            assert_eq!(p.state(), RootState::Idle);
        })
    })
    .unwrap()
}

/// Pattern C (viewer Task 25). The root's state is a store on the bus, `hrafn-state/<id>`: a pause is one change of it
/// (the delta names the root), and a resume is a later one. A new subscriber hears one resync first, and the pause
/// makes no other change: the state moved once.
#[test]
fn a_pause_publishes_one_change_and_a_resume_another() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let root = repo(b, home.path(), "a", 3, false);
            let permits = Arc::new(Semaphore::new(100));
            let p = open(
                b,
                home.path(),
                state.path(),
                &root,
                Vec::new(),
                &no_power(),
                &permits,
            )
            .await;
            let bus = straumr::Bus::new(straumr::Limits::default());
            p.publish_to(bus.clone()).await.unwrap();
            let store = straumr::StoreId::from(format!("hrafn-state/{}", p.id()).as_str());
            let mut sub = bus.subscribe([straumr::Cursor::start(store.clone())]);
            assert!(
                matches!(sub.next().await, straumr::Delivery::Resync(_)),
                "a new subscriber is sent to the head first"
            );
            assert_eq!(p.state(), RootState::Paused(PauseWhy::NoEmbedder));
            p.pause().await.unwrap();
            let straumr::Delivery::Change(paused) = sub.next().await else {
                panic!("the pause is a change");
            };
            assert_eq!(paused.store, store);
            assert_eq!(
                paused.delta,
                straumr::Delta::State {
                    roots: std::iter::once(p.id().to_owned()).collect()
                }
            );
            assert!(sub.try_next().is_none(), "the pause moved the state once");
            p.resume().await.unwrap();
            let straumr::Delivery::Change(resumed) = sub.next().await else {
                panic!("the resume is a change");
            };
            assert!(
                resumed.version > paused.version,
                "{resumed:?} after {paused:?}"
            );
            assert_eq!(resumed.instance_id, paused.instance_id);
        })
    })
    .unwrap()
}

/// The longest a test of the real gauge waits for a state that must come; past it the row fails on its assertion.
const SHORT: Duration = Duration::from_secs(10);

/// Pattern C (B4: the real gauge). With the store's own gauge and the hub's WAL and depth limits (the disk's speed is out
/// of it), tier 2 of a quiet machine runs to its end: the store's gauge has heard the pass and nothing is held by it.
#[test]
fn tier_2_runs_to_its_end_under_the_real_pressure_gauge() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state, sys) = (
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
            );
            let root = repo(b, home.path(), "a", 5, false);
            let id = ident("builtin");
            let local = Gated::new(SourceKind::Builtin, &id, None);
            let permits = Arc::new(Semaphore::new(1000));
            let host = machine(b, sys.path(), 0.5, 4, 500 * GB, 1000 * GB);
            let sources: Vec<Arc<dyn Source>> = vec![local.clone()];
            let hour = std::time::Duration::from_secs(3600);
            let p = open_judged(
                b,
                home.path(),
                state.path(),
                &root,
                (sources, &host, &permits),
                // the gauge is the store's own and hears the pass, but the disk's speed is out of its judgement (a
                // loaded build machine read "commits take 196 ms" and held tier 2 past the wait, 2026-12-18): the speed
                // is the slow-commit row's, with a forced commit time
                Some(urdr::pressure::Limits {
                    commit_slow: hour,
                    commit_stall: hour,
                    queue_slow: hour,
                    ..urdr::pressure::Limits::DEFAULT
                }),
            )
            .await;
            p.start_tier2();
            let mut rx = p.status();
            let done = stund::real::timeout(SHORT, rx.wait_for(|s| s.tier2 == Tier2::Idle)).await;
            assert!(
                done.is_ok(),
                "tier 2 stays {:?} on a quiet machine",
                p.status().borrow().tier2
            );
            assert!(!local.texts().is_empty());
            // the real gauge heard the pass's own events; what it reads is the disk's, so no speed is asserted
            let r = p.store().pressure();
            assert!(
                r.seen_at.is_some(),
                "the store's gauge heard nothing of the pass: {r:?}"
            );
        })
    })
    .unwrap()
}

/// Pattern C (B4: a real WAL past the limit, a paused index that must resume). One real write leaves the project's WAL
/// file larger than the hard limit; the store's thread checkpoints it, so no frame is pending, and fast commits follow.
/// Tier 2, started after that, must go on and end; it stays held by the store when the gauge reads the file's size.
#[test]
fn tier_2_resumes_when_a_checkpoint_left_the_wal_file_past_the_hard_limit() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state, sys) = (
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
            );
            let root = repo(b, home.path(), "a", 5, false);
            let id = ident("builtin");
            let local = Gated::new(SourceKind::Builtin, &id, None);
            let permits = Arc::new(Semaphore::new(1000));
            let host = machine(b, sys.path(), 0.5, 4, 500 * GB, 1000 * GB);
            // past `WAL_SOFT` (4 MiB), so a checkpoint runs, and under the one write's size. The question is the WAL's
            // alone: the disk's speed (a commit's time, a request's age) and the state's hold (its own test, urdr's) are
            // out of it, so the verdict is the same on a slow machine and inside the 10 s the test waits
            let hour = std::time::Duration::from_secs(3600);
            let limits = urdr::pressure::Limits {
                wal_warn: 6 << 20,
                wal_hard: 8 << 20,
                commit_slow: hour,
                commit_stall: hour,
                queue_slow: hour,
                hold: std::time::Duration::ZERO,
                ..urdr::pressure::Limits::DEFAULT
            };
            let sources: Vec<Arc<dyn Source>> = vec![local.clone()];
            let p = open_judged(
                b,
                home.path(),
                state.path(),
                &root,
                (sources, &host, &permits),
                Some(limits),
            )
            .await;
            let chunks: Vec<hrafn::ChunkIn> = (0..12)
                .map(|i| {
                    let text = format!("{i:02}{}", "x".repeat(1 << 20));
                    hrafn::ChunkIn {
                        start: 0,
                        end: text.len() as u32,
                        line_start: 1,
                        line_end: 1,
                        symbol: None,
                        key: hrafn::chunk_key(&text),
                        embed: false,
                        embed_text: text,
                        symbols: String::new(),
                        doc: String::new(),
                        body: String::new(),
                    }
                })
                .collect();
            p.store()
                .replace_chunks("big.txt", "b", chunks, Vec::new())
                .await
                .unwrap();
            for i in 0..24 {
                p.store().meta_set("k", &i.to_string()).await.unwrap();
            }
            p.start_tier2();
            let mut rx = p.status();
            let done = stund::real::timeout(SHORT, rx.wait_for(|s| s.tier2 == Tier2::Idle)).await;
            assert!(
                done.is_ok(),
                "tier 2 stays {:?}: the store reads {:?} with no frame pending",
                p.status().borrow().tier2,
                p.store().pressure().pressure
            );
            assert!(!local.texts().is_empty());
        })
    })
    .unwrap()
}
