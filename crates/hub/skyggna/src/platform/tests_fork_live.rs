//! Live: what-if forks of Python and JS programs in Gleipnir's full tier, through the hub's [`Forks`] with the real
//! trees and seal. Run alone, in the adapter image with bwrap (`test/container/Containerfile.debug`, `ctr.sh
//! --sandbox`), the hub built beside the tests (`cargo build --bin drgnx`):
//! `ratatoskr-* --ignored --test-threads=1 debug::tests_fork_live`. `DRGNX_DEBUG_LIVE_PYTHON` (default
//! `python3`, with debugpy) and `DRGNX_DEBUG_LIVE_JS_DEBUG` (default `/opt/js-debug/src/dapDebugServer.js`) say where
//! the adapters are; the tests give them a tools folder of their own, as Debug: Install Adapter would.
//!
//! A recorded run is stood in for: its stops and probe hits are what the fixture prints (it is deterministic but for
//! the clock row), and its launch snapshot is taken of the fixture; one row records a real run (D1) and forks it.
//! Also: a trace (D3) with an injected environment value and file, and plain runs in a bisect slot (D5).
use super::fork::{At, Change, RunEnd, Until, Watch};
use super::fork_hub::{Ask, Forks, Made};
use super::fork_seal::{DirTrees, Sealed};
use super::record::{RunHit, RunInfo, RunProbe, RunSnapshot, RunStop, Runs, config_hash};
use super::{BoxFut, Connected, Launcher, Opened, Sink, Terminals};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
struct Events(Mutex<Vec<(String, Value)>>);

impl Sink for Events {
    fn broadcast(&self, event: &str, data: Value, _: Option<u64>) {
        saman::lock(&self.0).push((event.to_owned(), data));
    }
    fn send(&self, _: u64, event: &str, data: Value) -> bool {
        saman::lock(&self.0).push((event.to_owned(), data));
        true
    }
}

impl Events {
    fn last(&self, fork: &str) -> Option<Value> {
        saman::lock(&self.0)
            .iter()
            .rev()
            .find(|(e, d)| e == "debug-fork" && d["fork"] == json!(fork))
            .map(|(_, d)| d.clone())
    }
}

struct OneRun(RunInfo);

impl Runs for OneRun {
    fn run(&self, _b: &saman::Blocking, id: &str) -> Option<RunInfo> {
        (id == self.0.id).then(|| self.0.clone())
    }
}

/// The hub built beside the tests is the sandbox's helper (as `exec::tests` does).
fn pin_hub(b: &saman::Blocking) {
    let hub = skuld::workspace_bin("drgnx", None, None);
    assert!(
        eitri::fs::is_file(b, &hub),
        "{} is not built",
        hub.display()
    );
    stofn::exe::pin_exe_for_test(eitri::fs::canonicalize(b, &hub).unwrap());
}

/// A tools folder as Debug: Install Adapter makes it: `venv/` with debugpy, `js-debug/`. The venv is a real one
/// (`pyvenv.cfg`, `lib/pythonX.Y/site-packages`) over the interpreter DRGNX_DEBUG_LIVE_PYTHON runs on, whether that
/// is a system python with debugpy installed or a venv of its own (the CI lane's): a symlink to a venv's python
/// would not find the venv it names, since python looks for `pyvenv.cfg` beside the path it was started by, and
/// debugpy is copied in.
fn tools(b: &saman::Blocking, at: &Path) -> PathBuf {
    let python = stig::var("DRGNX_DEBUG_LIVE_PYTHON").unwrap_or_else(|| "python3".into());
    let out = crate::proc::Command::new(&python)
        .args([
            "-c",
            "import debugpy, os, sys; print(os.path.dirname(debugpy.__file__)); print(os.path.realpath(sys.executable)); print('python%d.%d' % sys.version_info[:2])",
        ])
        .output(b)
        .unwrap();
    // a lane without the adapters (.github/ci/debug-adapters.sh) says so, not "None"
    assert!(
        out.status.success(),
        "{python} cannot import debugpy: the lane installs it with .github/ci/debug-adapters.sh and points \
         DRGNX_DEBUG_LIVE_PYTHON at its venv: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    let text = String::from_utf8(out.stdout).unwrap();
    let mut lines = text.lines();
    let (pkg, exe, ver) = (
        lines.next().unwrap(),
        lines.next().unwrap(),
        lines.next().unwrap(),
    );
    let t = at.join("tools");
    let site = t.join(format!("venv/lib/{ver}/site-packages"));
    eitri::fs::create_dir_all(b, t.join("venv/bin")).unwrap();
    eitri::fs::create_dir_all(b, &site).unwrap();
    eitri::fs::write(
        b,
        t.join("venv/pyvenv.cfg"),
        format!(
            "home = {}\ninclude-system-site-packages = false\n",
            Path::new(exe).parent().unwrap().display()
        ),
    )
    .unwrap();
    eitri::fs::symlink(b, exe, t.join("venv/bin/python3")).unwrap();
    // copied, not linked: the fork's sandbox binds the venv, and a link out of it (to a venv elsewhere) dangles there
    let copied = crate::proc::Command::new("cp")
        .args(["-r", pkg])
        .arg(&site)
        .status(b)
        .unwrap();
    assert!(copied.success(), "cp -r {pkg} {}", site.display());
    let js = stig::var("DRGNX_DEBUG_LIVE_JS_DEBUG")
        .unwrap_or_else(|| "/opt/js-debug/src/dapDebugServer.js".into());
    let release = Path::new(&js).parent().unwrap().parent().unwrap();
    eitri::fs::symlink(b, release, t.join("js-debug")).unwrap();
    t
}

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    forks: Forks,
    events: Arc<Events>,
    resolved: Value,
    /// The process groups of the sessions its forks start (the macOS row's sweep reads them).
    #[cfg(target_os = "macos")]
    groups: super::blocked::Groups,
}

const N: u32 = 40;
const POINT: u32 = 21;
/// The point's stop in the fixture's run (after every hit before it, before every hit after).
const AT: u64 = 100_000;

/// A project of FILE with TEXT (and a `.env`), a run of CONFIG recorded as if: the probe `shortfall` on PROBE_LINE
/// printing VALUE(i) for i in 0..N, a breakpoint stop at the POINT-th pass of POINT_LINE, one at END_LINE.
async fn fixture(
    file: &str,
    text: &str,
    config: impl Fn(&Path) -> Value,
    lines: (u32, u32, u32),
    value: impl Fn(u32) -> String,
) -> Fixture {
    fixture_at(file, text, config, lines, value, (N, POINT)).await
}

/// [`tools`] under AT, made on a blocking thread (the tests run on a runtime).
async fn tools_on(at: &Path) -> PathBuf {
    let at = at.to_path_buf();
    crate::clock::blocking(move |b| tools(b, &at))
        .await
        .unwrap()
}

/// [`fixture`] with N passes of the probe and the point's stop at pass POINT of its line.
async fn fixture_at(
    file: &str,
    text: &str,
    config: impl Fn(&Path) -> Value,
    lines: (u32, u32, u32),
    value: impl Fn(u32) -> String,
    (n, point): (u32, u32),
) -> Fixture {
    crate::clock::blocking(pin_hub).await.unwrap();
    let d = tempfile::tempdir_in("/tmp").unwrap();
    // by its true name: macOS's /tmp is a link to /private/tmp, and Gleipnir takes no path through a link
    let base = eitri::fs::canonicalize_async(&d.path()).await.unwrap();
    let home = base.as_path().join("home");
    let root = base.as_path().join("proj");
    eitri::fs::create_dir_all_async(&home).await.unwrap();
    eitri::fs::create_dir_all_async(&root).await.unwrap();
    eitri::fs::write_async(
        root.join(file),
        text.replace("@ROOT@", &root.display().to_string()),
    )
    .await
    .unwrap();
    eitri::fs::write_async(root.join(".env"), "API_TOKEN=s3cr3t-value\n")
        .await
        .unwrap();
    let checkpoints = base.as_path().join("checkpoints");
    let (cp, r) = (
        eykt::snapshot::Checkpoints::unguarded(checkpoints.clone()),
        root.clone(),
    );
    let tree = crate::clock::blocking(move |b| {
        crate::timeline::snapshot::tree_now(b, &cp, &r, &r, &[]).unwrap()
    })
    .await
    .unwrap();
    let resolved = config(&root);
    let path = root.join(file).display().to_string();
    let (probe_line, point_line, end_line) = lines;
    let hits = (0..n)
        .map(|i| RunHit {
            probe: "shortfall".into(),
            thread: "1".into(),
            value: value(i),
            // the passes before the point's stop come before it
            seq: if i + 1 < point {
                u64::from(i) + 1
            } else {
                AT + 1 + u64::from(i)
            },
            t_ms: 0,
        })
        .collect();
    let stop = |index, line, hit| RunStop {
        index,
        t_ms: 100,
        reason: "breakpoint".into(),
        thread: 1,
        path: path.clone(),
        line,
        bp_hit: Some(hit),
        steps: vec![],
        session: "d1".into(),
    };
    let run = RunInfo {
        id: "r1".into(),
        root: root.display().to_string(),
        start: json!({}),
        config_hash: Some(config_hash(&resolved)),
        adapter_id: resolved["type"].as_str().unwrap().into(),
        request: "launch".into(),
        snapshot: Some(RunSnapshot {
            checkpoints,
            source: root.clone(),
            tree,
        }),
        hash_seed: Some(0),
        to_stop_ms: Some(100),
        stops: vec![stop(AT, point_line, point), stop(5 * AT, end_line, 1)],
        probes: vec![RunProbe {
            id: "shortfall".into(),
            path: path.clone(),
            line: probe_line,
            expr: "shortfall".into(),
        }],
        hits,
        imported: false,
    };
    let path_env = stig::var("PATH").unwrap();
    let env = runstav::paths::Env::new(
        &[
            (stig::HOME_VAR, home.to_str().unwrap()),
            ("PATH", &path_env),
            (
                stig::SYSTEM_RUNTIME_VAR,
                base.as_path().join("run").to_str().unwrap(),
            ),
        ],
        unsafe { libc::getuid() },
    );
    let events = Arc::new(Events::default());
    let groups = super::blocked::Groups::default();
    let forks = Forks::new(
        events.clone(),
        Arc::new(OneRun(run)),
        Arc::new(DirTrees::new(
            base.as_path().join("runs/debug-forks"),
            Some(eykt::snapshot::Checkpoints::unguarded(
                base.as_path().join("checkpoints"),
            )),
            norn::deny::SharedDeny::empty(),
        )),
        Arc::new(Sealed {
            parsers: Arc::new(hrafn::chunk::Parsers::text_only()),
            env,
            path: std::env::split_paths(&path_env).collect(),
            tools: tools_on(base.as_path()).await,
            groups: Some(groups.clone()),
        }),
        true,
    );
    Fixture {
        #[cfg(target_os = "macos")]
        groups,
        _dir: d,
        root,
        forks,
        events,
        resolved,
    }
}

/// FORKS' fork of ASK, asked on a blocking thread (it reads the recorded run).
async fn fork_on(forks: &Forks, ask: Ask) -> villa::Result<Made> {
    let forks = forks.clone();
    crate::clock::blocking(move |b| forks.fork(b, ask)).await?
}

impl Fixture {
    fn ask(&self, until: Until, resolved: Value) -> Ask {
        Ask {
            run: "r1".into(),
            at: At::Stop(AT),
            change: Change::Nothing,
            until,
            confirm: false,
            anyway: false,
            resolved,
        }
    }

    /// Fork ASK, wait for it to finish: its last view.
    async fn fork(&self, ask: Ask) -> Value {
        let Made::Fork(id) = fork_on(&self.forks, ask).await.unwrap() else {
            panic!("asked");
        };
        for _ in 0..1200 {
            if let Some(v) = self.events.last(&id)
                && matches!(v["state"].as_str(), Some("done" | "failed"))
            {
                return v;
            }
            crate::clock::sleep(Duration::from_millis(100)).await;
        }
        panic!("fork {id} did not finish: {:?}", self.events.last(&id));
    }
}

const PY: &str = r#"import os, socket, time
CLOCK = os.environ.get("FIXTURE_CLOCK") == "1"
def step(i):
    shortfall = time.monotonic_ns() % 1000 if CLOCK else (i * 7) % 13
    return shortfall
total = 0
for i in range(40):
    total += step(i)
try:
    socket.create_connection(("1.1.1.1", 80), timeout=3)
    net = "out"
except OSError:
    net = "blocked"
try:
    with open("@ROOT@/escaped.txt", "w") as f:
        f.write("x")
    wrote = "outside"
except OSError:
    wrote = "refused"
try:
    has_env = "API_TOKEN=" in open(".env").read()
except OSError:
    has_env = False
done = 1
"#;

fn py_config(root: &Path) -> Value {
    json!({"type": "debugpy", "request": "launch", "name": "Stock", "program": root.join("stock.py"),
           "cwd": root, "console": "internalConsole", "justMyCode": true})
}

fn local<'a>(view: &'a Value, name: &str) -> &'a str {
    view["now"]["locals"]
        .as_array()
        .and_then(|l| l.iter().find(|v| v["name"] == json!(name)))
        .and_then(|v| v["value"].as_str())
        .unwrap_or_else(|| panic!("no local {name} in {view}"))
}

#[test]
#[ignore = "live: the adapter image with bwrap"]
fn a_python_fork_replays_its_run_sealed() {
    saman::entry(|_b| {
        saman::block_on_current(async move {
            let f = fixture("stock.py", PY, py_config, (5, 8, 24), |i| {
                ((i * 7) % 13).to_string()
            })
            .await;
            let v = f.fork(f.ask(Until::NextStop, f.resolved.clone())).await;
            assert_eq!(v["state"], json!("done"), "{v}");
            assert_eq!(
                v["matched"],
                json!({"matched": 20, "of": 20, "first": null}),
                "{v}"
            );
            assert_eq!(v["now"]["line"], json!(24), "{v}");
            // nothing gets out, nothing is written outside the tree, the .env is read in place and never copied or shown
            assert_eq!(local(&v, "net"), "'blocked'");
            assert_eq!(local(&v, "wrote"), "'refused'");
            assert_eq!(local(&v, "has_env"), "True");
            assert!(!eitri::fs::present_async(&f.root.join("escaped.txt")).await);
            let tree = PathBuf::from(v["tree"].as_str().unwrap());
            assert_eq!(eitri::fs::read_async(tree.join(".env")).await.unwrap(), b"");
            assert!(
                !saman::lock(&f.events.0)
                    .iter()
                    .any(|(_, d)| d.to_string().contains("s3cr3t")),
                "an environment value is in an event"
            );
            // after the point: the same values, then and now
            let lane = &v["lanes"][0];
            assert_eq!(lane["then"], lane["now"], "{v}");
        })
    })
    .unwrap();
}

#[test]
#[ignore = "live: the adapter image with bwrap"]
fn a_clock_fixture_shows_its_first_difference() {
    saman::entry(|_b| {
        saman::block_on_current(async move {
            let f = fixture("stock.py", PY, py_config, (5, 8, 24), |i| {
                ((i * 7) % 13).to_string()
            })
            .await;
            let mut resolved = f.resolved.clone();
            resolved["env"] = json!({"FIXTURE_CLOCK": "1"});
            // the configuration resolves differently: refused, never a fork of another run
            assert!(
                fork_on(&f.forks, f.ask(Until::Exit, resolved))
                    .await
                    .is_err()
            );
            // the run's own configuration with the clock in the program: the hits differ
            let clock = PY.replace(r#"os.environ.get("FIXTURE_CLOCK") == "1""#, "True");
            let g = fixture("stock.py", &clock, py_config, (5, 8, 24), |i| {
                ((i * 7) % 13).to_string()
            })
            .await;
            let v = g.fork(g.ask(Until::Exit, g.resolved.clone())).await;
            assert_eq!(v["state"], json!("done"), "{v}");
            assert_eq!(v["matched"]["of"], json!(20), "{v}");
            assert!(v["matched"]["first"].is_object(), "{v}");
            assert_eq!(v["now"]["kind"], json!("exit"), "{v}");
        })
    })
    .unwrap();
}

const JS: &str = r#"function step(i) {
  const shortfall = (i * 7) % 13;
  return shortfall;
}
let total = 0;
for (let i = 0; i < 40; i++) {
  total += step(i);
}
const done = 1;
"#;

fn js_config(root: &Path) -> Value {
    json!({"type": "pwa-node", "request": "launch", "name": "Stock", "program": root.join("stock.js"),
           "cwd": root, "console": "internalConsole"})
}

#[test]
#[ignore = "live: the adapter image with bwrap"]
fn a_js_fork_replays_its_run_sealed() {
    saman::entry(|_b| {
        saman::block_on_current(async move {
            let f = fixture("stock.js", JS, js_config, (3, 7, 9), |i| {
                ((i * 7) % 13).to_string()
            })
            .await;
            let v = f.fork(f.ask(Until::NextStop, f.resolved.clone())).await;
            assert_eq!(v["state"], json!("done"), "{v}");
            assert_eq!(
                v["matched"],
                json!({"matched": 20, "of": 20, "first": null}),
                "{v}"
            );
            assert_eq!(v["now"]["line"], json!(9), "{v}");
        })
    })
    .unwrap();
}

/// The trace row's program: given `TRACE_AT` (the tree's path), it writes what it saw into the tree first.
const PY_SEES: &str = "O = __import__('os').environ.get('TRACE_AT'); O and open(O + '/seen.txt', 'w').write(O + '|' + open(O + '/in/given.txt').read())\n";

#[test]
#[ignore = "live: the adapter image with bwrap"]
fn a_python_trace_sees_its_injected_env_and_file() {
    saman::entry(|_b| {
        saman::block_on_current(async move {
            // one line first: the run's lines move down by one
            let text = format!("{PY_SEES}{PY}");
            let f = fixture("stock.py", &text, py_config, (6, 9, 25), |i| {
                ((i * 7) % 13).to_string()
            })
            .await;
            let g = f
                .forks
                .trace(
                    "r1",
                    AT,
                    f.resolved.clone(),
                    |tree: &Path| vec![("TRACE_AT".into(), tree.display().to_string())],
                    vec![("in/given.txt".into(), b"origin-17".to_vec())],
                    vec![],
                )
                .await
                .unwrap();
            let seen = eitri::fs::read_to_string_async(g.path.join("seen.txt"))
                .await
                .unwrap();
            assert_eq!(seen, format!("{}|origin-17", g.path.display()));
            // no fork entry; the tree goes with the guard
            assert!(f.forks.list().is_empty());
            let tree = g.path.clone();
            drop(g);
            for _ in 0..100 {
                if !eitri::fs::present_async(&tree).await {
                    break;
                }
                crate::clock::sleep(Duration::from_millis(50)).await;
            }
            assert!(
                !eitri::fs::present_async(&tree).await,
                "{} is still there",
                tree.display()
            );
        })
    })
    .unwrap();
}

/// D3's replay through these forks: the trace's tree gets the tracer, its records are read back as the project's.
struct Traces {
    forks: Forks,
    resolved: Value,
    root: PathBuf,
}

impl super::origin::Replay for Traces {
    fn trace(
        &self,
        run: &str,
        stop: u64,
        watch: Vec<String>,
    ) -> BoxFut<'static, villa::Result<super::origin::Traced>> {
        let (forks, resolved, root, run) = (
            self.forks.clone(),
            self.resolved.clone(),
            self.root.clone(),
            run.to_owned(),
        );
        Box::pin(async move {
            let t = forks
                .trace(
                    &run,
                    stop,
                    resolved,
                    move |tree: &Path| super::origin::trace_env(tree, &watch),
                    super::origin::trace_files(&skald::builtin::opened()),
                    vec![],
                )
                .await
                .map_err(|e| villa::Error::invalid(e.to_string()))?;
            // the tree stays (T is its guard) until the records are read
            let path = t.path.clone();
            let traced =
                crate::clock::blocking(move |b| super::origin::read_trace(b, &path, &root)).await?;
            drop(t);
            traced
        })
    }

    fn probe(
        &self,
        run: &str,
        stop: u64,
        probes: Vec<super::record::RunProbe>,
    ) -> BoxFut<'static, villa::Result<Vec<super::record::RunHit>>> {
        let (forks, resolved, run) = (self.forks.clone(), self.resolved.clone(), run.to_owned());
        Box::pin(async move {
            let t = forks
                .trace(&run, stop, resolved, |_: &Path| vec![], vec![], probes)
                .await?;
            Ok(t.hits.clone())
        })
    }
}

#[test]
#[ignore = "live: the adapter image with bwrap"]
fn a_python_trail_is_traced_in_sealed_replays() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            // the origin fixture, stopped at its first pass of `return shortfall` (line 16)
            let text = include_str!("../../tests/fixtures/origin/stock.py");
            let f = fixture_at(
                "stock.py",
                text,
                py_config,
                (15, 16, 23),
                |_| "16".into(),
                (1, 1),
            )
            .await;
            let r = Traces {
                forks: f.forks.clone(),
                resolved: f.resolved.clone(),
                root: f.root.clone(),
            };
            let t = super::origin::trail(
                &crate::test_set(b),
                &r,
                &super::origin::Ask {
                    run: "r1",
                    stop: AT,
                    question: "shortfall",
                    depth: 3,
                },
                Vec::new,
                |_| {},
            )
            .await
            .unwrap();
            let got: Vec<(u32, &str, Option<&str>, u32)> = t
                .links
                .iter()
                .map(|l| (l.level, l.target.as_str(), l.value.as_deref(), l.line))
                .collect();
            assert_eq!(
                got,
                vec![
                    (1, "shortfall", Some("16"), 15),
                    (2, "self.min", Some("10"), 4),
                    (2, "self.qty", Some("2"), 3),
                    (2, "item.reserve", Some("8"), 10),
                ],
                "{:#?}",
                t.links
            );
            // the links name the project's file, not the trace's tree, and are traced
            let file = f.root.join("stock.py").display().to_string();
            assert!(
                t.links.iter().all(|l| l.path == file && l.traced),
                "{:#?}",
                t.links
            );
            assert!(t.note.is_none());
        })
    })
    .unwrap();
}

#[test]
#[ignore = "live: the adapter image with bwrap"]
fn a_js_trail_is_traced_by_logpoints_in_sealed_replays() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            // the JS origin fixture, stopped at its first pass of `return shortfall` (line 17)
            let text = include_str!("../../tests/fixtures/origin/stock.js");
            let f = fixture_at(
                "stock.js",
                text,
                js_config,
                (16, 17, 22),
                |_| "16".into(),
                (1, 1),
            )
            .await;
            let r = Traces {
                forks: f.forks.clone(),
                resolved: f.resolved.clone(),
                root: f.root.clone(),
            };
            let file = f.root.join("stock.js").display().to_string();
            let sources = || vec![(file.clone(), text.to_owned())];
            let t = super::origin::trail(
                &crate::test_set(b),
                &r,
                &super::origin::Ask {
                    run: "r1",
                    stop: AT,
                    question: "shortfall",
                    depth: 3,
                },
                sources,
                |_| {},
            )
            .await;
            assert!(t.is_ok(), "{t:?}");
            let t = t.unwrap();
            let got: Vec<(u32, &str, Option<&str>, u32)> = t
                .links
                .iter()
                .map(|l| (l.level, l.target.as_str(), l.value.as_deref(), l.line))
                .collect();
            assert_eq!(
                got,
                vec![
                    (1, "shortfall", Some("16"), 16),
                    (2, "this.min", Some("10"), 4),
                    (2, "this.qty", Some("2"), 3),
                    (2, "item.reserve", Some("8"), 11),
                ],
                "{:#?}",
                t.links
            );
            assert!(
                t.links.iter().all(|l| l.path == file && l.traced),
                "{:#?}",
                t.links
            );
            assert_eq!(t.note.as_deref(), Some(super::origin::PROBED));
        })
    })
    .unwrap();
}

#[test]
#[ignore = "live: the adapter image with bwrap"]
fn python_runs_in_bisect_slots_report_a_probe_and_an_exception() {
    saman::entry(|_b| {
    saman::block_on_current(async move {
        let f = fixture("stock.py", PY, py_config, (5, 8, 24), |i| {
            ((i * 7) % 13).to_string()
        })
        .await;
        let slots = f._dir.path().join("runs/debug-forks/slots/b1");
        // slot 1: the project as it is; the probe's values, the program's exit
        let one = slots.join("s1");
        eitri::fs::create_dir_all_async(&one).await.unwrap();
        eitri::fs::copy_async(f.root.join("stock.py"), one.join("stock.py")).await.unwrap();
        let end = f
            .forks
            .run_in(
                "r1",
                f.resolved.clone(),
                one,
                Watch::Probe {
                    path: "stock.py".into(),
                    line: 5,
                    expr: "shortfall".into(),
                },
                Duration::from_secs(60),
            )
            .await
            .unwrap();
        let want: Vec<String> = (0..N).map(|i| ((i * 7) % 13).to_string()).collect();
        assert_eq!(end.probe_values, want, "{end:?}");
        assert_eq!(end.exit, Some(0), "{end:?}");
        assert!(!end.timed_out && end.exception_at.is_none(), "{end:?}");
        // slot 2: a version that raises (one caught on line 2 first): the watched raise is found
        let two = slots.join("s2");
        eitri::fs::create_dir_all_async(&two).await.unwrap();
        eitri::fs::write_async(
        two.join("stock.py"),
        "def f():\n    raise ValueError('x')\ntry:\n    f()\nexcept ValueError:\n    pass\nraise KeyError('y')\n",
    ).await
    .unwrap();
        let end = f
            .forks
            .run_in(
                "r1",
                f.resolved.clone(),
                two,
                Watch::Exception {
                    path: "stock.py".into(),
                    line: 7,
                },
                Duration::from_secs(60),
            )
            .await
            .unwrap();
        assert_eq!(end.exception_at, Some(("stock.py".into(), 7)), "{end:?}");
        // slot 3: a program that never ends: the time box
        let three = slots.join("s3");
        eitri::fs::create_dir_all_async(&three).await.unwrap();
        eitri::fs::write_async(
            three.join("stock.py"),
            "import time\nwhile True:\n    time.sleep(0.1)\n",
        )
        .await
        .unwrap();
        let end = f
            .forks
            .run_in(
                "r1",
                f.resolved.clone(),
                three,
                Watch::Probe {
                    path: "stock.py".into(),
                    line: 3,
                    expr: "1".into(),
                },
                Duration::from_secs(3),
            )
            .await
            .unwrap();
        assert!(end.timed_out, "{end:?}");
        assert!(!end.probe_values.is_empty(), "{end:?}");
        assert_ne!(end, RunEnd::default());
    })
}).unwrap();
}

struct NoTerms;

impl Terminals for NoTerms {
    fn open(
        &self,
        _: u64,
        _: String,
        _: Vec<String>,
        _: Vec<(String, String)>,
    ) -> BoxFut<'_, villa::Result<Opened>> {
        Box::pin(async { Err(villa::Error::invalid("no terminals")) })
    }
}

/// debugpy's adapter on stdio, unsealed: how the user's own run is debugged.
struct Debugpy;

impl Launcher for Debugpy {
    fn connect(&self) -> BoxFut<'_, villa::Result<Connected>> {
        Box::pin(async move {
            let python = stig::var("DRGNX_DEBUG_LIVE_PYTHON").unwrap_or_else(|| "python3".into());
            let mut child = draugr::spawn(draugr::Spec {
                program: PathBuf::from(python),
                args: vec!["-m".into(), "debugpy.adapter".into()],
                env: stig::vars(),
                cwd: None,
                stdin_null: false,
                pass_fds: vec![],
                new_session: false,
            })
            .await
            .map_err(|e| villa::Error::invalid(e.to_string()))?;
            let (Some(stdin), Some(stdout)) = (child.take_stdin(), child.take_stdout()) else {
                return Err(villa::Error::invalid("no stdio"));
            };
            let (client, incoming) = vor::Client::new(stdout, stdin);
            Ok(Connected {
                client,
                incoming,
                proc: Box::new(child),
            })
        })
    }
}

#[test]
#[ignore = "live: the adapter image with bwrap"]
fn a_recorded_python_run_is_forked_end_to_end() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            pin_hub(b2);
            let d = tempfile::tempdir_in("/tmp").unwrap();
            let home = d.path().join("home");
            let root = d.path().join("proj");
            eitri::fs::create_dir_all_async(&home).await.unwrap();
            eitri::fs::create_dir_all_async(&root).await.unwrap();
            let text = PY.replace("@ROOT@", &root.display().to_string());
            let file = root.join("stock.py");
            eitri::fs::write_async(&file, &text).await.unwrap();
            let path = file.display().to_string();
            let root_s = root.display().to_string();
            let resolved = py_config(&root);

            // the user's run, recorded: a probe on `shortfall`, a breakpoint at the end
            let ev = Arc::new(Events::default());
            let dbg = super::Debug::new(ev.clone(), Arc::new(NoTerms));
            let rec = dbg.record_into(super::record::Opts::new(
                d.path().join("runs"),
                Some(eykt::snapshot::Checkpoints::unguarded(
                    d.path().join("checkpoints"),
                )),
            ));
            let (r, p, t) = (root_s.clone(), path.clone(), text.clone());
            super::tests_record::on_rec(&rec, move |b, rec| {
                rec.probes(b, &r, |probes| {
                    probes
                        .apply(super::probes::Op::Result {
                            path: p,
                            line: 4,
                            expr: "shortfall".into(),
                            text: t,
                            lang: super::probes::Lang::Python,
                        })
                        .unwrap()
                })
            })
            .await;
            // the project's breakpoint store: sessions start from it
            dbg.breakpoints(
                &root_s,
                Some(super::breakpoints::Op::Add {
                    path: path.clone(),
                    line: 24,
                    column: None,
                    enabled: true,
                    condition: None,
                    hit: None,
                    log: None,
                }),
                None,
            )
            .await;
            let start = super::session::Start {
                name: "Stock".into(),
                adapter_id: "debugpy".into(),
                request: super::session::Request::Launch,
                arguments: resolved.clone(),
                breakpoints: vec![],
                functions: vec![],
                exception_filters: None,
                exception_conditions: Default::default(),
            };
            let launch = super::record::Launch {
                config_hash: Some(config_hash(&resolved)),
                start: json!({"root": root_s, "config": "launch:0"}),
                ..Default::default()
            };
            let id = dbg
                .start_with(1, &root_s, start, Arc::new(Debugpy), launch)
                .await
                .unwrap();
            let mut stop = None;
            for _ in 0..600 {
                stop = dbg.stop_of(&id);
                if stop.is_some() {
                    break;
                }
                crate::clock::sleep(Duration::from_millis(100)).await;
            }
            let stop = stop.unwrap_or_else(|| {
                let seen: Vec<String> = saman::lock(&ev.0)
                    .iter()
                    .map(|(e, d)| {
                        format!(
                            "{e} {}",
                            d.to_string().chars().take(400).collect::<String>()
                        )
                    })
                    .collect();
                panic!(
                    "the run never stopped at the end; events:\n{}",
                    seen.join("\n")
                )
            });
            dbg.control(
                &id,
                super::Op::Continue {
                    thread: Some(stop.thread),
                },
            )
            .await
            .unwrap();
            let ended = || {
                saman::lock(&ev.0)
                    .iter()
                    .any(|(e, d)| e == "debug-run" && d["state"] == json!("ended"))
            };
            for _ in 0..600 {
                if ended() {
                    break;
                }
                crate::clock::sleep(Duration::from_millis(100)).await;
            }
            assert!(ended(), "the run did not end");
            let r = root_s.clone();
            let (listed, info) = super::tests_record::on_rec(&rec, move |b, rec| {
                let runs = rec.list(b, &r);
                let info = runs.first().and_then(|m| rec.run(b, &m.id));
                (runs.len(), info)
            })
            .await;
            assert_eq!(listed, 1);
            let info = info.unwrap();
            assert_eq!(info.hits.len(), N as usize);
            assert_eq!(info.stops.len(), 1);

            // forked from its stop, sealed, to the end: every hit before the point matched
            let path_env = stig::var("PATH").unwrap();
            let env = runstav::paths::Env::new(
                &[
                    (stig::HOME_VAR, home.to_str().unwrap()),
                    ("PATH", &path_env),
                    (
                        stig::SYSTEM_RUNTIME_VAR,
                        d.path().join("run").to_str().unwrap(),
                    ),
                ],
                unsafe { libc::getuid() },
            );
            let fev = Arc::new(Events::default());
            let forks = Forks::new(
                fev.clone(),
                rec.clone(),
                Arc::new(DirTrees::new(
                    d.path().join("runs/debug-forks"),
                    Some(eykt::snapshot::Checkpoints::unguarded(
                        d.path().join("checkpoints"),
                    )),
                    norn::deny::SharedDeny::empty(),
                )),
                Arc::new(Sealed {
                    parsers: Arc::new(hrafn::chunk::Parsers::text_only()),
                    env,
                    path: std::env::split_paths(&path_env).collect(),
                    tools: tools_on(d.path()).await,
                    groups: None,
                }),
                true,
            );
            let asked = Ask {
                run: info.id.clone(),
                at: At::Stop(info.stops[0].index),
                change: Change::Nothing,
                until: Until::Exit,
                confirm: false,
                anyway: false,
                resolved,
            };
            let Made::Fork(fork) = fork_on(&forks, asked).await.unwrap() else {
                panic!("asked");
            };
            let mut v = Value::Null;
            for _ in 0..1200 {
                if let Some(l) = fev.last(&fork)
                    && matches!(l["state"].as_str(), Some("done" | "failed"))
                {
                    v = l;
                    break;
                }
                crate::clock::sleep(Duration::from_millis(100)).await;
            }
            assert_eq!(v["state"], json!("done"), "{v}");
            assert_eq!(
                v["matched"],
                json!({"matched": N, "of": N, "first": null}),
                "{v}"
            );
            assert_eq!(v["now"]["kind"], json!("exit"), "{v}");
        })
    })
    .unwrap();
}

/// `debug-fork-start` (spec §22, at most 2 s at the 95th percentile on Linux): a fork's tree restored, its sandbox and
/// adapter started and its program run to its first stop (the point is the first pass of its line), here a trace,
/// ten times. It measures and prints; the combined pass judges.
#[test]
#[ignore = "timing: live, the adapter image with bwrap"]
fn debug_fork_start() {
    saman::block_on_current(async move {
        let f = fixture_at(
            "stock.py",
            PY,
            py_config,
            (5, 8, 24),
            |i| ((i * 7) % 13).to_string(),
            (N, 1),
        )
        .await;
        let mut took = vec![];
        for _ in 0..10 {
            let t0 = crate::clock::now();
            let g = f
                .forks
                .trace(
                    "r1",
                    AT,
                    f.resolved.clone(),
                    |_: &Path| vec![],
                    vec![],
                    vec![],
                )
                .await
                .unwrap();
            took.push(t0.elapsed());
            drop(g);
        }
        took.sort();
        let p95 = took[(took.len() * 95).div_ceil(100) - 1];
        annall::out_line(&format!(
            "debug-fork-start: 10 forks to the point, p50 {:.0} ms, p95 {:.0} ms, max {:.0} ms (budget p95 2000)",
            took[took.len() / 2].as_secs_f64() * 1000.0,
            p95.as_secs_f64() * 1000.0,
            took[took.len() - 1].as_secs_f64() * 1000.0
        ));
    })
}

/// A replay to a late pass (spec §19.9's fork start, for a point deep in a loop): pass 200 of 300 within 6 s, where a
/// stop per pass would take about 50 s. The adapter counts the passes (`hitCondition`), and the fork's landing is
/// checked against the run's probe hits before it.
async fn a_late_pass(
    file: &str,
    text: &str,
    config: impl Fn(&Path) -> Value,
    lines: (u32, u32, u32),
) {
    let f = fixture_at(
        file,
        text,
        config,
        lines,
        |i| ((i * 7) % 13).to_string(),
        (300, 200),
    )
    .await;
    let t0 = crate::clock::now();
    let v = f.fork(f.ask(Until::NextStop, f.resolved.clone())).await;
    let took = t0.elapsed();
    assert_eq!(v["state"], json!("done"), "{v}");
    assert_eq!(
        v["matched"],
        json!({"matched": 199, "of": 199, "first": null}),
        "{v}"
    );
    annall::out_line(&format!(
        "{file}: a fork to pass 200 in {} ms (budget 6000)",
        took.as_millis()
    ));
    assert!(
        took < Duration::from_secs(6),
        "a fork to pass 200 took {took:?}"
    );
}

#[test]
#[ignore = "timing: live, the adapter image with bwrap"]
fn a_python_fork_to_a_late_pass_is_quick() {
    saman::block_on_current(async move {
        let text = PY.replace("range(40)", "range(300)");
        a_late_pass("stock.py", &text, py_config, (5, 8, 24)).await;
    })
}

#[test]
#[ignore = "timing: live, the adapter image with bwrap"]
fn a_js_fork_to_a_late_pass_is_quick() {
    saman::block_on_current(async move {
        let text = JS.replace("i < 40", "i < 300");
        a_late_pass("stock.js", &text, js_config, (3, 7, 9)).await;
    })
}

/// Every TCP socket of the process groups GROUPS as lsof sees them: (local port, remote port, if connected).
#[cfg(target_os = "macos")]
fn sockets_of(b: &saman::Blocking, groups: &[i32]) -> Vec<(u16, Option<u16>)> {
    let list = groups
        .iter()
        .map(i32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let mut cmd = crate::proc::Command::new("/usr/sbin/lsof");
    cmd.args(["-b", "-w", "-nP", "-a", "-iTCP", "-g", &list, "-Fn"]);
    let out = match super::ports::output_within(b, cmd, super::ports::LSOF_WITHIN) {
        Ok(o) => o,
        Err(e) => {
            annall::out_line(&format!("lsof sweep: {e}"));
            return vec![];
        }
    };
    let port = |s: &str| s.rsplit(':').next().and_then(|p| p.parse::<u16>().ok());
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.strip_prefix('n'))
        .filter_map(|n| {
            let mut ends = n.split("->");
            let local = port(ends.next()?)?;
            Some((local, ends.next().and_then(port)))
        })
        .collect()
}

/// How long the macOS row gives one fork (each takes seconds; the step has its own 5-minute limit).
#[cfg(target_os = "macos")]
const FORK_WITHIN: Duration = Duration::from_secs(90);

/// What the process groups GROUPS were doing when their fork was stuck: their processes (state, wait channel,
/// command), their sockets (lsof, bounded) and a short stack sample of each.
#[cfg(target_os = "macos")]
fn stuck(b: &saman::Blocking, groups: &[i32]) {
    annall::out_line(&format!("stuck fork: process groups {groups:?}"));
    let run = |name: &str, args: &[&str]| {
        let mut cmd = crate::proc::Command::new(name);
        cmd.args(args);
        match super::ports::output_within(b, cmd, Duration::from_secs(10)) {
            Ok(o) => {
                annall::out_line(&format!("$ {name} {}", args.join(" ")));
                for l in String::from_utf8_lossy(&o.stdout).lines().take(80) {
                    annall::out_line(&format!("  {l}"));
                }
            }
            Err(e) => annall::out_line(&format!("{name}: {e}")),
        }
    };
    let list = groups
        .iter()
        .map(i32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    run(
        "/bin/ps",
        &["-o", "pid,pgid,stat,wchan,etime,command", "-g", &list],
    );
    run("/usr/sbin/lsof", &["-b", "-w", "-nP", "-a", "-g", &list]);
    let out = crate::proc::Command::new("/bin/ps")
        .args(["-o", "pid=", "-g", &list])
        .output(b);
    for pid in out
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
        .split_whitespace()
    {
        run("/usr/bin/sample", &[pid, "1", "-mayDie"]);
    }
}

/// The system log's Seatbelt refusals of the last 3 minutes (their last 60 lines), for a failed fork's report.
#[cfg(target_os = "macos")]
fn sandbox_denials(b: &saman::Blocking) {
    let out = crate::proc::Command::new("/usr/bin/log")
        .args([
            "show",
            "--style",
            "compact",
            "--last",
            "3m",
            "--predicate",
            r#"sender == "Sandbox" OR eventMessage CONTAINS "deny(""#,
        ])
        .output(b);
    match out {
        Ok(o) => {
            let text = String::from_utf8_lossy(&o.stdout);
            let lines: Vec<&str> = text.lines().collect();
            annall::out_line(&format!(
                "Seatbelt refusals (last 3 min, {} lines):",
                lines.len()
            ));
            for l in &lines[lines.len().saturating_sub(60)..] {
                annall::out_line(&format!("  {l}"));
            }
        }
        Err(e) => annall::out_line(&format!("log show: {e}")),
    }
}

/// macOS (spec §21): a fork's adapter and program run in Seatbelt with only their block's ports. While each fork
/// runs, lsof sweeps their process groups every 50 ms: every socket has an end in one block of the range, and the
/// fork replays as on Linux (nothing gets out, nothing is written outside the tree, the .env is read in place).
#[cfg(target_os = "macos")]
#[test]
#[ignore = "live: macOS with debugpy and js-debug (the runtime workflow's mac fork row)"]
fn mac_forks_keep_to_their_port_block() {
    saman::Executor::new(2).unwrap().block_on(async move {
        use std::sync::atomic::{AtomicBool, Ordering};
        for js in [false, true] {
            let f = if js {
                fixture("stock.js", JS, js_config, (3, 7, 9), |i| {
                    ((i * 7) % 13).to_string()
                })
            } else {
                fixture("stock.py", PY, py_config, (5, 8, 24), |i| {
                    ((i * 7) % 13).to_string()
                })
            };
            let done = Arc::new(AtomicBool::new(false));
            let sweep = {
                let (done, held) = (done.clone(), f.groups.clone());
                crate::clock::spawn("test:lsof-sweep", async move {
                    let mut seen = vec![];
                    while !done.load(Ordering::Relaxed) {
                        let groups = held.lock().unwrap().clone();
                        if !groups.is_empty() {
                            seen.extend(
                                crate::clock::blocking(move |b| sockets_of(b, &groups))
                                    .await
                                    .unwrap(),
                            );
                        }
                        crate::clock::sleep(Duration::from_millis(50)).await;
                    }
                    seen
                })
            };
            // a fork replays in seconds: one still running at FORK_WITHIN says what its processes were doing, then fails
            let v = match crate::clock::timeout(
                FORK_WITHIN,
                f.fork(f.ask(Until::NextStop, f.resolved.clone())),
            )
            .await
            {
                Ok(v) => v,
                Err(_) => {
                    done.store(true, Ordering::Relaxed);
                    let groups = f.groups.lock().unwrap().clone();
                    // the report runs ps, lsof and log: on a blocking thread
                    crate::clock::blocking(move |b| {
                        stuck(b, &groups);
                        sandbox_denials(b);
                    })
                    .await
                    .unwrap();
                    panic!(
                        "js {js}: the fork did not end within {} s",
                        FORK_WITHIN.as_secs()
                    );
                }
            };
            done.store(true, Ordering::Relaxed);
            let seen = sweep.await.unwrap();
            if v["state"] != json!("done") {
                crate::clock::blocking(sandbox_denials).await.unwrap();
            }
            assert_eq!(v["state"], json!("done"), "js {js}: {v}");
            assert_eq!(
                v["matched"],
                json!({"matched": 20, "of": 20, "first": null}),
                "js {js}: {v}"
            );
            if !js {
                assert_eq!(local(&v, "net"), "'blocked'");
                assert_eq!(local(&v, "wrote"), "'refused'");
                assert_eq!(local(&v, "has_env"), "True");
            }
            let range = super::ports::RANGE;
            let first =
                |p: u16| range.start + (p - range.start) / super::ports::LEN * super::ports::LEN;
            let ends: Vec<u16> = seen
                .iter()
                .map(|&(l, r)| {
                    if range.contains(&l) {
                        l
                    } else {
                        r.filter(|r| range.contains(r)).unwrap_or_else(|| {
                            panic!("js {js}: a socket outside the block: {l} -> {r:?} in {seen:?}")
                        })
                    }
                })
                .collect();
            assert!(!ends.is_empty(), "js {js}: lsof saw no socket");
            let block = first(ends[0]);
            assert!(
                ends.iter().all(|&p| first(p) == block),
                "js {js}: sockets in more than one block: {seen:?}"
            );
        }
    })
}
