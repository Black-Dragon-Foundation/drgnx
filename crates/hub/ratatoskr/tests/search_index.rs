//! Hrafn's index in the hub: the embed worker (`ratatoskr embed-worker`, a child process), the hub's side of it
//! (`WorkerEmbedder`), and a project (`Project`: its store, tier 1, tier 2 and their gates).
//!
//! The worker loads the real Granite small from the read-only model volume (`DRGNX_TEST_MODELS`) and fails without
//! it. Worker tests pass `--device cpu` unless they name an adapter (`DRGNX_TEST_ADAPTER`); those are ignored on macOS,
//! whose CI runner has no GPU (as `hrafn-embed/tests/parity_gpu.rs`).
//!
//! test-pattern: handshake (C) for the worker's own tests: the child announces (`ready`, `parked`) and the test acts
//! on that line. The project's gates are gated (B): the hub clock moves only by `clock::advance` (250 ms at a time),
//! tier 2 takes a request only on a permit the test gives, and the test asserts on the status tier 2 publishes when
//! it stops at a gate. The project's tier-1 and identity tests are pure (D): git runs to its exit, no clock.
#![cfg(feature = "test-hooks")]

use draugr::StdChild as Child;
use holl::clock;
use holl::proc::{Command, Io};
use muninn::search::DocEmbedder;
use muninn::search::project::{
    Doubt, Project, ProjectError, ProjectSpec, Status, Tier2, TreeState, UnwatchedWhy, Wait,
    project_id,
};
use muninn::search::send::{Gate, NotOfFiles};
use muninn::search::worker::{WorkerEmbedder, WorkerSpec};
use norn::deny::SharedDeny;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, ExitStatus};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::Semaphore;

/// The texts of these tests are no project's files.
fn gate() -> Gate {
    Gate::not_of_files(NotOfFiles::Eval)
}

const MODEL: &str = "granite-embedding-small-english-r2";
const DIMS: usize = 384;
/// Only bounds a failure: a passing test never waits on it.
const BOUND: Duration = Duration::from_secs(180);

fn exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_drgnx"))
}

/// What the built-in model's vectors are keyed by: its fingerprint (`vec.model` is never the model's name).
fn model_id() -> hrafn_embed::fingerprint::Identity {
    muninn::search::builtin_identity(hrafn_embed::default_model())
}

fn model_dir() -> PathBuf {
    PathBuf::from(stig::var("DRGNX_TEST_MODELS").expect("DRGNX_TEST_MODELS names the model volume"))
        .join(MODEL)
}

fn adapter() -> String {
    stig::var("DRGNX_TEST_ADAPTER").expect("DRGNX_TEST_ADAPTER names the GPU adapter of this run")
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

fn vectors(v: &Value) -> Vec<Vec<f32>> {
    v["vectors"]
        .as_array()
        .unwrap_or_else(|| panic!("no vectors in {v}"))
        .iter()
        .map(|row| {
            row.as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_f64().unwrap() as f32)
                .collect()
        })
        .collect()
}

/// A worker child, its stdin, and its stdout's lines read on a thread.
struct Worker {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    lines: Receiver<Option<Value>>,
    _cache: TempDir,
}

impl Worker {
    fn start(b2: &saman::Blocking, device: &str, extra: &[&str]) -> Worker {
        let cache = tempfile::tempdir().unwrap();
        let mut child = Command::new(exe())
            .arg("embed-worker")
            .args(["--model", MODEL, "--threads", "2", "--device", device])
            .arg("--dir")
            .arg(model_dir())
            .arg("--device-cache")
            .arg(cache.path().join("device.json"))
            .args(extra)
            .spawn(b2, Io::Pipe, Io::Pipe, Io::Inherit)
            .unwrap();
        let stdin = child.stdin.take();
        let out = child.stdout.take().unwrap();
        let (tx, lines) = channel();
        saman::spawn_thread("search-index-lines", move |_b| {
            for line in BufReader::new(out).lines() {
                let Ok(line) = line else { break };
                let v: Value =
                    serde_json::from_str(&line).unwrap_or_else(|e| panic!("{line}: {e}"));
                if tx.send(Some(v)).is_err() {
                    return;
                }
            }
            annall::done(tx.send(None), "tx send");
        })
        .unwrap();
        Worker {
            child: Some(child),
            stdin,
            lines,
            _cache: cache,
        }
    }

    fn send(&mut self, v: Value) {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{v}").unwrap();
        stdin.flush().unwrap();
    }

    /// The next line; `None` at the end of the output.
    fn line(&self, b: &saman::Blocking) -> Option<Value> {
        saman::recv_timeout(b, &self.lines, BOUND).expect("the worker said nothing")
    }

    fn exit(&mut self, b2: &saman::Blocking) -> ExitStatus {
        let mut child = self.child.take().unwrap();
        let (tx, rx) = channel();
        saman::spawn_thread("search-index-wait", move |_b| {
            annall::done(tx.send(child.wait()), "tx send");
        })
        .unwrap();
        saman::recv_timeout(b2, &rx, BOUND)
            .expect("the worker never exited")
            .unwrap()
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(c) = self.child.as_mut() {
            annall::done(c.kill(), "search_index");
            annall::done(c.wait(), "search_index");
        }
    }
}

fn doc(id: u64, texts: &[&str]) -> Value {
    json!({"id": id, "kind": "doc", "texts": texts})
}

/// Pattern C. `--idle-ms 50`, its stdin left open: the test waits for the exit itself, and asserts no time.
#[test]
fn worker_unloads_after_idle() {
    saman::entry(|b| {
        let mut w = Worker::start(b, "cpu", &["--idle-ms", "50"]);
        assert!(w.line(b).unwrap().get("ready").is_some());
        assert!(w.exit(b).success());
        assert_eq!(w.line(b), None);
        assert!(
            w.stdin.is_some(),
            "it went by itself, not at the end of its stdin"
        );
    })
    .unwrap();
}

/// Pattern C. The hub's end closes the worker's stdin: a dead hub leaves no worker.
#[test]
fn worker_exits_when_the_hub_goes() {
    saman::entry(|b| {
        let mut w = Worker::start(b, "cpu", &[]);
        assert!(w.line(b).unwrap().get("ready").is_some());
        drop(w.stdin.take());
        assert!(w.exit(b).success());
        assert_eq!(w.line(b), None);
    })
    .unwrap();
}

/// Pattern C.
#[test]
fn worker_says_its_device_first() {
    saman::entry(|b| {
        let w = Worker::start(b, "cpu", &[]);
        let first = w.line(b).unwrap();
        let ready = &first["ready"];
        assert_eq!(ready["device"], "cpu", "{first}");
        assert!(
            ready["name"].as_str().is_some_and(|n| !n.is_empty()),
            "{first}"
        );
        assert!(ready["why"].as_str().is_some(), "{first}");
    })
    .unwrap();
}

/// Pattern C. `gpu:NAME` (test-hooks) runs on that adapter and destroys its device after the first batch; the next
/// batch runs again on the CPU path, says so first, and its vectors are interchangeable with the GPU's.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "a GPU row: CI's Mac has no GPU, Metal is a real Mac's"
)]
fn device_loss_requeues_on_cpu() {
    saman::entry(|b| {
    let mut w = Worker::start(b, &format!("gpu:{}", adapter()), &[]);
    let first = w.line(b).unwrap();
    assert_eq!(first["ready"]["device"], "gpu", "{first}");
    let text =
        "(defun drgnx-hub-call (method params) \"Send METHOD to the hub.\" (ignore method params))";
    w.send(doc(1, &[text]));
    let on_gpu = vectors(&w.line(b).unwrap()).remove(0);
    assert_eq!(on_gpu.len(), DIMS);
    w.send(doc(2, &[text]));
    let fallback = w.line(b).unwrap();
    assert_eq!(fallback["fallback"]["from"], "gpu", "{fallback}");
    assert!(
        fallback["fallback"]["reason"].as_str().is_some(),
        "{fallback}"
    );
    let answer = w.line(b).unwrap();
    assert_eq!(answer["id"], 2, "{answer}");
    let on_cpu = vectors(&answer).remove(0);
    assert!(
        cosine(&on_gpu, &on_cpu) >= 0.999,
        "{}",
        cosine(&on_gpu, &on_cpu)
    );
}).unwrap();
}

/// Pattern C. `--test-park`: before each batch after a request's first, the worker says `parked` and waits for a
/// line. A query sent then is answered before the next batch, not after the whole request. On the CPU path each text is
/// a batch, however short the texts are.
#[test]
fn query_runs_before_the_next_batch() {
    saman::entry(|b| {
        let mut w = Worker::start(b, "cpu", &["--test-park"]);
        assert!(w.line(b).unwrap().get("ready").is_some());
        w.send(doc(1, &["one", "two", "three"]));
        for (parked, id) in [(1, 2), (2, 3)] {
            assert_eq!(w.line(b).unwrap(), json!({"parked": parked}));
            w.send(
                json!({"id": id, "kind": "query", "texts": ["where does the editor call the hub"]}),
            );
            let query = w.line(b).unwrap();
            assert_eq!(query["id"], id, "the query first: {query}");
            assert_eq!(vectors(&query).len(), 1);
        }
        let docs = w.line(b).unwrap();
        assert_eq!(docs["id"], 1, "{docs}");
        assert_eq!(vectors(&docs).len(), 3);
    })
    .unwrap();
}

/// Pattern C. The GPU path has no address-space cap (a Vulkan driver maps far more than it uses), so the worker reads
/// its peak resident memory between batches. `--test-rss-cap-mb 1` stands for the 1.5 GiB cap, which any worker is
/// over: before a batch it answers the request with the reason (and `exit`) and exits, by itself and cleanly.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "a GPU row: CI's Mac has no GPU, Metal is a real Mac's"
)]
fn gpu_worker_exits_over_its_rss_cap() {
    saman::entry(|b| {
        let mut w = Worker::start(
            b,
            &format!("gpu:{}", adapter()),
            &["--test-rss-cap-mb", "1"],
        );
        let first = w.line(b).unwrap();
        assert_eq!(first["ready"]["device"], "gpu", "{first}");
        let long = "word ".repeat(900);
        w.send(doc(1, &[&long, &long, &long]));
        let answer = w.line(b).unwrap();
        assert_eq!(answer["id"], 1, "{answer}");
        let why = answer["error"]
            .as_str()
            .unwrap_or_else(|| panic!("{answer}"));
        assert!(why.contains("memory") && why.contains("cap"), "{why}");
        assert!(w.exit(b).success());
        assert_eq!(w.line(b), None);
    })
    .unwrap();
}

/// Pattern C. The hub sees that exit as the worker's answer, not a crash: no retry, no crash counted, and the next
/// request starts a fresh worker.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "a GPU row: CI's Mac has no GPU, Metal is a real Mac's"
)]
fn rss_exit_is_not_a_crash_loop() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (cache, ac) = (tempfile::tempdir().unwrap(), power(b, true));
            let dev = format!("gpu:{}", adapter());
            let e = WorkerEmbedder::new(spec(
                cache.path(),
                ac.path(),
                &["--device", &dev, "--test-rss-cap-mb", "1"],
            ));
            let long = "word ".repeat(900);
            let texts = vec![long.clone(), long.clone(), long];
            let err = e.embed_docs(&texts, false, &gate()).await.unwrap_err();
            assert!(err.0.contains("memory"), "{err:?}");
            let facts = e.facts();
            assert_eq!((facts.crashes, facts.spawns), (0, 1), "{facts:?}");
            let err = e.embed_docs(&texts, false, &gate()).await.unwrap_err();
            assert!(err.0.contains("memory"), "{err:?}");
            let facts = e.facts();
            assert_eq!((facts.crashes, facts.spawns), (0, 2), "{facts:?}");
        })
    })
    .unwrap()
}

/// The stop tree of the workers' owners in these tests: one for the process, which ends with it.
fn owners() -> saman::tree::Tree {
    static OWNERS: std::sync::OnceLock<saman::tree::Tree> = std::sync::OnceLock::new();
    OWNERS
        .get_or_init(|| saman::tree::Tree::strict("search-index-test", saman::tree::Mode::Together))
        .clone()
}

fn spec(cache: &Path, power: &Path, test_args: &[&str]) -> WorkerSpec {
    WorkerSpec {
        owners: owners(),
        exe: exe(),
        model: MODEL.into(),
        dir: model_dir(),
        device_cache: cache.join("device.json"),
        threads: 2,
        idle_ms: None,
        power_root: power.to_path_buf(),
        test_args: test_args.iter().map(|s| s.to_string()).collect(),
    }
}

/// `<root>/class/power_supply/`: a mains supply, online or not, and a battery.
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

/// Pattern C. The worker dies inside a request (killed mid-batch): the embedder reports it, starts another and sends
/// the request again, once.
#[test]
fn worker_crash_is_reported_and_retried_once() {
    // the workers crash on purpose: no core dump for the kernel to write (a piped `core_pattern` takes seconds each)
    draugr::limit_cores().unwrap();
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (cache, ac) = (tempfile::tempdir().unwrap(), power(b, true));
            let marker = cache.path().join("crashed");
            let once = WorkerEmbedder::new(spec(
                cache.path(),
                ac.path(),
                &[
                    "--device",
                    "cpu",
                    "--test-crash-once",
                    marker.to_str().unwrap(),
                ],
            ));
            let got = once
                .embed_docs(&["(defun a () 1)".to_string()], false, &gate())
                .await
                .unwrap();
            assert_eq!(got.len(), 1);
            let facts = once.facts();
            assert_eq!((facts.crashes, facts.spawns), (1, 2), "{facts:?}");
            assert!(eitri::fs::present_async(&marker).await);

            let always = WorkerEmbedder::new(spec(
                cache.path(),
                ac.path(),
                &["--device", "cpu", "--test-crash-always"],
            ));
            let err = always
                .embed_docs(&["(defun a () 1)".to_string()], false, &gate())
                .await
                .unwrap_err();
            assert!(err.0.contains("crash"), "{err:?}");
            let facts = always.facts();
            assert_eq!(
                (facts.crashes, facts.spawns),
                (2, 2),
                "retried once only: {facts:?}"
            );
        })
    })
    .unwrap()
}

/// The embed worker runs under the supervisor: every crash is one restart, and the fourth inside 60 s puts it down; a
/// down worker starts nothing (the request has the reason).
#[test]
fn the_embed_worker_runs_under_the_supervisor() {
    use saman::supervise::{ChildState, DownReason, INTENSITY, WINDOW};
    // the workers crash on purpose: no core dump for the kernel to write (a piped `core_pattern` takes seconds each)
    draugr::limit_cores().unwrap();
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (cache, ac) = (tempfile::tempdir().unwrap(), power(b, true));
            let always = WorkerEmbedder::new(spec(
                cache.path(),
                ac.path(),
                &["--device", "cpu", "--test-crash-always"],
            ));
            let texts = ["(defun a () 1)".to_string()];
            // each request starts a worker twice (the first crash is retried once)
            for _ in 0..2 {
                always.embed_docs(&texts, false, &gate()).await.unwrap_err();
            }
            let err = always.embed_docs(&texts, false, &gate()).await.unwrap_err();
            assert!(err.0.contains("60 s"), "{err:?}");
            assert_eq!(
                always.child_state(),
                ChildState::Down {
                    reason: DownReason::Intensity {
                        restarts: INTENSITY,
                        within: WINDOW,
                        how: saman::supervise::How::Died,
                    }
                }
            );
            assert_eq!(
                always.facts().spawns,
                INTENSITY + 1,
                "no start past the third restart"
            );
        })
    })
    .unwrap()
}

/// A worker that ends after its idle time (status 0, no word) is no crash: any number of idle exits leaves the child
/// down as stopped, counts nothing, and the next request starts another.
#[test]
fn an_idle_exit_of_the_embed_worker_is_not_a_crash() {
    use saman::supervise::{ChildState, DownReason, INTENSITY};
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (cache, ac) = (tempfile::tempdir().unwrap(), power(b, true));
            let mut s = spec(cache.path(), ac.path(), &["--device", "cpu"]);
            s.idle_ms = Some(300);
            let e = WorkerEmbedder::new(s);
            let texts = ["(defun a () 1)".to_string()];
            let rounds = INTENSITY + 2;
            for round in 0..rounds {
                e.embed_docs(&texts, false, &gate()).await.unwrap();
                skuld::wait_until_async("the worker exits after its idle time", 60, || async {
                    (e.child_state()
                        == ChildState::Down {
                            reason: DownReason::Stopped,
                        })
                    .then_some(())
                })
                .await;
                assert_eq!(e.facts().crashes, 0, "round {round}");
            }
            e.embed_docs(&texts, false, &gate()).await.unwrap();
            assert_eq!(e.facts().spawns, rounds + 1, "started again each time");
            assert_eq!(e.child_state(), ChildState::Running { pid: None });
        })
    })
    .unwrap()
}

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) {
    let st = holl::proc::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .status(b)
        .unwrap();
    assert!(st.success(), "git {args:?}");
}

fn repo_at(b: &saman::Blocking, dir: &Path, files: &[(&str, &str)]) {
    eitri::fs::create_dir_all(b, dir).unwrap();
    git(b, dir, &["init", "-q"]);
    for (p, c) in files {
        let f = dir.join(p);
        eitri::fs::create_dir_all(b, f.parent().unwrap()).unwrap();
        eitri::fs::write(b, f, c).unwrap();
    }
    git(b, dir, &["add", "-A"]);
    git(b, dir, &["commit", "-q", "-m", "one"]);
}

/// A project of N small Lisp files, one chunk each.
fn lisp_files(n: usize) -> Vec<(String, String)> {
    (0..n)
        .map(|i| {
            (
                format!("core/f{i}.el"),
                format!(";;; f{i}.el\n(defun f{i}-run () \"Run number {i}.\" {i})\n"),
            )
        })
        .collect()
}

struct Fixture {
    home: TempDir,
    state: TempDir,
    root: PathBuf,
}

fn fixture(b: &saman::Blocking, files: &[(String, String)]) -> Fixture {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("src/proj");
    let refs: Vec<(&str, &str)> = files
        .iter()
        .map(|(p, c)| (p.as_str(), c.as_str()))
        .collect();
    repo_at(b, &root, &refs);
    Fixture {
        home,
        state: tempfile::tempdir().unwrap(),
        root,
    }
}

fn project_spec(
    b: &saman::Blocking,
    f: &Fixture,
    embedders: Vec<Arc<WorkerEmbedder>>,
    power: &Path,
) -> ProjectSpec {
    let door = norn::project::Door::in_dir(b, f.state.path());
    project_spec_on(b, f, embedders, power, door)
}

/// [`project_spec`] with the project table's DOOR: a test that opens the project again keeps one table store for both
/// opens (a store dropped on the runtime frees its lease later).
fn project_spec_on(
    b: &saman::Blocking,
    f: &Fixture,
    embedders: Vec<Arc<WorkerEmbedder>>,
    power: &Path,
    door: norn::project::Door,
) -> ProjectSpec {
    ProjectSpec {
        door: Arc::new(door),
        root: f.root.clone(),
        caches: muninn::search::caches::Caches::new(f.state.path()),
        state: f.state.path().to_path_buf(),
        deny: SharedDeny::load(b, f.home.path(), &f.home.path().join(".config/drgnx")),
        parsers: holl::parse_worker::test_parsers(b),
        config: hrafn::Config::default(),
        embedders: embedders
            .into_iter()
            .map(|e| e as Arc<dyn DocEmbedder>)
            .collect(),
        power_root: power.to_path_buf(),
        base: None,
        test_permits: None,
        // the tests wait for tier 2's work: the speed of the machine's disk must not hold it (`StoreSlow`)
        test_pressure: Some(urdr::pressure::Limits::never_moved()),
    }
}

/// F on the virtual clock, on the hub's runtime (`serve`'s: two workers and the clock's park hooks), one F at a time.
/// The clock is the process's, and so is this runtime: an advance and a barrier wait for the workers to park, which
/// only a runtime with the hooks reports, and for every task the clock tracks, so the tests that start tier 2 run
/// here, one after another.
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

async fn status_until(p: &Project, what: &str, f: impl Fn(&Status) -> bool) -> Status {
    let mut rx = p.status();
    let got = stund::real::timeout(BOUND, rx.wait_for(|s| f(s)))
        .await
        .unwrap_or_else(|_| {
            panic!(
                "tier 2 never reached: {what} (now {:?})",
                *p.status().borrow()
            )
        });
    got.unwrap().clone()
}

/// B4: the real gauge. The first pass of a project whose store has no test limits writes its files, and the store's
/// gauge has heard it (its reading is the disk's, never asserted).
#[test]
fn tier1_pass_is_heard_by_the_store_under_the_real_pressure_gauge() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let f = fixture(b, &lisp_files(3));
            let mut spec = project_spec(b, &f, vec![], Path::new("/nonexistent"));
            spec.test_pressure = None;
            let p = Project::open(spec).await.unwrap();
            let r = p.refresh_now().await.unwrap();
            assert_eq!(r.files_changed, 3);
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

/// Pattern D.
#[test]
fn tier1_without_embedder() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let f = fixture(b, &lisp_files(3));
            let p = Project::open(project_spec(b, &f, vec![], Path::new("/nonexistent")))
                .await
                .unwrap();
            let r = p.refresh_now().await.unwrap();
            assert_eq!(r.files_changed, 3);
            assert!(r.chunks_written >= 3);
            assert_eq!(r.keys_missing, 0, "no model, nothing to embed");
            let lag = p.lag(None).await.unwrap();
            assert_eq!(lag.model, None);
            assert_eq!(lag.chunks_behind, 0);
            let symbols: i64 = p
                .store()
                .handle()
                .read(|c| {
                    Ok(c.query_row(
                        "select count(*) from symbol where name = 'f1-run'",
                        [],
                        |r| r.get(0),
                    )?)
                })
                .await
                .unwrap();
            assert_eq!(symbols, 1, "keyword and symbol search have their rows");
            assert_eq!(p.refresh_now().await.unwrap().files_changed, 0);
        })
    })
    .unwrap()
}

/// Pattern D. A query never waits for the base's pass past the gate's wait (the hub's first query after a restart finds
/// the first pass of the base still to run, and the pass queues behind tier 1's other work). The answer is of the stored
/// rows and names the pass as its lag; the pass goes on, and a query that waits for it gets the exact answer.
#[test]
fn the_base_gate_never_waits_for_a_pass_past_its_wait() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let f = fixture(b, &lisp_files(3));
            let p = Project::open(project_spec(b, &f, vec![], Path::new("/nonexistent")))
                .await
                .unwrap();
            // nothing is built: the first pass of the base is due, and the gate does not wait for it
            p.set_gate_wait(Duration::ZERO);
            let v = p.view_for(&f.root, false).await.unwrap();
            assert_eq!(v.view, hrafn::View::Base);
            assert!(
                v.fresh
                    .lags
                    .iter()
                    .any(|l| l.why == hrafn::LagWhy::BasePass),
                "the answer names the pass it did not wait for: {:?}",
                v.fresh
            );
            // the pass went on by itself: a query that waits gets the base as built
            p.set_gate_wait(BOUND);
            let v = p.view_for(&f.root, false).await.unwrap();
            assert!(v.fresh.exact(), "{:?}", v.fresh);
            assert!(v.fresh.base.is_some(), "the base is built: {:?}", v.fresh);
        })
    })
    .unwrap()
}

/// Pattern D. A linked worktree is its main checkout's project: worktree agents search main's store.
#[test]
fn worktree_maps_to_the_main_store() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let f = fixture(b, &lisp_files(1));
            let wt = f.home.path().join("src/proj-topic");
            git(
                b,
                &f.root,
                &["worktree", "add", "-q", "-b", "topic", wt.to_str().unwrap()],
            );
            // the project's door is the one writer of the state's work.db: the lookups below ask through it too
            let mut s = project_spec(b, &f, vec![], Path::new("/nonexistent"));
            s.root = wt.clone();
            let door = s.door.clone();
            let (main_root, main_id) = project_id(&door, &f.root).await.unwrap();
            let (wt_root, wt_id) = project_id(&door, &wt).await.unwrap();
            assert_eq!(wt_id, main_id);
            assert_eq!(wt_root, main_root);
            assert_eq!(
                main_root,
                eitri::fs::canonicalize_async(&f.root).await.unwrap()
            );
            // minted: `p` and 12 hex
            assert_eq!(main_id.len(), 13);
            assert!(
                main_id.starts_with('p') && main_id[1..].bytes().all(|b| b.is_ascii_hexdigit())
            );

            let p = Project::open(s).await.unwrap();
            assert_eq!(p.id(), main_id);
            assert!(
                eitri::fs::present_async(&f.state.path().join(format!("code/{main_id}.db"))).await
            );
        })
    })
    .unwrap()
}

/// Pattern D. A worktree whose main checkout holds nothing but its `.git` (the worktree mounted alone, with the repo's
/// git dir beside it) is its own project: the worktree's files are indexed, not the empty main checkout's.
#[test]
fn worktree_without_its_main_checkout_is_its_own_root() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let f = fixture(b, &lisp_files(2));
            let wt = f.home.path().join("src/proj-alone");
            git(
                b,
                &f.root,
                &["worktree", "add", "-q", "-b", "alone", wt.to_str().unwrap()],
            );
            for e in eitri::fs::read_dir_async(&f.root).await.unwrap().flatten() {
                if e.file_name() != ".git" {
                    let p = e.path();
                    if eitri::fs::is_dir_async(&p).await {
                        eitri::fs::remove_dir_all_async(p).await.unwrap();
                    } else {
                        eitri::fs::remove_file_async(p).await.unwrap();
                    }
                }
            }
            // the project's door is the one writer of the state's work.db: the lookup asks through it
            let mut s = project_spec(b, &f, vec![], Path::new("/nonexistent"));
            let (root, _) = project_id(&s.door, &wt).await.unwrap();
            assert_eq!(root, eitri::fs::canonicalize_async(&wt).await.unwrap());
            s.root = root;
            let p = Project::open(s).await.unwrap();
            p.refresh_now().await.unwrap();
            assert!(
                p.lag(None).await.unwrap().chunks_total > 0,
                "the worktree's files are indexed"
            );
        })
    })
    .unwrap()
}

/// Pattern D. Storage §5.6: a root under `~/org` is refused before anything is listed; a root that holds `~/org`
/// (HOME itself) indexes around it, and a canary there never reaches what tier 2 would embed.
#[test]
fn denied_root_refused_and_canary_never_embedded() {
    saman::entry(|b| saman::Executor::new(2).unwrap().drive(async move {
        let home = tempfile::tempdir().unwrap();
        let canary = format!(
            "canary-{:016x}",
            u64::from(std::process::id()).wrapping_mul(0x9e37_79b9_7f4a_7c15)
        );
        let inside = home.path().join("org/proj");
        repo_at(b, &inside, &[("a.el", "(defun a () 1)\n")]);
        let state = tempfile::tempdir().unwrap();
        let spec_for = |root: PathBuf| ProjectSpec {
            door: Arc::new(norn::project::Door::in_dir(b, state.path())),
            root,
            caches: muninn::search::caches::Caches::new(state.path()),
            state: state.path().to_path_buf(),
            deny: SharedDeny::load(b, home.path(), &home.path().join(".config/drgnx")),
            parsers: holl::parse_worker::test_parsers(b),
            config: hrafn::Config::default(),
            embedders: vec![],
            power_root: PathBuf::from("/nonexistent"),
            base: None,
            test_permits: None,
            test_pressure: None,
        };
        match Project::open(spec_for(inside.clone())).await {
            Err(ProjectError::Denied(why)) => assert!(why.contains("personal notes"), "{why}"),
            Err(e) => panic!("refused for the wrong reason: {e}"),
            Ok(_) => panic!("a root under ~/org was opened"),
        }
        assert!(
            !eitri::fs::present_async(&state.path().join("code")).await,
            "no store for a refused root"
        );

        // HOME as a repository holding ~/org
        eitri::fs::remove_dir_all_async(home.path().join("org/proj/.git")).await.unwrap();
        eitri::fs::write_async(home.path().join("org/notes.org"), format!("* {canary}\n")).await.unwrap();
        repo_at(b, home.path(), &[("src/a.el", "(defun a-home () 1)\n")]);
        let p = Project::open(spec_for(home.path().to_path_buf()))
            .await
            .unwrap();
        let r = p.refresh_now().await.unwrap();
        assert_eq!(r.files_changed, 1, "src/a.el only: {r:?}");
        let leaked: i64 = {
            let like = format!("%{canary}%");
            p.store()
                .handle()
                .read(move |c| {
                    Ok(c.query_row(
                        "select count(*) from chunk c where c.embed_text like ?1
                           or exists (select 1 from file f where f.parse = c.parse and f.path like 'org/%')",
                        [&like],
                        |r| r.get(0),
                    )?)
                })
                .await
                .unwrap()
        };
        assert_eq!(leaked, 0);
        let cache = p.cache(&model_id()).await.unwrap();
        let pending = hrafn::missing(p.store(), &cache, 1000).await.unwrap();
        assert!(pending.iter().all(|(_, _, t)| !t.contains(&canary)));
    })).unwrap()
}

/// Pattern B: tier 2 holds while typing holds, and only between requests. The clock moves by 250 ms advances;
/// tier 2 takes each request on a permit the test gives.
#[test]
fn typing_holds_tier2_between_requests() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let (cache, ac) = (tempfile::tempdir().unwrap(), power(b, true));
            let f = fixture(b, &lisp_files(20));
            let embedder = Arc::new(WorkerEmbedder::new(spec(
                cache.path(),
                ac.path(),
                &["--device", "cpu"],
            )));
            let permits = Arc::new(Semaphore::new(0));
            let mut s = project_spec(b, &f, vec![embedder], ac.path());
            s.test_permits = Some(permits.clone());
            let p = Project::open(s).await.unwrap();
            let total = p.refresh_now().await.unwrap().keys_missing as u64;
            assert_eq!(total, 20);

            p.note_typing();
            p.start_tier2();
            permits.add_permits(1);
            let held =
                status_until(&p, "typing", |s| s.tier2 == Tier2::Waiting(Wait::Typing)).await;
            assert_eq!(held.embedded, 0);
            for _ in 0..11 {
                clock::advance(Duration::from_millis(250)).await;
                let now = p.status().borrow().clone();
                assert_eq!(
                    (now.tier2, now.embedded),
                    (Tier2::Waiting(Wait::Typing), 0),
                    "held for 3 s from the last keystroke"
                );
            }
            clock::advance(Duration::from_millis(250)).await;
            // one request of 8 keys (4 one-chunk files: each chunk's key, then its path's), then tier 2 waits for its
            // next permit
            let after_one = status_until(&p, "the first request", |s| s.embedded == 4).await;
            assert_eq!(after_one.tier2, Tier2::Running);

            p.note_typing();
            permits.add_permits(1);
            let again = status_until(&p, "typing again", |s| {
                s.tier2 == Tier2::Waiting(Wait::Typing)
            })
            .await;
            assert_eq!(again.embedded, 4, "held between requests, never inside one");
            assert_eq!(
                p.lag(Some(&model_id())).await.unwrap().chunks_behind as u64,
                total - 4
            );

            permits.add_permits(100);
            for _ in 0..12 {
                clock::advance(Duration::from_millis(250)).await;
            }
            let done = status_until(&p, "idle", |s| s.tier2 == Tier2::Idle).await;
            assert_eq!(done.embedded, total);
            assert_eq!(p.lag(Some(&model_id())).await.unwrap().chunks_behind, 0);
        })
    })
    .unwrap()
}

/// Pattern B (the gate is the power supply's state). On battery tier 2 waits for AC and no worker starts; tier 1
/// goes on.
#[test]
fn battery_holds_tier2_and_tier1_goes_on() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let (cache, bat) = (tempfile::tempdir().unwrap(), power(b, false));
            let f = fixture(b, &lisp_files(3));
            let embedder = Arc::new(WorkerEmbedder::new(spec(cache.path(), bat.path(), &[])));
            let p = Project::open(project_spec(b, &f, vec![embedder.clone()], bat.path()))
                .await
                .unwrap();
            assert_eq!(p.refresh_now().await.unwrap().files_changed, 3);
            p.start_tier2();
            let held =
                status_until(&p, "battery", |s| s.tier2 == Tier2::Waiting(Wait::Battery)).await;
            assert_eq!(held.embedded, 0);
            assert_eq!(embedder.facts().spawns, 0, "no worker on battery");

            eitri::fs::write_async(
                f.root.join("core/f1.el"),
                ";;; f1.el\n(defun f1-run () \"Changed.\" 10)\n",
            )
            .await
            .unwrap();
            assert_eq!(p.refresh_now().await.unwrap().files_changed, 1);
            assert_eq!(p.status().borrow().tier2, Tier2::Waiting(Wait::Battery));
            assert_eq!(embedder.facts().spawns, 0);
        })
    })
    .unwrap()
}

/// Pattern B. `index now` overrides the battery wait, in a worker started with `--device auto`, which measures.
#[test]
fn index_now_overrides_battery() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let (cache, bat) = (tempfile::tempdir().unwrap(), power(b, false));
            let f = fixture(b, &lisp_files(3));
            let embedder = Arc::new(WorkerEmbedder::new(spec(cache.path(), bat.path(), &[])));
            let p = Project::open(project_spec(b, &f, vec![embedder.clone()], bat.path()))
                .await
                .unwrap();
            p.refresh_now().await.unwrap();
            p.start_tier2();
            status_until(&p, "battery", |s| s.tier2 == Tier2::Waiting(Wait::Battery)).await;
            p.index_now().await.unwrap();
            let done = status_until(&p, "idle", |s| s.tier2 == Tier2::Idle).await;
            assert_eq!(done.embedded, 3);
            let facts = embedder.facts();
            assert_eq!(facts.device_arg.as_deref(), Some("auto"), "{facts:?}");
            let ready = facts.ready.expect("the worker said its device");
            let why = ready["why"].as_str().unwrap();
            assert!(!why.contains("nothing measured"), "{ready}");
        })
    })
    .unwrap()
}

/// Pattern B. A choice measured on battery is kept with a mark: the next worker on battery takes it and measures nothing,
/// and the first one on AC measures and puts its own choice, with no mark, in its place.
#[test]
fn a_choice_measured_on_battery_is_kept_until_ac() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (cache, bat, ac) = (
                tempfile::tempdir().unwrap(),
                power(b, false),
                power(b, true),
            );
            let file = cache.path().join("device.json");
            let why = async |power: &Path| {
                let embedder = WorkerEmbedder::new(spec(cache.path(), power, &[]));
                embedder.embed_query("where is it", None).await.unwrap();
                let ready = embedder.facts().ready.expect("the worker said its device");
                ready["why"].as_str().unwrap().to_string()
            };
            let kept = || {
                eitri::fs::read_to_string(b, &file)
                    .ok()
                    .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            };

            why(bat.path()).await;
            let mut first = kept().unwrap_or_default();
            assert_eq!(first["battery"], true, "kept, with its mark: {first}");

            first["why"] = "kept by the test".into();
            eitri::fs::write(b, &file, first.to_string()).unwrap();
            assert_eq!(why(bat.path()).await, "kept by the test");
            assert_ne!(why(ac.path()).await, "kept by the test", "AC measures");
            let on_ac = kept().unwrap_or_default();
            assert_eq!(on_ac["battery"], false, "{on_ac}");
        })
    })
    .unwrap()
}

/// Pattern B. A wake that finds nothing missing leaves tier 2 idle. The refresh before tier 2 starts leaves a wake
/// (`Notify` keeps it), and `index now`, read at the gate of tier 2's first pass, is never waited for; once the request
/// is done that kept wake must not take tier 2 back to its battery gate. Tier 2 takes each pass on a permit, and the
/// test gives one more than the request and the pass that finds nothing; the hub's barrier is the gate after them.
#[test]
fn a_wake_with_nothing_missing_stays_idle() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let (cache, bat) = (tempfile::tempdir().unwrap(), power(b, false));
            let f = fixture(b, &lisp_files(3));
            let embedder = Arc::new(WorkerEmbedder::new(spec(cache.path(), bat.path(), &[])));
            let permits = Arc::new(Semaphore::new(0));
            let mut s = project_spec(b, &f, vec![embedder], bat.path());
            s.test_permits = Some(permits.clone());
            let p = Project::open(s).await.unwrap();
            assert_eq!(p.refresh_now().await.unwrap().keys_missing, 3);
            p.start_tier2();
            p.index_now().await.unwrap();
            permits.add_permits(3);
            let done = status_until(&p, "the request's end", |s| {
                s.embedded == 3 && s.tier2 != Tier2::Running
            })
            .await;
            assert_eq!(done.tier2, Tier2::Idle);
            assert_eq!(
                clock::barrier().await,
                Vec::<String>::new(),
                "the barrier held"
            );
            assert_eq!(
                *p.status().borrow(),
                Status {
                    tier2: Tier2::Idle,
                    embedded: 3
                },
                "nothing is missing: tier 2 stays idle"
            );
            assert_eq!(permits.available_permits(), 1, "no pass after the last");
        })
    })
    .unwrap()
}

/// Pattern B. A query on battery takes the measured device, as on AC (`search.battery-gpu` ships as `dgpu`).
#[test]
fn query_on_battery_takes_the_measured_device() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (cache, bat) = (tempfile::tempdir().unwrap(), power(b, false));
            let embedder = WorkerEmbedder::new(spec(cache.path(), bat.path(), &[]));
            let v = embedder
                .embed_query("where does the editor call the hub", None)
                .await
                .unwrap();
            assert_eq!(v.len(), DIMS);
            let facts = embedder.facts();
            assert_eq!(facts.device_arg.as_deref(), Some("auto"), "{facts:?}");
            assert_eq!(facts.spawns, 1);
        })
    })
    .unwrap()
}

/// Pattern B. Where the settings keep the GPU asleep on battery, a query there takes the CPU path and measures nothing.
#[test]
fn query_on_battery_takes_the_cpu_when_the_settings_say_so() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (cache, bat) = (tempfile::tempdir().unwrap(), power(b, false));
            let embedder = WorkerEmbedder::new(spec(cache.path(), bat.path(), &[]));
            embedder.set_gpu_on_battery(false);
            embedder
                .embed_query("where does the editor call the hub", None)
                .await
                .unwrap();
            let facts = embedder.facts();
            assert_eq!(facts.device_arg.as_deref(), Some("cpu"), "{facts:?}");
            assert_eq!(facts.ready.unwrap()["device"], "cpu");
        })
    })
    .unwrap()
}

// ---- worktree overlays in the hub (H16 overlay design §6, O6) ----

/// A project of three Lisp files, its base built, and N linked worktrees `wt-0`… on branches `b0`….
async fn with_trees(b: &saman::Blocking, n: usize) -> (Fixture, Project, Vec<PathBuf>) {
    let f = fixture(b, &lisp_files(3));
    let trees: Vec<PathBuf> = (0..n)
        .map(|i| {
            let wt = f.home.path().join(format!("src/wt-{i}"));
            git(
                b,
                &f.root,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    &format!("b{i}"),
                    wt.to_str().unwrap(),
                ],
            );
            wt
        })
        .collect();
    let p = Project::open(project_spec(b, &f, vec![], Path::new("/nonexistent")))
        .await
        .unwrap();
    // the rows under this fixture ask for the answer of the check their query starts. The product's own short bound on
    // that wait ("checking" in the answer) is another row's (`the_base_gate_never_waits_for_a_pass_past_its_wait`)
    p.set_gate_wait(BOUND);
    p.refresh_now().await.unwrap();
    (f, p, trees)
}

/// The file rows of the tree KEY names.
async fn tree_rows(p: &Project, key: &str) -> Vec<(String, Option<String>)> {
    let key = key.to_string();
    p.store()
        .handle()
        .read(move |c| {
            let mut st = c.prepare(
                "select f.path, f.blob from file f join tree t on t.id = f.tree where t.key = ?1 order by f.path",
            )?;
            Ok(st
                .query_map([key], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?)
        })
        .await
        .unwrap()
}

/// The tree's line in the project's tree status.
async fn tree_live(p: &Project, key: &str) -> muninn::search::project::TreeLive {
    p.tree_status()
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.key == key)
        .unwrap_or_else(|| panic!("no tree {key}"))
}

/// The tree at ROOT opened and seeded: its key.
async fn seeded(p: &Project, root: &Path) -> String {
    let v = p.view_for(root, false).await.unwrap();
    p.settle_trees().await;
    v.worktree.expect("a linked worktree has a key")
}

fn edit(b: &saman::Blocking, root: &Path, rel: &str, name: &str) {
    eitri::fs::write(
        b,
        root.join(rel),
        format!(";;; edited\n(defun {name} () \"Edited here.\" 1)\n"),
    )
    .unwrap();
}

/// Pattern D. The main checkout answers from the base; a linked worktree from its own view once seeded.
#[test]
fn view_for_names_the_tree() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (f, p, trees) = with_trees(b, 1).await;
            let v = p.view_for(&f.root, false).await.unwrap();
            assert_eq!(v.view, hrafn::View::Base);
            assert_eq!(v.worktree, None);
            edit(b, &trees[0], "core/f1.el", "wt-only-fn");
            let key = seeded(&p, &trees[0]).await;
            let v = p.view_for(&trees[0], false).await.unwrap();
            assert!(matches!(v.view, hrafn::View::Tree(_)), "{v:?}");
            assert_eq!(tree_rows(&p, &key).await.len(), 1);
        })
    })
    .unwrap()
}

/// Pattern D. F7: a tree with no watch is checked at every query when no check runs, never from a reading of the last
/// seconds: an edit right after the last check is in the next answer (a check was skipped for 5 s after the last).
#[test]
fn f7_an_unwatched_tree_is_checked_at_every_query() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (_f, p, trees) = with_trees(b, 1).await;
            let key = seeded(&p, &trees[0]).await;
            edit(b, &trees[0], "core/f1.el", "first-edit");
            p.view_for(&trees[0], false).await.unwrap();
            p.settle_trees().await;
            let first = tree_rows(&p, &key).await;
            edit(b, &trees[0], "core/f1.el", "second-edit");
            p.view_for(&trees[0], false).await.unwrap();
            p.settle_trees().await;
            assert_ne!(
                tree_rows(&p, &key).await,
                first,
                "the second edit was checked"
            );
        })
    })
    .unwrap()
}

/// Pattern D. A worktree named through a link (macOS's temporary folders are under /var, a link to /private/var) is
/// seeded and answers from its view: the overlay reads its true name, which `eitri` opens.
#[test]
fn a_worktree_named_through_a_link_is_seeded() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (f, p, trees) = with_trees(b, 1).await;
            let link = f.home.path().join("link");
            eitri::fs::symlink_async(f.home.path().join("src"), &link)
                .await
                .unwrap();
            let via = link.join(trees[0].file_name().unwrap());
            edit(b, &trees[0], "core/f1.el", "wt-only-fn");
            let key = seeded(&p, &via).await;
            let v = p.view_for(&via, false).await.unwrap();
            assert!(matches!(v.view, hrafn::View::Tree(_)), "{v:?}");
            assert_eq!(
                v.root,
                eitri::fs::canonicalize_async(&trees[0]).await.unwrap()
            );
            assert_eq!(tree_rows(&p, &key).await.len(), 1);
        })
    })
    .unwrap()
}

/// Pattern D. The watcher lost events (the kernel's queue overflowed): every worktree is read again as a whole, so an edit
/// that no event named reaches its overlay.
#[test]
fn a_lost_queue_reads_the_worktrees_again() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (_f, p, trees) = with_trees(b, 1).await;
            let q = quiet_watch(b, &p);
            let key = seeded(&p, &trees[0]).await;
            assert!(tree_rows(&p, &key).await.is_empty());
            edit(b, &trees[0], "core/f1.el", "missed-fn");
            let checks = tree_live(&p, &key).await.checks;
            q.send(hrafn::WatchEvent::Overflow);
            p.view_for(&trees[0], false).await.unwrap();
            p.settle_trees().await;
            assert_eq!(row_paths(&p, &key).await, ["core/f1.el"]);
            assert!(
                tree_live(&p, &key).await.checks > checks,
                "the whole tree was read"
            );
        })
    })
    .unwrap()
}

/// Pattern B: tier 2 takes each request on a permit that the test gives. An event of the project's own watcher names a file
/// of a worktree: that file is embedded before the rest, though it is the last one in every other order. Nothing but the
/// watcher tells the index of it.
#[test]
fn a_file_that_changed_in_a_worktree_is_embedded_before_the_rest() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let (cache, ac) = (tempfile::tempdir().unwrap(), power(b, true));
            let f = fixture(b, &lisp_files(20));
            let wt = f.home.path().join("src/wt-0");
            let at = wt.to_str().unwrap();
            git(b, &f.root, &["worktree", "add", "-q", "-b", "topic", at]);
            let embedder = Arc::new(WorkerEmbedder::new(spec(
                cache.path(),
                ac.path(),
                &["--device", "cpu"],
            )));
            let permits = Arc::new(Semaphore::new(0));
            let mut s = project_spec(b, &f, vec![embedder], ac.path());
            s.test_permits = Some(permits.clone());
            let p = Project::open(s).await.unwrap();
            p.set_gate_wait(BOUND);
            p.refresh_now().await.unwrap();
            let q = quiet_watch(b, &p);
            let key = seeded(&p, &wt).await;
            edit(b, &wt, "core/f9.el", "edited-in-the-worktree");
            let mut arrived = p.arrivals();
            q.send(hrafn::WatchEvent::File {
                tree: key,
                rel: "core/f9.el".into(),
            });
            // the project's reader has the event: no driver runs here, so only the question below takes it
            clock::timeout(Duration::from_secs(10), arrived.changed())
                .await
                .expect("the event arrives")
                .unwrap();
            p.view_for(&wt, false).await.unwrap();
            p.settle_trees().await;
            p.start_tier2();
            // a request holds the chunks of 4 files: `f9` is the last of 20 by its name
            permits.add_permits(2);
            status_until(&p, "the first files", |s| s.embedded >= 4).await;
            let vectors = p.cache(&model_id()).await.unwrap();
            let left = hrafn::missing(p.store(), &vectors, 1000).await.unwrap();
            assert!(!left.is_empty(), "the rest waits");
            assert!(
                left.iter().all(|(_, _, t)| !t.contains("Run number 9.")),
                "the changed file is embedded first"
            );
        })
    })
    .unwrap()
}

// ---- the gate: every answer is exact at query time, or says that it lags (Hrafn freshness design) ----

/// A watcher double that accepts every tree and sends only what a test gives it; it keeps no cookie, so the gate checks
/// a tree itself (the proof of a watcher is an accelerator, never the only way).
struct Quiet {
    rx: Mutex<Option<Receiver<hrafn::WatchEvent>>>,
    tx: std::sync::mpsc::Sender<hrafn::WatchEvent>,
    /// Every later `add_tree` of a tree besides main fails with `ENOSPC`.
    refuse: std::sync::atomic::AtomicBool,
}

impl Quiet {
    /// An event, as if the kernel's queue had it.
    fn send(&self, e: hrafn::WatchEvent) {
        self.tx.send(e).unwrap();
    }

    fn refuse(&self) {
        self.refuse.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

impl hrafn::Watch for Quiet {
    fn events(&self) -> Receiver<hrafn::WatchEvent> {
        saman::lock(&self.rx).take().unwrap_or_else(|| channel().1)
    }

    fn add_tree(&self, _b: &saman::Blocking, spec: hrafn::TreeSpec) -> Result<(), hrafn::AddError> {
        if spec.key != hrafn::MAIN_TREE && self.refuse.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(hrafn::AddError::NoSpace("the double's budget".into()));
        }
        Ok(())
    }
}

/// The project watched by a double that sends nothing but what a test gives it.
fn quiet_watch(b: &saman::Blocking, p: &Project) -> Arc<Quiet> {
    let (tx, rx) = channel();
    let q = Arc::new(Quiet {
        rx: Mutex::new(Some(rx)),
        tx,
        refuse: false.into(),
    });
    let q2 = q.clone();
    let w = Arc::new(hrafn::ProjectWatch::new(move || {
        Ok(q2.clone() as Arc<dyn hrafn::Watch>)
    }));
    w.add_tree(b, hrafn::TreeSpec::main(p.root())).unwrap();
    p.watch(b, w);
    q
}

/// The paths of the tree KEY's rows.
async fn row_paths(p: &Project, key: &str) -> Vec<String> {
    tree_rows(p, key).await.into_iter().map(|r| r.0).collect()
}

/// Pattern D. A commit made in a watched tree that no event told of (the stamp: HEAD moved) is in the next answer: the
/// gate reads HEAD and the index at query time, and no wait or settle is between the query and the rows.
#[test]
fn a_commit_no_event_told_of_is_in_the_next_answer() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (_f, p, trees) = with_trees(b, 1).await;
            let _tx = quiet_watch(b, &p);
            let key = seeded(&p, &trees[0]).await;
            assert!(tree_live(&p, &key).await.watched);
            edit(b, &trees[0], "core/f1.el", "committed-fn");
            git(b, &trees[0], &["add", "-A"]);
            git(b, &trees[0], &["commit", "-q", "-m", "two"]);
            let v = p.view_for(&trees[0], false).await.unwrap();
            assert_eq!(row_paths(&p, &key).await, ["core/f1.el"]);
            assert!(v.fresh.exact(), "{:?}", v.fresh);
            assert_eq!(v.fresh.at, hrafn::stamp::of_root(b, &trees[0]).head);
        })
    })
    .unwrap()
}

/// Pattern D. Files in directories that did not exist in the base (a new crate's source folder), committed in a watched
/// tree that no event told of, are in the next answer, and so is a new directory that is not committed yet.
#[test]
fn files_in_new_directories_are_in_the_next_answer() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (_f, p, trees) = with_trees(b, 1).await;
            let _tx = quiet_watch(b, &p);
            let key = seeded(&p, &trees[0]).await;
            edit_new(
                b,
                &trees[0],
                "tools/fix/rules/class.el",
                "committed-in-a-new-directory",
            );
            git(b, &trees[0], &["add", "-A"]);
            git(b, &trees[0], &["commit", "-q", "-m", "two"]);
            edit_new(b, &trees[0], "tools/more/deep/form.el", "not-committed-yet");
            let v = p.view_for(&trees[0], false).await.unwrap();
            assert_eq!(
                row_paths(&p, &key).await,
                ["tools/fix/rules/class.el", "tools/more/deep/form.el"]
            );
            assert!(v.fresh.exact(), "{:?}", v.fresh);
        })
    })
    .unwrap()
}

/// A file ROOT/REL, its directories made.
fn edit_new(b: &saman::Blocking, root: &Path, rel: &str, name: &str) {
    let dir = root.join(rel).parent().unwrap().to_path_buf();
    eitri::fs::create_dir_all(b, dir).unwrap();
    edit(b, root, rel, name);
}

/// Pattern D. An edit whose event the watcher dropped is in the next answer: a watched tree is proved at query time, and
/// without a proof it is checked.
#[test]
fn a_dropped_edit_event_is_in_the_next_answer() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (_f, p, trees) = with_trees(b, 1).await;
            let _tx = quiet_watch(b, &p);
            let key = seeded(&p, &trees[0]).await;
            edit(b, &trees[0], "core/f2.el", "dropped-fn");
            let v = p.view_for(&trees[0], false).await.unwrap();
            assert_eq!(row_paths(&p, &key).await, ["core/f2.el"]);
            assert!(v.fresh.exact(), "{:?}", v.fresh);
        })
    })
    .unwrap()
}

/// Pattern D. The base moved (a commit in the main checkout) inside the git quiet period, with no event: the answer is of
/// the new commit, and says which commit it is of.
#[test]
fn a_base_moved_inside_the_quiet_period_answers_at_the_new_commit() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (f, p, _trees) = with_trees(b, 0).await;
            let _tx = quiet_watch(b, &p);
            edit(b, &f.root, "core/f0.el", "new-base-fn");
            git(b, &f.root, &["add", "-A"]);
            git(b, &f.root, &["commit", "-q", "-m", "two"]);
            let v = p.view_for(&f.root, false).await.unwrap();
            assert!(base_names(&p).await.contains(&"new-base-fn".to_string()));
            assert!(v.fresh.exact(), "{:?}", v.fresh);
            assert_eq!(v.fresh.base, hrafn::stamp::of_root(b, &f.root).head);
        })
    })
    .unwrap()
}

/// Pattern D. Tier 1 is behind (git holds its lock, the base moved): the answer says `git-locked`, and when the store
/// thread says its disk is saturated it says `store-busy` too (an answer is exact or says it lags). A calm store never
/// says it.
#[test]
fn a_saturated_store_with_tier_1_behind_says_store_busy() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (f, p, _trees) = with_trees(b, 0).await;
            let _tx = quiet_watch(b, &p);
            edit(b, &f.root, "core/f0.el", "new-base-fn");
            git(b, &f.root, &["add", "-A"]);
            git(b, &f.root, &["commit", "-q", "-m", "two"]);
            eitri::fs::write(b, f.root.join(".git/index.lock"), "").unwrap();
            let v = p.view_for(&f.root, false).await.unwrap();
            let why = |v: &muninn::search::project::ViewOf| {
                v.fresh.lags.iter().map(|l| l.why).collect::<Vec<_>>()
            };
            assert!(why(&v).contains(&hrafn::LagWhy::GitLocked), "{:?}", v.fresh);
            assert!(
                !why(&v).contains(&hrafn::LagWhy::StoreBusy),
                "a calm store: {:?}",
                v.fresh
            );
            // this test puts the store under pressure by an event: the store judges by its own limits again
            p.store()
                .observe_pressure(urdr::pressure::Event::JudgeBy(
                    urdr::pressure::Limits::DEFAULT,
                ))
                .await
                .unwrap();
            p.store()
                .observe_pressure(urdr::pressure::Event::Wal(80 << 20))
                .await
                .unwrap();
            let mut watch = p.store().pressure_watch();
            stund::real::timeout(std::time::Duration::from_secs(60), async {
                while watch.borrow_and_update().pressure == urdr::pressure::Pressure::Normal {
                    if watch.changed().await.is_err() {
                        return;
                    }
                }
            })
            .await
            .expect("the store thread took the measurement");
            let v = p.view_for(&f.root, false).await.unwrap();
            assert!(why(&v).contains(&hrafn::LagWhy::GitLocked), "{:?}", v.fresh);
            assert!(why(&v).contains(&hrafn::LagWhy::StoreBusy), "{:?}", v.fresh);
        })
    })
    .unwrap()
}

/// Pattern D. A stale tree (edits while the hub was down) has its edits in the first answer, not in the second: the
/// query waits for the check it starts.
#[test]
fn a_stale_trees_first_answer_has_the_edit() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (f, p, trees) = with_trees(b, 1).await;
            let key = seeded(&p, &trees[0]).await;
            drop(p);
            edit(b, &trees[0], "core/f2.el", "while-down-fn");
            let p = Project::open(project_spec(b, &f, vec![], Path::new("/nonexistent")))
                .await
                .unwrap();
            p.set_gate_wait(BOUND);
            let v = p.view_for(&trees[0], false).await.unwrap();
            assert_eq!(row_paths(&p, &key).await, ["core/f2.el"]);
            assert!(v.fresh.exact(), "{:?}", v.fresh);
        })
    })
    .unwrap()
}

/// Pattern D. The watcher says it lost a tree: the tree is unwatched for a typed reason, and the next query checks it
/// (an edit made after the loss is in that answer).
#[test]
fn a_lost_tree_is_unwatched_and_checked_at_the_next_query() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (_f, p, trees) = with_trees(b, 1).await;
            let q = quiet_watch(b, &p);
            let key = seeded(&p, &trees[0]).await;
            assert!(tree_live(&p, &key).await.watched);
            // the budget is spent for good: the watch tried again at the next use fails too
            q.refuse();
            let mut arrived = p.arrivals();
            q.send(hrafn::WatchEvent::Lost {
                tree: key.clone(),
                why: "ENOSPC".into(),
            });
            // the project's reader has the event (a bound of seconds: a hung reader fails the test)
            clock::timeout(Duration::from_secs(10), arrived.changed())
                .await
                .expect("the event arrives")
                .unwrap();
            edit(b, &trees[0], "core/f1.el", "after-loss-fn");
            let v = p.view_for(&trees[0], false).await.unwrap();
            let l = tree_live(&p, &key).await;
            assert!(!l.watched);
            assert_eq!(
                l.state,
                TreeState::Unwatched(UnwatchedWhy::Lost),
                "the watch was refused"
            );
            assert_eq!(row_paths(&p, &key).await, ["core/f1.el"]);
            assert!(v.fresh.exact(), "{:?}", v.fresh);
        })
    })
    .unwrap()
}

/// Pattern D. A tree past the resident cap never answers from the base as if it were its own: an evicted tree's query
/// seeds it and waits (its edit is in the answer), and when the seed has not ended in the gate's wait the answer is of
/// the base and says that it lags.
#[test]
fn an_evicted_tree_never_answers_as_exact_from_base_data() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (_f, p, trees) = with_trees(b, 2).await;
            p.set_resident_cap(1);
            edit(b, &trees[0], "core/f0.el", "first-tree-fn");
            edit(b, &trees[1], "core/f1.el", "second-tree-fn");
            let a = seeded(&p, &trees[0]).await;
            seeded(&p, &trees[1]).await;
            assert!(tree_rows(&p, &a).await.is_empty(), "tree 0 was evicted");
            let v = p.view_for(&trees[0], false).await.unwrap();
            assert!(matches!(v.view, hrafn::View::Tree(_)), "{v:?}");
            assert_eq!(row_paths(&p, &a).await, ["core/f0.el"]);
            assert!(v.fresh.exact(), "{:?}", v.fresh);
            // evicted again, and the gate does not wait: the base answers, and the answer says so
            seeded(&p, &trees[1]).await;
            p.set_gate_wait(Duration::ZERO);
            let v = p.view_for(&trees[0], false).await.unwrap();
            assert_eq!(
                v.fresh.exact(),
                matches!(v.view, hrafn::View::Tree(_)),
                "a base answer for a tree is never exact: {v:?}"
            );
        })
    })
    .unwrap()
}

/// Every regular file under ROOT (not `.git`), relative, with its bytes.
fn files_of(b3: &saman::Blocking, root: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    fn walk(
        b2: &saman::Blocking,
        root: &Path,
        dir: &Path,
        out: &mut std::collections::BTreeMap<String, Vec<u8>>,
    ) {
        for e in eitri::fs::read_dir(b2, dir).unwrap().flatten() {
            let p = e.path();
            if p.file_name().is_some_and(|n| n == ".git") {
                continue;
            }
            if eitri::fs::is_dir(b2, &p) {
                walk(b2, root, &p, out);
            } else if let Ok(b) = eitri::fs::read(b2, &p) {
                let rel = p.strip_prefix(root).unwrap().to_string_lossy().into_owned();
                out.insert(rel, b);
            }
        }
    }
    let mut out = Default::default();
    walk(b3, root, root, &mut out);
    out
}

/// The oracle: the paths where TREE's files differ from the base checkout's, from the two checkouts on disk.
fn differing(b2: &saman::Blocking, base: &Path, tree: &Path) -> Vec<String> {
    let (b, t) = (files_of(b2, base), files_of(b2, tree));
    let mut all: Vec<&String> = b.keys().chain(t.keys()).collect();
    all.sort();
    all.dedup();
    all.into_iter()
        .filter(|p| b.get(*p) != t.get(*p))
        .cloned()
        .collect()
}

/// The answer for ROOT once the checks it started have ended. The project's gate wait is the test's bound: the gate waits
/// for the passes and checks it starts, and `settle_trees` is the event that ends the wait for the rest. A tree that is not watched checks on
/// every query, so the answer judged is the second one, with its own check ended too; its lags are `Checking` only.
async fn settled_view(p: &Project, root: &Path) -> muninn::search::project::ViewOf {
    p.view_for(root, false).await.unwrap();
    p.settle_trees().await;
    let v = p.view_for(root, false).await.unwrap();
    p.settle_trees().await;
    assert!(
        v.fresh
            .lags
            .iter()
            .all(|l| matches!(l.why, hrafn::LagWhy::Checking)),
        "an answer that is not exact names a running check only: {:?}",
        v.fresh
    );
    v
}

/// Pattern D. The property: after any sequence of edits, temporary renames, short-lived directories, commits, resets,
/// base moves, dropped events, evictions and restarts, the answer for a tree is exact and its rows are what a
/// from-scratch diff of the two checkouts gives. The sequences are from fixed seeds (no clock); the answer is judged
/// once the checks the gate started have ended.
#[test]
fn the_answer_is_the_from_scratch_diff_after_any_sequence() {
    for seed in 1..=6u64 {
        saman::entry(|b| {
            saman::Executor::new(2).unwrap().drive(async move {
                let (f, mut p, trees) = with_trees(b, 2).await;
                // a query waits for the passes and checks it started (a zero wait answers before the base's pass, naming it)
                p.set_gate_wait(BOUND);
                // held so that the double's channel stays open
                let mut _tx = (seed % 2 == 0).then(|| quiet_watch(b, &p));
                let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
                let mut next = move |n: u64| {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    state % n
                };
                let t = trees[0].clone();
                let key = seeded(&p, &t).await;
                let mut commits = 0;
                for step in 0..10 {
                    let file = format!("core/f{}.el", next(3));
                    let tag = format!("s{seed}-{step}");
                    let what = next(10);
                    match what {
                        0..=2 => edit(b, &t, &file, &tag),
                        3 => {
                            // an editor's atomic write: a temporary name, then the target
                            let tmp = t.join(format!("{file}.tmp.{step}"));
                            eitri::fs::write_async(&tmp, format!(";;; tmp {tag}\n"))
                                .await
                                .unwrap();
                            eitri::fs::rename_async(&tmp, t.join(&file)).await.unwrap();
                        }
                        4 => {
                            // a directory that lives for no time
                            let d = t.join(format!("short-{step}"));
                            eitri::fs::create_dir_async(&d).await.unwrap();
                            eitri::fs::write_async(d.join("x.el"), ";;; x\n")
                                .await
                                .unwrap();
                            eitri::fs::remove_file_async(d.join("x.el")).await.unwrap();
                            eitri::fs::remove_dir_async(&d).await.unwrap();
                        }
                        5 => {
                            git(b, &t, &["add", "-A"]);
                            git(b, &t, &["commit", "-q", "--allow-empty", "-m", &tag]);
                            commits += 1;
                        }
                        6 if commits > 0 => {
                            git(b, &t, &["reset", "-q", "--hard", "HEAD~1"]);
                            commits -= 1;
                        }
                        7 => {
                            edit(b, &f.root, &file, &tag);
                            git(b, &f.root, &["add", "-A"]);
                            git(b, &f.root, &["commit", "-q", "-m", &tag]);
                        }
                        8 => {
                            // the other tree takes the only resident place: this one is evicted
                            p.set_resident_cap(1);
                            seeded(&p, &trees[1]).await;
                        }
                        _ if what == 9 && step % 2 == 0 => {
                            // a restart
                            drop(p);
                            p = Project::open(project_spec(
                                b,
                                &f,
                                vec![],
                                Path::new("/nonexistent"),
                            ))
                            .await
                            .unwrap();
                            p.set_gate_wait(BOUND);
                            _tx = (seed % 2 == 0).then(|| quiet_watch(b, &p));
                        }
                        _ => {}
                    }
                    let base_v = settled_view(&p, &f.root).await;
                    let v = settled_view(&p, &t).await;
                    assert!(
                        base_v.fresh.exact(),
                        "seed {seed} step {step}: {:?}",
                        base_v.fresh
                    );
                    assert!(matches!(v.view, hrafn::View::Tree(_)), "{v:?}");
                    assert_eq!(
                        row_paths(&p, &key).await,
                        differing(b, &f.root, &t),
                        "seed {seed} step {step} (op {what})"
                    );
                }
            })
        })
        .unwrap();
    }
}

/// A watcher double: one tree besides main at a time, the next one is `ENOSPC`.
struct OneTree {
    trees: Mutex<Vec<String>>,
}

impl hrafn::Watch for OneTree {
    fn events(&self) -> Receiver<hrafn::WatchEvent> {
        channel().1
    }
    fn add_tree(&self, _b: &saman::Blocking, spec: hrafn::TreeSpec) -> Result<(), hrafn::AddError> {
        let mut t = saman::lock(&self.trees);
        if spec.key != hrafn::MAIN_TREE && t.iter().any(|k| k != hrafn::MAIN_TREE) {
            return Err(hrafn::AddError::NoSpace("the double's budget".into()));
        }
        t.push(spec.key);
        Ok(())
    }
    fn remove_tree(&self, key: &str) {
        saman::lock(&self.trees).retain(|k| k != key);
    }
}

/// How many threads of this process are named NAME (Linux: `/proc/self/task/*/comm`).
#[cfg(target_os = "linux")]
fn threads_named(b: &saman::Blocking, name: &str) -> usize {
    eitri::fs::read_dir(b, "/proc/self/task")
        .unwrap()
        .filter_map(Result::ok)
        .filter(|t| {
            eitri::fs::read_to_string(b, t.path().join("comm")).is_ok_and(|c| c.trim_end() == name)
        })
        .count()
}

/// Pattern D. Stop works from every state: the reader thread of a real watcher's stream ends when the project closes.
/// Close ends the watcher (`Watch::end` drops the stream's sender), the reader wakes on the disconnect and exits; no
/// thread is left, and nothing joins it. A watcher that keeps its own sender (a test's double) is not the production
/// path: its reader ends at its next event, which finds the project ended, and holds the project only for the length of
/// one event, so it keeps nothing alive.
#[cfg(target_os = "linux")]
#[test]
fn the_reader_thread_of_a_real_watcher_ends_after_close() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (_f, p, _trees) = with_trees(b, 0).await;
            let before = threads_named(b, "search:watch");
            let w = Arc::new(hrafn::ProjectWatch::new({
                let common = p.root().join(".git");
                move || hrafn::HostWatch::new(&common).map(|w| Arc::new(w) as Arc<dyn hrafn::Watch>)
            }));
            w.add_tree(b, hrafn::TreeSpec::main(p.root())).unwrap();
            p.watch(b, w);
            assert_eq!(
                threads_named(b, "search:watch"),
                before + 1,
                "the project reads the stream on one thread"
            );
            p.close().await;
            skuld::wait_until("the reader thread ends", 10, || {
                (threads_named(b, "search:watch") == before).then_some(())
            });
        })
    })
    .unwrap();
}

/// The project P watched by the real watcher.
#[cfg(target_os = "linux")]
fn really_watched(b: &saman::Blocking, p: &Project) {
    let w = Arc::new(hrafn::ProjectWatch::new({
        let common = p.root().join(".git");
        move || hrafn::HostWatch::new(&common).map(|w| Arc::new(w) as Arc<dyn hrafn::Watch>)
    }));
    w.add_tree(b, hrafn::TreeSpec::main(p.root())).unwrap();
    p.watch(b, w);
}

/// Pattern D. A folder that moves out of the project takes its files with it: the kernel tells of the folder alone, neither
/// the commit nor git's index moves, and the answer after it has no file at the old place (their rows stayed, and the answer
/// was exact). Out of the project, because files at a new place in it would start a pass over everything.
#[cfg(target_os = "linux")]
#[test]
fn a_folder_that_moves_leaves_no_file_at_its_old_place() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (f, p, _trees) = with_trees(b, 0).await;
            really_watched(b, &p);
            let first = p.view_for(&f.root, false).await.unwrap();
            assert!(first.fresh.exact(), "{:?}", first.fresh);
            eitri::fs::rename(b, f.root.join("core"), f.root.with_file_name("taken")).unwrap();
            let v = p.view_for(&f.root, false).await.unwrap();
            let paths: Vec<String> = p
                .store()
                .handle()
                .read(|c| {
                    let mut st = c.prepare("select path from file where tree = 0 order by path")?;
                    Ok(st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
                })
                .await
                .unwrap();
            assert!(v.fresh.exact(), "{:?}", v.fresh);
            assert!(
                !paths.iter().any(|p| p.starts_with("core/")),
                "the old place: {paths:?}"
            );
        })
    })
    .unwrap()
}

/// Pattern D. The same in a worktree: each file of the old place is gone from the worktree's view.
#[cfg(target_os = "linux")]
#[test]
fn a_worktrees_folder_that_moves_leaves_no_file_at_its_old_place() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (_f, p, trees) = with_trees(b, 1).await;
            really_watched(b, &p);
            let key = seeded(&p, &trees[0]).await;
            assert!(tree_live(&p, &key).await.watched);
            let first = p.view_for(&trees[0], false).await.unwrap();
            assert!(first.fresh.exact(), "{:?}", first.fresh);
            eitri::fs::rename(b, trees[0].join("core"), trees[0].join("moved")).unwrap();
            let v = p.view_for(&trees[0], false).await.unwrap();
            assert!(v.fresh.exact(), "{:?}", v.fresh);
            let rows = tree_rows(&p, &key).await;
            let at = |dir: &str, there: bool| {
                rows.iter()
                    .filter(|(p, blob)| p.starts_with(dir) && blob.is_some() == there)
                    .count()
            };
            assert_eq!(at("moved/", true), 3, "the new place: {rows:?}");
            assert_eq!(at("core/", false), 3, "the old place: {rows:?}");
        })
    })
    .unwrap()
}

/// The paths that the view of V shows: the base's rows with the tree's own over them.
#[cfg(target_os = "linux")]
async fn shown(p: &Project, v: &muninn::search::project::ViewOf) -> Vec<String> {
    let tree = v.view.tree();
    p.store()
        .handle()
        .read(move |c| {
            let mut st = c.prepare(
                "select path from file f where tree in (0, ?1) and blob is not null
                   and (tree = ?1 or not exists (select 1 from file t where t.tree = ?1 and t.path = f.path))
                 order by path",
            )?;
            Ok(st
                .query_map([tree], |r| r.get(0))?
                .collect::<Result<_, _>>()?)
        })
        .await
        .unwrap()
}

/// Git ignored the folder `gen` of the checkout at ROOT when it joined the watch, by the rules in RULES. The rules let the
/// folder in: the next answer has its file, and a save in the folder after it is in the answer after that (the folder had no
/// watch, so no event told of that save, and the answer was exact).
#[cfg(target_os = "linux")]
async fn a_folder_that_the_rules_let_in(
    b: &saman::Blocking,
    p: &Project,
    root: &Path,
    rules: &Path,
) {
    eitri::fs::write(b, rules, "gen/\n").unwrap();
    edit_new(b, root, "gen/first.el", "first-made-fn");
    really_watched(b, p);
    // a worktree is seeded, joins the watch and is exact
    p.view_for(root, false).await.unwrap();
    p.settle_trees().await;
    let v = p.view_for(root, false).await.unwrap();
    assert!(v.fresh.exact(), "{:?}", v.fresh);
    assert!(!shown(p, &v).await.contains(&"gen/first.el".to_string()));
    eitri::fs::write(b, rules, "").unwrap();
    let v = p.view_for(root, false).await.unwrap();
    assert!(v.fresh.exact(), "{:?}", v.fresh);
    let paths = shown(p, &v).await;
    assert!(paths.contains(&"gen/first.el".to_string()), "{paths:?}");
    edit(b, root, "gen/second.el", "second-made-fn");
    let v = p.view_for(root, false).await.unwrap();
    assert!(v.fresh.exact(), "{:?}", v.fresh);
    let paths = shown(p, &v).await;
    assert!(paths.contains(&"gen/second.el".to_string()), "{paths:?}");
}

/// Pattern D. The main checkout's `.gitignore` lets a folder in.
#[cfg(target_os = "linux")]
#[test]
fn a_folder_that_gitignore_lets_in_is_watched() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (f, p, _trees) = with_trees(b, 0).await;
            let rules = f.root.join(".gitignore");
            a_folder_that_the_rules_let_in(b, &p, &f.root, &rules).await;
        })
    })
    .unwrap()
}

/// Pattern D. The repository's own exclude file lets a folder in: it is no file of a checkout, and it counts for each one.
#[cfg(target_os = "linux")]
#[test]
fn a_folder_that_the_exclude_file_lets_in_is_watched() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (f, p, _trees) = with_trees(b, 0).await;
            let rules = f.root.join(".git/info/exclude");
            a_folder_that_the_rules_let_in(b, &p, &f.root, &rules).await;
        })
    })
    .unwrap()
}

/// Pattern D. The same in a worktree, by its own `.gitignore`.
#[cfg(target_os = "linux")]
#[test]
fn a_worktrees_folder_that_gitignore_lets_in_is_watched() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (_f, p, trees) = with_trees(b, 1).await;
            let rules = trees[0].join(".gitignore");
            a_folder_that_the_rules_let_in(b, &p, &trees[0], &rules).await;
        })
    })
    .unwrap()
}

/// Pattern D. The same in a worktree, by the exclude file of the common git folder.
#[cfg(target_os = "linux")]
#[test]
fn a_worktrees_folder_that_the_exclude_file_lets_in_is_watched() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (f, p, trees) = with_trees(b, 1).await;
            let rules = f.root.join(".git/info/exclude");
            a_folder_that_the_rules_let_in(b, &p, &trees[0], &rules).await;
        })
    })
    .unwrap()
}

/// Pattern D. On `ENOSPC` the least recently used tree is unwatched (the new one is watched), and the unwatched tree
/// still answers right after its check.
#[test]
fn watch_budget_unwatches_lru_tree() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (_f, p, trees) = with_trees(b, 2).await;
            let w = Arc::new(hrafn::ProjectWatch::new(|| {
                Ok(Arc::new(OneTree {
                    trees: Mutex::new(vec![]),
                }) as Arc<dyn hrafn::Watch>)
            }));
            w.add_tree(b, hrafn::TreeSpec::main(p.root())).unwrap();
            p.watch(b, w);
            let a = seeded(&p, &trees[0]).await;
            assert!(tree_live(&p, &a).await.watched);
            let newer = seeded(&p, &trees[1]).await;
            assert!(
                tree_live(&p, &newer).await.watched,
                "the new tree is watched"
            );
            let la = tree_live(&p, &a).await;
            assert!(!la.watched);
            assert_eq!(la.state, TreeState::Unwatched(UnwatchedWhy::Evicted));
            edit(b, &trees[0], "core/f2.el", "after-unwatch-fn");
            p.view_for(&trees[0], false).await.unwrap();
            p.settle_trees().await;
            assert_eq!(
                tree_rows(&p, &a)
                    .await
                    .iter()
                    .map(|r| r.0.as_str())
                    .collect::<Vec<_>>(),
                ["core/f2.el"]
            );
        })
    })
    .unwrap()
}

/// Pattern D. A query in an unwatched tree answers at once from its rows; its check reads only the stat-dirty file,
/// and a burst of queries runs one check at a time, each ask served by a check that began after it (no time to live: F7),
/// never more than one check for an ask.
#[test]
fn query_check_is_stat_bound_and_coalesced() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (_f, p, trees) = with_trees(b, 1).await;
            let key = seeded(&p, &trees[0]).await;
            let not_watched = TreeState::Unwatched(UnwatchedWhy::NotWatched);
            assert_eq!(tree_live(&p, &key).await.state, not_watched);
            let before = tree_live(&p, &key).await.checks;
            edit(b, &trees[0], "core/f1.el", "dirty-fn");
            // a burst: the base's listing waits until all three asks have come, so they ask together, and each waits for
            // the check that answers for it
            p.hold_base_listing(3);
            let listings = p.base_listings();
            let burst = tokio::join!(
                p.view_for(&trees[0], false),
                p.view_for(&trees[0], false),
                p.view_for(&trees[0], false)
            );
            for v in [burst.0, burst.1, burst.2] {
                let v = v.unwrap();
                assert!(matches!(v.view, hrafn::View::Tree(_)), "{v:?}");
                assert_eq!(v.state, Some(not_watched));
                assert!(v.fresh.exact(), "{:?}", v.fresh);
            }
            p.settle_trees().await;
            let l = tree_live(&p, &key).await;
            assert_eq!(
                p.base_listings() - listings,
                1,
                "the asks of a burst share one base listing"
            );
            assert!(
                (before + 1..=before + 2).contains(&l.checks),
                "the check, and at most one after it, for the burst: {}",
                l.checks - before
            );
            assert!(
                l.last.as_ref().is_some_and(|s| s.read <= 1),
                "stat-bound: {:?}",
                l.last
            );
            assert_eq!(tree_rows(&p, &key).await.len(), 1);
        })
    })
    .unwrap()
}

/// Pattern D. A 17th tree evicts the least recently used tree's rows; a tree used again is kept.
#[test]
fn resident_cap_evicts_lru() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            use muninn::search::project::RESIDENT_CAP;
            let (_f, p, trees) = with_trees(b, RESIDENT_CAP + 1).await;
            let mut keys = Vec::new();
            for (i, t) in trees.iter().enumerate().take(RESIDENT_CAP) {
                edit(b, t, "core/f0.el", &format!("tree-{i}-fn"));
                keys.push(seeded(&p, t).await);
            }
            // tree 0 is used again: tree 1 is now the least recently used
            p.view_for(&trees[0], false).await.unwrap();
            p.settle_trees().await;
            let last = &trees[RESIDENT_CAP];
            edit(b, last, "core/f0.el", "last-tree-fn");
            seeded(&p, last).await;
            let held: Vec<String> = p
                .tree_status()
                .await
                .unwrap()
                .into_iter()
                .map(|t| t.key)
                .collect();
            assert_eq!(held.len(), RESIDENT_CAP);
            assert!(!held.contains(&keys[1]), "{held:?}");
            assert!(held.contains(&keys[0]), "{held:?}");
            assert!(tree_rows(&p, &keys[1]).await.is_empty());
            assert_eq!(tree_rows(&p, &keys[0]).await.len(), 1);
        })
    })
    .unwrap()
}

/// The keys of the worktrees that P holds.
async fn held(p: &Project) -> Vec<String> {
    let trees = p.tree_status().await.unwrap();
    trees.into_iter().map(|t| t.key).collect()
}

/// Until a drop of a worktree is at HOLD: the worktree is chosen, and the drop has not had its turn.
async fn chosen(hold: &muninn::search::project::RoundHold) {
    stund::real::timeout(Duration::from_secs(60), hold.reached(1))
        .await
        .expect("a worktree is chosen");
}

/// Pattern D. A worktree that is used after the cap chose it, and before its drop has its turn, stays: the cap chooses again.
#[test]
fn a_worktree_used_after_the_cap_chose_it_stays() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (_f, p, trees) = with_trees(b, 3).await;
            let p = Arc::new(p);
            p.set_resident_cap(2);
            let first = seeded(&p, &trees[0]).await;
            let second = seeded(&p, &trees[1]).await;
            let hold = p.hold_drop();
            let (p2, root) = (p.clone(), trees[2].clone());
            let asked = clock::spawn("test:third", async move { seeded(&p2, &root).await });
            chosen(&hold).await;
            p.view_for(&trees[0], false).await.unwrap();
            hold.let_go();
            let third = asked.await.unwrap();
            let held = held(&p).await;
            assert_eq!(held.len(), 2, "{held:?}");
            assert!(held.contains(&first) && held.contains(&third), "{held:?}");
            assert!(!held.contains(&second), "{held:?}");
        })
    })
    .unwrap()
}

/// Pattern D. The sweep found a worktree's folder gone, and before the drop has its turn the folder is back and a query uses
/// it: the worktree stays, with its rows.
#[test]
fn a_worktree_used_after_the_sweep_chose_it_stays() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (_f, p, trees) = with_trees(b, 1).await;
            let p = Arc::new(p);
            edit(b, &trees[0], "core/f0.el", "stays-fn");
            let key = seeded(&p, &trees[0]).await;
            let away = trees[0].with_file_name("away");
            eitri::fs::rename(b, &trees[0], &away).unwrap();
            let hold = p.hold_drop();
            let p2 = p.clone();
            let swept = clock::spawn("test:sweep", async move { p2.sweep_trees().await });
            chosen(&hold).await;
            eitri::fs::rename(b, &away, &trees[0]).unwrap();
            let v = p.view_for(&trees[0], false).await.unwrap();
            hold.let_go();
            assert_eq!(swept.await.unwrap().unwrap(), 0, "nothing is dropped");
            assert_eq!(held(&p).await, std::slice::from_ref(&key));
            assert_eq!(tree_rows(&p, &key).await.len(), 1);
            let after = p.view_for(&trees[0], false).await.unwrap();
            assert_eq!(after.view, v.view);
            assert!(after.fresh.exact(), "{:?}", after.fresh);
        })
    })
    .unwrap()
}

/// Pattern D. `git worktree remove` drops the tree's overlay; a locked worktree whose folder is missing keeps its rows.
#[test]
fn removed_worktree_drops_its_overlay() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (f, p, trees) = with_trees(b, 2).await;
            edit(b, &trees[0], "core/f0.el", "gone-fn");
            edit(b, &trees[1], "core/f0.el", "locked-fn");
            let (gone, locked) = (seeded(&p, &trees[0]).await, seeded(&p, &trees[1]).await);
            git(
                b,
                &f.root,
                &["worktree", "lock", trees[1].to_str().unwrap()],
            );
            eitri::fs::rename_async(&trees[1], f.home.path().join("src/moved-away"))
                .await
                .unwrap();
            git(
                b,
                &f.root,
                &["worktree", "remove", "--force", trees[0].to_str().unwrap()],
            );
            p.sweep_trees().await.unwrap();
            let held: Vec<String> = p
                .tree_status()
                .await
                .unwrap()
                .into_iter()
                .map(|t| t.key)
                .collect();
            assert_eq!(held, std::slice::from_ref(&locked));
            assert!(tree_rows(&p, &gone).await.is_empty());
            assert_eq!(tree_rows(&p, &locked).await.len(), 1);
        })
    })
    .unwrap()
}

/// Pattern D. Edits made while the hub was down: on open the tree is stale, the first query answers at once from the
/// stored rows, and its check brings the edits in.
#[test]
fn restart_rechecks_stale_tree() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (f, p, trees) = with_trees(b, 1).await;
            edit(b, &trees[0], "core/f0.el", "before-down-fn");
            let key = seeded(&p, &trees[0]).await;
            drop(p);
            edit(b, &trees[0], "core/f2.el", "while-down-fn");
            let p = Project::open(project_spec(b, &f, vec![], Path::new("/nonexistent")))
                .await
                .unwrap();
            p.set_gate_wait(BOUND);
            let opened = TreeState::Stale(Doubt::Opened);
            assert_eq!(tree_live(&p, &key).await.state, opened);
            // the query waits for the check: the state is the one after it, and the edits are in the answer already
            let v = p.view_for(&trees[0], false).await.unwrap();
            let not_watched = TreeState::Unwatched(UnwatchedWhy::NotWatched);
            assert_eq!(v.state, Some(not_watched));
            p.settle_trees().await;
            assert_eq!(
                tree_rows(&p, &key)
                    .await
                    .iter()
                    .map(|r| r.0.as_str())
                    .collect::<Vec<_>>(),
                ["core/f0.el", "core/f2.el"]
            );
        })
    })
    .unwrap()
}

/// The symbol names the base view holds.
async fn base_names(p: &Project) -> Vec<String> {
    p.store()
        .handle()
        .read(|c| {
            let mut st = c.prepare(
                "select s.name from symbol s join file f on f.tree = 0 and f.parse = s.parse
                 order by s.name",
            )?;
            Ok(st
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .await
        .unwrap()
}

/// Pattern D. The repo's rules are read at every tier-1 listing, not when the project opens: no reopen, and a file a
/// new line ignores loses its rows at the next refresh; take the line away and the rows come back.
#[test]
fn editing_search_toml_takes_effect_at_the_next_refresh() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let f = fixture(b, &lisp_files(3));
            let p = Project::open(project_spec(b, &f, vec![], Path::new("/nonexistent")))
                .await
                .unwrap();
            assert_eq!(p.refresh_now().await.unwrap().files_changed, 3);
            assert!(base_names(&p).await.contains(&"f1-run".to_string()));
            let toml = f.root.join(".drgnx/search.toml");
            eitri::fs::create_dir_all_async(toml.parent().unwrap())
                .await
                .unwrap();
            eitri::fs::write_async(&toml, "ignore = [\"core/f1.el\"]\n")
                .await
                .unwrap();
            // f1 goes, and the dot path itself comes in as an unparsed row
            assert_eq!(p.refresh_now().await.unwrap().files_changed, 2);
            let n = base_names(&p).await;
            assert!(!n.contains(&"f1-run".to_string()), "{n:?}");
            assert!(n.contains(&"f0-run".to_string()) && n.contains(&"f2-run".to_string()));
            // a file that cannot be read is an error the listing reports, not the defaults
            eitri::fs::write_async(&toml, "ignore = [\n").await.unwrap();
            let e = p.refresh_now().await.unwrap_err();
            assert!(e.to_string().contains("search.toml cannot be read"), "{e}");
            eitri::fs::remove_file_async(&toml).await.unwrap();
            // f1 back, the rules file gone
            assert_eq!(p.refresh_now().await.unwrap().files_changed, 2);
            assert!(base_names(&p).await.contains(&"f1-run".to_string()));
        })
    })
    .unwrap()
}

/// Pattern D. The base-checkout setting (H16 overlay design §6.5): with another checkout as the base, tier 1 builds
/// from it, a query there answers from the base, and the main checkout is a worktree with its own overlay. Changing
/// the base back rebuilds from main and re-seeds the trees.
#[test]
fn base_setting_builds_from_that_checkout() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let f = fixture(b, &lisp_files(3));
            let next = f.home.path().join("src/proj-next");
            git(
                b,
                &f.root,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "next",
                    next.to_str().unwrap(),
                ],
            );
            edit(b, &next, "core/f1.el", "next-line-fn");
            git(b, &next, &["commit", "-qam", "next"]);
            // one project table for both opens: a door made again per open would meet the old one's lease
            let table = norn::store::CoordDb::spawn(b, f.state.path().join(norn::schema::FILE));
            let door = || norn::project::Door::new(table.clone());
            let mut spec = project_spec_on(b, &f, vec![], Path::new("/nonexistent"), door());
            spec.base = Some(next.clone());
            let p = Project::open(spec).await.unwrap();
            p.set_gate_wait(BOUND);
            p.refresh_now().await.unwrap();
            assert!(base_names(&p).await.contains(&"next-line-fn".to_string()));
            assert_eq!(
                p.view_for(&next, false).await.unwrap().view,
                hrafn::View::Base
            );
            let key = seeded(&p, &f.root).await;
            assert_eq!(
                tree_rows(&p, &key)
                    .await
                    .iter()
                    .map(|r| r.0.as_str())
                    .collect::<Vec<_>>(),
                ["core/f1.el"],
                "main differs from the base in f1"
            );
            // ended, then opened: the project's store is closed and awaited before the reopen
            p.close().await;
            // back to main as the base: tier 1 rebuilds from it
            let p = Project::open(project_spec_on(
                b,
                &f,
                vec![],
                Path::new("/nonexistent"),
                door(),
            ))
            .await
            .unwrap();
            p.set_gate_wait(BOUND);
            p.refresh_now().await.unwrap();
            let n = base_names(&p).await;
            assert!(!n.contains(&"next-line-fn".to_string()), "{n:?}");
            assert_eq!(
                p.view_for(&f.root, false).await.unwrap().view,
                hrafn::View::Base
            );
            p.close().await;
            table.end(b);
        })
    })
    .unwrap()
}

async fn symbol_count(p: &Project, name: &'static str) -> i64 {
    p.store()
        .handle()
        .read(move |c| {
            Ok(
                c.query_row("select count(*) from symbol where name = ?1", [name], |r| {
                    r.get(0)
                })?,
            )
        })
        .await
        .unwrap()
}

/// Pattern D. A grammar built after the last pass moves the language stamp: the hub's tick runs tier 1 though no
/// file changed, and the file that read as text has its symbol. The grammar is a new set the project's holder takes
/// (`search.packs_reload`'s effect); nothing is process-wide.
#[test]
fn a_grammar_built_later_makes_the_tick_parse_again_without_an_edit() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let f = fixture(
                b,
                &[(
                    "a.py".to_string(),
                    "def make_widget(n):\n    return n\n".to_string(),
                )],
            );
            let parsers = std::sync::Arc::new(hrafn::chunk::Parsers::text_only());
            let mut spec = project_spec(b, &f, vec![], Path::new("/nonexistent"));
            spec.parsers = parsers.clone();
            let p = Project::open(spec).await.unwrap();

            // the Python grammar is not built: the file reads as text, and a tick with nothing new does nothing
            p.refresh_now().await.unwrap();
            assert_eq!(symbol_count(&p, "make_widget").await, 0);
            assert!(
                p.run_due().await.unwrap().is_none(),
                "no file and no grammar changed"
            );

            // the grammar is built: the next tick parses the unedited file again
            assert!(parsers.replace(holl::parse_worker::test_set(b)).moved());
            assert!(
                p.run_due().await.unwrap().is_some(),
                "the moved stamp runs tier 1"
            );
            assert_eq!(symbol_count(&p, "make_widget").await, 1);
            assert!(
                p.run_due().await.unwrap().is_none(),
                "and then nothing is stale"
            );
        })
    })
    .unwrap()
}

// ---- the index's merges after overlay jobs (the owner runs `hrafn::maintain` after a tree's job, not inside it) ----

/// The live tier-0 segments of the project's n-gram index.
async fn live_tier_0(p: &Project) -> usize {
    use hrafn::ngram::merge::SegState;
    p.store()
        .ngram_segments()
        .await
        .unwrap()
        .iter()
        .filter(|s| s.state == SegState::Live && s.level == 0)
        .count()
}

/// Pattern D. Each overlay write adds one n-gram segment, and only the main checkout's saves and passes merged them: a
/// tree edited ten times left ten live tier-0 segments (at most seven are healthy). The owner merges after a tree's job.
#[test]
fn ten_overlay_writes_leave_fewer_than_eight_live_tier_0_segments() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (_f, p, trees) = with_trees(b, 1).await;
            let key = seeded(&p, &trees[0]).await;
            // each write's blob becomes a segment of its own
            p.store().set_fresh_min(1);
            for i in 0..10 {
                edit(b, &trees[0], "core/f1.el", &format!("wt-fn-{i}"));
                p.view_for(&trees[0], false).await.unwrap();
                p.settle_trees().await;
            }
            assert_eq!(row_paths(&p, &key).await, ["core/f1.el"]);
            let n = live_tier_0(&p).await;
            assert!(n < 8, "{n} live tier-0 segments after ten overlay writes");
        })
    })
    .unwrap()
}

/// Pattern D. A merge the overlay's job started never holds a query: the merge runs after the job's count is zero, a
/// step at a time, so the next query's gate waits for its own check only, and its answer lags in nothing.
#[test]
fn a_merge_after_an_overlay_job_never_holds_the_next_query() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (_f, p, trees) = with_trees(b, 1).await;
            let key = seeded(&p, &trees[0]).await;
            // one gram a step: the merge of ten segments takes many steps, and the queries below run between them
            p.store().set_merge_chunk(1);
            p.store().set_fresh_min(1);
            for i in 0..10 {
                edit(b, &trees[0], "core/f1.el", &format!("wt-fn-{i}"));
                let v = p.view_for(&trees[0], false).await.unwrap();
                assert!(
                    v.fresh.lags.is_empty(),
                    "query {i}: the answer lags in {:?}",
                    v.fresh.lags
                );
                assert_eq!(row_paths(&p, &key).await, ["core/f1.el"], "query {i}");
            }
            p.settle_trees().await;
            let n = live_tier_0(&p).await;
            assert!(n < 8, "{n} live tier-0 segments once the merges ended");
        })
    })
    .unwrap()
}

/// Pattern D (the index catch-up of a base that moved by hundreds of commits). A pass never waits for the merges of the
/// segments it wrote, and the merges wait while the store's thread says its disk is saturated: ten passes under a
/// saturated reading have returned and the merger still waits; once the checkpoint's report ends the state, the merger
/// looks again and the segments merge.
#[test]
fn the_merges_of_a_pass_wait_for_a_saturated_disk_and_never_hold_the_pass() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (f, p, _trees) = with_trees(b, 0).await;
            let _tx = quiet_watch(b, &p);
            // this test puts the store under pressure by an event: the store judges by its own limits again, and the good
            // commits of the passes do not end the state (the checkpoint's report below does)
            p.store()
                .observe_pressure(urdr::pressure::Event::JudgeBy(urdr::pressure::Limits {
                    calm: u32::MAX,
                    ..urdr::pressure::Limits::DEFAULT
                }))
                .await
                .unwrap();
            p.store()
                .observe_pressure(urdr::pressure::Event::Wal(80 << 20))
                .await
                .unwrap();
            let mut watch = p.store().pressure_watch();
            stund::real::timeout(std::time::Duration::from_secs(60), async {
                while watch.borrow_and_update().pressure == urdr::pressure::Pressure::Normal {
                    if watch.changed().await.is_err() {
                        return;
                    }
                }
            })
            .await
            .expect("the store thread took the measurement");
            for i in 0..10 {
                edit(b, &f.root, "core/f0.el", &format!("catch-up-fn-{i}"));
                git(b, &f.root, &["add", "-A"]);
                git(b, &f.root, &["commit", "-q", "-m", &format!("c{i}")]);
                p.refresh_now().await.unwrap();
            }
            // every pass returned, and the merger is still waiting for the disk: one look at the wait, not a wait by a clock
            let waiting = {
                let merged = p.merged();
                tokio::pin!(merged);
                std::future::poll_fn(|cx| {
                    std::task::Poll::Ready(
                        std::future::Future::poll(merged.as_mut(), cx).is_pending(),
                    )
                })
                .await
            };
            assert!(waiting, "the merges did not wait for the saturated disk");
            // the checkpoint's report: the frames that waited fell, so the state ends and the merger looks again
            p.store()
                .observe_pressure(urdr::pressure::Event::Checkpointed(0))
                .await
                .unwrap();
            stund::real::timeout(std::time::Duration::from_secs(60), p.merged())
                .await
                .expect("the merges ran once the disk could take them");
            let n = live_tier_0(&p).await;
            assert!(n < 8, "{n} live tier-0 segments once the merges ended");
        })
    })
    .unwrap()
}

/// Pattern D. The merger gives the allocator's free pages back after a merge, and not after a look that found nothing to
/// merge: each save asks for a look, and a trim holds every thread that needs memory. Here every third save finds enough
/// fresh blobs for a segment, so a merge ran when the number of live segments of the lowest tier changed.
#[test]
fn the_merger_gives_free_pages_back_after_a_merge_and_not_after_a_look() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (f, p, _trees) = with_trees(b, 0).await;
            let _tx = quiet_watch(b, &p);
            p.merged().await;
            p.store().set_fresh_min(3);
            let (mut looks, mut merges) = (0, 0);
            for i in 0..10 {
                let (live, trims) = (live_tier_0(&p).await, p.merge_trims());
                edit(b, &f.root, "core/f0.el", &format!("trimmed-fn-{i}"));
                p.refresh_now().await.unwrap();
                p.merged().await;
                let merged = live_tier_0(&p).await != live;
                assert_eq!(p.merge_trims() > trims, merged, "save {i}");
                if merged {
                    merges += 1;
                } else {
                    looks += 1;
                }
            }
            assert!(looks > 0 && merges > 0, "{looks} looks, {merges} merges");
        })
    })
    .unwrap()
}
