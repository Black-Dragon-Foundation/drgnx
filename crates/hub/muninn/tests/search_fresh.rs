//! Fresh vectors (Hrafn redesign H3, "vectors as fresh as grep"): the dirty set embedded at query time (Task 34), a
//! saved file embedded on save (Task 35), and on battery the fresh edits embedded while the backlog waits (Task 36).
//!
//! The project, its store, its caches and tier 2 are the real ones. What stands in is the embedder (`Meaning`: a text
//! about a suitcase points one way, every other text another, so a question finds the new text by its vector only), a
//! watcher (`Feed`: the test sends its events) and, for the battery, a stand-in sysfs.
//!
//! test-pattern: gated (B) for time: the hub's virtual clock, moved by the test (`clock::advance`, which returns once
//! the woken tasks have parked); handshake (C) for the embedder's calls and tier 2's published status. A wait bounds a
//! failure only, on real time (`real_bound`).
#![cfg(feature = "test-hooks")]

use eykt::clock;
use hrafn::{KeyKind, QuantRow, Query, Scope, WatchEvent};
use hrafn_embed::fingerprint::{Identity, builtin_record};
use muninn::search::project::{
    Fault, FreshWhy, GATE_WAIT, Project, ProjectSpec, Status, Tier2, Wait,
};
use muninn::search::send::Gate;
use muninn::search::sources::{Item, Source, SourceKind};
use muninn::search::{EMBED_TEXT_VERSION, TEST_TINY};
use norn::deny::SharedDeny;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tempfile::TempDir;
use urdr::graph::search::{BoxFuture, EmbedError};

const DIMS: usize = 8;
/// The longest a wait may take before the row fails (real time: it bounds a failure only).
const BOUND: Duration = Duration::from_secs(30);
/// The new function the edits add, and a question that shares none of its words.
const SUITCASE: &str =
    "(defun pack-the-suitcase () \"Shirts, socks and a toothbrush into the bag.\" 1)\n";
const QUESTION: &str = "luggage for the holiday";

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

/// F, or none once LIMIT of real time has passed (the virtual clock does not move by itself).
async fn real_bound<F: std::future::Future>(limit: Duration, f: F) -> Option<F::Output> {
    let mut f = std::pin::pin!(f);
    let mut s = std::pin::pin!(stund::real::sleep(limit));
    std::future::poll_fn(|cx| {
        if let std::task::Poll::Ready(v) = f.as_mut().poll(cx) {
            return std::task::Poll::Ready(Some(v));
        }
        if s.as_mut().poll(cx).is_ready() {
            return std::task::Poll::Ready(None);
        }
        std::task::Poll::Pending
    })
    .await
}

fn ident() -> Identity {
    ident_of("fresh")
}

/// The test model's identity under the name MODEL (another name, another fingerprint).
fn ident_of(model: &str) -> Identity {
    let mut r = builtin_record(&TEST_TINY, EMBED_TEXT_VERSION);
    r.model_id = model.into();
    Identity::new(r, model)
}

/// The vector of a text: about a suitcase, or not.
fn meaning(text: &str) -> Vec<f32> {
    let mut v = vec![0.0; DIMS];
    v[usize::from(!text.contains("suitcase"))] = 1.0;
    v
}

/// The embedder: [`meaning`]; with a DELAY each call takes that long on the hub's clock. Every text it was sent is
/// recorded, and each call is counted as it starts.
struct Meaning {
    kind: SourceKind,
    delay: Duration,
    ident: Identity,
    calls: AtomicUsize,
    texts: Mutex<Vec<String>>,
    /// Each embed call: when, on the test's clock, and whether it was refused.
    log: Mutex<Vec<(stund::Instant, bool)>>,
    /// While set, every call fails (a server that does not answer).
    down: std::sync::atomic::AtomicBool,
    /// While set, a request with a text that holds it fails.
    refuses: Mutex<Option<&'static str>>,
}

impl Meaning {
    fn new(kind: SourceKind, delay: Duration) -> Arc<Meaning> {
        Meaning::of(kind, delay, ident())
    }

    fn of(kind: SourceKind, delay: Duration, ident: Identity) -> Arc<Meaning> {
        Arc::new(Meaning {
            kind,
            delay,
            ident,
            calls: AtomicUsize::new(0),
            texts: Mutex::new(Vec::new()),
            log: Mutex::new(Vec::new()),
            down: false.into(),
            refuses: Mutex::new(None),
        })
    }

    fn texts(&self) -> Vec<String> {
        saman::lock(&self.texts).clone()
    }
}

impl Source for Meaning {
    fn id(&self) -> &str {
        "meaning"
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
        1
    }
    fn lookup<'a>(
        &'a self,
        _kind: KeyKind,
        keys: &'a [[u8; 32]],
        _gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Option<QuantRow>>, EmbedError>> {
        Box::pin(async move { Ok(vec![None; keys.len()]) })
    }
    fn embed<'a>(
        &'a self,
        items: &'a [Item],
        _overriding: bool,
        gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(async move {
            let _permit = gate.may().await.map_err(|held| EmbedError(held.0))?;
            self.calls.fetch_add(1, Ordering::SeqCst);
            let down = self.down.load(Ordering::SeqCst);
            saman::lock(&self.log).push((clock::now(), down));
            if down {
                return Err(EmbedError("meaning does not answer".into()));
            }
            if !self.delay.is_zero() {
                clock::sleep(self.delay).await;
            }
            let refuses = *saman::lock(&self.refuses);
            if refuses.is_some_and(|word| items.iter().any(|(_, _, t)| t.contains(word))) {
                return Err(EmbedError("meaning refuses a text".into()));
            }
            saman::lock(&self.texts).extend(items.iter().map(|(_, _, t)| t.clone()));
            Ok(items.iter().map(|(_, _, t)| meaning(t)).collect())
        })
    }
    fn probe(&self) -> BoxFuture<'_, Result<Identity, EmbedError>> {
        Box::pin(async move { Ok(self.ident.clone()) })
    }
}

/// A watcher the test feeds: the events it sends are the project's.
struct Feed {
    rx: Mutex<Option<Receiver<WatchEvent>>>,
    /// The stream's sender, for a watcher that proves its events: a cookie comes back at once, after every event sent.
    proof: Option<Sender<WatchEvent>>,
    cookies: Arc<Cookies>,
}

/// The cookies of a [`Feed`], for a test that loses them.
#[derive(Default)]
struct Cookies {
    /// How many were asked for: the next one's id.
    asked: std::sync::atomic::AtomicU64,
    /// While set, a cookie's event does not come.
    lost: std::sync::atomic::AtomicBool,
    /// The next cookie's file is made only when this has a word, or its sender is gone (a slow disk).
    slow: Mutex<Option<Receiver<()>>>,
    /// The next cookie's file is not made at all.
    fails: std::sync::atomic::AtomicBool,
    /// The ones that the project gave up.
    forgotten: Mutex<Vec<u64>>,
}

impl hrafn::Watch for Feed {
    fn events(&self) -> Receiver<WatchEvent> {
        saman::lock(&self.rx).take().unwrap_or_else(|| channel().1)
    }
    fn add_tree(
        &self,
        _b: &saman::Blocking,
        _spec: hrafn::TreeSpec,
    ) -> Result<(), hrafn::AddError> {
        Ok(())
    }
    fn remove_tree(&self, _key: &str) {}
    fn cookie(&self, b: &saman::Blocking, key: &str) -> Option<u64> {
        let tx = self.proof.as_ref()?;
        let id = self.cookies.asked.fetch_add(1, Ordering::SeqCst);
        let slow = saman::lock(&self.cookies.slow).take();
        if let Some(slow) = slow {
            annall::done(saman::recv(b, &slow), "a slow disk");
        }
        if self.cookies.fails.swap(false, Ordering::SeqCst) {
            return None;
        }
        if !self.cookies.lost.load(Ordering::SeqCst) {
            tx.send(WatchEvent::Cookie {
                tree: key.into(),
                id,
            })
            .ok()?;
        }
        Some(id)
    }
    fn forget_cookie(&self, _b: &saman::Blocking, _key: &str, id: u64) {
        saman::lock(&self.cookies.forgotten).push(id);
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

/// A sysfs with the AC adapter and a battery, on AC or not.
fn power(b: &saman::Blocking, on_ac: bool) -> TempDir {
    let d = tempfile::tempdir().unwrap();
    let ps = d.path().join("class/power_supply");
    for (name, ty, online) in [
        ("AC", "Mains", if on_ac { "1" } else { "0" }),
        ("BAT0", "Battery", "1"),
    ] {
        eitri::fs::create_dir_all(b, ps.join(name)).unwrap();
        eitri::fs::write(b, ps.join(name).join("type"), format!("{ty}\n")).unwrap();
        eitri::fs::write(b, ps.join(name).join("online"), format!("{online}\n")).unwrap();
    }
    d
}

/// A project of three files (one commit) in HOME/src/p, indexed (tier 1), with SOURCES; tier 2 takes PERMITS passes.
struct Fx {
    _home: TempDir,
    _state: TempDir,
    root: PathBuf,
    p: Arc<Project>,
}

async fn fixture(
    b: &saman::Blocking,
    sources: Vec<Arc<dyn Source>>,
    power_root: &Path,
    permits: usize,
) -> Fx {
    // the tests wait for tier 2's work: the speed of the machine's disk must not hold it (`StoreSlow`)
    let never = Some(urdr::pressure::Limits::never_moved());
    fixture_judged(b, sources, (power_root, permits), never).await
}

/// [`fixture`] with the store's pressure judged by LIMITS (none: the real gauge, as a hub has it); POWER is the power
/// root and the permits.
async fn fixture_judged(
    b: &saman::Blocking,
    sources: Vec<Arc<dyn Source>>,
    power: (&Path, usize),
    limits: Option<urdr::pressure::Limits>,
) -> Fx {
    let (power_root, permits) = power;
    let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let root = home.path().join("src/p");
    eitri::fs::create_dir_all_async(root.join("core"))
        .await
        .unwrap();
    git(b, &root, &["init", "-q", "-b", "main"]);
    for (i, word) in ["alpha", "beta", "gamma"].iter().enumerate() {
        eitri::fs::write_async(
            root.join(format!("core/{word}.el")),
            format!(";;; {word}.el\n(defun {word}-run () \"Run {word}.\" {i})\n"),
        )
        .await
        .unwrap();
    }
    git(b, &root, &["add", "-A"]);
    git(b, &root, &["commit", "-q", "-m", "three files"]);
    let p = open_at(
        b,
        (home.path(), state.path()),
        (power_root, permits),
        limits,
        hrafn::Config::default(),
    )
    .await;
    p.refresh_now().await.unwrap();
    p.add_sources(sources);
    Fx {
        _home: home,
        _state: state,
        root,
        p,
    }
}

/// The project of HOME/src/p with its state in STATE, under the settings CONFIG.
async fn open_at(
    b: &saman::Blocking,
    dirs: (&Path, &Path),
    power: (&Path, usize),
    limits: Option<urdr::pressure::Limits>,
    config: hrafn::Config,
) -> Arc<Project> {
    let ((home, state), (power_root, permits)) = (dirs, power);
    let deny = SharedDeny::load(b, home, &home.join(".config/drgnx"));
    // the user bypasses the problem of a list that has one
    if let Err(broken) = deny.held().search() {
        assert!(deny.bypass(broken.mark()));
    }
    let p = Project::open(ProjectSpec {
        door: Arc::new(norn::project::Door::in_dir(b, state)),
        root: home.join("src/p"),
        caches: muninn::search::caches::Caches::new(state),
        state: state.to_path_buf(),
        deny,
        parsers: muninn::parse_worker::test_parsers(b),
        config,
        embedders: Vec::new(),
        power_root: power_root.to_path_buf(),
        base: None,
        test_permits: Some(Arc::new(tokio::sync::Semaphore::new(permits))),
        test_pressure: limits,
    })
    .await
    .map(Arc::new)
    .unwrap();
    // these tests judge a complete answer: a query waits for the passes and checks that it starts
    p.set_gate_wait(BOUND);
    p
}

/// FX's project ended as a killed hub ends it (nothing of it runs on) and opened again over the same state, with
/// SOURCES; BETWEEN runs while it is closed.
async fn reopen(
    b: &saman::Blocking,
    fx: Fx,
    sources: Vec<Arc<dyn Source>>,
    power_root: &Path,
    permits: usize,
    between: impl FnOnce(&Path),
) -> Fx {
    let power = (power_root, permits);
    reopen_under(b, fx, sources, power, hrafn::Config::default(), between).await
}

/// [`reopen`] under the settings CONFIG.
async fn reopen_under(
    b: &saman::Blocking,
    fx: Fx,
    sources: Vec<Arc<dyn Source>>,
    power: (&Path, usize),
    config: hrafn::Config,
    between: impl FnOnce(&Path),
) -> Fx {
    let Fx {
        _home: home,
        _state: state,
        root,
        p,
    } = fx;
    // the project's one end: nothing of it runs on, and its store's thread is joined, so the next open in this process
    // finds the file's lease free (a killed hub frees it with the process; a drop on the runtime only asks the thread)
    p.close().await;
    drop(p);
    between(&root);
    // the tests wait for tier 2's work: the speed of the machine's disk must not hold it (`StoreSlow`)
    let never = Some(urdr::pressure::Limits::never_moved());
    let p = open_at(b, (home.path(), state.path()), power, never, config).await;
    p.add_sources(sources);
    Fx {
        _home: home,
        _state: state,
        root,
        p,
    }
}

/// The paths of the project's dirty set.
async fn dirty(p: &Project) -> Vec<String> {
    hrafn::state::dirty(p.store())
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.path)
        .collect()
}

/// Until F holds, the clock moved 10 ms at a time (a failure bound of real time).
async fn until(what: &str, f: impl Fn() -> bool) {
    assert!(reached(f).await, "never: {what}");
}

/// [`until`] for a test that says more than the name of what never came.
async fn reached(f: impl Fn() -> bool) -> bool {
    real_bound(BOUND, async {
        while !f() {
            clock::advance(Duration::from_millis(10)).await;
            stund::real::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .is_some()
}

/// What tier 2 and its source did, for a wait that never ended: each call's age on the test's clock and whether it was
/// refused (a source's backoff runs from its refused call), the loop, the status, the chains, the rows and the disks.
async fn tier2_said(p: &Project, m: &Meaning) -> String {
    let now = clock::now();
    let calls: Vec<(Duration, bool)> = saman::lock(&m.log)
        .iter()
        .map(|(at, down)| (now.saturating_duration_since(*at), *down))
        .collect();
    let status = p.status().borrow().clone();
    format!(
        "calls (age, refused): {calls:?}\nanswered texts: {}\nloop: {:?}\nstatus: {status:?}\nchains: {:?}\n\
         dirty: {:?}\nlacking: {:?}\nstores: {:?}",
        m.texts().len(),
        p.tier2_loop(),
        p.chains(),
        dirty(p).await,
        lacking(p).await,
        p.store_pressures().await,
    )
}

/// REL with TEXT appended.
fn append(b: &saman::Blocking, root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    let mut t = eitri::fs::read_to_string(b, &path).unwrap();
    t.push_str(text);
    eitri::fs::write(b, &path, t).unwrap();
}

/// The texts the project's cache of the test model still lacks.
async fn lacking(p: &Project) -> Vec<String> {
    let cache = p.cache(&ident()).await.unwrap();
    hrafn::missing(p.store(), &cache, 10_000)
        .await
        .unwrap()
        .into_iter()
        .map(|(_, _, t)| t)
        .collect()
}

/// The question asked as `search/query` asks it, its vector [`meaning`]'s.
async fn ask(p: &Project) -> hrafn::Answer {
    let cache = p.cache(&ident()).await.unwrap();
    let q = Query {
        text: QUESTION.into(),
        scope: Scope::Code,
        k: 10,
        path_weight: hrafn::query::PATH_WEIGHT,
        dir_weight: hrafn::query::DIR_WEIGHT,
    };
    hrafn::search(
        p.store(),
        &q,
        hrafn::View::Base,
        Some((&cache, meaning("suitcase").as_slice())),
        &hrafn::now_with(|_, _| None),
    )
    .await
    .unwrap()
}

/// Until tier 2 publishes a status F accepts.
async fn status_until(p: &Project, what: &str, f: impl Fn(&Status) -> bool) -> Status {
    let mut rx = p.status();
    let got = real_bound(BOUND, rx.wait_for(|s| f(s))).await;
    let got =
        got.unwrap_or_else(|| panic!("tier 2 never: {what} (now {:?})", *p.status().borrow()));
    got.unwrap().clone()
}

// ---- Task 34: the dirty set embedded at query time ----

/// B4: the real gauge. The fresh step of a query embeds an edit while the store's pressure is the real gauge's, and the
/// store's gauge has heard the pass (its reading is the disk's, never asserted).
#[test]
fn the_fresh_step_embeds_an_edit_under_the_real_pressure_gauge() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let m = Meaning::new(SourceKind::LocalEngine, Duration::ZERO);
            let fx = fixture_judged(b, vec![m.clone()], (Path::new("/nonexistent"), 0), None).await;
            append(b, &fx.root, "core/alpha.el", SUITCASE);
            fx.p.fresh_for_query().await.unwrap();
            let cache = fx.p.cache(&ident()).await.unwrap();
            let done =
                fx.p.embed_dirty(&cache, Duration::from_millis(150))
                    .await
                    .unwrap();
            assert_eq!(done.left, 0, "{done:?}");
            assert!(done.embedded > 0, "{done:?}");
            // the real gauge heard the pass's own events; what it reads is the disk's, so no speed is asserted
            let r = fx.p.store().pressure();
            assert!(
                r.seen_at.is_some(),
                "the store's gauge heard nothing of the pass: {r:?}"
            );
        })
    })
    .unwrap()
}

/// Task 34. An edit, then a question at once: the query's fresh step embeds the edited file's new keys (tier 2 never
/// runs here), and the question finds the new function by its vector.
#[test]
fn a_query_right_after_an_edit_finds_the_new_text_by_meaning() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let m = Meaning::new(SourceKind::LocalEngine, Duration::ZERO);
            let fx = fixture(b, vec![m.clone()], Path::new("/nonexistent"), 0).await;
            append(b, &fx.root, "core/alpha.el", SUITCASE);
            fx.p.fresh_for_query().await.unwrap();
            let cache = fx.p.cache(&ident()).await.unwrap();
            let done =
                fx.p.embed_dirty(&cache, Duration::from_millis(150))
                    .await
                    .unwrap();
            assert_eq!(done.left, 0, "{done:?}");
            assert!(done.embedded > 0, "{done:?}");
            let a = ask(&fx.p).await;
            let first = a.hits.first().unwrap_or_else(|| panic!("no hit: {a:?}"));
            assert_eq!(first.path, "core/alpha.el", "{:?}", a.hits);
            assert!(
                first.routes.contains(&"vector"),
                "found by its vector: {:?}",
                first.routes
            );
            assert!(
                m.texts()
                    .iter()
                    .all(|t| !t.contains("beta-run") && !t.contains("gamma-run")),
                "only the edited file's keys: {:?}",
                m.texts()
            );
        })
    })
    .unwrap()
}

/// Task 34. A dirty set larger than the time limit embeds what fits, answers in time and names the rest: each call
/// takes 50 ms on the hub's clock, the limit is 125 ms, so two keys go in and the third call is cut off.
#[test]
fn a_dirty_set_over_the_limit_answers_in_time_and_names_the_rest() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let m = Meaning::new(SourceKind::LocalEngine, Duration::from_millis(50));
            let fx = fixture(b, vec![m.clone()], Path::new("/nonexistent"), 0).await;
            // each form over half the chunk budget, so each is a chunk of its own
            let words = "word ".repeat(250);
            let more: String = (0..10)
                .map(|i| format!("\n(defun dirty-{i} ()\n  \"Number {i}: {words}\"\n  {i})\n"))
                .collect();
            append(b, &fx.root, "core/alpha.el", &more);
            fx.p.fresh_for_query().await.unwrap();
            let cache = fx.p.cache(&ident()).await.unwrap();
            let begun = clock::now();
            // the step is a task of the hub's clock, so a barrier knows when it waits on the clock and not on its store
            let fx = Arc::new(fx);
            let step = {
                let fx = fx.clone();
                clock::spawn("test:embed_dirty", async move {
                    fx.p.embed_dirty(&cache, Duration::from_millis(125))
                        .await
                        .unwrap()
                })
            };
            let mut step = std::pin::pin!(step);
            // the clock moves 25 ms at a time, each time the step waits on it: each call's 50 ms and the limit pass on it,
            // whatever the real time its store reads take
            let mut done = None;
            for _ in 0..40 {
                clock::barrier().await;
                if let Some(d) = real_bound(Duration::ZERO, step.as_mut()).await {
                    done = Some(d.expect("the step ran"));
                    break;
                }
                clock::advance(Duration::from_millis(25)).await;
            }
            let done = done.expect("the step answered");
            let took = clock::now() - begun;
            assert!(took <= Duration::from_millis(150), "in time: {took:?}");
            assert_eq!(done.embedded, 2, "{done:?}");
            assert!(done.left >= 8, "the rest named: {done:?}");
            assert_eq!(done.why, Some(FreshWhy::Timeout), "{done:?}");
        })
    })
    .unwrap()
}

/// A query's fresh step on the hub's clock: a task that the clock moves 25 ms at a time, each time it waits on it, until
/// it answers.
async fn embed_dirty_on_clock(
    fx: &Arc<Fx>,
    cache: &Arc<hrafn::VectorCache>,
    within: Duration,
) -> muninn::search::project::FreshEmbed {
    let step = {
        let (fx, cache) = (fx.clone(), cache.clone());
        clock::spawn("test:embed_dirty", async move {
            fx.p.embed_dirty(&cache, within).await.unwrap()
        })
    };
    let mut step = std::pin::pin!(step);
    for _ in 0..40 {
        clock::barrier().await;
        if let Some(d) = real_bound(Duration::ZERO, step.as_mut()).await {
            return d.expect("the step ran");
        }
        clock::advance(Duration::from_millis(25)).await;
    }
    panic!("the fresh step never answered");
}

/// A request the limit cut off is not lost: the query answers in time and names what lags, and the request that was in
/// flight goes on and its vectors are kept, so the next question finds them and sends nothing. (Before, the request was
/// dropped at the limit, its vectors never kept, and each question sent the same texts again: a worktree that differs
/// from the base in many files kept the engine busy for as long as it was asked.)
#[test]
fn a_request_the_limit_cut_off_still_fills_the_cache_and_is_not_sent_again() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let m = Meaning::new(SourceKind::LocalEngine, Duration::from_millis(50));
            let fx = fixture(b, vec![m.clone()], Path::new("/nonexistent"), 0).await;
            append(b, &fx.root, "core/alpha.el", SUITCASE);
            fx.p.fresh_for_query().await.unwrap();
            let cache = fx.p.cache(&ident()).await.unwrap();
            let fx = Arc::new(fx);
            let first = embed_dirty_on_clock(&fx, &cache, Duration::from_millis(20)).await;
            assert_eq!(first.why, Some(FreshWhy::Timeout), "{first:?}");
            assert!(first.left > 0, "{first:?}");
            // the request that was in flight goes on, and so do the rest of the step's keys
            until("the cut-off keys were embedded", || {
                m.texts().iter().any(|t| t.contains("pack-the-suitcase"))
            })
            .await;
            // the rest of the step's keys, on the clock
            clock::advance(Duration::from_secs(2)).await;
            let sent = m.calls.load(Ordering::SeqCst);
            assert_eq!(
                sent, 3,
                "one request each for the chunk, its file and its folder"
            );
            let after = embed_dirty_on_clock(&fx, &cache, Duration::from_millis(500)).await;
            assert_eq!(after, Default::default(), "nothing is fresh now");
            assert_eq!(
                m.calls.load(Ordering::SeqCst),
                sent,
                "the next question sent nothing"
            );
            assert!(
                lacking(&fx.p)
                    .await
                    .iter()
                    .all(|t| !t.contains("pack-the-suitcase")),
                "its vector is in the cache"
            );
        })
    })
    .unwrap()
}

/// A dirty set of many files is not embedded by a query: a query starts at most [`FRESH_QUERY_KEYS`] keys, and a second
/// question while that step runs starts none (the keys are the first step's; each text is sent once).
#[test]
fn a_query_over_a_large_dirty_set_starts_a_bounded_step_and_one_at_a_time() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let m = Meaning::new(SourceKind::LocalEngine, Duration::from_millis(10));
            let fx = fixture(b, vec![m.clone()], Path::new("/nonexistent"), 0).await;
            let words = "word ".repeat(250);
            let more: String = (0..60)
                .map(|i| format!("\n(defun dirty-{i} ()\n  \"Number {i}: {words}\"\n  {i})\n"))
                .collect();
            append(b, &fx.root, "core/alpha.el", &more);
            fx.p.fresh_for_query().await.unwrap();
            let cache = fx.p.cache(&ident()).await.unwrap();
            let fx = Arc::new(fx);
            let first = embed_dirty_on_clock(&fx, &cache, Duration::from_millis(5)).await;
            let second = embed_dirty_on_clock(&fx, &cache, Duration::from_millis(5)).await;
            assert!(first.left > 0 && second.left > 0, "{first:?} {second:?}");
            let cap = muninn::search::project::FRESH_QUERY_KEYS;
            until("the step's keys were embedded", || m.texts().len() >= cap).await;
            // the clock goes on: the step has no more to send, and neither question started another
            clock::advance(Duration::from_secs(2)).await;
            let sent = m.texts();
            assert_eq!(sent.len(), cap, "the step is bounded: {}", sent.len());
            let mut unique = sent.clone();
            unique.sort();
            unique.dedup();
            assert_eq!(unique.len(), sent.len(), "no text is sent twice");
        })
    })
    .unwrap()
}

/// A dead part shows a state. The only source of the cache's model is down: the query's fresh step leaves every dirty
/// key without a vector and says why (`SourceDown`), not only how many are left.
#[test]
fn a_dirty_set_with_its_source_down_says_the_source_is_down() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let m = Meaning::new(SourceKind::LocalEngine, Duration::ZERO);
            m.down.store(true, Ordering::SeqCst);
            let fx = fixture(b, vec![m.clone()], Path::new("/nonexistent"), 0).await;
            append(b, &fx.root, "core/alpha.el", SUITCASE);
            fx.p.fresh_for_query().await.unwrap();
            let cache = fx.p.cache(&ident()).await.unwrap();
            let done =
                fx.p.embed_dirty(&cache, Duration::from_millis(150))
                    .await
                    .unwrap();
            assert_eq!(done.embedded, 0, "{done:?}");
            assert!(done.left > 0, "{done:?}");
            assert!(
                matches!(done.why, Some(FreshWhy::SourceDown(_))),
                "the step names the dead source: {done:?}"
            );
        })
    })
    .unwrap()
}

/// Task 34. A tree with no edit since its last index embeds nothing at query time.
#[test]
fn an_unchanged_tree_embeds_nothing_at_query_time() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let m = Meaning::new(SourceKind::LocalEngine, Duration::ZERO);
            let fx = fixture(b, vec![m.clone()], Path::new("/nonexistent"), 0).await;
            fx.p.fresh_for_query().await.unwrap();
            let cache = fx.p.cache(&ident()).await.unwrap();
            let done =
                fx.p.embed_dirty(&cache, Duration::from_millis(150))
                    .await
                    .unwrap();
            assert_eq!(done, Default::default());
            assert!(m.texts().is_empty(), "{:?}", m.texts());
        })
    })
    .unwrap()
}

// ---- Task 35: embed on save ----

/// A project watched through a [`Feed`]; the sender of its events.
fn watched(b: &saman::Blocking, p: &Project) -> Sender<WatchEvent> {
    watched_by(b, p, false)
}

/// [`watched`] by a watcher that proves its events: the gate trusts it, and lists nothing itself.
fn watched_proved(b: &saman::Blocking, p: &Project) -> Sender<WatchEvent> {
    watched_by(b, p, true)
}

fn watched_by(b: &saman::Blocking, p: &Project, proves: bool) -> Sender<WatchEvent> {
    watched_with(b, p, proves, &Arc::default())
}

/// [`watched_by`], its cookies in COOKIES.
fn watched_with(
    b: &saman::Blocking,
    p: &Project,
    proves: bool,
    cookies: &Arc<Cookies>,
) -> Sender<WatchEvent> {
    let cookies = cookies.clone();
    let (tx, rx) = channel();
    let slot = Mutex::new(Some(rx));
    let proof = proves.then(|| tx.clone());
    let w = Arc::new(hrafn::ProjectWatch::new(move || {
        Ok(Arc::new(Feed {
            rx: Mutex::new(saman::lock(&slot).take()),
            proof: proof.clone(),
            cookies: cookies.clone(),
        }) as Arc<dyn hrafn::Watch>)
    }));
    w.add_tree(b, hrafn::TreeSpec::main(p.root())).unwrap();
    p.watch(b, w);
    tx
}

/// Sends EVENT and waits until the project has taken it from the watcher's stream: the stream is read by the project's
/// own thread, so a `tick` right after a bare `send` may run before the event is in. A test that ticks by hand waits
/// on the project's arrival counter (the one tier 1's driver wakes on), never on time.
async fn heard(p: &Project, tx: &Sender<WatchEvent>, event: WatchEvent) {
    let mut arrivals = p.arrivals();
    tx.send(event).unwrap();
    arrivals
        .changed()
        .await
        .expect("the project outlives its events");
}

fn saved(rel: &str) -> WatchEvent {
    WatchEvent::File {
        tree: hrafn::MAIN_TREE.into(),
        rel: rel.into(),
    }
}

/// The pass that a new watcher makes due (what came before it is in none of its events) has run: nothing is due.
async fn joined(p: &Project) {
    let r = p.run_due().await.unwrap();
    assert!(r.is_some(), "a watcher that comes makes a pass due");
}

/// Task 35. A save is embedded about 100 ms after it settles, before any question: no query, no tick from outside.
#[test]
fn a_saved_edit_is_embedded_before_any_query() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let m = Meaning::new(SourceKind::LocalEngine, Duration::ZERO);
            let fx = fixture(b, vec![m.clone()], Path::new("/nonexistent"), 1000).await;
            fx.p.start_tier2();
            status_until(&fx.p, "idle after the first fill", |s| {
                s.tier2 == Tier2::Idle
            })
            .await;
            let tx = watched(b, &fx.p);
            joined(&fx.p).await;
            fx.p.start_driver();
            append(b, &fx.root, "core/alpha.el", SUITCASE);
            tx.send(saved("core/alpha.el")).unwrap();
            clock::advance(Duration::from_millis(100)).await;
            // the embedder is sent the text first and the vector is written to the cache after its answer: the wait is for
            // the cache, the thing asserted, not for the embedder having been sent the text
            let filled = real_bound(BOUND, async {
                loop {
                    if m.texts().iter().any(|t| t.contains("pack-the-suitcase"))
                        && lacking(&fx.p)
                            .await
                            .iter()
                            .all(|t| !t.contains("pack-the-suitcase"))
                    {
                        return;
                    }
                    clock::advance(Duration::from_millis(10)).await;
                    stund::real::sleep(Duration::from_millis(5)).await;
                }
            })
            .await;
            assert!(
                filled.is_some(),
                "the save was embedded and its vector is in the cache: {:?}",
                m.texts()
            );
        })
    })
    .unwrap()
}

/// Tier 2 is idle and waits for a wake with no timer, and the driver waits for an event, when the watcher is set. The
/// watcher wakes the driver, and the pass of the save wakes tier 2, so the save is embedded with no query.
#[test]
fn a_watcher_set_while_tier2_waits_still_embeds_the_save() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let m = Meaning::new(SourceKind::LocalEngine, Duration::ZERO);
            let fx = fixture(b, vec![m.clone()], Path::new("/nonexistent"), 1000).await;
            fx.p.start_tier2();
            status_until(&fx.p, "idle after the first fill", |s| {
                s.tier2 == Tier2::Idle
            })
            .await;
            fx.p.start_driver();
            // every task parked (the barrier, not an advance: one waits only for the tasks it woke): tier 2 and the driver
            // are in their waits, unwatched, before the watcher comes
            let left = clock::barrier().await;
            assert!(left.is_empty(), "every task parked: {left:?}");
            let tx = watched(b, &fx.p);
            append(b, &fx.root, "core/alpha.el", SUITCASE);
            tx.send(saved("core/alpha.el")).unwrap();
            clock::advance(Duration::from_millis(100)).await;
            let filled = real_bound(BOUND, async {
                loop {
                    if m.texts().iter().any(|t| t.contains("pack-the-suitcase")) {
                        return;
                    }
                    clock::advance(Duration::from_millis(10)).await;
                    stund::real::sleep(Duration::from_millis(5)).await;
                }
            })
            .await;
            assert!(filled.is_some(), "the save was embedded: {:?}", m.texts());
        })
    })
    .unwrap()
}

/// The driver waits when the watcher is set, and its next round takes the join: a file that changed before the watcher came,
/// of which no event tells, is in the index with no tick of the clock and no query.
#[test]
fn a_watcher_set_while_the_driver_waits_brings_what_changed_before_it() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let fx = fixture(b, Vec::new(), Path::new("/nonexistent"), 0).await;
            fx.p.start_driver();
            let left = clock::barrier().await;
            assert!(left.is_empty(), "every task parked: {left:?}");
            append(b, &fx.root, "core/alpha.el", SUITCASE);
            let _tx = watched(b, &fx.p);
            let left = clock::barrier().await;
            assert!(left.is_empty(), "every task parked: {left:?}");
            assert!(has_suitcase(&fx.p).await, "the join's pass has the edit");
        })
    })
    .unwrap()
}

/// Task 35. Three saves of one file 30 ms apart are one re-chunk after the last settles: the last text is embedded
/// once and the ones before it never.
#[test]
fn a_burst_of_saves_embeds_the_last_text_once() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let m = Meaning::new(SourceKind::LocalEngine, Duration::ZERO);
            let fx = fixture(b, vec![m.clone()], Path::new("/nonexistent"), 0).await;
            let tx = watched(b, &fx.p);
            joined(&fx.p).await;
            for n in 1..=3 {
                eitri::fs::write_async(
                    fx.root.join("core/alpha.el"),
                    format!(";;; alpha.el\n(defun alpha-run () \"Draft {n}.\" {n})\n"),
                )
                .await
                .unwrap();
                heard(&fx.p, &tx, saved("core/alpha.el")).await;
                clock::advance(Duration::from_millis(30)).await;
                assert!(
                    fx.p.run_due().await.unwrap().is_none(),
                    "not while it saves"
                );
            }
            clock::advance(Duration::from_millis(100)).await;
            let r =
                fx.p.run_due()
                    .await
                    .unwrap()
                    .expect("one refresh after the last save settled");
            assert_eq!(r.files_changed, 1);
            let cache = fx.p.cache(&ident()).await.unwrap();
            fx.p.embed_dirty(&cache, Duration::from_secs(1))
                .await
                .unwrap();
            let sent = m.texts();
            assert_eq!(
                sent.iter().filter(|t| t.contains("Draft 3.")).count(),
                1,
                "{sent:?}"
            );
            assert!(
                sent.iter()
                    .all(|t| !t.contains("Draft 1.") && !t.contains("Draft 2.")),
                "{sent:?}"
            );
        })
    })
    .unwrap()
}

/// Task 35. A branch switch (a git event) goes through the batch path: no refresh before git's quiet period, then one
/// listing of the whole tree.
#[test]
fn a_branch_switch_goes_through_the_batch_path() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let m = Meaning::new(SourceKind::LocalEngine, Duration::ZERO);
            let fx = fixture(b, vec![m.clone()], Path::new("/nonexistent"), 0).await;
            let tx = watched(b, &fx.p);
            joined(&fx.p).await;
            git(b, &fx.root, &["checkout", "-q", "-b", "other"]);
            eitri::fs::write_async(
                fx.root.join("core/delta.el"),
                ";;; delta.el\n(defun delta-run () 4)\n",
            )
            .await
            .unwrap();
            git(b, &fx.root, &["add", "-A"]);
            git(b, &fx.root, &["commit", "-q", "-m", "delta"]);
            let git_moved = WatchEvent::Git {
                tree: hrafn::MAIN_TREE.into(),
            };
            heard(&fx.p, &tx, git_moved).await;
            clock::advance(Duration::from_millis(100)).await;
            assert!(
                fx.p.run_due().await.unwrap().is_none(),
                "not on the save path"
            );
            clock::advance(muninn::search::project::GIT_QUIET).await;
            let r =
                fx.p.run_due()
                    .await
                    .unwrap()
                    .expect("the batch path after git's quiet");
            assert_eq!(r.files_changed, 1);
        })
    })
    .unwrap()
}

// ---- A save taken is a save written: the watcher's events between the queue and the store ----

/// A project of one save (the suitcase in `core/alpha.el`) whose event has come in, under a watcher the gate trusts.
async fn one_save(b: &saman::Blocking) -> (Arc<Fx>, Sender<WatchEvent>) {
    let fx = fixture(b, Vec::new(), Path::new("/nonexistent"), 0).await;
    fx.p.set_gate_wait(GATE_WAIT);
    let tx = watched_proved(b, &fx.p);
    // the pass after the first commit has run and nothing is due: from here only the save can change an answer
    let first = fx.p.view_for(&fx.root, false).await.unwrap();
    assert!(first.fresh.exact(), "{:?}", first.fresh);
    append(b, &fx.root, "core/alpha.el", SUITCASE);
    heard(&fx.p, &tx, saved("core/alpha.el")).await;
    (Arc::new(fx), tx)
}

/// Whether the index has the save's definition.
async fn has_suitcase(p: &Project) -> bool {
    p.store()
        .handle()
        .read(|c| {
            Ok(c.query_row(
                "select count(*) from symbol where name = 'pack-the-suitcase'",
                [],
                |r| r.get::<_, i64>(0),
            )? > 0)
        })
        .await
        .unwrap()
}

/// A query of the main checkout as a task of the hub's clock.
fn query(fx: &Arc<Fx>) -> clock::Spawned<hrafn::Freshness> {
    let fx = fx.clone();
    clock::spawn("test:query", async move {
        fx.p.view_for(&fx.root, false).await.unwrap().fresh
    })
}

/// The answer of ASKED while a step is held: the hub's clock moves until it comes, so the gate's limit passes.
async fn limited(asked: clock::Spawned<hrafn::Freshness>) -> hrafn::Freshness {
    until("the query answers", || asked.is_finished()).await;
    asked.await.expect("the query ran")
}

/// The next query with nothing held, and the save: the clock stands still, so no limit passes, and the answer is exact.
async fn answers_with_the_save(fx: &Fx) {
    let next = real_bound(BOUND, fx.p.view_for(&fx.root, false)).await;
    let fresh = next.expect("the next query answers").unwrap().fresh;
    assert!(has_suitcase(&fx.p).await, "the save is in the index");
    assert!(fresh.exact(), "{fresh:?}");
}

/// A save that another caller has taken and not written yet is not lost for a query that comes meanwhile: the query waits
/// for it or names a lag, and never answers from the rows before the save as if they were exact (it found an empty queue
/// and nothing due).
#[test]
fn a_query_while_a_save_is_taken_and_not_written_never_answers_as_exact() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let (fx, _tx) = one_save(b).await;
            let hold = fx.p.hold_events();
            // the other caller: tier 1's driver
            let driver = {
                let fx = fx.clone();
                clock::spawn("test:driver", async move {
                    fx.p.run_due().await.map(drop).unwrap();
                })
            };
            let held = real_bound(BOUND, hold.reached(1)).await;
            assert!(held.is_some(), "the save was taken");
            let fresh = limited(query(&fx)).await;
            assert!(
                has_suitcase(&fx.p).await || !fresh.exact(),
                "an answer without the save says that it lags: {fresh:?}"
            );
            hold.let_go();
            let ended = real_bound(BOUND, driver).await;
            ended.expect("the driver's step ends").unwrap();
            answers_with_the_save(&fx).await;
        })
    })
    .unwrap()
}

/// A query's own limit that passes while it takes a save loses nothing: the answer names a lag, the step goes on without
/// the query, and the next query has the save (the step was dropped at the limit, and the save with it).
#[test]
fn a_query_that_stops_waiting_while_it_takes_a_save_does_not_lose_it() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let (fx, _tx) = one_save(b).await;
            let hold = fx.p.hold_events();
            let asked = query(&fx);
            let held = real_bound(BOUND, hold.reached(1)).await;
            assert!(held.is_some(), "the query took the save");
            let fresh = limited(asked).await;
            assert!(
                fresh.lags.iter().any(|l| l.why == hrafn::LagWhy::BasePass),
                "the answer names the pass it did not wait for: {fresh:?}"
            );
            hold.let_go();
            answers_with_the_save(&fx).await;
        })
    })
    .unwrap()
}

/// An error after the take loses nothing, whatever fails: here the store refuses the write. The save is written by the
/// next step, and the worktree the watcher lost meanwhile is unwatched then.
#[test]
fn a_store_error_after_the_take_loses_no_save_and_no_lost_tree() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let (fx, tx) = one_save(b).await;
            let tree = fx.root.with_file_name("tree");
            let named = tree.to_str().unwrap();
            git(b, &fx.root, &["worktree", "add", "-q", "-b", "w", named]);
            // the seed of the worktree takes the first save: another one is in the queue for the step that fails
            let v = fx.p.view_for(&tree, false).await.unwrap();
            let key = v.worktree.expect("a linked worktree has a key");
            fx.p.settle_trees().await;
            assert!(fx.p.tree_status().await.unwrap()[0].watched);
            assert!(dirty(&fx.p).await.is_empty(), "the first save's pass ran");
            append(b, &fx.root, "core/beta.el", ";;; more\n");
            heard(&fx.p, &tx, saved("core/beta.el")).await;
            let lost = WatchEvent::Lost {
                tree: key,
                why: "ENOSPC".into(),
            };
            heard(&fx.p, &tx, lost).await;
            fx.p.fail_events_once();
            assert!(fx.p.run_due().await.is_err(), "the step fails");
            assert!(dirty(&fx.p).await.is_empty(), "nothing was written");
            // no new event: what the failed step had taken is there for the next one
            fx.p.run_due().await.unwrap();
            assert_eq!(dirty(&fx.p).await, ["core/beta.el"], "the save");
            fx.p.settle_trees().await;
            let t = &fx.p.tree_status().await.unwrap()[0];
            assert!(!t.watched, "the lost tree");
            assert_eq!(
                t.state,
                muninn::search::project::TreeState::Unwatched(
                    muninn::search::project::UnwatchedWhy::Lost
                )
            );
        })
    })
    .unwrap()
}

/// While the step fails, an answer names a lag and is never exact: here the driver's step fails, then the query's own. The
/// first query whose step writes the save is exact, and has it.
#[test]
fn a_query_whose_step_fails_names_a_lag_and_the_next_has_the_save() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let (fx, _tx) = one_save(b).await;
            fx.p.fail_events_once();
            assert!(fx.p.run_due().await.is_err(), "the driver's step fails");
            fx.p.fail_events_once();
            let v = fx.p.view_for(&fx.root, false).await.unwrap();
            assert!(!has_suitcase(&fx.p).await, "the save is not written yet");
            assert!(
                v.fresh
                    .lags
                    .iter()
                    .any(|l| l.why == hrafn::LagWhy::BasePass),
                "the answer names the lag: {:?}",
                v.fresh
            );
            answers_with_the_save(&fx).await;
        })
    })
    .unwrap()
}

/// The driver's step fails and nothing else comes, no event and no query: the driver tries it again at its retry.
#[test]
fn a_step_that_failed_is_tried_again_with_no_new_event() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let (fx, _tx) = one_save(b).await;
            fx.p.fail_events_once();
            fx.p.start_driver();
            let left = clock::barrier().await;
            assert!(left.is_empty(), "every task parked: {left:?}");
            assert!(!has_suitcase(&fx.p).await, "the step failed");
            // the retry, then the save's quiet period. The clock does not wait for the step's file work, so the save can
            // be written at the end of the first move, and its quiet period begins there
            for secs in [31, 1] {
                clock::advance(Duration::from_secs(secs)).await;
                let left = clock::barrier().await;
                assert!(left.is_empty(), "every task parked: {left:?}");
            }
            assert!(has_suitcase(&fx.p).await, "the retry wrote the save");
        })
    })
    .unwrap()
}

/// The coverage of files that cannot be listed is not known, and the status says so: no error, and never the empty list of a
/// complete coverage.
#[test]
fn the_coverage_of_files_that_cannot_be_listed_is_not_known() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let fx = fixture(b, Vec::new(), Path::new("/nonexistent"), 0).await;
            fx.p.refresh_now().await.unwrap();
            assert_eq!(fx.p.coverage_errors().await.unwrap(), Vec::<String>::new());
            eitri::fs::rename(b, &fx.root, fx.root.with_file_name("away")).unwrap();
            let unknown = fx.p.coverage_errors().await.unwrap();
            assert_eq!(unknown.len(), 1, "{unknown:?}");
            assert!(unknown[0].starts_with("it is not known"), "{unknown:?}");
        })
    })
    .unwrap()
}

/// Git's error can name a file outside the checkout, or one that the user keeps out (here: a broken file that git's config
/// includes). An agent can ask for the status, so what the status says of the failed pass and of the coverage has no text of
/// the error.
#[test]
fn a_status_never_repeats_the_error_of_a_failed_pass() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let fx = fixture(b, Vec::new(), Path::new("/nonexistent"), 0).await;
            fx.p.refresh_now().await.unwrap();
            let outside = fx.root.with_file_name("kept-out.conf");
            eitri::fs::write(b, &outside, "[broken\n").unwrap();
            let path = outside.to_string_lossy();
            git(b, &fx.root, &["config", "include.path", &path]);
            let error = fx.p.refresh_now().await.unwrap_err().to_string();
            assert!(error.contains("kept-out"), "git names the file: {error}");

            let failed = fx.p.failed_pass().await.unwrap().expect("it failed");
            let failed = serde_json::to_string(&failed).unwrap();
            assert!(failed.contains("list"), "the kind is told: {failed}");
            assert!(!failed.contains("kept-out"), "{failed}");
            let coverage = fx.p.coverage_errors().await.unwrap();
            assert_eq!(coverage.len(), 1, "{coverage:?}");
            assert!(!coverage[0].contains("kept-out"), "{coverage:?}");
        })
    })
    .unwrap()
}

/// The same for a pass that could not write the index: the store's error names the hub's own file, and the status gives the
/// kind only. The error stays in the store's row, which no answer reads.
#[test]
fn a_status_never_repeats_the_error_of_an_index_that_cannot_be_written() {
    use hrafn::snapshot::Change;
    use hrafn::state::{Cause, FailKind, Pass, index_state};
    saman::entry(|b| {
        on_hub_runtime(async {
            let fx = fixture(b, Vec::new(), Path::new("/nonexistent"), 0).await;
            fx.p.refresh_now().await.unwrap();
            let pass = Pass {
                cause: Cause::Edit,
                head: None,
                at: 0,
                mark: u64::MAX,
                served: 0,
            };
            let failed = Change::PassFailed {
                pass: pass.clone(),
                kind: FailKind::Store,
                detail: "/state/hub/kept-out.db: the disk is full".to_owned(),
            };
            for change in [Change::BeginPass(pass), failed] {
                let done = fx.p.store().apply(vec![change]).await.unwrap();
                done.outcomes().unwrap();
            }
            let stored = format!("{:?}", index_state(fx.p.store()).await.unwrap());
            assert!(stored.contains("kept-out"), "the store has it: {stored}");

            let failed = fx.p.failed_pass().await.unwrap().expect("it failed");
            assert_eq!(failed.why, runstav::methods::search::FailedPassWhy::Store);
            let told = serde_json::to_string(&failed).unwrap();
            assert!(!told.contains("kept-out"), "{told}");
        })
    })
    .unwrap()
}

/// A pass that failed three times waits two minutes, and the status says so. A save ends the wait: the driver runs the pass
/// once the save has settled, and the status no longer names a failure.
#[test]
fn a_save_ends_the_wait_of_a_failed_pass() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let fx = fixture(b, Vec::new(), Path::new("/nonexistent"), 0).await;
            let tx = watched_proved(b, &fx.p);
            joined(&fx.p).await;
            assert_eq!(fx.p.failed_pass().await.unwrap(), None);
            let away = fx.root.with_file_name("away");
            eitri::fs::rename(b, &fx.root, &away).unwrap();
            for _ in 0..3 {
                assert!(fx.p.refresh_now().await.is_err(), "nothing can be listed");
            }
            let failed = fx.p.failed_pass().await.unwrap().expect("it failed");
            assert_eq!(failed.failures, 3);
            assert!((1..=120).contains(&failed.retry_in_s), "{failed:?}");
            assert_eq!(failed.why, runstav::methods::search::FailedPassWhy::List);
            eitri::fs::rename(b, &away, &fx.root).unwrap();
            fx.p.start_driver();
            let left = clock::barrier().await;
            assert!(left.is_empty(), "every task parked: {left:?}");
            assert!(
                fx.p.failed_pass().await.unwrap().is_some(),
                "nothing told of the repair: it waits"
            );
            append(b, &fx.root, "core/alpha.el", SUITCASE);
            heard(&fx.p, &tx, saved("core/alpha.el")).await;
            let left = clock::barrier().await;
            assert!(left.is_empty(), "every task parked: {left:?}");
            clock::advance(Duration::from_secs(1)).await;
            let left = clock::barrier().await;
            assert!(left.is_empty(), "every task parked: {left:?}");
            assert_eq!(fx.p.failed_pass().await.unwrap(), None, "the pass ran");
            assert!(has_suitcase(&fx.p).await, "and wrote the save");
        })
    })
    .unwrap()
}

/// A save that comes while the driver's third pass fails ends the wait too: that pass listed before the save, so its two
/// minutes do not count for it. The test holds the pass between its listing and its failure.
#[test]
fn a_save_during_a_pass_that_fails_ends_its_wait() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let fx = fixture(b, Vec::new(), Path::new("/nonexistent"), 0).await;
            let tx = watched_proved(b, &fx.p);
            joined(&fx.p).await;
            let away = fx.root.with_file_name("away");
            eitri::fs::rename(b, &fx.root, &away).unwrap();
            for _ in 0..2 {
                assert!(fx.p.refresh_now().await.is_err(), "nothing can be listed");
            }
            let second = fx.p.failed_pass().await.unwrap().expect("it failed");
            assert_eq!(second.failures, 2);
            fx.p.start_driver();
            let left = clock::barrier().await;
            assert!(left.is_empty(), "every task parked: {left:?}");
            let hold = fx.p.hold_pass();
            clock::advance(Duration::from_secs(second.retry_in_s)).await;
            hold.reached(1).await;

            // the listing found nothing; the checkout is back, and the user saves
            eitri::fs::rename(b, &away, &fx.root).unwrap();
            append(b, &fx.root, "core/alpha.el", SUITCASE);
            heard(&fx.p, &tx, saved("core/alpha.el")).await;
            hold.let_go();
            let left = clock::barrier().await;
            assert!(left.is_empty(), "every task parked: {left:?}");
            let third = fx.p.failed_pass().await.unwrap().expect("it failed");
            assert_eq!(third.failures, 3, "the held pass");
            clock::advance(Duration::from_secs(1)).await;
            let left = clock::barrier().await;
            assert!(left.is_empty(), "every task parked: {left:?}");
            assert_eq!(fx.p.failed_pass().await.unwrap(), None, "the pass ran");
            assert!(has_suitcase(&fx.p).await, "and wrote the save");
        })
    })
    .unwrap()
}

/// A barrier waits for an event that the project's reader has and the driver was not woken for yet. The reader is a thread
/// of its own, no task of the clock: a barrier that did not know of it ended with the driver asleep, and a test that then
/// moved the clock looked before the save's pass. The test holds the reader between the two.
#[test]
fn a_barrier_waits_for_an_event_on_its_way_to_the_driver() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let fx = fixture(b, Vec::new(), Path::new("/nonexistent"), 0).await;
            let tx = watched_proved(b, &fx.p);
            joined(&fx.p).await;
            fx.p.start_driver();
            let left = clock::barrier().await;
            assert!(left.is_empty(), "every task parked: {left:?}");

            let (reached, go) = fx.p.hold_wake();
            append(b, &fx.root, "core/alpha.el", SUITCASE);
            tx.send(saved("core/alpha.el")).unwrap();
            saman::recv_timeout(b, &reached, Duration::from_secs(10)).expect("the reader has it");
            // real time, for an end that must not come: a slow machine cannot make this red
            let early = real_bound(Duration::from_millis(200), clock::barrier()).await;
            assert_eq!(early, None, "a barrier ended before the driver was woken");

            go.send(()).unwrap();
            let left = clock::barrier().await;
            assert!(left.is_empty(), "every task parked: {left:?}");
            clock::advance(Duration::from_secs(1)).await;
            let left = clock::barrier().await;
            assert!(left.is_empty(), "every task parked: {left:?}");
            assert!(has_suitcase(&fx.p).await, "the save's pass ran");
        })
    })
    .unwrap()
}

/// The same with a real cause outside the store: the checkout is away while the step reads the save.
#[test]
fn a_checkout_that_is_away_during_the_take_loses_no_save() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let (fx, _tx) = one_save(b).await;
            let away = fx.root.with_file_name("away");
            eitri::fs::rename(b, &fx.root, &away).unwrap();
            assert!(fx.p.run_due().await.is_err(), "the save cannot be read");
            eitri::fs::rename(b, &away, &fx.root).unwrap();
            fx.p.run_due().await.unwrap();
            assert_eq!(dirty(&fx.p).await, ["core/alpha.el"], "the save");
        })
    })
    .unwrap()
}

/// The text of a file that the save's fast path leaves to the pass (over its size limit), so that nothing but its dirty row
/// says that it waits.
fn big_text() -> String {
    let padding = ";;; a line of the big file\n".repeat(12_000);
    assert!(padding.len() as u64 > hrafn::save::MAX_FAST_BYTES);
    padding
}

/// `core/big.el`, of [`big_text`], in the index of a project with a watcher that proves its events, and nothing due.
async fn big_file(b: &saman::Blocking) -> (Arc<Fx>, Sender<WatchEvent>) {
    let fx = fixture(b, Vec::new(), Path::new("/nonexistent"), 0).await;
    eitri::fs::write(b, fx.root.join("core/big.el"), big_text()).unwrap();
    fx.p.refresh_now().await.unwrap();
    let tx = watched_proved(b, &fx.p);
    let first = fx.p.view_for(&fx.root, false).await.unwrap();
    assert!(first.fresh.exact(), "{:?}", first.fresh);
    (Arc::new(fx), tx)
}

/// A pass as a task of the hub's clock.
fn pass(fx: &Arc<Fx>) -> clock::Spawned<()> {
    let fx = fx.clone();
    clock::spawn("test:pass", async move {
        fx.p.refresh_now().await.map(drop).unwrap();
    })
}

/// A question between a pass's last batch and its end names the lag. No batch is left to tell of the end, so the end is
/// told as a change of the index, after the records have it: a caller that waits for the next change asks again and is
/// answered.
#[test]
fn the_end_of_a_pass_is_a_change_after_a_question_was_told_of_the_lag() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let fx = Arc::new(fixture(b, Vec::new(), Path::new("/nonexistent"), 0).await);
            let bus = straumr::Bus::new(straumr::Limits::default());
            fx.p.publish_to(bus.clone()).await.unwrap();
            let store = straumr::StoreId::from(format!("hrafn/{}", fx.p.id()).as_str());
            append(b, &fx.root, "core/alpha.el", SUITCASE);
            let hold = fx.p.hold_pass_end();
            // no watcher: the question lists the files, and its pass stops at the hold
            let asked = query(&fx);
            unheld("the pass", hold.reached(1)).await;
            let fresh = limited(asked).await;
            assert!(
                fresh.lags.iter().any(|l| l.why == hrafn::LagWhy::BasePass),
                "{fresh:?}"
            );
            let mut sub = bus.subscribe([bus.head(&store).expect("the index publishes")]);
            assert!(sub.try_next().is_none(), "the last batch is out already");
            hold.let_go();
            let told = unheld("the change of the pass's end", sub.next()).await;
            assert!(matches!(told, straumr::Delivery::Change(_)), "{told:?}");
            answers_with_the_save(&fx).await;
        })
    })
    .unwrap()
}

/// A pass takes away only what its listing can have seen. The driver takes a save while a pass has listed and not written:
/// the save's dirty row stays for the next pass (the pass read its stamp after the listing, deleted it, and every later
/// answer was of the old rows and exact). The save is of a new file: a listed one that changed is read again by the pass.
#[test]
fn a_save_during_a_passs_listing_is_not_lost_with_the_pass() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let (fx, tx) = big_file(b).await;
            let hold = fx.p.hold_pass();
            let running = pass(&fx);
            let held = real_bound(BOUND, hold.reached(1)).await;
            assert!(held.is_some(), "the pass has listed");
            let text = big_text() + SUITCASE;
            eitri::fs::write(b, fx.root.join("core/new.el"), text).unwrap();
            heard(&fx.p, &tx, saved("core/new.el")).await;
            // the save has not been quiet for its period, so the driver starts no pass of its own
            fx.p.run_due().await.unwrap();
            assert_eq!(dirty(&fx.p).await, ["core/new.el"]);
            hold.let_go();
            real_bound(BOUND, running)
                .await
                .expect("the pass ends")
                .unwrap();
            answers_with_the_save(&fx).await;
        })
    })
    .unwrap()
}

/// The same for a pass over everything that becomes due during the listing: git's own rules moved a file out of the tree.
/// The running pass listed before that, so the mark stays (the pass wrote its own state over it).
#[test]
fn a_git_change_during_a_passs_listing_is_not_lost_with_the_pass() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let fx = fixture(b, Vec::new(), Path::new("/nonexistent"), 0).await;
            eitri::fs::write(b, fx.root.join("core/loose.el"), SUITCASE).unwrap();
            fx.p.refresh_now().await.unwrap();
            let tx = watched_proved(b, &fx.p);
            let first = fx.p.view_for(&fx.root, false).await.unwrap();
            assert!(first.fresh.exact(), "{:?}", first.fresh);
            assert!(has_suitcase(&fx.p).await, "an untracked file is indexed");
            let fx = Arc::new(fx);
            let hold = fx.p.hold_pass();
            let running = pass(&fx);
            let held = real_bound(BOUND, hold.reached(1)).await;
            assert!(held.is_some(), "the pass has listed");
            let exclude = fx.root.join(".git/info/exclude");
            eitri::fs::write(b, &exclude, "core/loose.el\n").unwrap();
            let git = WatchEvent::Git {
                tree: hrafn::MAIN_TREE.into(),
            };
            heard(&fx.p, &tx, git).await;
            // the gitdir has not been quiet for its period, so the driver starts no pass of its own
            fx.p.run_due().await.unwrap();
            hold.let_go();
            real_bound(BOUND, running)
                .await
                .expect("the pass ends")
                .unwrap();
            let next = real_bound(BOUND, fx.p.view_for(&fx.root, false)).await;
            let fresh = next.expect("the next query answers").unwrap().fresh;
            assert!(fresh.exact(), "{fresh:?}");
            assert!(!has_suitcase(&fx.p).await, "the file is ignored now");
        })
    })
    .unwrap()
}

/// The file changes again between the listing and the read of the query's own pass: the pass leaves it dirty, and the
/// answer says that it lags. The next query has it.
#[test]
fn a_file_that_changes_after_its_listing_is_a_lag_of_the_answer() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let (fx, tx) = big_file(b).await;
            append(b, &fx.root, "core/big.el", SUITCASE);
            heard(&fx.p, &tx, saved("core/big.el")).await;
            let hold = fx.p.hold_pass();
            let asked = query(&fx);
            let held = real_bound(BOUND, hold.reached(1)).await;
            assert!(held.is_some(), "the query's pass has listed");
            append(b, &fx.root, "core/big.el", ";;; again\n");
            hold.let_go();
            let ended = real_bound(BOUND, asked).await;
            let fresh = ended.expect("the query answers").unwrap();
            assert!(!has_suitcase(&fx.p).await, "the pass left the file");
            assert!(
                fresh
                    .lags
                    .iter()
                    .any(|l| l.why == hrafn::LagWhy::BasePass
                        && l.files == ["core/big.el".to_string()]),
                "the answer names the file: {fresh:?}"
            );
            heard(&fx.p, &tx, saved("core/big.el")).await;
            answers_with_the_save(&fx).await;
        })
    })
    .unwrap()
}

/// A worktree's save whose re-check fails is no lost save: the answer lags, and the next query checks the tree again.
#[test]
fn a_worktrees_save_whose_check_fails_is_a_lag_until_a_check_ends_well() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let (fx, tx) = one_save(b).await;
            let tree = fx.root.with_file_name("tree");
            let named = tree.to_str().unwrap();
            git(b, &fx.root, &["worktree", "add", "-q", "-b", "w", named]);
            let v = fx.p.view_for(&tree, false).await.unwrap();
            let key = v.worktree.expect("a linked worktree has a key");
            fx.p.settle_trees().await;
            let first = fx.p.view_for(&tree, false).await.unwrap();
            assert!(first.fresh.exact(), "{:?}", first.fresh);
            let rows = async || {
                fx.p.store()
                    .handle()
                    .read(|c| {
                        Ok(c.query_row(
                            "select count(*) from file where tree > 0 and path = 'core/beta.el'",
                            [],
                            |r| r.get::<_, i64>(0),
                        )?)
                    })
                    .await
                    .unwrap()
            };
            append(b, &tree, "core/beta.el", ";;; more\n");
            let save = WatchEvent::File {
                tree: key,
                rel: "core/beta.el".into(),
            };
            heard(&fx.p, &tx, save).await;
            fx.p.fail_tree_job_once();
            let v = fx.p.view_for(&tree, false).await.unwrap();
            assert!(
                rows().await == 1 || !v.fresh.exact(),
                "an answer without the save says that it lags: {:?}",
                v.fresh
            );
            let v = fx.p.view_for(&tree, false).await.unwrap();
            assert_eq!(rows().await, 1, "the next query's check has the save");
            assert!(v.fresh.exact(), "{:?}", v.fresh);
        })
    })
    .unwrap()
}

// ---- Task 36: the gates hold back only the backlog ----

/// Task 36. While the user types (the signal again every 10 ms), a fresh edit is still embedded: typing holds only the
/// backlog, never the dirty set.
#[test]
fn typing_does_not_hold_a_fresh_edit() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let m = Meaning::new(SourceKind::LocalEngine, Duration::ZERO);
            let fx = fixture(b, vec![m.clone()], Path::new("/nonexistent"), 1000).await;
            fx.p.start_tier2();
            status_until(&fx.p, "idle after the first fill", |s| {
                s.tier2 == Tier2::Idle
            })
            .await;
            fx.p.note_typing();
            append(b, &fx.root, "core/alpha.el", SUITCASE);
            fx.p.refresh_now().await.unwrap();
            // the typing never stops, so a hold of the dirty set would never end
            let filled = real_bound(BOUND, async {
                loop {
                    if m.texts().iter().any(|t| t.contains("pack-the-suitcase")) {
                        return;
                    }
                    fx.p.note_typing();
                    clock::advance(Duration::from_millis(10)).await;
                    stund::real::sleep(Duration::from_millis(5)).await;
                }
            })
            .await;
            assert!(filled.is_some(), "embedded while typing: {:?}", m.texts());
        })
    })
    .unwrap()
}

/// Task 36. On battery tier 2 still embeds a fresh edit (a few keys); the backlog (the files never embedded) waits.
#[test]
fn on_battery_a_fresh_edit_still_embeds_and_the_backlog_waits() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let bat = power(b, false);
            let m = Meaning::new(SourceKind::LocalEngine, Duration::ZERO);
            let fx = fixture(b, vec![m.clone()], bat.path(), 1000).await;
            fx.p.start_tier2();
            status_until(&fx.p, "waits on battery", |s| {
                s.tier2 == Tier2::Waiting(Wait::Battery)
            })
            .await;
            assert!(m.texts().is_empty(), "the backlog waits: {:?}", m.texts());
            append(b, &fx.root, "core/alpha.el", SUITCASE);
            fx.p.refresh_now().await.unwrap();
            let filled = real_bound(BOUND, async {
                loop {
                    if m.texts().iter().any(|t| t.contains("pack-the-suitcase")) {
                        return;
                    }
                    clock::advance(Duration::from_millis(10)).await;
                    stund::real::sleep(Duration::from_millis(5)).await;
                }
            })
            .await;
            assert!(filled.is_some(), "the fresh edit was embedded on battery");
            let left = lacking(&fx.p).await;
            assert!(
                left.iter().any(|t| t.contains("beta-run"))
                    && left.iter().any(|t| t.contains("gamma-run")),
                "the backlog still waits: {left:?}"
            );
        })
    })
    .unwrap()
}

/// Task 25's review. Two models, a cache each: a question fills the first's cache with an edit at once, and the edit
/// stays fresh for the second, whose tier 2 pass embeds it on battery (where the backlog waits). One cache filled is not
/// every cache filled.
#[test]
fn an_edit_one_cache_has_stays_fresh_for_the_other() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let bat = power(b, false);
            let a = Meaning::new(SourceKind::LocalEngine, Duration::ZERO);
            let second = Meaning::of(SourceKind::LocalEngine, Duration::ZERO, ident_of("other"));
            let fx = fixture(b, vec![a.clone(), second.clone()], bat.path(), 1000).await;
            append(b, &fx.root, "core/alpha.el", SUITCASE);
            fx.p.fresh_for_query().await.unwrap();
            let cache = fx.p.cache(&ident()).await.unwrap();
            let done =
                fx.p.embed_dirty(&cache, Duration::from_millis(150))
                    .await
                    .unwrap();
            assert_eq!(done.left, 0, "the first cache has the edit: {done:?}");
            assert!(second.texts().is_empty(), "{:?}", second.texts());
            fx.p.start_tier2();
            let filled = real_bound(BOUND, async {
                loop {
                    if second
                        .texts()
                        .iter()
                        .any(|t| t.contains("pack-the-suitcase"))
                    {
                        return;
                    }
                    clock::advance(Duration::from_millis(10)).await;
                    stund::real::sleep(Duration::from_millis(5)).await;
                }
            })
            .await;
            assert!(
                filled.is_some(),
                "the second model embedded the edit: {:?}",
                second.texts()
            );
            let other = fx.p.cache(&ident_of("other")).await.unwrap();
            let left: Vec<String> = hrafn::missing(fx.p.store(), &other, 10_000)
                .await
                .unwrap()
                .into_iter()
                .map(|(_, _, t)| t)
                .collect();
            assert!(
                left.iter().any(|t| t.contains("beta-run"))
                    && left.iter().any(|t| t.contains("gamma-run")),
                "the backlog still waits: {left:?}"
            );
        })
    })
    .unwrap()
}

// ---- Hrafn batch 5: one owner per state ----

/// Pattern B. F1a: a save is in the store's dirty set as soon as the project hears of it, before it settles, so a hub
/// killed before the pass loses nothing: the next one serves it (a save lived in memory until its pass took it).
#[test]
fn f1a_a_save_survives_a_kill_before_its_pass() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let m = Meaning::new(SourceKind::LocalEngine, Duration::ZERO);
            let fx = fixture(b, vec![m.clone()], Path::new("/nonexistent"), 0).await;
            let tx = watched(b, &fx.p);
            joined(&fx.p).await;
            append(b, &fx.root, "core/alpha.el", SUITCASE);
            heard(&fx.p, &tx, saved("core/alpha.el")).await;
            clock::advance(Duration::from_millis(30)).await;
            assert!(fx.p.run_due().await.unwrap().is_none(), "not settled yet");
            assert_eq!(
                dirty(&fx.p).await,
                ["core/alpha.el"],
                "in the store at once"
            );
            let fx = reopen(b, fx, vec![m.clone()], Path::new("/nonexistent"), 0, |_| {}).await;
            assert_eq!(dirty(&fx.p).await, ["core/alpha.el"], "and after the kill");
            clock::advance(muninn::search::project::SAVE_DEBOUNCE).await;
            let r = fx.p.run_due().await.unwrap().expect("the save's pass");
            assert_eq!(r.files_changed, 1);
            assert!(dirty(&fx.p).await.is_empty());
        })
    })
    .unwrap()
}

/// Pattern B. F1b: an open makes a pass over everything due, so an edit made while the hub was down is in the index with
/// no watcher event and no tick of the clock (it stayed unseen until the next save). The pass of an open with no edit
/// changes nothing.
#[test]
fn f1b_an_edit_while_the_hub_was_down_is_in_the_first_pass() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let m = Meaning::new(SourceKind::LocalEngine, Duration::ZERO);
            let fx = fixture(b, vec![m.clone()], Path::new("/nonexistent"), 0).await;
            let fx = reopen(
                b,
                fx,
                vec![m.clone()],
                Path::new("/nonexistent"),
                0,
                |root| {
                    append(b, root, "core/beta.el", SUITCASE);
                },
            )
            .await;
            let r = fx.p.run_due().await.unwrap().expect("the open's pass");
            assert_eq!(r.files_changed, 1);
            assert!(dirty(&fx.p).await.is_empty());
            let fx = reopen(b, fx, vec![m.clone()], Path::new("/nonexistent"), 0, |_| {}).await;
            let r = fx.p.run_due().await.unwrap().expect("the open's pass");
            assert_eq!(r.files_changed, 0, "a second open finds nothing");
            assert!(fx.p.run_due().await.unwrap().is_none(), "one pass");
        })
    })
    .unwrap()
}

/// Pattern B. Git cannot read its index while the project opens: the open lists nothing, and the first answer has the edit
/// made while the hub was down. With nothing due and a watcher that proves its events, the answer was of the old rows and
/// said that it is exact.
#[test]
fn an_open_while_git_cannot_read_its_index_answers_with_the_edit() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let fx = fixture(b, Vec::new(), Path::new("/nonexistent"), 0).await;
            let index = fx.root.join(".git/index");
            let good = eitri::fs::read(b, &index).unwrap();
            let fx = reopen(b, fx, Vec::new(), Path::new("/nonexistent"), 0, |root| {
                append(b, root, "core/alpha.el", SUITCASE);
                eitri::fs::write(b, root.join(".git/index"), "no index").unwrap();
            })
            .await;
            eitri::fs::write(b, &index, good).unwrap();
            let _tx = watched_proved(b, &fx.p);
            answers_with_the_save(&fx).await;
        })
    })
    .unwrap()
}

/// Pattern B. F1c: a fresh edit whose pass filled nothing (the source did not answer) stays fresh: once the source is
/// back it is embedded on battery, where only fresh edits go (the set was cleared on "nothing filled", and the edit
/// waited with the backlog).
#[test]
fn f1c_an_edit_stays_fresh_when_its_pass_fills_nothing() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let bat = power(b, false);
            let m = Meaning::new(SourceKind::LocalEngine, Duration::ZERO);
            m.down.store(true, Ordering::SeqCst);
            let fx = fixture(b, vec![m.clone()], bat.path(), 1000).await;
            fx.p.start_tier2();
            append(b, &fx.root, "core/alpha.el", SUITCASE);
            fx.p.refresh_now().await.unwrap();
            until("the fresh pass tried the source", || {
                m.calls.load(Ordering::SeqCst) > 0
            })
            .await;
            m.down.store(false, Ordering::SeqCst);
            clock::advance(muninn::embed::BACKOFF[0]).await;
            let embedded =
                reached(|| m.texts().iter().any(|t| t.contains("pack-the-suitcase"))).await;
            assert!(
                embedded,
                "never: the edit was embedded once the source was back\n{}",
                tier2_said(&fx.p, &m).await
            );
            let left = lacking(&fx.p).await;
            assert!(
                left.iter().any(|t| t.contains("beta-run")),
                "the backlog still waits: {left:?}"
            );
        })
    })
    .unwrap()
}

/// Pattern B. F4: new sources are a transition of the project, never a reopen: tier 2 goes on, with the new source.
#[test]
fn f4_new_sources_keep_the_project_and_tier2() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let a = Meaning::new(SourceKind::LocalEngine, Duration::ZERO);
            let fx = fixture(b, vec![a.clone()], Path::new("/nonexistent"), 1000).await;
            fx.p.start_tier2();
            status_until(&fx.p, "idle after the first fill", |s| {
                s.tier2 == Tier2::Idle
            })
            .await;
            let b = Meaning::of(SourceKind::LocalEngine, Duration::ZERO, ident_of("other"));
            fx.p.set_sources(vec![b.clone()], false);
            until("the new source fills its own cache", || {
                b.texts().iter().any(|t| t.contains("gamma-run"))
            })
            .await;
        })
    })
    .unwrap()
}

/// Pattern D. A project that opens reads its vectors' sign bits before a question comes: the first question by meaning
/// after a start does not read every vector.
#[test]
fn a_project_that_opens_reads_its_vectors_before_the_first_question() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let m = Meaning::new(SourceKind::LocalEngine, Duration::ZERO);
            let nowhere = Path::new("/nonexistent");
            let fx = fixture(b, vec![m.clone()], nowhere, 1000).await;
            fx.p.start_tier2();
            status_until(&fx.p, "idle after the first fill", |s| {
                s.tier2 == Tier2::Idle
            })
            .await;
            let fx = reopen(b, fx, vec![m.clone()], nowhere, 1000, |_| {}).await;
            assert_eq!(hrafn::query::sign_loads(fx.p.store()), 0);
            fx.p.start_tier2();
            until("the vectors are read before a question", || {
                hrafn::query::sign_loads(fx.p.store()) == 1
            })
            .await;
            let a = ask(&fx.p).await;
            assert!(!a.hits.is_empty());
            assert_eq!(
                hrafn::query::sign_loads(fx.p.store()),
                1,
                "the question read every vector again"
            );
        })
    })
    .unwrap()
}

/// Pattern B. F5: a pass that failed says why, typed, and when it is tried again; at that time tier 2 tries again by
/// itself (a failure waited for the next change, with a reason in words only).
#[test]
fn f5_a_failed_pass_is_typed_and_tried_again() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let m = Meaning::new(SourceKind::LocalEngine, Duration::ZERO);
            m.down.store(true, Ordering::SeqCst);
            let fx = fixture(b, vec![m.clone()], Path::new("/nonexistent"), 1000).await;
            fx.p.start_tier2();
            let s = status_until(&fx.p, "failed, with a retry", |s| {
                matches!(
                    &s.tier2,
                    Tier2::Failed {
                        reason: Fault::Down(_),
                        retry_at: Some(_)
                    }
                )
            })
            .await;
            let Tier2::Failed {
                reason,
                retry_at: Some(at),
            } = s.tier2
            else {
                unreachable!()
            };
            assert!(reason.detail().contains("does not answer"), "{reason:?}");
            m.down.store(false, Ordering::SeqCst);
            clock::advance(at.saturating_duration_since(clock::now())).await;
            status_until(&fx.p, "idle after the retry", |s| s.tier2 == Tier2::Idle).await;
            assert!(lacking(&fx.p).await.is_empty());
        })
    })
    .unwrap()
}

/// Pattern B. F5: `index now` is the user's, kept in the store: it holds over a restart (on battery, the backlog fills
/// after the hub came back), and ends once nothing is missing.
#[test]
fn f5_index_now_survives_a_restart() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let bat = power(b, false);
            let m = Meaning::new(SourceKind::LocalEngine, Duration::ZERO);
            let fx = fixture(b, vec![m.clone()], bat.path(), 1000).await;
            fx.p.index_now().await.unwrap();
            let fx = reopen(b, fx, vec![m.clone()], bat.path(), 1000, |_| {}).await;
            // `index now` does not end while the open's pass is due
            fx.p.run_due().await.unwrap().expect("the open's pass");
            fx.p.start_tier2();
            until("the backlog filled on battery", || {
                m.texts().iter().any(|t| t.contains("gamma-run"))
            })
            .await;
            status_until(&fx.p, "idle once nothing is missing", |s| {
                s.tier2 == Tier2::Idle
            })
            .await;
            let fx = reopen(b, fx, vec![m.clone()], bat.path(), 1000, |root| {
                append(
                    b,
                    root,
                    "core/beta.el",
                    ";;; more\n(defun beta-more () 2)\n",
                );
            })
            .await;
            fx.p.run_due().await.unwrap().expect("the open's pass");
            fx.p.start_tier2();
            status_until(&fx.p, "the battery holds the backlog again", |s| {
                s.tier2 == Tier2::Waiting(Wait::Battery)
            })
            .await;
        })
    })
    .unwrap()
}

/// Pattern B. While the user bypasses a problem of the deny-list no text goes to a model: tier 2 waits and says why, also for
/// `index now`, and a question's fresh step leaves its keys. A text that the right list denies cannot be taken back.
#[test]
fn a_bypass_of_the_deny_list_gives_no_text_to_a_model() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let nowhere = Path::new("/nonexistent");
            let m = Meaning::new(SourceKind::LocalEngine, Duration::ZERO);
            let fx = fixture(b, Vec::new(), nowhere, 1000).await;
            fx.p.index_now().await.unwrap();
            let fx = reopen(b, fx, vec![m.clone()], nowhere, 1000, |root| {
                let config = root.ancestors().nth(2).unwrap().join(".config/drgnx");
                eitri::fs::create_dir_all(b, &config).unwrap();
                eitri::fs::write(b, config.join(norn::deny::DENY_FILE), "{").unwrap();
            })
            .await;
            // what the open's pass finds is the backlog's; the edit below is fresh
            fx.p.run_due().await.unwrap().expect("the open's pass");
            fx.p.start_tier2();
            status_until(&fx.p, "the deny-list holds it", |s| {
                s.tier2 == Tier2::Waiting(Wait::DenyList)
            })
            .await;
            append(b, &fx.root, "core/alpha.el", SUITCASE);
            fx.p.fresh_for_query().await.unwrap();
            let cache = fx.p.cache(&ident()).await.unwrap();
            let done =
                fx.p.embed_dirty(&cache, Duration::from_millis(150))
                    .await
                    .unwrap();
            assert_eq!(
                (done.embedded, done.why),
                (0, Some(FreshWhy::DenyList)),
                "{} left",
                done.left
            );
            assert!(m.texts().is_empty(), "{:?}", m.texts());
        })
    })
    .unwrap()
}

/// The files that P's index has with their content.
async fn indexed(p: &Project) -> Vec<String> {
    p.store()
        .handle()
        .read(|c| {
            let mut st = c.prepare("select path from file where blob is not null order by path")?;
            let paths = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
            Ok(paths)
        })
        .await
        .unwrap()
}

/// Pattern B. What the settings keep out now is out of the stores when the open is done, before the pass that is due then:
/// an ignored file has no row and no vector, a `no-embed` file no vector, and the pass brings its row back without one. The
/// vector of a file that no rule names stays. A search that is off keeps nothing.
#[test]
fn new_settings_take_rows_and_vectors_out_at_the_open() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let power = (Path::new("/nonexistent"), 1000);
            let m = Meaning::new(SourceKind::LocalEngine, Duration::ZERO);
            let fx = fixture(b, vec![m.clone()], power.0, power.1).await;
            fx.p.index_now().await.unwrap();
            fx.p.start_tier2();
            status_until(&fx.p, "idle once nothing is missing", |s| {
                s.tier2 == Tier2::Idle
            })
            .await;
            assert!(lacking(&fx.p).await.is_empty());
            // which of the three files have the vectors of their text
            let texts = m.texts();
            let with_vectors = async |p: &Project| {
                let cache = p.cache(&ident()).await.unwrap();
                let mut out = Vec::new();
                for word in ["alpha", "beta", "gamma"] {
                    let keys: Vec<[u8; 32]> = texts
                        .iter()
                        .filter(|t| t.contains(&format!("{word}-run")))
                        .map(|t| hrafn::chunk_key(t))
                        .collect();
                    assert!(!keys.is_empty(), "{word}: {texts:?}");
                    let has = cache.has(KeyKind::Chunk, &keys).await.unwrap();
                    if has.contains(&true) {
                        out.push(word);
                    }
                }
                out
            };
            assert_eq!(with_vectors(&fx.p).await, ["alpha", "beta", "gamma"]);

            let mut config = hrafn::Config::default();
            config.user.ignore = vec!["core/beta.el".into()];
            config.user.no_embed = vec!["core/gamma.el".into()];
            let fx = reopen_under(b, fx, vec![m.clone()], power, config, |_| {}).await;
            assert_eq!(with_vectors(&fx.p).await, ["alpha"]);
            assert!(!indexed(&fx.p).await.contains(&"core/beta.el".to_owned()));
            fx.p.run_due().await.unwrap().expect("the open's pass");
            assert_eq!(indexed(&fx.p).await, ["core/alpha.el", "core/gamma.el"]);
            assert_eq!(lacking(&fx.p).await, Vec::<String>::new());

            let off = hrafn::Config {
                off: true,
                ..Default::default()
            };
            let fx = reopen_under(b, fx, vec![m.clone()], power, off, |_| {}).await;
            assert_eq!(indexed(&fx.p).await, Vec::<String>::new());
            assert_eq!(with_vectors(&fx.p).await, Vec::<&str>::new());
        })
    })
    .unwrap()
}

// ---- Whether a question can be answered now ----

/// What a question that is about no worktree never asks: whether a sandbox worked in it.
fn no_worktree() -> bool {
    panic!("the question opens a worktree")
}

/// A project says yes only for what its rows hold now, and why not in words: the grammar of the files' language is there,
/// the base's passes and the checkout's checks are through, the files are in the view, and none of them waits for a pass.
/// It reads the state alone: each "no" stays a "no" until something else brings the rows up.
#[test]
fn a_project_says_whether_its_rows_can_answer_a_question() {
    use muninn::index::{AnswerOp, CanAnswer};
    saman::entry(|b| {
        on_hub_runtime(async {
            let fx = fixture(b, Vec::new(), Path::new("/nonexistent"), 0).await;
            eitri::fs::write(b, fx.root.join("notes.txt"), "words\n").unwrap();
            git(b, &fx.root, &["add", "-A"]);
            git(b, &fx.root, &["commit", "-q", "-m", "words"]);
            let of = async |root: &Path, op, path: &str| {
                let q = CanAnswer {
                    root: root.to_path_buf(),
                    op,
                    paths: if path.is_empty() {
                        vec![]
                    } else {
                        vec![path.into()]
                    },
                    names: Vec::new(),
                };
                fx.p.can_answer(&q, async { no_worktree() }).await.unwrap()
            };
            let ask = async |op, path: &str| of(&fx.root, op, path).await;
            let no = async |op, path: &str, why: &str| {
                let said = ask(op, path).await.expect_err(why);
                assert!(said.contains(why), "{why}: {said}");
            };
            let alpha = "core/alpha.el";

            // nobody watches the files: the rows can be older than they are
            no(AnswerOp::Search, alpha, "not complete").await;
            let tx = watched_proved(b, &fx.p);
            no(AnswerOp::Search, alpha, "not complete").await;
            joined(&fx.p).await;
            for (op, path) in [
                (AnswerOp::Search, ""),
                (AnswerOp::Search, "notes.txt"),
                (AnswerOp::Read, alpha),
                (AnswerOp::Outline, alpha),
                (AnswerOp::Symbols, "core/"),
                (AnswerOp::Usages, ""),
            ] {
                assert_eq!(ask(op, path).await, Ok(()), "{op:?} {path}");
            }
            no(AnswerOp::Outline, "notes.txt", "no definitions").await;
            no(AnswerOp::Search, "core/none.el", "core/none.el").await;
            // a name that begins as the folder does is not in it
            no(AnswerOp::Search, "cor", "cor").await;

            // a save that came in and is in no row yet, then one that waits for its pass
            append(b, &fx.root, alpha, SUITCASE);
            heard(&fx.p, &tx, saved(alpha)).await;
            no(AnswerOp::Outline, alpha, "not complete").await;
            fx.p.view_for(&fx.root, false).await.unwrap();
            assert_eq!(ask(AnswerOp::Outline, alpha).await, Ok(()));
            let waits = [alpha.to_owned()];
            hrafn::state::mark_dirty(fx.p.store(), &waits, hrafn::state::Cause::Edit, 1)
                .await
                .unwrap();
            no(AnswerOp::Outline, alpha, alpha).await;
            no(AnswerOp::Symbols, "", alpha).await;
            assert_eq!(ask(AnswerOp::Outline, "core/beta.el").await, Ok(()));
            assert_eq!(dirty(&fx.p).await, [alpha], "the question ran no pass");
            fx.p.refresh_now().await.unwrap();

            // no grammar: the words answer, the definitions do not
            let none = hrafn::chunk::ParserSet::text_only();
            fx.p.store().parsers().replace(none);
            no(AnswerOp::Search, alpha, "not complete").await;
            fx.p.refresh_now().await.unwrap();
            for op in [AnswerOp::Search, AnswerOp::Read] {
                assert_eq!(ask(op, alpha).await, Ok(()), "{op:?}");
            }
            for (op, path) in [
                (AnswerOp::Outline, alpha),
                (AnswerOp::Symbols, "core"),
                (AnswerOp::Usages, ""),
            ] {
                no(op, path, "no grammar for elisp,").await;
            }
        })
    })
    .unwrap()
}

/// Who asks whether a question about a worktree can be answered goes to the files on a "no", so this must open the worktree
/// itself: the first time it says no, and after the opening's end the same question says yes, with no other call between
/// them. The same after a new start of the hub, whose rows of the worktree are from before. A folder that is no worktree
/// opens nothing, and a worktree that is open is not opened again.
#[test]
fn to_ask_whether_a_worktree_can_answer_opens_it() {
    use muninn::index::{AnswerOp, CanAnswer};
    saman::entry(|b| {
        on_hub_runtime(async {
            let fx = fixture(b, Vec::new(), Path::new("/nonexistent"), 0).await;
            let opened = AtomicUsize::new(0);
            let ask = async |p: &Project, root: &Path| {
                let q = CanAnswer {
                    root: root.to_path_buf(),
                    op: AnswerOp::Outline,
                    paths: vec!["core/alpha.el".into()],
                    names: Vec::new(),
                };
                let touched = async {
                    opened.fetch_add(1, Ordering::SeqCst);
                    false
                };
                p.can_answer(&q, touched).await.unwrap()
            };
            let _tx = watched_proved(b, &fx.p);
            joined(&fx.p).await;
            let tree = fx.root.with_file_name("tree");
            let named = tree.to_str().unwrap();
            git(b, &fx.root, &["worktree", "add", "-q", "-b", "w", named]);
            let folder = fx.root.join("core");
            assert_eq!(ask(&fx.p, &folder).await, Ok(()));
            assert_eq!(opened.load(Ordering::SeqCst), 0, "a folder was opened");

            let says_no_then_yes = async |fx: &Fx, times: usize| {
                let said = ask(&fx.p, &tree).await;
                assert!(said.is_err_and(|e| e.contains("not complete")));
                unheld("the opening", fx.p.settle_trees()).await;
                for _ in 0..2 {
                    assert_eq!(ask(&fx.p, &tree).await, Ok(()));
                }
                assert_eq!(opened.load(Ordering::SeqCst), times);
            };
            says_no_then_yes(&fx, 1).await;

            let fx = reopen(b, fx, Vec::new(), Path::new("/nonexistent"), 0, |_| {}).await;
            let _tx = watched_proved(b, &fx.p);
            joined(&fx.p).await;
            says_no_then_yes(&fx, 2).await;
        })
    })
    .unwrap()
}

/// One checkout is one tree, whatever its path is written like. Two names of one checkout would be two trees for the
/// watcher, which gives each event to one of them: the other gets no proof, and each question about it waits for one.
#[test]
fn a_checkout_is_one_tree_however_its_path_is_written() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let fx = fixture(b, Vec::new(), Path::new("/nonexistent"), 0).await;
            let tree = fx.root.with_file_name("tree");
            let named = tree.to_str().unwrap();
            git(b, &fx.root, &["worktree", "add", "-q", "-b", "w", named]);
            let link = fx.root.with_file_name("link");
            eitri::fs::symlink(b, &tree, &link).unwrap();
            let common = fx.root.join(".git");
            let w = Arc::new(hrafn::ProjectWatch::new(move || {
                let w = hrafn::HostWatch::new(&common)?;
                Ok(Arc::new(w) as Arc<dyn hrafn::Watch>)
            }));
            w.add_tree(b, hrafn::TreeSpec::main(fx.p.root())).unwrap();
            fx.p.watch(b, w);

            let mut keys = std::collections::BTreeSet::new();
            for path in [tree.join("."), tree.clone(), tree.join("core/.."), link] {
                // a proof that never comes is waited for on the hub's clock, which stands still here
                let what = format!("the question of {}", path.display());
                let v = unheld(&what, fx.p.view_for(&path, false)).await.unwrap();
                keys.insert(v.worktree.expect("a linked worktree has a key"));
                unheld("the worktree's job", fx.p.settle_trees()).await;
            }
            assert_eq!(keys.len(), 1, "{keys:?}");
            assert_eq!(fx.p.tree_status().await.unwrap().len(), 1);
            // each proof came back: its file is taken away then
            let own = eitri::fs::read_dir(b, fx.root.join(".git/worktrees/tree")).unwrap();
            let left = own
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with("hrafn.cookie"));
            assert_eq!(left.collect::<Vec<_>>(), Vec::<String>::new());
        })
    })
    .unwrap()
}

// ---- A question while the index works: what is ready answers, and no work of the index holds the answer ----

/// The kinds of question.
#[derive(Clone, Copy, Debug)]
enum Kind {
    Name,
    Words,
    Meaning,
    Lag,
}

const KINDS: [Kind; 4] = [Kind::Name, Kind::Words, Kind::Meaning, Kind::Lag];

/// The question of KIND about the checkout at ROOT, in the steps of the hub's methods: its view, then its reads.
async fn asked(p: &Project, root: &Path, kind: Kind) -> hrafn::Freshness {
    let v = p.view_for(root, false).await.unwrap();
    match kind {
        Kind::Name => {
            let find = hrafn::symbols::Find {
                name: "beta-run".into(),
                mode: hrafn::symbols::Match::Exact,
                kinds: Vec::new(),
                glob: None,
                scope: Scope::All,
                k: 10,
            };
            let found = hrafn::symbols::find(p.store(), v.view, &find).await;
            assert_eq!(found.unwrap().hits.len(), 1);
        }
        Kind::Words => {
            let q = hrafn::exact::ExactQuery {
                pattern: "beta-run".into(),
                ..Default::default()
            };
            let read = p.store().snapshot_planned(v.view, hrafn::exact::need(&q));
            assert!(!read.await.unwrap().snap.is_empty());
        }
        Kind::Meaning => {
            let cache = p.cache(&ident()).await.unwrap();
            p.embed_dirty(&cache, GATE_WAIT).await.unwrap();
            ask(p).await;
        }
        Kind::Lag => {
            let cache = p.cache(&ident()).await.unwrap();
            let lag = hrafn::lag(p.store(), Some(&cache), v.view).await.unwrap();
            assert_eq!(lag.chunks_behind, lag.chunks_total, "no vector is made");
        }
    }
    v.fresh
}

/// A linked worktree of FX, its rows made and its watch on.
async fn worktree(b: &saman::Blocking, fx: &Fx) -> PathBuf {
    let tree = fx.root.with_file_name("tree");
    let named = tree.to_str().unwrap();
    git(b, &fx.root, &["worktree", "add", "-q", "-b", "w", named]);
    for _ in 0..2 {
        fx.p.view_for(&tree, false).await.unwrap();
        fx.p.settle_trees().await;
    }
    tree
}

/// A thread of a store that does nothing else until it is let go.
struct Busy {
    go: Sender<()>,
    ended: saman::Task<()>,
}

impl Busy {
    /// READ is given a closure that waits, and runs it on the thread.
    async fn of<F>(read: impl FnOnce(Box<dyn FnOnce() + Send>) -> F) -> Busy
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let (here, is_here) = tokio::sync::oneshot::channel();
        let (go, wait) = channel::<()>();
        let ended = saman::spawn(
            "test-busy",
            read(Box::new(move || {
                here.send(()).unwrap();
                // the thread is no runtime's: it takes its own token. A test that failed lets it go too
                let let_go = saman::entry(|b| saman::recv(b, &wait).is_ok());
                assert!(let_go.is_ok(), "the thread takes the token");
            })),
        );
        unheld("a read that needs a free thread", is_here)
            .await
            .unwrap();
        Busy { go, ended }
    }

    /// The one thread that writes P's store.
    async fn writer(p: &Project) -> Busy {
        let thread = p.store().store_thread();
        Busy::of(|wait| async move {
            let held = thread.read(move |_| {
                wait();
                Ok(())
            });
            held.await.unwrap();
        })
        .await
    }

    async fn end(self) {
        self.go.send(()).unwrap();
        self.ended.await.unwrap();
    }
}

/// F with the hub's clock standing still, so no limit passes: it ends only when nothing holds it.
async fn unheld<F: std::future::Future>(what: &str, f: F) -> F::Output {
    let got = real_bound(BOUND, f).await;
    got.unwrap_or_else(|| panic!("{what} waits"))
}

/// The writer of the store is busy (a pass writes, a merge step, a checkpoint): each kind of question is answered, about
/// the main checkout and about a worktree, and with no grammar too. (Every read but the text's plan was on the writer's
/// thread: a question by name took 60 s in a first pass.)
#[test]
fn a_question_never_waits_for_the_writer() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let m = Meaning::new(SourceKind::LocalEngine, Duration::ZERO);
            let fx = fixture(b, vec![m], Path::new("/nonexistent"), 0).await;
            let _tx = watched_proved(b, &fx.p);
            joined(&fx.p).await;
            let tree = worktree(b, &fx).await;
            // the cache's file is made by its first use
            fx.p.cache(&ident()).await.unwrap();
            let writer = Busy::writer(&fx.p).await;
            for root in [&fx.root, &tree, &fx.root, &tree] {
                for kind in KINDS {
                    let what = format!("{kind:?} of {}", root.display());
                    let fresh = unheld(&what, asked(&fx.p, root, kind)).await;
                    assert!(fresh.exact(), "{what}: {fresh:?}");
                }
            }
            writer.end().await;
            fx.p.settle_trees().await;

            fx.p.store()
                .parsers()
                .replace(hrafn::chunk::ParserSet::text_only());
            fx.p.refresh_now().await.unwrap();
            for _ in 0..2 {
                fx.p.view_for(&tree, false).await.unwrap();
                fx.p.settle_trees().await;
            }
            let writer = Busy::writer(&fx.p).await;
            for root in [&fx.root, &tree] {
                let what = format!("words of {} with no grammar", root.display());
                unheld(&what, asked(&fx.p, root, Kind::Words)).await;
            }
            writer.end().await;
        })
    })
    .unwrap()
}

/// Four agents ask at one time while a pass runs, the index's own read takes its place, and one long question has a reader:
/// each of the four is answered. The readers of a store are few, so the index has one place among them and no more.
#[test]
fn four_questions_at_once_are_answered_during_a_pass_and_a_long_question() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let m = Meaning::new(SourceKind::LocalEngine, Duration::ZERO);
            let fx = Arc::new(fixture(b, vec![m], Path::new("/nonexistent"), 0).await);
            let _tx = watched_proved(b, &fx.p);
            joined(&fx.p).await;
            let tree = worktree(b, &fx).await;
            let cache = fx.p.cache(&ident()).await.unwrap();
            let hold = fx.p.hold_pass();
            let running = pass(&fx);
            unheld("the pass", hold.reached(1)).await;
            let writer = Busy::writer(&fx.p).await;
            let p = fx.p.clone();
            let long = Busy::of(|wait| async move {
                let read = p.store().handle().read(move |_| {
                    wait();
                    Ok(())
                });
                read.await.unwrap();
            });
            let long = long.await;
            let p = fx.p.clone();
            let own = Busy::of(|wait| async move {
                let read = p.store().attach_cache(cache.path(), move |_| {
                    wait();
                    Ok(())
                });
                read.await.unwrap();
            });
            let own = own.await;
            // a second read of the index's own waits for its place, not for a reader
            let p = fx.p.clone();
            let next = clock::spawn("test:own", async move { lacking(&p).await });

            let four = async {
                tokio::join!(
                    asked(&fx.p, &fx.root, Kind::Name),
                    asked(&fx.p, &tree, Kind::Words),
                    asked(&fx.p, &tree, Kind::Meaning),
                    asked(&fx.p, &fx.root, Kind::Lag),
                )
            };
            unheld("one of four questions", four).await;
            assert!(!next.is_finished(), "the index took a second reader");
            for busy in [own, long, writer] {
                busy.end().await;
            }
            hold.let_go();
            unheld("the pass", running).await.unwrap();
            unheld("the next read", next).await.unwrap();
        })
    })
    .unwrap()
}

/// A question that comes while a long pass runs does not wait for it at all, and names the file that it knows to lack: a
/// save that came during the pass and whose row waits for the store. The first question, when nobody can know yet that the
/// pass is long, waits its short time.
#[test]
fn a_question_behind_a_long_pass_answers_at_once_and_names_the_saved_file() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let fx = Arc::new(fixture(b, Vec::new(), Path::new("/nonexistent"), 0).await);
            fx.p.set_gate_wait(GATE_WAIT);
            let tx = watched_proved(b, &fx.p);
            joined(&fx.p).await;
            let hold = fx.p.hold_pass();
            let running = pass(&fx);
            unheld("the pass", hold.reached(1)).await;
            let writer = Busy::writer(&fx.p).await;
            append(b, &fx.root, "core/alpha.el", SUITCASE);
            heard(&fx.p, &tx, saved("core/alpha.el")).await;
            let names = |fresh: &hrafn::Freshness| {
                let lag = &fresh.lags[..];
                assert_eq!(lag.len(), 1, "{fresh:?}");
                assert_eq!(lag[0].why, hrafn::LagWhy::BasePass);
                assert_eq!(lag[0].files, ["core/alpha.el"], "{fresh:?}");
            };
            let first = query(&fx);
            for _ in 0..3 {
                clock::advance(Duration::from_millis(10)).await;
            }
            assert!(!first.is_finished(), "a small edit is worth a short wait");
            names(&limited(first).await);
            for _ in 0..2 {
                let next = fx.p.view_for(&fx.root, false);
                names(&unheld("a question", next).await.unwrap().fresh);
            }
            writer.end().await;
            hold.let_go();
            unheld("the pass", running).await.unwrap();
            answers_with_the_save(&fx).await;
        })
    })
    .unwrap()
}

/// A file that the user's list denies is in no answer, and a lag is a part of the answer: its save during a long pass is
/// not named, whether the save is still an event or marks the file for the next pass.
#[test]
fn a_lag_never_names_a_denied_file() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let none = Path::new("/nonexistent");
            let fx = fixture(b, Vec::new(), none, 0).await;
            let fx = reopen(b, fx, Vec::new(), none, 0, |root| {
                let config = root.ancestors().nth(2).unwrap().join(".config/drgnx");
                eitri::fs::create_dir_all(b, &config).unwrap();
                let path = root.join("core/alpha.el");
                let list = format!(
                    r#"{{"version": 1, "entries": [{{"kind": "file", "path": "{}"}}]}}"#,
                    path.display()
                );
                eitri::fs::write(b, config.join(norn::deny::DENY_FILE), list).unwrap();
            });
            let fx = Arc::new(fx.await);
            fx.p.set_gate_wait(GATE_WAIT);
            let tx = watched_proved(b, &fx.p);
            joined(&fx.p).await;
            for busy in [true, false] {
                let hold = fx.p.hold_pass();
                let running = pass(&fx);
                unheld("the pass", hold.reached(1)).await;
                let writer = match busy {
                    true => Some(Busy::writer(&fx.p).await),
                    false => None,
                };
                append(b, &fx.root, "core/alpha.el", SUITCASE);
                heard(&fx.p, &tx, saved("core/alpha.el")).await;
                let fresh = limited(query(&fx)).await;
                assert!(!format!("{fresh:?}").contains("alpha"), "{fresh:?}");
                if let Some(writer) = writer {
                    writer.end().await;
                }
                hold.let_go();
                unheld("the pass", running).await.unwrap();
            }
        })
    })
    .unwrap()
}

/// The first question about a worktree opens it and does not wait for that when the store is behind: the base answers and
/// says that the worktree's rows are being made. The opening goes on, and a later question has them.
#[test]
fn a_question_does_not_wait_for_a_worktree_to_open() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let fx = Arc::new(fixture(b, Vec::new(), Path::new("/nonexistent"), 0).await);
            fx.p.set_gate_wait(GATE_WAIT);
            let _tx = watched_proved(b, &fx.p);
            joined(&fx.p).await;
            let tree = fx.root.with_file_name("tree");
            let named = tree.to_str().unwrap();
            git(b, &fx.root, &["worktree", "add", "-q", "-b", "w", named]);
            let writer = Busy::writer(&fx.p).await;
            let mut arrivals = fx.p.arrivals();
            let first = {
                let (fx, tree) = (fx.clone(), tree.clone());
                clock::spawn("test:query", async move {
                    fx.p.view_for(&tree, false).await.unwrap()
                })
            };
            // the main checkout proves its events while the opening waits, before the question's time has passed
            unheld("the proof", arrivals.changed()).await.unwrap();
            unheld("the proof is taken", async {
                while fx.p.proofs_untaken() > 0 {
                    stund::real::sleep(Duration::from_millis(1)).await;
                }
            })
            .await;
            until("the question answers", || first.is_finished()).await;
            let v = first.await.unwrap();
            assert_eq!(v.view, hrafn::View::Base);
            assert!(v.worktree.is_some(), "it says which worktree it is about");
            let whys: Vec<_> = v.fresh.lags.iter().map(|l| l.why).collect();
            assert_eq!(whys, [hrafn::LagWhy::Seeding]);
            assert!(fx.p.tree_status().await.unwrap().is_empty());

            writer.end().await;
            unheld("the opening", fx.p.settle_trees()).await;
            assert_eq!(fx.p.tree_status().await.unwrap().len(), 1);
            fx.p.set_gate_wait(BOUND);
            let v = unheld("the next question", fx.p.view_for(&tree, false)).await;
            let v = v.unwrap();
            assert!(matches!(v.view, hrafn::View::Tree(_)), "{:?}", v.view);
            assert!(v.fresh.exact(), "{:?}", v.fresh);
        })
    })
    .unwrap()
}

/// The event of a proof that does not come costs one question its short wait, not every question: its file is taken away, and
/// the next questions list the checkout instead. The event ends that when it comes after all.
#[test]
fn a_proof_that_does_not_come_is_waited_for_once() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let fx = Arc::new(fixture(b, Vec::new(), Path::new("/nonexistent"), 0).await);
            fx.p.set_gate_wait(GATE_WAIT);
            let cookies = Arc::new(Cookies::default());
            let tx = watched_with(b, &fx.p, true, &cookies);
            joined(&fx.p).await;
            answered(&fx).await;
            let asked = || cookies.asked.load(Ordering::SeqCst);
            let lost = asked();
            cookies.lost.store(true, Ordering::SeqCst);
            limited(query(&fx)).await;
            assert_eq!(asked(), lost + 1);
            until("the file is taken away", || {
                *saman::lock(&cookies.forgotten) == [lost]
            })
            .await;
            for _ in 0..3 {
                answered(&fx).await;
            }
            assert_eq!(asked(), lost + 1, "a second question waited for a proof");
            append(b, &fx.root, "core/alpha.el", SUITCASE);
            answers_with_the_save(&fx).await;

            cookies.lost.store(false, Ordering::SeqCst);
            let late = WatchEvent::Cookie {
                tree: hrafn::MAIN_TREE.into(),
                id: lost,
            };
            heard(&fx.p, &tx, late).await;
            answered(&fx).await;
            assert_eq!(asked(), lost + 2, "the watcher proves again");
        })
    })
    .unwrap()
}

/// A disk that is slow to make the file of a proof costs one question its short wait: the next ones list the checkout. When
/// the file is there after all it is taken away, and the questions ask for proofs again.
#[test]
fn a_question_does_not_wait_for_a_disk_that_makes_the_file_of_a_proof_slowly() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let fx = Arc::new(fixture(b, Vec::new(), Path::new("/nonexistent"), 0).await);
            fx.p.set_gate_wait(GATE_WAIT);
            let cookies = Arc::new(Cookies::default());
            let _tx = watched_with(b, &fx.p, true, &cookies);
            joined(&fx.p).await;
            answered(&fx).await;
            let asked = || cookies.asked.load(Ordering::SeqCst);
            let slow = asked();
            let (made, disk) = channel();
            *saman::lock(&cookies.slow) = Some(disk);
            limited(query(&fx)).await;
            answered(&fx).await;
            assert_eq!(asked(), slow + 1, "a second question waited for the disk");
            assert!(saman::lock(&cookies.forgotten).is_empty());

            drop(made);
            until("the file is taken away", || {
                *saman::lock(&cookies.forgotten) == [slow]
            })
            .await;
            answered(&fx).await;
            assert_eq!(asked(), slow + 2, "the questions ask for proofs again");

            // a disk that says no after a long time: no event can tell that, and the questions ask again as well
            let failed = asked();
            let (refused, disk) = channel();
            *saman::lock(&cookies.slow) = Some(disk);
            cookies.fails.store(true, Ordering::SeqCst);
            limited(query(&fx)).await;
            assert_eq!(asked(), failed + 1);
            drop(refused);
            unheld("the next proof", async {
                while asked() == failed + 1 {
                    answered(&fx).await;
                }
            })
            .await;
        })
    })
    .unwrap()
}

/// A question of the main checkout with the clock standing still: its answer is exact.
async fn answered(fx: &Fx) {
    let v = unheld("a question", fx.p.view_for(&fx.root, false)).await;
    let fresh = v.unwrap().fresh;
    assert!(fresh.exact(), "{fresh:?}");
}

/// A text that the source refused alone is asked again when its time comes, with no edit, no question and no event.
#[test]
fn a_refused_text_is_asked_again_at_its_time() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let m = Meaning::new(SourceKind::LocalEngine, Duration::ZERO);
            *saman::lock(&m.refuses) = Some("beta-run");
            let fx = fixture(b, vec![m.clone()], Path::new("/nonexistent"), 1000).await;
            fx.p.start_tier2();
            fx.p.start_driver();
            let has = |word: &str| m.texts().iter().any(|t| t.contains(word));
            let settled = real_bound(BOUND, async {
                while !(has("alpha-run") && has("gamma-run") && lacking(&fx.p).await.is_empty()) {
                    clock::advance(Duration::from_millis(10)).await;
                    stund::real::sleep(Duration::from_millis(5)).await;
                }
            })
            .await;
            assert!(settled.is_some(), "the pass did not end: {:?}", m.texts());
            assert!(!has("beta-run"), "refused");

            *saman::lock(&m.refuses) = None;
            clock::advance(hrafn::state::POISON_RETRY + Duration::from_secs(1)).await;
            until("the refused text is asked again", || has("beta-run")).await;
        })
    })
    .unwrap();
}
