//! Recorded runs: the configuration's hash, a stop's capture and its cap, the run file (blocks, index, cap), the
//! event order, retention, and a whole run through the hub with a mock adapter (launch snapshot, probes, stops, steps).
use super::record::{self, Launch, Opts, RunMeta, RunSink, Runs};
use super::runfile::{Frame, Reader, RunFile, RunHit, RunStop};
use super::session::{Op, Proc, Request, ScopeVars, Sig, Start, Stop};
use super::{BoxFut, Connected, Debug, Launcher, Opened, Sink, Terminals};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use vor::mock::{Mock, Script};

#[test]
fn the_config_hash_does_not_depend_on_key_order() {
    let a: Value = serde_json::from_str(
        r#"{"type":"debugpy","env":{"A":"1","B":"2"},"args":["x",{"k":1,"j":2}],"name":"n"}"#,
    )
    .unwrap();
    let b: Value = serde_json::from_str(
        r#"{"name":"n","args":["x",{"j":2,"k":1}],"env":{"B":"2","A":"1"},"type":"debugpy"}"#,
    )
    .unwrap();
    assert_eq!(record::config_hash(&a), record::config_hash(&b));
    assert_eq!(record::config_hash(&a).len(), 16);
    // an env value is part of it; array order is
    let mut c = a.clone();
    c["env"]["A"] = json!("9");
    assert_ne!(record::config_hash(&a), record::config_hash(&c));
    let d: Value = serde_json::from_str(
        r#"{"type":"debugpy","env":{"A":"1","B":"2"},"args":[{"k":1,"j":2},"x"],"name":"n"}"#,
    )
    .unwrap();
    assert_ne!(record::config_hash(&a), record::config_hash(&d));
}

fn var(name: &str, size: usize) -> Value {
    json!({"name": name, "value": "x".repeat(size), "variablesReference": 0})
}

fn a_stop(vars: Vec<Vec<Value>>, frames: usize) -> Stop {
    Stop {
        epoch: 1,
        thread: 1,
        reason: "breakpoint".into(),
        description: None,
        all_threads: false,
        threads: vec![json!({"id": 1, "name": "main"})],
        frames: (0..frames)
            .map(|i| json!({"id": i + 1, "name": format!("f{i}"), "line": 10 + i, "source": {"path": "/p/a.py"}}))
            .collect(),
        total_frames: Some(frames as i64),
        exception: None,
        hit: vec![],
        frame: 1,
        scopes: vars
            .into_iter()
            .enumerate()
            .map(|(i, v)| ScopeVars {
                scope: json!({"name": format!("s{i}"), "variablesReference": 100 + i}),
                variables: Some(v),
            })
            .collect(),
    }
}

#[test]
fn a_stop_is_captured_from_what_was_fetched() {
    let c = record::capture(&a_stop(vec![vec![var("a", 3)], vec![var("b", 4)]], 3));
    assert_eq!(c["cut"], 0);
    assert_eq!(c["frames"].as_array().unwrap().len(), 3);
    assert_eq!(c["scopes"][1]["variables"][0]["name"], "b");
    assert_eq!(c["reason"], "breakpoint");
}

#[test]
fn a_capture_is_cut_to_64_kb_from_the_last_scope_first() {
    let locals: Vec<Value> = (0..20).map(|i| var(&format!("l{i}"), 1000)).collect();
    let globals: Vec<Value> = (0..200).map(|i| var(&format!("g{i}"), 1000)).collect();
    let c = record::capture(&a_stop(vec![locals, globals], 50));
    let size = serde_json::to_vec(&c).unwrap().len();
    assert!(size <= record::CAPTURE_MAX, "{size}");
    assert!(c["cut"].as_u64().unwrap() > 0);
    // the locals (the first scope) are whole; the globals were cut
    assert_eq!(c["scopes"][0]["variables"].as_array().unwrap().len(), 20);
    assert!(c["scopes"][1]["variables"].as_array().map_or(0, Vec::len) < 200);
    // the frames stay while variables can go
    assert_eq!(c["frames"].as_array().unwrap().len(), 50);
}

fn stop_frame(index: u64, line: u32) -> Frame {
    Frame::Stop {
        stop: RunStop {
            index,
            t_ms: index,
            reason: "breakpoint".into(),
            thread: 1,
            path: "/p/a.py".into(),
            line,
            bp_hit: Some(1),
            steps: vec![],
            session: "d1".into(),
        },
        capture: json!({"line": line}),
    }
}

/// Text that does not compress: a small LCG's digits.
fn noise(seed: u64, len: usize) -> String {
    let mut x = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
    (0..len)
        .map(|_| {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            char::from(b'!' + ((x >> 33) % 90) as u8)
        })
        .collect()
}

fn hit_frame(seq: u64, value: String) -> Frame {
    Frame::Hit(RunHit {
        probe: "p1".into(),
        thread: "7".into(),
        value,
        seq,
        t_ms: seq,
    })
}

#[test]
fn the_run_file_writes_zstd_blocks_with_an_index() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("r1.drun");
        let k = super::runkey::random_key();
        let mut f = RunFile::create(b2, &p, 64 << 20, &k).unwrap();
        let mut seq = 0;
        for i in 0..3000u64 {
            seq += 1;
            if i % 500 == 0 {
                f.append(b2, stop_frame(seq, i as u32));
            } else {
                f.append(
                    b2,
                    hit_frame(seq, format!("value {i} {}", "same text ".repeat(10))),
                );
            }
        }
        f.flush(b2);
        let r = Reader::open(b2, &p, &k).unwrap();
        assert!(r.index.blocks.len() > 1, "{} blocks", r.index.blocks.len());
        // compressed: the file is much smaller than the frames
        let raw: u64 = r.index.blocks.iter().map(|b| u64::from(b.raw)).sum();
        assert!(f.size() * 4 < raw, "{} of {raw}", f.size());
        assert_eq!(r.frames().len(), 3000);
        assert_eq!(r.index.stops.len(), 6);
        assert_eq!(r.index.hits["p1"], 2994);
        // a stop is read from its block
        let (s, c) = r.stop(r.index.stops[3].index).unwrap();
        assert_eq!((s.line, &c["line"]), (1500, &json!(1500)));
        assert!(r.stop(2).is_none());
    })
    .unwrap();
}

#[test]
fn past_the_cap_the_oldest_hits_go_and_stops_stay() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("r1.drun");
        let k = super::runkey::random_key();
        let cap = 600 * 1024;
        let mut f = RunFile::create(b, &p, cap, &k).unwrap();
        let mut seq = 0;
        for i in 0..2000u64 {
            seq += 1;
            if i % 100 == 0 {
                f.append(b, stop_frame(seq, i as u32));
            } else {
                f.append(b, hit_frame(seq, noise(i, 1000)));
            }
        }
        f.flush(b);
        assert!(f.size() <= cap, "{} > {cap}", f.size());
        let r = Reader::open(b, &p, &k).unwrap();
        let frames = r.frames();
        let stops = frames
            .iter()
            .filter(|f| matches!(f, Frame::Stop { .. }))
            .count();
        assert_eq!(stops, 20, "every stop stays");
        assert!(r.index.dropped > 0);
        // the hits kept are the newest: the last one is there, the first is gone
        let hits: Vec<u64> = frames
            .iter()
            .filter_map(|f| match f {
                Frame::Hit(h) => Some(h.seq),
                _ => None,
            })
            .collect();
        assert_eq!(hits.last(), Some(&2000));
        assert!(hits[0] > 2);
        assert_eq!(hits.len() as u64 + r.index.dropped, 1980);
        // every stop is still read from its block
        for s in &r.index.stops {
            assert!(r.stop(s.index).is_some(), "stop {}", s.index);
        }
    })
    .unwrap();
}

#[test]
fn stops_and_hits_share_one_counter() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("r1.drun");
        let k = super::runkey::random_key();
        let mut f = RunFile::create(b, &p, 64 << 20, &k).unwrap();
        // hit, hit, stop, hit, stop, hit
        for (seq, is_stop) in [
            (1, false),
            (2, false),
            (3, true),
            (4, false),
            (5, true),
            (6, false),
        ] {
            f.append(
                b,
                if is_stop {
                    stop_frame(seq, 1)
                } else {
                    hit_frame(seq, format!("{seq}"))
                },
            );
        }
        f.flush(b);
        let r = Reader::open(b, &p, &k).unwrap();
        let hits: Vec<RunHit> = r
            .frames()
            .into_iter()
            .filter_map(|f| match f {
                Frame::Hit(h) => Some(h),
                _ => None,
            })
            .collect();
        let before = |k: usize| -> Vec<u64> {
            let at = r.index.stops[k].index;
            hits.iter().filter(|h| h.seq < at).map(|h| h.seq).collect()
        };
        assert_eq!(before(0), [1, 2]);
        assert_eq!(before(1), [1, 2, 4]);
    })
    .unwrap();
}

/// Every Urdr record put, and every one gone.
#[derive(Default)]
pub(super) struct Store(pub(super) Mutex<Vec<RunMeta>>, Mutex<Vec<String>>);

impl RunSink for Store {
    fn put(&self, meta: &RunMeta) {
        saman::lock(&self.0).push(meta.clone());
    }
    fn gone(&self, id: &str) {
        saman::lock(&self.1).push(id.to_owned());
    }
}

#[derive(Default)]
pub(super) struct Events(Mutex<Vec<(String, Value)>>);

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
    pub(super) fn named(&self, name: &str) -> Vec<Value> {
        saman::lock(&self.0)
            .iter()
            .filter(|e| e.0 == name)
            .map(|e| e.1.clone())
            .collect()
    }
}

fn meta(id: &str, root: &str, ended_days_ago: Option<f64>, now: f64) -> RunMeta {
    RunMeta {
        id: id.into(),
        root: root.into(),
        started: now - 30.0 * 86400.0,
        ended: ended_days_ago.map(|d| now - d * 86400.0),
        ..RunMeta::default()
    }
}

async fn put_run(dir: &Path, m: &RunMeta, bytes: usize) {
    eitri::fs::create_dir_all_async(dir).await.unwrap();
    eitri::fs::write_async(
        dir.join(format!("{}.json", m.id)),
        serde_json::to_string(m).unwrap(),
    )
    .await
    .unwrap();
    eitri::fs::write_async(dir.join(format!("{}.drun", m.id)), vec![0u8; bytes])
        .await
        .unwrap();
}

/// [D] a temp runs folder (runner disk spec §12): the runs the disk engine never plans are the ones with no recorded end,
/// the pinned ones and the ones whose task is open; a run of a closed task and a plain old one are the engine's to plan.
#[test]
fn a_debug_run_of_an_open_task_is_kept() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let runs = d.path().join("runs");
        let now = 2_000_000_000.0;
        let mut opts = Opts::new(
            runs.clone(),
            Some(eykt::snapshot::Checkpoints::unguarded(d.path().join("cp"))),
        );
        opts.task_open = Arc::new(|t| Box::pin(async move { t == "task:open" }));
        let mut pinned = meta("r-pinned", "/p", Some(20.0), now);
        pinned.pinned = true;
        let mut open = meta("r-open", "/p", Some(20.0), now);
        open.task = Some("task:open".into());
        let mut closed = meta("r-closed", "/p", Some(20.0), now);
        closed.task = Some("task:done".into());
        for m in [
            meta("r-old", "/p", Some(15.0), now),
            meta("r-new", "/p", Some(1.0), now),
            meta("r-live", "/p", None, now),
            pinned,
            open,
            closed,
        ] {
            put_run(&runs, &m, 10).await;
        }
        let rec = record::Records::new(opts, Arc::new(Events::default()));
        let kept: Vec<String> = rec.kept_ids().await.into_iter().collect();
        assert_eq!(kept, ["r-live", "r-open", "r-pinned"]);
    })
}

// A whole run through the hub, with the mock adapter.

struct Exits;

impl Proc for Exits {
    fn signal(&mut self, _: Sig) {}
    fn wait(&mut self) -> BoxFut<'_, ()> {
        Box::pin(async {})
    }
}

pub(super) struct NoTerms;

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

#[derive(Default)]
pub(super) struct Mocks {
    pub(super) scripts: Mutex<VecDeque<Vec<Value>>>,
    pub(super) running: Mutex<Vec<Mock>>,
}

impl Launcher for Mocks {
    fn connect(&self) -> BoxFut<'_, villa::Result<Connected>> {
        Box::pin(async move {
            let steps = saman::lock(&self.scripts)
                .pop_front()
                .ok_or("no script left")
                .map_err(|e| villa::Error::invalid(e.to_string()))?;
            let script: Script = serde_json::from_value(Value::Array(steps)).unwrap();
            let (a, b) = tokio::io::duplex(1 << 20);
            let (cr, cw) = tokio::io::split(a);
            let (mr, mw) = tokio::io::split(b);
            saman::lock(&self.running).push(Mock::start(script, mr, mw));
            let (client, incoming) = vor::Client::new(cr, cw);
            Ok(Connected {
                client,
                incoming,
                proc: Box::new(Exits),
            })
        })
    }
}

/// F with REC and a blocking thread's token (the clock's blocking pool): the sync reads of a test on a runtime.
pub(super) async fn on_rec<R: Send + 'static>(
    rec: &Arc<record::Records>,
    f: impl FnOnce(&saman::Blocking, &record::Records) -> R + Send + 'static,
) -> R {
    let rec = Arc::clone(rec);
    crate::clock::blocking(move |b| f(b, &rec)).await.unwrap()
}

pub(super) async fn until(what: &str, mut cond: impl FnMut() -> bool) {
    for _ in 0..2000 {
        if cond() {
            return;
        }
        crate::clock::sleep(Duration::from_millis(5)).await;
    }
    panic!("never happened: {what}");
}

fn stopped(reason: &str, line: u32, path: &str) -> Vec<Value> {
    vec![
        json!({"event": "stopped", "body": {"reason": reason, "threadId": 1}}),
        json!({"expect": "threads", "ok": {"threads": [{"id": 1, "name": "main"}]}}),
        json!({"expect": "stackTrace", "ok": {"stackFrames": [{"id": 5, "name": "f", "line": line, "column": 1, "source": {"path": path}}]}}),
        json!({"expect": "scopes", "ok": {"scopes": [{"name": "Locals", "variablesReference": 9}]}}),
        json!({"expect": "variables", "ok": {"variables": [{"name": "shortfall", "value": "16", "variablesReference": 0}]}}),
    ]
}

fn hit(probe: &str, value: &str) -> Value {
    json!({"event": "output", "body": {"category": "console", "output": format!("\u{1e}drgnx:{probe}:140:{value}\n")}})
}

#[test]
fn a_run_is_recorded_against_the_files_that_ran() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let project = d.path().join("proj");
        eitri::fs::create_dir_all_async(&project).await.unwrap();
        let file = project.join("stock.py");
        eitri::fs::write_async(&file, "shortfall = 16\nprint(shortfall)\nprint('done')\n")
            .await
            .unwrap();
        let other = project.join("other.py");
        eitri::fs::write_async(&other, "x = 1\n").await.unwrap();
        let root = project.to_string_lossy().into_owned();
        let path = file.to_string_lossy().into_owned();

        let ev = Arc::new(Events::default());
        let dbg = Debug::new(ev.clone(), Arc::new(NoTerms));
        let store = Arc::new(Store::default());
        let mut opts = Opts::new(
            d.path().join("runs"),
            Some(eykt::snapshot::Checkpoints::unguarded(
                d.path().join("checkpoints"),
            )),
        );
        opts.store = store.clone();
        let rec = dbg.record_into(opts);
        // "Probe the result" of line 1: the probe sits on line 2
        let (r, p, f) = (root.clone(), path.clone(), file.clone());
        on_rec(&rec, move |b, rec| {
            rec.probes(b, &r, |probes| {
                probes
                    .apply(super::probes::Op::Result {
                        path: p,
                        line: 1,
                        expr: "shortfall".into(),
                        text: eitri::fs::read_to_string(b, &f).unwrap(),
                        lang: super::probes::Lang::Python,
                    })
                    .unwrap()
            })
        })
        .await;

        let mut script = vec![
            json!({"expect": "initialize", "ok": {"supportsConfigurationDoneRequest": true, "supportsLogPoints": true}}),
            json!({"expect": "launch", "args": {"program": path}, "ok": {}}),
            json!({"event": "initialized"}),
            json!({"expect": "setBreakpoints", "args": {"source": {"path": path},
            "breakpoints": [{"line": 2, "logMessage": super::probes::log_message(&super::probes::texts_opened("debugpy"), "p1", "shortfall")}]},
            "ok": {"breakpoints": [{"verified": true, "line": 2}]}}),
            json!({"expect": "configurationDone"}),
            hit("p1", "16"),
            json!({"event": "output", "body": {"category": "stdout", "output": "16\n"}}),
            hit("p1", "11"),
        ];
        script.extend(stopped("breakpoint", 3, &path));
        script.push(json!({"expect": "next", "ok": {}}));
        script.extend(stopped("step", 4, &path));
        script.push(hit("p1", "12"));
        script.extend([
            json!({"expect": "disconnect", "ok": {}}),
            json!({"die": true}),
        ]);
        let mocks = Arc::new(Mocks {
            scripts: Mutex::new(vec![script].into()),
            ..Mocks::default()
        });
        let start = Start {
            name: "Python: stock".into(),
            adapter_id: "debugpy".into(),
            request: Request::Launch,
            arguments: json!({"program": path}),
            breakpoints: vec![],
            functions: vec![],
            exception_filters: None,
            exception_conditions: Default::default(),
        };
        let launch = Launch {
            config_hash: Some("abc".into()),
            start: json!({"root": root, "config": "launch:0"}),
            unsaved: vec![other.to_string_lossy().into_owned()],
            ..Launch::default()
        };
        let id = dbg
            .start_with(7, &root, start, mocks.clone(), launch)
            .await
            .unwrap();
        until("the first stop", || dbg.stop_of(&id).is_some()).await;
        // a heap graph read at this stop goes with it, the last read of each graph kept
        let epoch = dbg.stop_of(&id).unwrap().epoch;
        rec.heap(&id, epoch, json!({"graph": "h1", "nodes": [], "n": 1}));
        rec.heap(&id, epoch, json!({"graph": "h1", "nodes": [], "n": 2}));
        rec.heap(&id, epoch, json!({"graph": "h2", "nodes": []}));
        // the file changes on disk after the launch: the run keeps the launch's text
        eitri::fs::write_async(&file, "changed\n").await.unwrap();
        dbg.control(&id, Op::Next { thread: None }).await.unwrap();
        until("the step stop", || {
            dbg.stop_of(&id).is_some_and(|s| s.reason == "step")
        })
        .await;
        until("the last hit", || {
            ev.named("debug-probe-hits")
                .iter()
                .flat_map(|e| e["hits"].as_array().cloned().unwrap_or_default())
                .count()
                == 3
        })
        .await;
        dbg.control(
            &id,
            Op::Stop {
                kill_debuggee: None,
            },
        )
        .await
        .unwrap();
        let running = std::mem::take(&mut *saman::lock(&mocks.running));
        for m in running {
            m.finish().await.unwrap();
        }
        // the session's events are recorded off the workers, in order: all of them now
        rec.written().await;

        // the record: put at the start and at the end
        let metas = saman::lock(&store.0).clone();
        let last = metas.last().unwrap();
        assert!(metas.len() >= 2);
        assert_eq!((last.stops, last.hits, last.n), (2, 3, 1));
        assert!(last.ended.is_some());
        assert_eq!(last.config_hash.as_deref(), Some("abc"));
        // the hub picked a PYTHONHASHSEED and kept it
        let seed = last.hash_seed.unwrap();
        assert!(seed > 0);
        let other_path = other.to_string_lossy().into_owned();
        let (runs, info, past, past4, other_past, strip) = on_rec(&rec, move |b, rec| {
            let runs = rec.list(b, &root);
            let run = runs[0].id.clone();
            (
                runs.clone(),
                rec.run(b, &run),
                rec.past_stop(b, &run, 3, None),
                rec.past_stop(b, &run, 4, None),
                rec.past_stop(b, &run, 3, Some(&other_path)),
                rec.get(b, &run, 0, 50),
            )
        })
        .await;
        assert_eq!(runs.len(), 1);

        let info = info.unwrap();
        assert_eq!(info.adapter_id, "debugpy");
        assert_eq!(info.request, "launch");
        assert!(info.snapshot.is_some());
        assert_eq!(info.probes.len(), 1);
        assert_eq!(info.probes[0].line, 2);
        // one counter: hit, hit, stop, stop, hit
        let seqs: Vec<u64> = info.hits.iter().map(|h| h.seq).collect();
        assert_eq!(seqs, [1, 2, 5]);
        assert_eq!(info.hits[0].thread, "140");
        assert_eq!(info.hits[1].value, "11");
        assert_eq!(
            info.stops
                .iter()
                .map(|s| (s.index, s.reason.as_str(), s.line))
                .collect::<Vec<_>>(),
            [(3, "breakpoint", 3), (4, "step", 4)]
        );
        assert_eq!(info.stops[0].bp_hit, Some(1));
        assert_eq!(info.stops[1].steps, ["next"]);
        assert!(info.to_stop_ms.is_some());

        // a past stop: its capture and the file as it ran
        let past = past.unwrap();
        assert_eq!(past["capture"]["scopes"][0]["variables"][0]["value"], "16");
        assert_eq!(
            past["source"]["text"],
            "shortfall = 16\nprint(shortfall)\nprint('done')\n"
        );
        assert_eq!(past["source"]["not_what_ran"], false);
        assert_eq!(
            past["heaps"],
            json!([{"graph": "h1", "nodes": [], "n": 2}, {"graph": "h2", "nodes": []}]),
            "the graphs read at the stop"
        );
        assert_eq!(past4.unwrap()["heaps"], json!([]));
        let other_past = other_past.unwrap();
        assert_eq!(other_past["source"]["not_what_ran"], true);
        // the strip: stops and the probe's lane
        let strip = strip.unwrap();
        assert_eq!(strip["total"], 2);
        assert_eq!(strip["lanes"][0]["hits"].as_array().unwrap().len(), 3);
        // the events
        let runs_ev = ev.named("debug-run");
        assert_eq!(runs_ev.first().unwrap()["state"], "recording");
        assert_eq!(runs_ev.last().unwrap()["state"], "ended");
        assert!(runs_ev.iter().any(|e| e["stop"]["reason"] == "step"));
    })
}

#[test]
fn an_unknown_run_is_refused() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let rec = record::Records::new(
            Opts::new(
                d.path().join("runs"),
                Some(eykt::snapshot::Checkpoints::unguarded(d.path().join("cp"))),
            ),
            Arc::new(Events::default()),
        );
        let (get, past, run) = on_rec(&rec, |b, rec| {
            (
                rec.get(b, "../../etc/passwd", 0, 10).is_err(),
                rec.past_stop(b, "r1", 1, None).is_err(),
                rec.run(b, "nope").is_none(),
            )
        })
        .await;
        assert!(get && past && run, "{get} {past} {run}");
    })
}

/// A stop's write that waits on the disk (here the run file held: `eitri::fs::disk`) holds no async worker
/// and no lock the session's events wait for: the step's frame is still published.
#[test]
fn a_run_write_that_waits_on_the_disk_holds_no_worker() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let d = tempfile::tempdir().unwrap();
        let project = d.path().join("proj");
        eitri::fs::create_dir_all_async(&project).await.unwrap();
        let file = project.join("app.py");
        eitri::fs::write_async(&file, "a = 1\nb = 2\nc = 3\nd = 4\n")
            .await
            .unwrap();
        let root = project.to_string_lossy().into_owned();
        let path = file.to_string_lossy().into_owned();
        let ev = Arc::new(Events::default());
        let dbg = Debug::new(ev.clone(), Arc::new(NoTerms));
        let runs = d.path().join("runs");
        let rec = dbg.record_into(Opts::new(
            runs.clone(),
            Some(eykt::snapshot::Checkpoints::unguarded(
                d.path().join("checkpoints"),
            )),
        ));
        let mut script = vec![
            json!({"expect": "initialize", "ok": {"supportsConfigurationDoneRequest": true}}),
            json!({"expect": "launch", "ok": {}}),
            json!({"event": "initialized"}),
            json!({"expect": "configurationDone"}),
        ];
        script.extend(stopped("breakpoint", 3, &path));
        script.push(json!({"expect": "next", "ok": {}}));
        script.extend(stopped("step", 4, &path));
        script.extend([
            json!({"expect": "disconnect", "ok": {}}),
            json!({"die": true}),
        ]);
        let mocks = Arc::new(Mocks {
            scripts: Mutex::new(vec![script].into()),
            ..Mocks::default()
        });
        let start = Start {
            name: "Python: app".into(),
            adapter_id: "debugpy".into(),
            request: Request::Launch,
            arguments: json!({"program": path}),
            breakpoints: vec![],
            functions: vec![],
            exception_filters: None,
            exception_conditions: Default::default(),
        };
        let launch = Launch {
            start: json!({"root": root, "config": "launch:0"}),
            ..Launch::default()
        };
        let id = dbg
            .start_with(7, &root, start, mocks.clone(), launch)
            .await
            .unwrap();
        until("the first stop recorded", || {
            ev.named("debug-run")
                .iter()
                .any(|e| e["stop"]["reason"] == "breakpoint")
        })
        .await;
        let r = root.clone();
        let run = on_rec(&rec, move |b, rec| rec.list(b, &r)[0].id.clone()).await;
        let drun = runs.join(format!("{run}.drun"));
        let slow = eitri::fs::disk::slow(&drun);
        // the step's stop is written to the run file, which waits for the disk
        dbg.control(&id, Op::Next { thread: None }).await.unwrap();
        until(
            "the step's frame published while its record waits on the disk",
            || ev.named("debug-frame").iter().any(|f| f["line"] == 4),
        )
        .await;
        slow.release();
        dbg.control(
            &id,
            Op::Stop {
                kill_debuggee: None,
            },
        )
        .await
        .unwrap();
        let running = std::mem::take(&mut *saman::lock(&mocks.running));
        for m in running {
            m.finish().await.unwrap();
        }
    })
}

#[derive(Clone, Debug)]
enum PinEv {
    Pin,
    Ended,
}

skuld::events!(PinEv { Pin, Ended });

struct PinRun {
    rec: Arc<record::Records>,
    _dir: tempfile::TempDir,
}

impl skuld::Core for PinRun {
    type Event = PinEv;
    fn step(&mut self, b: &saman::Blocking, ev: PinEv) -> Vec<PinEv> {
        match ev {
            PinEv::Pin => self.rec.pin(b, "r1", true).unwrap(),
            PinEv::Ended => self.rec.end(
                b,
                "s",
                &super::session::End {
                    reason: "exited".into(),
                    exit_code: Some(0),
                    restart: None,
                },
            ),
        }
        Vec::new()
    }
}

/// Catches: a pin of a run that ends is lost, or takes the end away, in one of the two orders: the run that the user
/// wanted to keep is deleted, or stays "recording" for ever.
#[test]
fn a_pin_and_the_end_of_a_run_keep_both_in_either_order() {
    saman::entry(|b| {
        let mut p = skuld::Partial::new();
        p.source("user", vec![PinEv::Pin]);
        p.source("adapter", vec![PinEv::Ended]);
        let rt = saman::Executor::new(1).unwrap();
        let make = || {
            let dir = tempfile::tempdir().unwrap();
            let opts = record::Opts::new(dir.path().to_path_buf(), None);
            let sink = Arc::new(Events::default());
            let rec = rt.drive(async { record::Records::new(opts, sink) });
            let mut m = meta("r1", "/p", None, 0.0);
            m.session = "s".into();
            // not before the recorder was made: it is no run of a hub that stopped
            m.started = crate::clock::wall_secs();
            rec.live_for_test(b, m, super::runkey::random_key());
            PinRun { rec, _dir: dir }
        };
        let report = skuld::every_order(b, &p, skuld::Bound::default(), make, |run, order| {
            let m = run.rec.run_meta(b, "r1").ok_or("no record")?;
            if !m.pinned || m.ended.is_none() {
                return Err(format!(
                    "{order:?}: pinned {}, ended {:?}",
                    m.pinned, m.ended
                ));
            }
            Ok(())
        });
        assert_eq!(report.orders, 2);
    })
    .unwrap();
}

/// Catches: the end of a run comes between a pin's read and its write, and the pin writes the older record over it:
/// the run stays "recording" for ever.
#[test]
fn an_end_that_comes_inside_a_pin_waits_for_it() {
    saman::entry(|b| {
        let rt = saman::Executor::new(1).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let opts = record::Opts::new(dir.path().to_path_buf(), None);
        let sink = Arc::new(Events::default());
        let rec = rt.drive(async { record::Records::new(opts, sink) });
        let mut m = meta("r1", "/p", None, 0.0);
        m.session = "s".into();
        m.started = crate::clock::wall_secs();
        rec.live_for_test(b, m, super::runkey::random_key());
        let ended = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let end = {
            let (rec, ended) = (rec.clone(), ended.clone());
            move |b: &saman::Blocking| {
                ended.store(true, std::sync::atomic::Ordering::Release);
                let end = super::session::End {
                    reason: "exited".into(),
                    exit_code: Some(0),
                    restart: None,
                };
                rec.end(b, "s", &end);
            }
        };
        let inside = end.clone();
        // the end comes inside the pin when nothing holds it off; else it waits, as on a thread of its own
        *saman::lock(&rec.between) = Some(Box::new(move |r, b| {
            if r.metas.try_enter().is_some() {
                inside(b);
            }
        }));
        rec.pin(b, "r1", true).unwrap();
        if !ended.load(std::sync::atomic::Ordering::Acquire) {
            end(b);
        }
        let m = rec.run_meta(b, "r1").expect("the record");
        assert!(m.pinned && m.ended.is_some(), "{} {:?}", m.pinned, m.ended);
    })
    .unwrap();
}

/// Catches: a run of a hub that stopped stays "recording" for ever, and the disk engine never removes it.
#[test]
fn a_run_that_a_stopped_hub_left_gets_an_end() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let dir = tempfile::tempdir().unwrap();
        let runs = dir.path().to_path_buf();
        let left = r#"{"id":"r1-1","n":1,"session":"s","root":"/p","name":"a","adapter_id":"python","request":"launch","started":1.0,"start":"sealed"}"#;
        eitri::fs::write_async(runs.join("r1-1.json"), left)
            .await
            .unwrap();
        eitri::fs::write_async(runs.join("r1-1.drun"), "frames")
            .await
            .unwrap();
        let opts = record::Opts::new(runs.clone(), None);
        let rec = record::Records::new(opts, Arc::new(Events::default()));
        rec.written().await;
        let text = eitri::fs::read_to_string_async(runs.join("r1-1.json"))
            .await
            .unwrap();
        let after: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(after["outcome"], "the hub stopped");
        assert_eq!(after["size"], 6);
        assert!(after["ended"].is_number());
        assert_eq!(after["start"], "sealed", "the sealed start is kept");
    })
}
