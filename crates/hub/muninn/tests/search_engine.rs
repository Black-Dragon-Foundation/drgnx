//! The local engine (`search::engine`, MP-8) against `ratatoskr-mock embed --as llama-server`, the stand-in for llama.cpp's
//! server: a wrapper script named `llama-server` execs it, so the engine starts it as it starts the real one. The mock
//! is found at `RATATOSKR_MOCK`, else beside this test's binary (`cargo build -p domr --bin ratatoskr-mock`).
//!
//! test-pattern: gated (B) for the idle exit: the engine's idle timer runs on the hub's virtual clock and fires only
//! when the test advances it (`clock::advance`, which returns once the woken task has parked, its process gone); the
//! rest is handshake (C): each request's answer is the event, and the mock's log says what it was asked.

#![cfg(feature = "test-hooks")]

use eykt::clock;
use hrafn_embed::fingerprint::{FingerprintRecord, Pooling};
use muninn::search::engine::{
    EngineSpec, EngineState, KeepWarm, LocalEngine, REFUSED_RETRY, REPORT_EVERY, Refusal,
    SelfCheck, as_caller,
};
use muninn::search::engine_pool::{DOWN_FOR, MemberState};
use muninn::search::send::{Gate, NotOfFiles};
use norn::deny::SharedDeny;
use serde_json::Value;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tempfile::TempDir;

/// The texts of these tests are no project's files.
fn gate() -> Gate {
    Gate::not_of_files(NotOfFiles::Eval)
}

const DIMS: usize = 8;
const MAX_TOKENS: u32 = 64;
const IDLE: Duration = Duration::from_secs(300);

/// The rows on the hub's runtime (its two workers and the clock's park hooks), one at a time: the clock is the process's.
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

fn mock_bin(b: &saman::Blocking) -> PathBuf {
    let bin = skuld::workspace_bin("ratatoskr-mock", None, Some("RATATOSKR_MOCK"));
    assert!(
        eitri::fs::present(b, &bin),
        "{} is missing: build it first (cargo build -p domr --bin ratatoskr-mock) or name it in RATATOSKR_MOCK",
        bin.display()
    );
    bin
}

fn record() -> FingerprintRecord {
    FingerprintRecord {
        model_id: "mock/qwen3".into(),
        weights_sha256: "00".repeat(32),
        quant: "Q8_0".into(),
        pooling: Pooling::Last,
        normalized: true,
        dims: DIMS as u32,
        max_tokens: MAX_TOKENS,
        doc_prefix: String::new(),
        query_template: "Instruct: {task}\nQuery:{query}".into(),
        embed_text_version: 3,
    }
}

/// A folder with a `llama-server` that is the mock with KNOBS, and its log.
struct Rig {
    dir: TempDir,
    exe: PathBuf,
    log: PathBuf,
}

impl Rig {
    fn new(b: &saman::Blocking, knobs: &[&str]) -> Rig {
        let dir = TempDir::new().unwrap();
        let (exe, log) = (dir.path().join("llama-server"), dir.path().join("mock.log"));
        let knobs: Vec<String> = knobs
            .iter()
            .map(|k| k.replace("{dir}", &dir.path().display().to_string()))
            .map(|k| format!("'{k}'"))
            .collect();
        eitri::fs::write(
            b,
            &exe,
            format!(
                "#!/bin/sh\nexec '{}' embed --as llama-server --log '{}' --dims {DIMS} {} \"$@\"\n",
                mock_bin(b).display(),
                log.display(),
                knobs.join(" ")
            ),
        )
        .unwrap();
        eitri::fs::set_permissions(b, &exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        Rig { dir, exe, log }
    }

    fn spec(&self) -> EngineSpec {
        EngineSpec {
            serves: Default::default(),
            make_room: None,
            exe: self.exe.clone(),
            gguf: self.dir.path().join("model.gguf"),
            record: record(),
            label: "the mock engine".into(),
            ctx: 8192,
            ubatch: MAX_TOKENS,
            idle: IDLE,
            selfcheck: None,
            device: None,
            limits: muninn::search::engine_limits::Limits::default(),
            systemd: None,
            hold: None,
            free: None,
            devices: Default::default(),
            keep_warm: KeepWarm::OnDemand,
        }
    }

    fn engine(&self) -> LocalEngine {
        LocalEngine::new(self.spec())
    }

    fn lines(&self, b: &saman::Blocking, key: &str) -> Vec<Value> {
        eitri::fs::read_to_string(b, &self.log)
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .filter_map(|v| v.get(key).cloned())
            .collect()
    }

    /// Each start's arguments.
    fn starts(&self, b: &saman::Blocking) -> Vec<Vec<String>> {
        self.lines(b, "start")
            .iter()
            .map(|a| serde_json::from_value(a.clone()).unwrap())
            .collect()
    }

    /// Each embeddings request's inputs, in the order they were answered.
    fn embeds(&self, b: &saman::Blocking) -> Vec<Vec<String>> {
        self.lines(b, "embed")
            .iter()
            .map(|a| serde_json::from_value(a.clone()).unwrap())
            .collect()
    }

    /// Each embeddings request's inputs, in the order they came.
    fn arrivals(&self, b: &saman::Blocking) -> Vec<Vec<String>> {
        self.lines(b, "arrive")
            .iter()
            .map(|a| serde_json::from_value(a.clone()).unwrap())
            .collect()
    }
}

fn texts(t: &[&str]) -> Vec<String> {
    t.iter().map(|s| s.to_string()).collect()
}

fn alive(pid: i32) -> bool {
    draugr::alive(pid)
}

#[test]
fn engine_starts_on_demand_and_exits_idle() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = Rig::new(b, &[]);
            let e = r.engine();
            assert!(r.starts(b).is_empty(), "nothing runs before a request");
            assert_eq!(e.pid(), None);

            let v = e
                .embed_docs(&texts(&["a short one", "b"]), &gate())
                .await
                .unwrap();
            assert_eq!(v.len(), 2);
            assert!(v.iter().all(|x| x.len() == DIMS));
            let starts = r.starts(b);
            assert_eq!(starts.len(), 1, "{starts:?}");
            let args = &starts[0];
            let after = |flag: &str| {
                let i = args
                    .iter()
                    .position(|a| a == flag)
                    .unwrap_or_else(|| panic!("{flag} in {args:?}"));
                args[i + 1].clone()
            };
            for flag in ["--embedding", "--no-webui"] {
                assert!(args.iter().any(|a| a == flag), "{flag} in {args:?}");
            }
            assert_eq!(after("--pooling"), "last");
            assert_eq!(after("--host"), "127.0.0.1");
            assert_eq!(after("--port"), "0", "a free port, read from its log line");
            assert_eq!(
                after("-c"),
                "8192",
                "the spec's whole context: no later request starts it again with more"
            );
            assert_eq!(
                after("-m"),
                r.dir.path().join("model.gguf").display().to_string()
            );
            let pid = e.pid().expect("running");

            clock::advance(IDLE - Duration::from_secs(1)).await;
            assert!(alive(pid), "not before its idle time");
            assert_eq!(e.pid(), Some(pid));

            clock::advance(Duration::from_secs(1)).await;
            skuld::wait_until("the engine exits after its idle time", 30, || {
                (!alive(pid)).then_some(())
            });
            assert_eq!(e.pid(), None);

            e.embed_docs(&texts(&["again"]), &gate()).await.unwrap();
            assert_eq!(r.starts(b).len(), 2, "started again on demand");
            e.close().await;
        })
    })
    .unwrap();
}

/// (the embed loop of 2026-12-13: 90 requests a second went to llama-server and the hub could not say who sent them) the
/// engine counts each request under the name of the task that asked, and says the minute's counts in one line: the
/// callers with the most texts first, nothing before the minute ends, and a request of a task that named none under
/// `unknown`.
#[test]
fn two_callers_requests_show_in_one_minute_line_with_their_counts() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = Rig::new(b, &[]);
            let e = r.engine();
            as_caller("tier2 p1", e.embed_docs(&texts(&["a", "b", "c"]), &gate()))
                .await
                .unwrap();
            as_caller("history p1", e.embed_docs(&texts(&["d"]), &gate()))
                .await
                .unwrap();
            as_caller("tier2 p1", e.embed_docs(&texts(&["e"]), &gate()))
                .await
                .unwrap();
            e.embed_docs(&texts(&["f"]), &gate()).await.unwrap();
            assert_eq!(e.callers_line(), None, "nothing is said before the minute ends");
            clock::advance(REPORT_EVERY).await;
            let line = skuld::wait_until("the minute's line", 30, || e.callers_line());
            assert_eq!(
                line,
                "tier2 p1 requests 2 texts 4, history p1 requests 1 texts 1, unknown requests 1 texts 1"
            );
            e.close().await;
        })
    })
    .unwrap();
}

/// Hrafn Task 33's finding: a batch with a longer text than the engine was started for cost a whole start (the process,
/// the model, the self-check: 543 ms on the RX 7900 XTX), so one edit's tier 2 took 622 ms for a 22 ms embed. The
/// engine starts at the spec's whole context, and a longer batch is sent to the running process.
#[test]
fn a_longer_batch_never_starts_the_engine_again() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = Rig::new(b, &[]);
            let mut spec = r.spec();
            spec.record.max_tokens = 4096;
            spec.ubatch = 4096;
            let e = LocalEngine::new(spec);
            e.embed_docs(&texts(&["a short one"]), &gate())
                .await
                .unwrap();
            let long = "y".repeat(1500);
            e.embed_docs(&[long], &gate()).await.unwrap();
            let starts = r.starts(b);
            assert_eq!(starts.len(), 1, "one start for both batches: {starts:?}");
            let args = &starts[0];
            let c = args
                .iter()
                .position(|a| a == "-c")
                .map(|i| args[i + 1].clone());
            assert_eq!(
                c.as_deref(),
                Some("8192"),
                "the spec's whole context: {args:?}"
            );
            e.close().await;
        })
    })
    .unwrap();
}

/// A request past the spec's context goes in several batches to the one engine: it is never started past the spec.
#[test]
fn a_request_past_the_spec_context_is_split_and_never_starts_past_it() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = Rig::new(b, &[]);
            let mut spec = r.spec();
            spec.record.max_tokens = 4096;
            spec.ubatch = 4096;
            let e = LocalEngine::new(spec);
            let long: Vec<String> = (0..4).map(|i| format!("{i}{}", "z".repeat(3000))).collect();
            assert_eq!(e.embed_docs(&long, &gate()).await.unwrap().len(), 4);
            let starts = r.starts(b);
            assert_eq!(starts.len(), 1, "one start: {starts:?}");
            assert_eq!(flag_after(&starts[0], "-c").as_deref(), Some("8192"));
            let embeds = r.embeds(b);
            assert!(
                embeds.len() >= 3,
                "split in batches of the ubatch: {embeds:?}"
            );
            for b in &embeds {
                let bytes: usize = b.iter().map(String::len).sum();
                assert!(bytes <= 8192, "no batch past the spec's context: {bytes}");
            }
            e.close().await;
        })
    })
    .unwrap();
}

/// A device without the memory for the whole context keeps the batch's own (rounded up to 512), and a longer batch
/// starts it again with more, as before.
#[test]
fn a_device_short_of_memory_starts_at_the_batch_context() {
    saman::entry(|b| {
        on_hub_runtime(async {
            // the whole context needs about 1,332 MiB with no model file; 1,536 needs about 570
            let r = rig_with_devices(
                b,
                "  ROCm0: AMD Radeon RX 7900 XTX (24560 MiB, 1200 MiB free)\n",
            );
            let mut spec = r.spec();
            spec.device = Some("ROCm0".into());
            spec.record.max_tokens = 4096;
            spec.ubatch = 4096;
            let e = LocalEngine::new(spec);
            e.embed_docs(&texts(&["a short one"]), &gate())
                .await
                .unwrap();
            e.embed_docs(&["y".repeat(1500)], &gate()).await.unwrap();
            let starts = r.starts(b);
            let c: Vec<Option<String>> = starts.iter().map(|a| flag_after(a, "-c")).collect();
            assert_eq!(
                c,
                // 1,500 characters and the special tokens, rounded up to 512
                vec![Some("512".into()), Some("1536".into())],
                "the batch's own context, then more: {starts:?}"
            );
            e.close().await;
        })
    })
    .unwrap();
}

/// Hrafn batch 3's re-measure: started at `-ub 8192`, the whole context, the first index of 277 chunks took 13.9 s on
/// the RX 7900 XTX against 7.6 s at the batch's own context. The physical batch is 2,048 tokens; the logical batch and
/// the context stay whole, and a request or a text past the physical batch is split by llama.cpp (it may split a
/// sequence when the pooling is the last token's).
#[test]
fn the_physical_batch_is_one_request_not_the_whole_context() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = Rig::new(b, &[]);
            let mut spec = r.spec();
            spec.record.max_tokens = 4096;
            spec.ubatch = 4096;
            let e = LocalEngine::new(spec);
            let long = "y".repeat(3000);
            e.embed_docs(&[long.clone(), "a short one".into()], &gate())
                .await
                .unwrap();
            let starts = r.starts(b);
            assert_eq!(starts.len(), 1, "{starts:?}");
            let args = &starts[0];
            assert_eq!(flag_after(args, "-c").as_deref(), Some("8192"), "{args:?}");
            assert_eq!(flag_after(args, "-b").as_deref(), Some("8192"), "{args:?}");
            assert_eq!(
                flag_after(args, "-ub").as_deref(),
                Some("2048"),
                "the physical batch is 2,048 tokens, not the whole context: {args:?}"
            );
            assert!(
                r.embeds(b).iter().any(|b| b.contains(&long)),
                "the long text was embedded, uncut: {:?}",
                r.embeds(b).iter().map(Vec::len).collect::<Vec<_>>()
            );
            e.close().await;
        })
    })
    .unwrap();
}

/// Hrafn batch 3 (a search on the user's hub failed for two minutes while the entity vectors' pass ran): the engine
/// answers one request at a time, as one busy GPU does, so a question sent behind two background passes waited for
/// both. Document requests take turns, one in flight, and none is sent while a question is: a question waits for at
/// most the one request in flight. Forced: the mock answers in the order requests came and holds each `slow` one until
/// the test lets it go.
#[test]
fn a_question_waits_for_at_most_the_one_request_in_flight() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = Rig::new(b, &["--serial", "--hold-dir", "{dir}"]);
            let go =
                |n: usize| eitri::fs::write(b, r.dir.path().join(format!("go-{n}")), "").unwrap();
            let slow_came = || {
                r.arrivals(b)
                    .iter()
                    .filter(|b| b[0].starts_with("slow"))
                    .count()
            };
            let mut spec = r.spec();
            // one text per request
            spec.ubatch = 16;
            let e = std::sync::Arc::new(LocalEngine::new(spec));
            let pass = |name: &'static str, t: [&str; 2]| {
                let (e, t) = (e.clone(), texts(&t));
                clock::spawn(name, async move { e.embed_docs(&t, &gate()).await })
            };
            // the entity vectors' pass, its first request in flight
            let a = pass("test:entity-pass", ["slow a1", "slow a2"]);
            skuld::wait_until("the first pass's request came", 30, || {
                (slow_came() >= 1).then_some(())
            });
            // an index's pass: its request came behind it, or waits for its turn
            let second = pass("test:index-pass", ["slow b1", "slow b2"]);
            skuld::wait_until("the second pass queued", 30, || {
                (slow_came() >= 2 || e.docs_waiting() >= 1).then_some(())
            });
            let question = "where is the timer";
            let q = {
                let e = e.clone();
                clock::spawn("test:question", async move {
                    e.embed_query(question, None).await
                })
            };
            skuld::wait_until("the question came", 30, || {
                r.arrivals(b).iter().any(|b| b[0] == question).then_some(())
            });
            // the request in flight ends; the next held one never does until the question is answered
            go(1);
            skuld::wait_until(
                "the question is answered after the one request in flight",
                30,
                || q.is_finished().then_some(()),
            );
            assert_eq!(q.await.unwrap().unwrap().len(), DIMS);
            let served: Vec<String> = r.embeds(b).iter().map(|b| b[0].clone()).collect();
            assert_eq!(served[..2], ["slow a1", question], "{served:?}");
            for n in 2..=4 {
                go(n);
            }
            assert_eq!(a.await.unwrap().unwrap().len(), 2);
            assert_eq!(second.await.unwrap().unwrap().len(), 2);
            e.close().await;
        })
    })
    .unwrap();
}

/// Task 25's review. A document request that waits for its turn and is dropped (tier 2's fresh pass gives up at its
/// deadline) is no longer counted as waiting.
#[test]
fn a_dropped_document_wait_is_no_longer_counted() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = Rig::new(b, &["--serial", "--hold-dir", "{dir}"]);
            let mut spec = r.spec();
            spec.ubatch = 16;
            let e = std::sync::Arc::new(LocalEngine::new(spec));
            let pass = |name: &'static str, t: [&str; 1]| {
                let (e, t) = (e.clone(), texts(&t));
                clock::spawn(name, async move { e.embed_docs(&t, &gate()).await })
            };
            let a = pass("test:in-flight", ["slow a1"]);
            skuld::wait_until("the first request came", 30, || {
                r.arrivals(b)
                    .iter()
                    .any(|b| b[0] == "slow a1")
                    .then_some(())
            });
            let b = pass("test:waiting", ["slow b1"]);
            skuld::wait_until("the second waits for its turn", 30, || {
                (e.docs_waiting() == 1).then_some(())
            });
            // stopped: its future is dropped before this returns
            assert!(b.stop().await.is_err(), "it was waiting, not done");
            assert_eq!(e.docs_waiting(), 0, "the dropped wait is not counted");
            eitri::fs::write_async(r.dir.path().join("go-1"), "")
                .await
                .unwrap();
            assert_eq!(a.await.unwrap().unwrap().len(), 1);
            e.close().await;
        })
    })
    .unwrap();
}

/// Task 25's review. A question waits for at most the one document request in flight, so that request is one physical
/// batch (2,048 tokens), not the whole context (four of them, which on a slow GPU can pass the question's one second).
/// The first index costs about the same (an RTX 2060 Max-Q: 22.7 s at 2,048 a request, 23.5 s at 8,192).
#[test]
fn a_document_request_is_one_physical_batch() {
    assert_eq!(
        muninn::search::engine::DOC_REQUEST_TOKENS,
        muninn::search::engine::PHYSICAL_BATCH
    );
}

/// A question behind a long background request (the user's hub: a search timed out three times in a row) answers within
/// `QUESTION_WAIT` on the hub's clock, an error that says why, so the search goes on with its other lists; the
/// background request still ends. Forced: the mock holds the document request until the test lets it go.
#[test]
fn a_question_behind_a_long_background_request_answers_within_its_wait() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = Rig::new(b, &["--serial", "--hold-dir", "{dir}"]);
            let mut spec = r.spec();
            spec.ubatch = 16;
            let e = std::sync::Arc::new(LocalEngine::new(spec));
            let a = {
                let (e, t) = (e.clone(), texts(&["slow a1"]));
                clock::spawn("test:entity-pass", async move {
                    e.embed_docs(&t, &gate()).await
                })
            };
            skuld::wait_until("the background request came", 30, || {
                r.arrivals(b)
                    .iter()
                    .any(|b| b[0] == "slow a1")
                    .then_some(())
            });
            let question = "where is the timer";
            let q = {
                let e = e.clone();
                clock::spawn("test:question", async move {
                    e.embed_query(question, None).await
                })
            };
            skuld::wait_until("the question came", 30, || {
                r.arrivals(b).iter().any(|b| b[0] == question).then_some(())
            });
            clock::advance(muninn::search::engine::QUESTION_WAIT).await;
            skuld::wait_until("the question answered within its wait", 30, || {
                q.is_finished().then_some(())
            });
            let why = q.await.unwrap().unwrap_err().0;
            assert!(why.contains("did not answer the question within"), "{why}");
            eitri::fs::write_async(r.dir.path().join("go-1"), "")
                .await
                .unwrap();
            assert_eq!(
                a.await.unwrap().unwrap().len(),
                1,
                "the background request ended"
            );
            e.close().await;
        })
    })
    .unwrap();
}

/// A question never waits on a held device (a game, video memory another program took): while indexing waits on it, a
/// question answers at once with the reason, and the search goes on with its other lists. It never looks at the device
/// itself (on NVIDIA a look samples for a second): the hold's look runs for the document request only.
#[test]
fn a_question_on_a_held_device_answers_at_once_with_the_reason() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = rig_with_devices(b, ROCM_ONE);
            let looks = Arc::new(AtomicUsize::new(0));
            let mut spec = r.spec();
            spec.device = Some("ROCm0".into());
            let l = looks.clone();
            spec.hold = Some(Arc::new(move |_b, _device, _own| {
                l.fetch_add(1, Ordering::SeqCst);
                Some("game (pid 9) uses the GPU".to_owned())
            }));
            let e = Arc::new(LocalEngine::new(spec));
            let index = {
                let e = e.clone();
                clock::spawn("test:index-pass", async move {
                    e.embed_docs(&texts(&["a chunk"]), &gate()).await
                })
            };
            skuld::wait_until_async("indexing waits on the device", 30, || async { e.holding() })
                .await;
            let looked = looks.load(Ordering::SeqCst);
            let q = {
                let e = e.clone();
                clock::spawn("test:question", async move {
                    e.embed_query("where is the timer", None).await
                })
            };
            skuld::wait_until("the question answered at once", 30, || {
                q.is_finished().then_some(())
            });
            let why = q.await.unwrap().unwrap_err().0;
            assert!(why.contains("game (pid 9)"), "{why}");
            assert!(
                r.embeds(b).is_empty(),
                "nothing was sent: {:?}",
                r.embeds(b)
            );
            assert_eq!(
                looks.load(Ordering::SeqCst),
                looked,
                "the question did not look itself"
            );
            assert!(
                index.stop().await.is_err(),
                "the index still waited on the device"
            );
            e.close().await;
        })
    })
    .unwrap();
}

/// Hrafn Task 36: `search.engine.keep-warm = always` keeps the engine up past its idle time (a cold start was 543 ms on
/// the RX 7900 XTX and 1.7 s on an RTX 2060 laptop, a warm question 8 and 12 ms).
#[test]
fn keep_warm_always_keeps_the_engine_past_idle() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = Rig::new(b, &[]);
            let mut spec = r.spec();
            spec.keep_warm = KeepWarm::Always;
            let e = LocalEngine::new(spec);
            e.embed_docs(&texts(&["a"]), &gate()).await.unwrap();
            let pid = e.pid().expect("running");
            clock::advance(IDLE * 3).await;
            assert!(alive(pid), "still up after three idle times");
            assert_eq!(e.pid(), Some(pid));
            e.embed_docs(&texts(&["b"]), &gate()).await.unwrap();
            assert_eq!(r.starts(b).len(), 1, "no second start");
            e.close().await;
        })
    })
    .unwrap();
}

/// A kept-warm engine is started by `warm` with no request, so that the first question finds it up (a start is slower
/// than a question may wait: the first search of a hub went without vectors); the first question then adds no start. An
/// engine that is not kept warm starts only with its first request.
#[test]
fn a_kept_warm_engine_is_started_before_its_first_request() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = Rig::new(b, &[]);
            let mut spec = r.spec();
            spec.keep_warm = KeepWarm::Always;
            let e = LocalEngine::new(spec);
            assert_eq!(e.pid(), None, "nothing runs before the warm-up");
            e.warm();
            // its pid is there before it is up
            skuld::wait_until("the warmed engine is up", 30, || {
                (e.warmth() == "kept warm").then_some(())
            });
            assert_eq!(r.starts(b).len(), 1);
            e.embed_docs(&texts(&["a"]), &gate()).await.unwrap();
            assert_eq!(r.starts(b).len(), 1, "the first request adds no start");
            e.close().await;

            let on_demand = Rig::new(b, &[]);
            let mut spec = on_demand.spec();
            spec.keep_warm = KeepWarm::OnDemand;
            let e = LocalEngine::new(spec);
            e.warm();
            e.embed_docs(&texts(&["a"]), &gate()).await.unwrap();
            assert_eq!(
                on_demand.starts(b).len(),
                1,
                "one start, made by the request"
            );
            e.close().await;
        })
    })
    .unwrap();
}

/// On battery a kept-warm engine ends after its idle time and is not started again before a request asks; the charger starts
/// it again, and it stays. Its label says `up` meanwhile, not `kept warm`.
#[test]
fn a_kept_warm_engine_rests_on_battery_until_the_charger_comes() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = Rig::new(b, &[]);
            let mut spec = r.spec();
            spec.keep_warm = KeepWarm::Always;
            let e = LocalEngine::new(spec);
            e.embed_docs(&texts(&["a"]), &gate()).await.unwrap();
            let pid = e.pid().expect("running");
            e.rest();
            skuld::wait_until("the engine rests", 30, || {
                (e.warmth() == "up").then_some(())
            });
            assert!(alive(pid), "not before its idle time");
            clock::advance(IDLE).await;
            skuld::wait_until("the engine exits after its idle time", 30, || {
                (!alive(pid)).then_some(())
            });
            assert_eq!(r.starts(b).len(), 1, "no request, no start");

            // a request starts it, and it rests again
            e.embed_docs(&texts(&["b"]), &gate()).await.unwrap();
            assert_eq!(r.starts(b).len(), 2);
            assert_eq!(e.warmth(), "up");

            e.warm();
            skuld::wait_until("the engine is kept warm", 30, || {
                (e.warmth() == "kept warm").then_some(())
            });
            let pid = e.pid().expect("running");
            clock::advance(IDLE * 3).await;
            assert!(alive(pid), "still up after three idle times");
            assert_eq!(r.starts(b).len(), 2);
            e.close().await;
        })
    })
    .unwrap();
}

/// The pool's label says what the engine's process does now, from its state: `stopped` before the warm-up, `starting`
/// while the process starts (held here by the mock), `kept warm` once it is up. It never says `kept warm` from the
/// setting alone.
#[test]
fn the_pools_label_follows_the_engines_own_state() {
    use muninn::search::engine_pool::{EnginePool, Lane};
    use std::sync::Arc;
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = Rig::new(b, &["--start-hold", "{dir}/go"]);
            let mut spec = r.spec();
            spec.keep_warm = KeepWarm::Always;
            spec.label = "the engine (m on gpu)".into();
            let e = Arc::new(LocalEngine::new(spec));
            let lane: Arc<dyn Lane> = e.clone();
            let pool = EnginePool::new(vec![("mock".into(), lane, 1.0)], e.identity(), None);
            assert_eq!(pool.identity().label, "the engine (m on gpu, stopped)");
            e.warm();
            skuld::wait_until("the process starts", 30, || {
                (!r.starts(b).is_empty()).then_some(())
            });
            assert_eq!(pool.identity().label, "the engine (m on gpu, starting)");
            eitri::fs::write_async(r.dir.path().join("go"), "")
                .await
                .unwrap();
            // its pid is there before it is up
            skuld::wait_until("the engine is up", 30, || {
                (e.warmth() == "kept warm").then_some(())
            });
            assert_eq!(pool.identity().label, "the engine (m on gpu, kept warm)");
            e.close().await;
        })
    })
    .unwrap();
}

/// Hrafn Task 36: `search.engine.keep-warm = on-demand` ends the engine after its idle time, as before.
#[test]
fn keep_warm_on_demand_stops_the_engine_when_idle() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = Rig::new(b, &[]);
            let mut spec = r.spec();
            spec.keep_warm = KeepWarm::OnDemand;
            let e = LocalEngine::new(spec);
            e.embed_docs(&texts(&["a"]), &gate()).await.unwrap();
            let pid = e.pid().expect("running");
            clock::advance(IDLE).await;
            skuld::wait_until("the engine exits after its idle time", 30, || {
                (!alive(pid)).then_some(())
            });
            assert_eq!(e.pid(), None);
            e.close().await;
        })
    })
    .unwrap();
}

#[test]
fn engine_never_truncates() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = Rig::new(b, &[]);
            let e = r.engine();
            let long = "x".repeat(MAX_TOKENS as usize * 3);
            let got = e.embed_docs(&[long], &gate()).await;
            let why = got.expect_err("an over-long text is an error").0;
            assert!(
                why.contains(&MAX_TOKENS.to_string()) && why.contains("tokens"),
                "it says the limit: {why}"
            );
            assert_eq!(
                r.embeds(b),
                Vec::<Vec<String>>::new(),
                "no embeddings request"
            );
            e.close().await;
        })
    })
    .unwrap();
}

/// The chunker's count (`LocalEngine::count_tokens`, through the pool's `PoolTokens`) is the engine's own tokenizer's:
/// an over-long text counts over the limit, a short one under it, and no embeddings request is made.
#[test]
fn engine_counts_tokens_for_the_chunker() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = Rig::new(b, &[]);
            let e = r.engine();
            let long = e
                .count_tokens(&"x".repeat(MAX_TOKENS as usize * 3), &gate())
                .await
                .expect("the engine counts");
            let short = e
                .count_tokens("x", &gate())
                .await
                .expect("the engine counts");
            assert!(long > MAX_TOKENS as usize, "{long}");
            assert!(short >= 1 && short <= MAX_TOKENS as usize, "{short}");
            assert_eq!(
                r.embeds(b),
                Vec::<Vec<String>>::new(),
                "no embeddings request"
            );
            e.close().await;
        })
    })
    .unwrap();
}

/// The reranking lane (`RerankEngine`): started on the embedder's GPU with the server's rank flags, proved by the
/// install check and scoring through `/v1/rerank`.
#[test]
fn the_reranking_lane_starts_on_its_gpu_with_the_rank_flags_and_scores() {
    use hrafn::rerank::Reranker;
    use muninn::search::engine::{RerankEngine, RerankSpec};
    saman::entry(|b| {
        on_hub_runtime(async {
            let rig = Rig::new(b, &[]);
            let owners = saman::tree::Tree::strict("rerank-test", saman::tree::Mode::Together);
            let lane = RerankEngine::new(RerankSpec {
                exe: rig.exe.clone(),
                gguf: rig.dir.path().join("reranker.gguf"),
                device: Some("ROCm0".into()),
                limits: muninn::search::engine_limits::Limits::default(),
                systemd: None,
                owners: owners.clone(),
                make_room: None,
                free: None,
                devices: Default::default(),
            });
            let docs = vec![
                "Bananas ripen faster in a paper bag.".to_string(),
                "Use sorted() to sort a list in Python.".to_string(),
            ];
            let scores = lane
                .gated(gate())
                .score("how do I sort a list in Python", &docs)
                .await;
            assert!(scores.is_ok(), "{scores:?}");
            let scores = scores.unwrap();
            assert!(scores[1] > scores[0], "{scores:?}");
            let starts = rig.starts(b);
            assert_eq!(starts.len(), 1, "one server, started once: {starts:?}");
            let args = starts[0].join(" ");
            for flag in [
                "--reranking",
                "--pooling rank",
                "--device ROCm0",
                "--split-mode none",
                "-ngl 999",
            ] {
                assert!(args.contains(flag), "{flag} in {args}");
            }
            assert!(!args.contains("--embedding"), "{args}");
            // the next request uses the running server
            lane.gated(gate())
                .score("sort a list", &docs)
                .await
                .unwrap();
            assert_eq!(rig.starts(b).len(), 1);
            lane.close().await;
            owners.stop(&saman::Cancel::new()).await;
        })
    })
    .unwrap();
}

/// A lane with no GPU (the CPU engine, or no device) is refused at once, with the reason and no server started: the
/// reranker has no CPU fallback.
#[test]
fn the_reranking_lane_refuses_a_machine_without_a_gpu() {
    use hrafn::rerank::Reranker;
    use muninn::search::engine::{RerankEngine, RerankSpec};
    saman::entry(|b| {
        on_hub_runtime(async {
            let rig = Rig::new(b, &[]);
            let owners = saman::tree::Tree::strict("rerank-test", saman::tree::Mode::Together);
            for device in [None, Some("none".to_string())] {
                let lane = RerankEngine::new(RerankSpec {
                    exe: rig.exe.clone(),
                    gguf: rig.dir.path().join("reranker.gguf"),
                    device,
                    limits: muninn::search::engine_limits::Limits::default(),
                    systemd: None,
                    owners: owners.clone(),
                    make_room: None,
                    free: None,
                    devices: Default::default(),
                });
                let docs = vec!["a".to_string(), "b".to_string()];
                let err = lane
                    .gated(gate())
                    .score("q", &docs)
                    .await
                    .unwrap_err()
                    .to_string();
                assert!(
                    err.contains("GPU") && err.contains("no CPU fallback"),
                    "{err}"
                );
            }
            assert!(rig.starts(b).is_empty(), "no server was started");
            owners.stop(&saman::Cancel::new()).await;
        })
    })
    .unwrap();
}

/// B4: the real gauge. A project that is indexed beside the engine's pool, with the store's pressure as a hub has it (no
/// test limits), has its store's gauge hear its first pass (the reading is the disk's, never asserted).
#[test]
fn a_project_beside_the_engine_pool_hears_its_first_pass_under_the_real_pressure_gauge() {
    use muninn::search::project::{Project, ProjectSpec};
    saman::entry(|b| {
        on_hub_runtime(async {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let root = home.path().join("src/p");
            eitri::fs::create_dir_all_async(&root).await.unwrap();
            let git = |args: &[&str]| {
                let st = stofn::proc::Command::new("git")
                    .arg("-C")
                    .arg(&root)
                    .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                    .args(args)
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .status(b)
                    .unwrap();
                assert!(st.success(), "git {args:?}");
            };
            git(&["init", "-q", "-b", "main"]);
            eitri::fs::write_async(root.join("small.el"), "(defun small () 1)\n")
                .await
                .unwrap();
            git(&["add", "-A"]);
            git(&["commit", "-q", "-m", "a small file"]);
            let p = Project::open(ProjectSpec {
                door: std::sync::Arc::new(norn::project::Door::in_dir(b, state.path())),
                root: root.clone(),
                caches: muninn::search::caches::Caches::new(state.path()),
                state: state.path().to_path_buf(),
                deny: SharedDeny::load(b, home.path(), &home.path().join(".config/drgnx")),
                parsers: muninn::parse_worker::test_parsers(b),
                config: hrafn::Config::default(),
                embedders: Vec::new(),
                power_root: PathBuf::from("/nonexistent"),
                base: None,
                test_permits: Some(std::sync::Arc::new(tokio::sync::Semaphore::new(0))),
                test_pressure: None,
            })
            .await
            .unwrap();
            let r = p.refresh_now().await.unwrap();
            assert_eq!(r.files_changed, 1);
            // the real gauge heard the pass's own events; what it reads is the disk's, so no speed is asserted
            let r = p.store().pressure();
            assert!(
                r.seen_at.is_some(),
                "the store's gauge heard nothing of the pass: {r:?}"
            );
        })
    })
    .unwrap();
}

/// The wiring `Project::set_token_count` is given by the hub (`PoolTokens` over the engine pool): a project indexed with
/// it fits every embedded chunk to the model's limit as the engine counts (the mock counts a token a byte, and the two
/// the embedding request adds), asking the engine only for the chunks its bytes do not prove fit.
#[test]
fn a_project_with_the_pools_tokens_fits_its_chunks_to_the_engines_count() {
    use muninn::search::engine_pool::{EnginePool, Lane};
    use muninn::search::project::{Project, ProjectSpec};
    saman::entry(|b| {
        on_hub_runtime(async {
            let rig = Rig::new(b, &[]);
            let engine = std::sync::Arc::new(rig.engine());
            let identity = engine.identity();
            let lane: std::sync::Arc<dyn Lane> = engine.clone();
            let pool = std::sync::Arc::new(EnginePool::new(
                vec![("mock".into(), lane, 1.0)],
                identity,
                None,
            ));
            let (home, state, power) = (
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
            );
            let ps = power.path().join("class/power_supply");
            for (name, ty) in [("AC", "Mains"), ("BAT0", "Battery")] {
                eitri::fs::create_dir_all_async(ps.join(name))
                    .await
                    .unwrap();
                eitri::fs::write_async(ps.join(name).join("type"), format!("{ty}\n"))
                    .await
                    .unwrap();
                eitri::fs::write_async(ps.join(name).join("online"), "1\n")
                    .await
                    .unwrap();
            }
            let root = home.path().join("src/p");
            eitri::fs::create_dir_all_async(&root).await.unwrap();
            let git = |args: &[&str]| {
                let st = stofn::proc::Command::new("git")
                    .arg("-C")
                    .arg(&root)
                    .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                    .args(args)
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .status(b)
                    .unwrap();
                assert!(st.success(), "git {args:?}");
            };
            git(&["init", "-q", "-b", "main"]);
            // the project opens (and may chunk what is there) before the tokens are set: the long file comes after
            eitri::fs::write_async(root.join("small.el"), "(defun small () 1)\n")
                .await
                .unwrap();
            git(&["add", "-A"]);
            git(&["commit", "-q", "-m", "a small file"]);
            let p = Project::open(ProjectSpec {
                door: std::sync::Arc::new(norn::project::Door::in_dir(b, state.path())),
                root: root.clone(),
                caches: muninn::search::caches::Caches::new(state.path()),
                state: state.path().to_path_buf(),
                deny: SharedDeny::load(b, home.path(), &home.path().join(".config/drgnx")),
                parsers: muninn::parse_worker::test_parsers(b),
                config: hrafn::Config::default(),
                embedders: Vec::new(),
                power_root: power.path().to_path_buf(),
                base: None,
                test_permits: Some(std::sync::Arc::new(tokio::sync::Semaphore::new(0))),
                test_pressure: Some(urdr::pressure::Limits::never_moved()),
            })
            .await
            .unwrap();
            p.set_token_count(Some(pool));
            let long: String = (0..200)
                .map(|i| format!("line {i} says alpha beta gamma delta\n"))
                .collect();
            eitri::fs::write_async(root.join("long.txt"), long)
                .await
                .unwrap();
            git(&["add", "-A"]);
            git(&["commit", "-q", "-m", "one long file"]);
            p.refresh_now().await.unwrap();
            let texts: Vec<String> = p
                .store()
                .handle()
                .read(|c| {
                    let mut st = c.prepare("select embed_text from chunk where embed = 1")?;
                    Ok(st
                        .query_map([], |r| r.get::<_, String>(0))?
                        .collect::<Result<Vec<_>, _>>()?)
                })
                .await
                .unwrap();
            assert!(texts.len() > 1, "the file is cut into several chunks");
            for t in &texts {
                assert!(
                    t.len() + 2 <= MAX_TOKENS as usize,
                    "{} bytes over the engine's {MAX_TOKENS} tokens: {t:?}",
                    t.len()
                );
            }
            let counted = rig.lines(b, "tokenize");
            assert!(!counted.is_empty(), "the engine was asked to count");
            assert!(
                counted
                    .iter()
                    .all(|n| n.as_u64().is_some_and(|n| n + 2 > u64::from(MAX_TOKENS))),
                "only texts over the byte bound were counted: {counted:?}"
            );
            engine.close().await;
        })
    })
    .unwrap();
}

#[test]
fn engine_selfcheck_refuses_a_vector_below_0_99_to_the_reference() {
    saman::entry(|b| {
        on_hub_runtime(async {
            const TEXT: &str = "(defun drgnx-selfcheck () \"The engine's own check.\")";
            // the reference: this text's vector as a sound engine gives it
            let sound = Rig::new(b, &[]);
            let reference = sound
                .engine()
                .embed_docs(&texts(&[TEXT]), &gate())
                .await
                .unwrap()
                .remove(0);
            let check = SelfCheck {
                text: TEXT.into(),
                vector: reference,
            };

            let mut spec = sound.spec();
            spec.selfcheck = Some(check.clone());
            let good = LocalEngine::new(spec);
            let c = good.selfcheck().await.unwrap();
            assert!(c > 0.999, "{c}");
            good.close().await;

            let off = Rig::new(b, &["--perturb"]);
            let mut spec = off.spec();
            spec.selfcheck = Some(check);
            let bad = LocalEngine::new(spec);
            let why = bad.selfcheck().await.expect_err("refused").0;
            assert!(why.contains("0.99"), "it says the threshold: {why}");
            let got = bad.embed_docs(&texts(&["any text"]), &gate()).await;
            assert!(
                got.is_err(),
                "an engine that failed its check embeds nothing: {got:?}"
            );
            assert!(
                !off.embeds(b).iter().flatten().any(|t| t == "any text"),
                "never sent: {:?}",
                off.embeds(b)
            );
            bad.close().await;
        })
    })
    .unwrap();
}

#[test]
fn crash_mid_request_restarts_once() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = Rig::new(b, &["--crash-once", "{dir}/crashed"]);
            let e = r.engine();
            let v = e
                .embed_docs(&texts(&["one", "two"]), &gate())
                .await
                .unwrap();
            assert_eq!(v.len(), 2);
            assert!(
                eitri::fs::present_async(&r.dir.path().join("crashed")).await,
                "the first one died"
            );
            assert_eq!(r.starts(b).len(), 2, "started again once");
            assert_eq!(r.embeds(b).len(), 2, "the request sent again");
            e.close().await;
        })
    })
    .unwrap();
}

/// A folder with a `llama-server` that logs its start and ends at once: a process that dies while it starts.
fn dying_rig(b: &saman::Blocking) -> Rig {
    let dir = TempDir::new().unwrap();
    let (exe, log) = (dir.path().join("llama-server"), dir.path().join("mock.log"));
    eitri::fs::write(
        b,
        &exe,
        format!(
            "#!/bin/sh\necho started >> '{}'\nexit 3\n",
            dir.path().join("starts").display()
        ),
    )
    .unwrap();
    eitri::fs::set_permissions(b, &exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    Rig { dir, exe, log }
}

/// The supervisor counts each start that ends in a crash: the fourth inside 60 s puts the engine down, and a down
/// engine starts nothing (its requests have the reason).
#[test]
fn the_engine_runs_under_the_supervisor() {
    use saman::supervise::{ChildState, DownReason, INTENSITY, WINDOW};
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = dying_rig(b);
            let e = r.engine();
            for n in 0..=INTENSITY {
                let err = e.embed_docs(&texts(&["a"]), &gate()).await.unwrap_err();
                assert!(err.0.contains("exited"), "start {n}: {err:?}");
            }
            assert_eq!(
                e.child_state(),
                ChildState::Down {
                    reason: DownReason::Intensity {
                        restarts: INTENSITY,
                        within: WINDOW,
                        how: saman::supervise::How::Died,
                    }
                }
            );
            let err = e.embed_docs(&texts(&["a"]), &gate()).await.unwrap_err();
            assert!(err.0.contains("60 s"), "{err:?}");
            let starts = eitri::fs::read_to_string_async(r.dir.path().join("starts"))
                .await
                .unwrap();
            assert_eq!(
                starts.lines().count(),
                (INTENSITY + 1) as usize,
                "the first start and three restarts, no more"
            );
            e.close().await;
        })
    })
    .unwrap();
}

/// The engine that ends after its idle time is not a crash: any number of idle stops leaves it startable and counts
/// none of them.
#[test]
fn an_idle_stop_is_not_a_crash() {
    use saman::supervise::{ChildState, DownReason, INTENSITY};
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = Rig::new(b, &[]);
            let mut spec = r.spec();
            spec.idle = Duration::from_secs(1);
            spec.keep_warm = KeepWarm::OnDemand;
            let e = LocalEngine::new(spec);
            let rounds = INTENSITY + 2;
            for round in 0..rounds {
                e.embed_docs(&texts(&["a"]), &gate()).await.unwrap();
                let pid = e.pid().expect("running");
                assert_eq!(
                    e.child_state(),
                    ChildState::Running { pid: None },
                    "round {round}"
                );
                clock::advance(Duration::from_secs(1)).await;
                skuld::wait_until("the engine exits after its idle time", 30, || {
                    (!alive(pid)).then_some(())
                });
                assert_eq!(
                    e.child_state(),
                    ChildState::Down {
                        reason: DownReason::Stopped
                    },
                    "round {round}: an idle stop, not a crash"
                );
            }
            e.embed_docs(&texts(&["again"]), &gate()).await.unwrap();
            assert_eq!(
                r.starts(b).len(),
                (rounds + 1) as usize,
                "started again each time"
            );
            e.close().await;
        })
    })
    .unwrap();
}

#[test]
fn batches_sorted_by_length() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = Rig::new(b, &[]);
            let e = r.engine();
            let given = texts(&[
                &"a".repeat(40),
                "bbbbb",
                &"c".repeat(30),
                &"d".repeat(10),
                &"e".repeat(20),
            ]);
            let got = e.embed_docs(&given, &gate()).await.unwrap();
            let asked = r.embeds(b);
            assert!(
                asked.len() > 1,
                "more than one batch under a budget of {MAX_TOKENS}: {asked:?}"
            );
            let lengths: Vec<usize> = asked.iter().flatten().map(String::len).collect();
            assert!(
                lengths.windows(2).all(|w| w[0] <= w[1]),
                "shortest first: {lengths:?}"
            );
            assert_eq!(lengths.len(), given.len(), "each text once");
            // and the answer is in the caller's order
            for (t, v) in given.iter().zip(&got) {
                let one = e
                    .embed_docs(std::slice::from_ref(t), &gate())
                    .await
                    .unwrap();
                assert_eq!(&one[0], v, "{t}");
            }
            e.close().await;
        })
    })
    .unwrap();
}

/// Pattern C. The engine takes more texts a request than the built-in model: a pass of the chain costs a store read
/// and a write whatever its size, so eight keys a pass left the GPU idle between requests (the first real run).
#[test]
fn the_engine_takes_a_wide_batch() {
    saman::entry(|b| {
        let rig = Rig::new(b, &[]);
        let batch = muninn::search::DocEmbedder::max_batch(&rig.engine());
        assert_eq!(batch, muninn::search::engine::ENGINE_BATCH);
        assert!(batch >= 32, "{batch}");
    })
    .unwrap();
}

/// The args of the start that ran the server (the mock logs `{"start": ARGS}` only for a server, not for `--list-devices`).
/// The text engine's spec on RIG, with no look at the machine's GPU.
fn text_spec(r: &Rig, device: &str) -> EngineSpec {
    let mut s = muninn::search::text_engine::spec(
        r.exe.clone(),
        r.dir.path().join("text.gguf"),
        device.to_string(),
        muninn::search::engine_limits::Limits::default(),
        None,
        Default::default(),
    );
    s.hold = None;
    s.free = None;
    s
}

#[test]
fn the_text_engine_starts_on_demand_without_a_prompt_cache_and_ends_after_five_idle_minutes() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = rig_with_devices(b, ROCM_ONE);
            let e = LocalEngine::new(text_spec(&r, "ROCm0"));
            assert!(r.starts(b).is_empty(), "nothing runs before a question");

            let port = e.port().await.unwrap();
            let starts = r.starts(b);
            assert_eq!(starts.len(), 1, "{starts:?}");
            assert_eq!(flag_after(&starts[0], "--cache-ram").as_deref(), Some("0"));
            assert!(!starts[0].iter().any(|a| a == "--embedding"), "{starts:?}");
            let body = serde_json::json!({"input_prefix": "fn f(", "input_suffix": ""});
            let answer = muninn::infill::post(port, "/infill", &body).await.unwrap();
            assert_eq!(answer["content"], "x");
            let pid = e.pid().expect("running");

            // a question before the end of its time keeps it
            clock::advance(IDLE - Duration::from_secs(1)).await;
            assert_eq!(e.port().await.unwrap(), port);
            clock::advance(IDLE - Duration::from_secs(1)).await;
            assert!(alive(pid), "not before its idle time");
            clock::advance(Duration::from_secs(1)).await;
            skuld::wait_until("the text engine exits after its idle time", 30, || {
                (!alive(pid)).then_some(())
            });
            assert_eq!(e.pid(), None);
            assert_eq!(r.starts(b).len(), 1);
        })
    })
    .unwrap();
}

#[test]
fn the_text_engine_gives_its_memory_to_the_vectors_engine_and_to_the_reranker() {
    use hrafn::rerank::Reranker;
    use muninn::search::engine::{RerankEngine, RerankSpec};
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = rig_with_devices(b, ROCM_ONE);
            let text = std::sync::Arc::new(LocalEngine::new(text_spec(&r, "ROCm0")));
            let slot: muninn::search::text_engine::TextSlot = Default::default();
            *saman::lock(&slot) = Some(("one".into(), text.clone()));
            let room = muninn::search::text_engine::make_room(&slot);
            // the device has no room while the text engine lives
            let held = text.clone();
            let free: muninn::search::engine_hold::FreeFn =
                std::sync::Arc::new(move |_: &saman::Blocking, _: &str| {
                    Some(if held.pid().is_some() { 50 } else { 22212 })
                });

            text.port().await.unwrap();
            assert!(text.pid().is_some());
            let mut spec = r.spec();
            spec.device = Some("ROCm0".into());
            spec.make_room = Some(room.clone());
            spec.free = Some(free.clone());
            let vectors = LocalEngine::new(spec);
            vectors.embed_docs(&texts(&["a"]), &gate()).await.unwrap();
            assert_eq!(text.pid(), None, "the search has priority");
            assert!(vectors.pid().is_some());
            vectors.close().await;

            text.port().await.unwrap();
            assert!(text.pid().is_some());
            let owners = saman::tree::Tree::strict("room-test", saman::tree::Mode::Together);
            let lane = RerankEngine::new(RerankSpec {
                exe: r.exe.clone(),
                gguf: r.dir.path().join("reranker.gguf"),
                device: Some("ROCm0".into()),
                limits: muninn::search::engine_limits::Limits::default(),
                systemd: None,
                owners: owners.clone(),
                make_room: Some(room),
                free: Some(free),
                devices: Default::default(),
            });
            let docs = vec!["one".to_string(), "two".to_string()];
            lane.gated(gate()).score("one", &docs).await.unwrap();
            assert_eq!(text.pid(), None, "the reranker too");
            lane.close().await;
            owners.stop(&saman::Cancel::new()).await;
            text.close().await;
        })
    })
    .unwrap();
}

fn flag_after(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1).cloned())
}

const ROCM_ONE: &str = "  ROCm0: AMD Radeon RX 7900 XTX (24560 MiB, 22212 MiB free)\n";

/// The rig with a device list the mock prints for `--list-devices`.
fn rig_with_devices(b: &saman::Blocking, text: &str) -> Rig {
    let r = Rig::new(b, &["--devices", "{dir}/devices.txt"]);
    eitri::fs::write(b, r.dir.path().join("devices.txt"), text).unwrap();
    r
}

#[test]
fn the_engine_is_pinned_to_its_device_with_no_split() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = rig_with_devices(b, ROCM_ONE);
            let mut spec = r.spec();
            spec.device = Some("ROCm0".into());
            let e = LocalEngine::new(spec);
            e.embed_docs(&texts(&["a"]), &gate()).await.unwrap();
            let starts = r.starts(b);
            assert_eq!(
                starts.len(),
                1,
                "the device list is asked, not started: {starts:?}"
            );
            let args = &starts[0];
            assert_eq!(flag_after(args, "--device").as_deref(), Some("ROCm0"));
            assert_eq!(flag_after(args, "--split-mode").as_deref(), Some("none"));
            assert_eq!(
                flag_after(args, "-ngl").as_deref(),
                Some("999"),
                "every layer on the GPU"
            );
            // all layers on the GPU: the CPU only launches kernels, so two threads and no spin-wait (an idle
            // engine used 24 to 28 % of a core with llama.cpp's pool of one thread per core)
            assert_eq!(flag_after(args, "-t").as_deref(), Some("2"));
            assert_eq!(flag_after(args, "--poll").as_deref(), Some("0"));
            e.close().await;
        })
    })
    .unwrap();
}

/// The engine's CPU pool follows where its layers are: all on the GPU, two threads and no spin; some or none there, the
/// pool llama.cpp sizes (the layers computed on the CPU need it); the user's own thread limit always holds.
#[test]
fn the_cpu_pool_shrinks_only_when_every_layer_is_on_the_gpu() {
    use muninn::search::engine::{ALL_LAYERS, pool_args};
    let args = |ngl, t| -> Vec<String> {
        pool_args(ngl, t)
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    };
    assert_eq!(args(ALL_LAYERS, None), ["-t", "2", "--poll", "0"]);
    assert_eq!(args(ALL_LAYERS, Some("6")), ["-t", "6", "--poll", "0"]);
    assert!(
        args(20, None).is_empty(),
        "a partial offload keeps the CPU pool"
    );
    assert_eq!(args(20, Some("6")), ["-t", "6"]);
    assert!(args(0, None).is_empty(), "no layer on the GPU");
}

#[test]
fn a_cpu_engine_says_so_in_its_args() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = Rig::new(b, &[]);
            let mut spec = r.spec();
            spec.device = Some("none".into());
            let e = LocalEngine::new(spec);
            e.embed_docs(&texts(&["a"]), &gate()).await.unwrap();
            let args = &r.starts(b)[0];
            assert_eq!(flag_after(args, "--device").as_deref(), Some("none"));
            assert_eq!(flag_after(args, "-ngl").as_deref(), Some("0"));
            assert_eq!(
                flag_after(args, "--poll"),
                None,
                "a CPU engine keeps llama.cpp's pool"
            );
            e.close().await;
        })
    })
    .unwrap();
}

#[test]
fn the_cpu_limit_sets_the_engines_threads() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = Rig::new(b, &[]);
            let mut spec = r.spec();
            spec.limits.cpu_percent = Some(1);
            let e = LocalEngine::new(spec);
            e.embed_docs(&texts(&["a"]), &gate()).await.unwrap();
            assert_eq!(
                flag_after(&r.starts(b)[0], "-t").as_deref(),
                Some("1"),
                "1 percent is one thread"
            );
            e.close().await;
        })
    })
    .unwrap();
}

#[test]
fn a_start_over_the_video_memory_limit_is_refused_and_not_started() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = rig_with_devices(b, ROCM_ONE);
            let mut spec = r.spec();
            spec.device = Some("ROCm0".into());
            spec.limits.vram_mib = Some(100);
            let e = LocalEngine::new(spec);
            let err = e.embed_docs(&texts(&["a"]), &gate()).await.unwrap_err();
            assert!(err.0.contains("search.vram-limit"), "{}", err.0);
            assert!(r.starts(b).is_empty(), "never started over the ceiling");
            assert_eq!(e.pid(), None);
        })
    })
    .unwrap();
}

#[test]
fn a_start_without_the_free_video_memory_is_refused_with_the_numbers() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = rig_with_devices(
                b,
                "  ROCm0: AMD Radeon RX 7900 XTX (24560 MiB, 50 MiB free)\n",
            );
            let mut spec = r.spec();
            spec.device = Some("ROCm0".into());
            let e = LocalEngine::new(spec);
            let err = e.embed_docs(&texts(&["a"]), &gate()).await.unwrap_err();
            assert!(err.0.contains("50 MiB free"), "{}", err.0);
            assert!(r.starts(b).is_empty());
        })
    })
    .unwrap();
}

/// A pool member that records what it was given and fails when told to.
struct Fake {
    got: Mutex<Vec<String>>,
    fail: std::sync::atomic::AtomicBool,
    /// Its failure is a text over the model's tokens (the text's fault, not the engine's).
    too_long: std::sync::atomic::AtomicBool,
}

impl Fake {
    fn new(fail: bool) -> std::sync::Arc<Fake> {
        std::sync::Arc::new(Fake {
            got: Mutex::new(Vec::new()),
            fail: fail.into(),
            too_long: false.into(),
        })
    }

    fn count(&self) -> usize {
        saman::lock(&self.got).len()
    }
}

impl muninn::search::engine_pool::Lane for Fake {
    fn embed<'a>(
        &'a self,
        t: &'a [String],
        _gate: &'a Gate,
    ) -> urdr::graph::search::BoxFuture<'a, Result<Vec<Vec<f32>>, urdr::graph::search::EmbedError>>
    {
        Box::pin(async move {
            if self.too_long.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(urdr::graph::search::EmbedError(format!(
                    "{}: a text of 9000 tokens",
                    muninn::search::engine::TOO_LONG
                )));
            }
            if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(urdr::graph::search::EmbedError("this engine died".into()));
            }
            saman::lock(&self.got).extend(t.iter().cloned());
            // the vector says which text it is: the order of the answer is checkable
            Ok(t.iter()
                .map(|x| vec![x[1..].parse::<f32>().unwrap()])
                .collect())
        })
    }

    fn query<'a>(
        &'a self,
        _: &'a str,
        _: Option<&'a str>,
    ) -> urdr::graph::search::BoxFuture<'a, Result<Vec<f32>, urdr::graph::search::EmbedError>> {
        Box::pin(async { Ok(vec![0.0]) })
    }
}

fn pool_of(
    b: &saman::Blocking,
    lanes: &[(&str, &std::sync::Arc<Fake>, f64)],
) -> muninn::search::engine_pool::EnginePool {
    let identity = Rig::new(b, &[]).engine().identity();
    muninn::search::engine_pool::EnginePool::new(
        lanes
            .iter()
            .map(|(id, f, rate)| {
                (
                    id.to_string(),
                    {
                        let own: std::sync::Arc<Fake> = std::sync::Arc::clone(*f);
                        let lane: std::sync::Arc<dyn muninn::search::engine_pool::Lane> = own;
                        lane
                    },
                    *rate,
                )
            })
            .collect(),
        identity,
        None,
    )
}

fn numbered(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("t{i}")).collect()
}

fn in_order(v: &[Vec<f32>]) -> bool {
    v.iter().enumerate().all(|(i, x)| x[0] == i as f32)
}

#[test]
fn weighted_splits_sum_to_the_whole_and_follow_the_weights() {
    use muninn::search::engine_pool::split_weighted;
    assert_eq!(split_weighted(8, &[3.0, 1.0]), [6, 2]);
    assert_eq!(
        split_weighted(10, &[1.0, 1.0, 1.0]),
        [4, 3, 3],
        "the remainder goes to the first of equals"
    );
    assert_eq!(split_weighted(5, &[1.0]), [5]);
    assert_eq!(split_weighted(0, &[2.0, 1.0]), [0, 0]);
    assert_eq!(
        split_weighted(7, &[0.0, 0.0]),
        [4, 3],
        "no rates: an even split"
    );
    let eight = split_weighted(64, &[8.0, 7.0, 6.0, 5.0, 4.0, 3.0, 2.0, 1.0]);
    assert_eq!(eight.iter().sum::<usize>(), 64);
    assert!(eight.windows(2).all(|w| w[0] >= w[1]), "{eight:?}");
}

#[test]
fn a_pool_gives_each_engine_batches_by_its_rate_and_keeps_the_order() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let (fast, slow) = (Fake::new(false), Fake::new(false));
            let p = pool_of(b, &[("CUDA0", &fast, 3.0), ("CUDA1", &slow, 1.0)]);
            let v = p.embed_docs(&numbered(8), &gate()).await.unwrap();
            assert!(in_order(&v), "{v:?}");
            assert_eq!((fast.count(), slow.count()), (6, 2));
        })
    })
    .unwrap();
}

#[test]
fn eight_engines_share_a_batch_by_their_rates() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let fakes: Vec<_> = (0..8).map(|_| Fake::new(false)).collect();
            let ids: Vec<String> = (0..8).map(|i| format!("CUDA{i}")).collect();
            let lanes: Vec<(&str, &std::sync::Arc<Fake>, f64)> = fakes
                .iter()
                .zip(&ids)
                .enumerate()
                .map(|(i, (f, id))| (id.as_str(), f, (8 - i) as f64))
                .collect();
            let p = pool_of(b, &lanes);
            let v = p.embed_docs(&numbered(72), &gate()).await.unwrap();
            assert!(in_order(&v));
            let counts: Vec<usize> = fakes.iter().map(|f| f.count()).collect();
            assert_eq!(counts, [16, 14, 12, 10, 8, 6, 4, 2]);
        })
    })
    .unwrap();
}

#[test]
fn a_dead_engines_batch_moves_to_the_others() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let (dead, live) = (Fake::new(true), Fake::new(false));
            let p = pool_of(b, &[("ROCm0", &dead, 5.0), ("ROCm1", &live, 5.0)]);
            let v = p.embed_docs(&numbered(10), &gate()).await.unwrap();
            assert!(in_order(&v), "every text has its own vector");
            assert_eq!((dead.count(), live.count()), (0, 10));
            // the dead one gets nothing the next time
            saman::lock(&live.got).clear();
            dead.fail.store(false, std::sync::atomic::Ordering::SeqCst);
            let v = p.embed_docs(&numbered(4), &gate()).await.unwrap();
            assert!(in_order(&v));
            assert_eq!((dead.count(), live.count()), (0, 4));
        })
    })
    .unwrap();
}

#[test]
fn the_only_engine_failing_is_an_error_not_a_silent_loss() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let a = Fake::new(true);
            let p = pool_of(b, &[("CUDA0", &a, 1.0)]);
            let err = p.embed_docs(&numbered(3), &gate()).await.unwrap_err();
            assert!(err.0.contains("died"), "{}", err.0);
            let (x, y) = (Fake::new(true), Fake::new(true));
            let p = pool_of(b, &[("A", &x, 1.0), ("B", &y, 1.0)]);
            assert!(
                p.embed_docs(&numbered(3), &gate()).await.is_err(),
                "all dead is an error"
            );
        })
    })
    .unwrap();
}

// The hold (the manager's ruling): another program using the device, or its free video memory under the engine's need,
// pauses the engine after the batch it is on; `search status` says why; it goes on when both clear.

/// Five texts of different lengths: more than one batch under the budget.
fn several() -> Vec<String> {
    texts(&[
        &"a".repeat(40),
        "bbbbb",
        &"c".repeat(30),
        &"d".repeat(10),
        &"e".repeat(20),
    ])
}

#[test]
fn a_game_on_the_device_pauses_the_engine_after_its_batch_and_says_why() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = rig_with_devices(b, ROCM_ONE);
            let game = Arc::new(AtomicBool::new(true));
            let looks = Arc::new(AtomicUsize::new(0));
            let mut spec = r.spec();
            spec.device = Some("ROCm0".into());
            let (g, l) = (game.clone(), looks.clone());
            // the first look is before the first batch: the game starts as that batch runs
            spec.hold = Some(Arc::new(move |_b, device, _own| {
                assert_eq!(device, "ROCm0", "the look is at the engine's own device");
                let first = l.fetch_add(1, Ordering::SeqCst) == 0;
                (!first && g.load(Ordering::SeqCst)).then(|| "game (pid 9) uses the GPU".to_owned())
            }));
            let e = Arc::new(LocalEngine::new(spec));
            assert_eq!(e.holding(), None);
            let run = saman::spawn("embed", {
                let e = e.clone();
                async move { e.embed_docs(&several(), &gate()).await }
            });
            let why =
                skuld::wait_until_async("the engine says it is held", 30, || async { e.holding() })
                    .await;
            assert!(why.contains("game (pid 9)"), "{why}");
            assert_eq!(
                r.embeds(b).len(),
                1,
                "it finished the batch it was on and no more"
            );
            assert!(!run.is_finished());
            game.store(false, Ordering::SeqCst);
            clock::advance(muninn::search::engine_hold::HOLD_POLL).await;
            let out = clock::real_timeout(Duration::from_secs(10), run)
                .await
                .expect("the hold ended with the game");
            assert_eq!(out.unwrap().unwrap().len(), 5, "every text got its vector");
            assert!(r.embeds(b).len() > 1);
            assert_eq!(e.holding(), None, "released once the game stopped");
            e.close().await;
        })
    })
    .unwrap();
}

#[test]
fn video_memory_taken_by_another_program_pauses_the_engine_until_it_is_back() {
    use std::sync::Arc;
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = rig_with_devices(b, ROCM_ONE);
            let mut spec = r.spec();
            spec.device = Some("ROCm0".into());
            let e = Arc::new(LocalEngine::new(spec));
            e.embed_docs(&texts(&["a"]), &gate()).await.unwrap();
            let devices = r.dir.path().join("devices.txt");
            eitri::fs::write_async(
                &devices,
                "  ROCm0: AMD Radeon RX 7900 XTX (24560 MiB, 50 MiB free)\n",
            )
            .await
            .unwrap();
            let before = r.embeds(b).len();
            let run = saman::spawn("embed", {
                let e = e.clone();
                async move { e.embed_docs(&several(), &gate()).await }
            });
            let why =
                skuld::wait_until_async("the engine says it is held", 30, || async { e.holding() })
                    .await;
            assert!(why.contains("50 MiB"), "{why}");
            assert_eq!(
                r.embeds(b).len(),
                before,
                "nothing was sent while it was short"
            );
            eitri::fs::write_async(&devices, ROCM_ONE).await.unwrap();
            clock::advance(muninn::search::engine_hold::HOLD_POLL).await;
            let out = clock::real_timeout(Duration::from_secs(10), run)
                .await
                .expect("the hold ended when the memory came back");
            assert_eq!(out.unwrap().unwrap().len(), 5);
            assert_eq!(e.holding(), None);
            e.close().await;
        })
    })
    .unwrap();
}

#[test]
fn a_held_engine_shows_as_held_with_its_reason_in_the_chain_status() {
    use muninn::search::DocEmbedder;
    use muninn::search::sources::{DocSource, Sends, Source, SourceChain};
    use std::sync::Arc;
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = rig_with_devices(b, ROCM_ONE);
            let mut spec = r.spec();
            spec.device = Some("ROCm0".into());
            spec.hold = Some(Arc::new(|_b, _, _| {
                Some("train.py (pid 4) uses the GPU".to_owned())
            }));
            let e = Arc::new(LocalEngine::new(spec));
            let fp = DocEmbedder::identity(&*e).unwrap().fp;
            let deny = norn::deny::SharedDeny::empty();
            let judged = deny.held().now();
            let chain = SourceChain::new(
                fp,
                vec![Arc::new(DocSource::new(e.clone())) as Arc<dyn Source>],
                Arc::new(Sends::new(deny, judged)),
            );
            let engine_entry =
                |c: &SourceChain| c.status().into_iter().find(|s| s.kind != "cache").unwrap();
            assert_eq!(engine_entry(&chain).state, "answering");
            let run = saman::spawn("embed", {
                let e = e.clone();
                async move { e.embed_docs(&several(), &gate()).await }
            });
            skuld::wait_until_async("held", 30, || async { e.holding() }).await;
            let entry = engine_entry(&chain);
            assert_eq!(entry.state, "held");
            assert!(entry.why.unwrap().contains("train.py (pid 4)"));
            drop(run); // a saman task is cancelled when dropped
            e.close().await;
        })
    })
    .unwrap();
}

/// The engine's own memory is not "taken": a card with little memory left from the start (a compositor, the engine) is
/// not held while nothing changes (a 6 GB laptop card held its own indexing for ever before this).
#[test]
fn little_free_video_memory_that_never_changes_does_not_hold() {
    use std::sync::Arc;
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = rig_with_devices(b, "  ROCm0: AMD Radeon RTX (6144 MiB, 3500 MiB free)\n");
            let mut spec = r.spec();
            spec.device = Some("ROCm0".into());
            let e = Arc::new(LocalEngine::new(spec));
            let out = e.embed_docs(&several(), &gate()).await.unwrap();
            assert_eq!(out.len(), 5);
            assert!(r.embeds(b).len() > 1, "several batches ran");
            assert_eq!(e.holding(), None);
            e.close().await;
        })
    })
    .unwrap();
}

// One owner per engine (Hrafn batch 5): the engine's state is one value its task writes, every state has its exit, and
// a caller that gives up takes nothing of the engine's with it.

/// An engine whose self-check fails (the reference's vector as a sound engine gives it; a `--perturb` engine's is off).
async fn refused_engine(b: &saman::Blocking) -> (Rig, LocalEngine) {
    const TEXT: &str = "(defun drgnx-selfcheck () \"The engine's own check.\")";
    let sound = Rig::new(b, &[]);
    let first = sound.engine();
    let reference = first
        .embed_docs(&texts(&[TEXT]), &gate())
        .await
        .unwrap()
        .remove(0);
    first.close().await;
    let off = Rig::new(b, &["--perturb"]);
    let mut spec = off.spec();
    spec.selfcheck = Some(SelfCheck {
        text: TEXT.into(),
        vector: reference,
    });
    let e = LocalEngine::new(spec);
    (off, e)
}

/// Pattern B. F3a: a refusal says why and when it ends. The engine is not started again before its wait is over, and is
/// tried again after it (a refusal was for ever: one transient failure of the check kept the engine out until a
/// restart).
#[test]
fn f3a_a_refused_engine_is_tried_again_after_its_wait() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let (off, e) = refused_engine(b).await;
            assert!(e.embed_docs(&texts(&["a"]), &gate()).await.is_err());
            match e.state() {
                EngineState::Refused {
                    reason: Refusal::Cosine(c),
                    retry_at,
                } => {
                    assert!(c < muninn::search::engine::SELFCHECK_MIN, "{c}");
                    assert!(retry_at > clock::now(), "a wait with an end");
                }
                other => panic!("refused, with the cosine: {other:?}"),
            }
            assert_eq!(off.starts(b).len(), 1);
            assert!(e.embed_docs(&texts(&["b"]), &gate()).await.is_err());
            assert_eq!(off.starts(b).len(), 1, "not started again within its wait");
            clock::advance(REFUSED_RETRY).await;
            assert!(e.embed_docs(&texts(&["c"]), &gate()).await.is_err());
            assert_eq!(off.starts(b).len(), 2, "tried again once the wait is over");
            e.close().await;
        })
    })
    .unwrap();
}

/// Pattern C. F3c: a close while the engine starts (a model that loads slowly) ends the start at once: the process is
/// gone and the request waiting on it has its error, without waiting for the start's own limit.
#[test]
fn f3c_a_close_during_a_start_ends_it_at_once() {
    use std::sync::Arc;
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = Rig::new(b, &["--start-hold", "{dir}/go"]);
            let e = Arc::new(r.engine());
            let req = saman::spawn("embed", {
                let e = e.clone();
                async move { e.embed_docs(&texts(&["a"]), &gate()).await }
            });
            let pid = skuld::wait_until_async("the engine starts", 30, || async {
                match e.state() {
                    EngineState::Starting { pid: Some(p) } => Some(p),
                    _ => None,
                }
            })
            .await;
            clock::real_timeout(Duration::from_secs(10), e.close())
                .await
                .expect("a close never waits for the start");
            assert!(!alive(pid), "the starting process is gone");
            assert_eq!(e.state(), EngineState::Absent);
            let got = clock::real_timeout(Duration::from_secs(10), req)
                .await
                .expect("the request ends with the start");
            assert!(got.unwrap().is_err());
        })
    })
    .unwrap();
}

/// Pattern B. F3c: a question while the engine starts is bounded by its wait, as in every state: it answers with an
/// error, and the start goes on for the documents.
#[test]
fn f3c_a_question_during_a_start_answers_within_its_wait() {
    use std::sync::Arc;
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = Rig::new(b, &["--start-hold", "{dir}/go"]);
            let e = Arc::new(r.engine());
            let doc = saman::spawn("embed", {
                let e = e.clone();
                async move { e.embed_docs(&texts(&["a"]), &gate()).await }
            });
            skuld::wait_until("the engine starts", 30, || {
                (!r.starts(b).is_empty()).then_some(())
            });
            let q = clock::spawn("question", {
                let e = e.clone();
                async move { e.embed_query("a question", None).await }
            });
            clock::advance(muninn::search::engine::QUESTION_WAIT).await;
            let got = clock::real_timeout(Duration::from_secs(10), q)
                .await
                .expect("the question answers within its wait")
                .unwrap();
            assert!(got.is_err(), "no vector yet: {got:?}");
            eitri::fs::write_async(r.dir.path().join("go"), "")
                .await
                .unwrap();
            let v = clock::real_timeout(Duration::from_secs(30), doc)
                .await
                .expect("the start went on")
                .unwrap();
            assert_eq!(v.unwrap().len(), 1);
            e.close().await;
        })
    })
    .unwrap();
}

/// Pattern C. F3d: a document request on a held device whose caller gives up (a query's time limit) leaves no hold
/// behind: once the other program is gone, a question gets its vector (the hold stayed set for ever, and every question
/// after it had none).
#[test]
fn f3d_a_dropped_request_leaves_no_hold_behind() {
    use std::sync::Arc;
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = rig_with_devices(b, ROCM_ONE);
            let game = Arc::new(Mutex::new(Some("game (pid 9) uses the GPU".to_owned())));
            let mut spec = r.spec();
            spec.device = Some("ROCm0".into());
            let g = game.clone();
            spec.hold = Some(Arc::new(move |_b, _, _| saman::lock(&g).clone()));
            let e = LocalEngine::new(spec);
            let waited = clock::real_timeout(
                Duration::from_millis(300),
                e.embed_docs(&texts(&["doc"]), &gate()),
            )
            .await;
            assert!(waited.is_err(), "it waited on the held device");
            *saman::lock(&game) = None;
            let q = clock::real_timeout(Duration::from_secs(10), e.embed_query("a question", None))
                .await
                .expect("the question answers");
            assert!(q.is_ok(), "no hold left behind: {q:?}");
            assert_eq!(e.holding(), None);
            e.close().await;
        })
    })
    .unwrap();
}

/// Pattern C. F3e: an engine dropped while its process starts leaves no process behind.
#[test]
fn f3e_dropping_the_engine_during_its_start_kills_the_process() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = Rig::new(b, &["--start-hold", "{dir}/go"]);
            let e = r.engine();
            let one = texts(&["a"]);
            let doc_gate = gate();
            let pid = {
                let mut req = std::pin::pin!(e.embed_docs(&one, &doc_gate));
                let started = async {
                    loop {
                        if let EngineState::Starting { pid: Some(p) } = e.state() {
                            return p;
                        }
                        stund::real::sleep(Duration::from_millis(10)).await;
                    }
                };
                let mut started = std::pin::pin!(started);
                let found = clock::real_timeout(
                    Duration::from_secs(30),
                    std::future::poll_fn(|cx| {
                        // the request runs while the test looks: its start is what is waited for
                        if req.as_mut().poll(cx).is_ready() {
                            return std::task::Poll::Ready(None);
                        }
                        started.as_mut().poll(cx).map(Some)
                    }),
                )
                .await;
                found.ok().flatten().expect("the engine was starting")
            };
            drop(e);
            skuld::wait_until("the process is gone", 30, || (!alive(pid)).then_some(()));
        })
    })
    .unwrap();
}

/// Pattern B. F3b: a member that failed is left out for a while, then given batches again (a dead member was dead for
/// ever).
#[test]
fn f3b_a_failed_member_revives_after_its_wait() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let (dead, live) = (Fake::new(true), Fake::new(false));
            let p = pool_of(b, &[("ROCm0", &dead, 5.0), ("ROCm1", &live, 5.0)]);
            assert!(in_order(
                &p.embed_docs(&numbered(10), &gate()).await.unwrap()
            ));
            assert!(
                matches!(&p.members()[0], (id, MemberState::Down { .. }) if id == "ROCm0"),
                "{:?}",
                p.members()
            );
            dead.fail.store(false, std::sync::atomic::Ordering::SeqCst);
            clock::advance(DOWN_FOR).await;
            assert!(in_order(
                &p.embed_docs(&numbered(10), &gate()).await.unwrap()
            ));
            assert!(dead.count() > 0, "the member is back");
            assert_eq!(p.members()[0].1, MemberState::Live);
        })
    })
    .unwrap();
}

/// Pattern D. F4: a text over the model's tokens is no member's failure: the pool answers with it, and no member goes
/// down (one over-long chunk took the member, then the pool, out).
#[test]
fn f4_a_text_over_the_tokens_takes_no_member_down() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let (first, second) = (Fake::new(false), Fake::new(false));
            first
                .too_long
                .store(true, std::sync::atomic::Ordering::SeqCst);
            let p = pool_of(b, &[("CUDA0", &first, 1.0), ("CUDA1", &second, 1.0)]);
            let err = p.embed_docs(&numbered(4), &gate()).await.unwrap_err();
            assert!(muninn::search::engine::too_long(&err), "{}", err.0);
            assert!(
                p.members().iter().all(|(_, s)| *s == MemberState::Live),
                "{:?}",
                p.members()
            );
        })
    })
    .unwrap();
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(8))]

    /// Property (P) over the mock: documents, questions, a request given up midway, the idle time and a close, in any
    /// order. After each, the state says what the engine is (`Ready` with its pid after an answer, `Absent` after a
    /// close) and no waiting request is counted; at the end a close leaves it `Absent` and no process behind.
    #[test]
    fn the_engine_ends_absent_from_every_state(
        evs in proptest::collection::vec(0u8..5, 1..10)
    ) {
        saman::entry(|b| engine_events(b, evs)).unwrap();
    }
}

/// Pattern P. The property's seed of 2026-11-28 (`proptest-regressions/search_engine.txt`), replayed by name: one
/// document answered, then the close, leaves the engine absent and no process behind.
#[test]
fn one_document_then_a_close_ends_absent() {
    saman::entry(|b| engine_events(b, vec![0])).unwrap();
}

/// The engine property's run of EVS (see `the_engine_ends_absent_from_every_state`): 0 a document, 1 a question, 2 a
/// close, 3 the idle time, 4 a request given up midway.
fn engine_events(b: &saman::Blocking, evs: Vec<u8>) {
    {
        on_hub_runtime(async move {
            let r = Rig::new(b, &[]);
            let e = r.engine();
            let mut pids = Vec::new();
            for x in evs {
                match x {
                    0 => {
                        e.embed_docs(&texts(&["doc"]), &gate()).await.unwrap();
                        match e.state() {
                            EngineState::Ready { pid, .. } => pids.push(pid),
                            other => panic!("ready after an answer: {other:?}"),
                        }
                    }
                    1 => {
                        e.embed_query("a question", None).await.unwrap();
                    }
                    2 => {
                        e.close().await;
                        assert_eq!(e.state(), EngineState::Absent);
                    }
                    3 => {
                        clock::advance(IDLE).await;
                    }
                    _ => {
                        let given_up = clock::real_timeout(
                            Duration::from_millis(1),
                            e.embed_docs(&texts(&["dropped"]), &gate()),
                        )
                        .await;
                        if let Ok(v) = given_up {
                            v.unwrap();
                        }
                    }
                }
                assert_eq!(e.docs_waiting(), 0, "no waiting request left counted");
            }
            e.close().await;
            assert_eq!(e.state(), EngineState::Absent);
            for p in pids {
                skuld::wait_until("no process left", 30, || (!alive(p)).then_some(()));
            }
        });
    }
}

/// Pattern C. F7: the device's free memory is looked at for every document request that needs it, never taken from a
/// reading of the last seconds: two more requests look twice more.
#[test]
fn f7_every_document_request_looks_at_the_device() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = rig_with_devices(b, ROCM_ONE);
            let mut spec = r.spec();
            spec.device = Some("ROCm0".into());
            let e = LocalEngine::new(spec);
            e.embed_docs(&texts(&["a"]), &gate()).await.unwrap();
            let looks = r.lines(b, "list").len();
            e.embed_docs(&texts(&["b"]), &gate()).await.unwrap();
            e.embed_docs(&texts(&["c"]), &gate()).await.unwrap();
            assert_eq!(r.lines(b, "list").len(), looks + 2, "one look a request");
            e.close().await;
        })
    })
    .unwrap();
}

// The OOM of 2026-11-28: every request that read the device's free memory started its own `llama-server
// --list-devices` (about 118 MB each, up to 20 s), each probe's memory read as "another program took video memory", the
// engine stayed held and the requests probed again: 87 probes, about 10 GB, were alive when the kernel killed the
// session. The device's reading has one probe in flight, and the hub's own engines never count as another program.

/// Pattern C. N reads of one device's free memory at once start one probe, and each has its answer.
#[test]
fn n_concurrent_reads_of_a_device_start_at_most_one_probe() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    const N: usize = 8;
    on_hub_runtime(async {
        let devices = Arc::new(muninn::search::engine_hold::Devices::default());
        let probes = Arc::new(AtomicUsize::new(0));
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let wait = Arc::new(Mutex::new(wait));
        let readers: Vec<_> = (0..N)
            .map(|_| {
                let (probes, wait, devices) = (probes.clone(), wait.clone(), devices.clone());
                clock::spawn_untracked("test:read", async move {
                    devices
                        .reading("CUDA7", move |b| {
                            probes.fetch_add(1, Ordering::SeqCst);
                            // the probe runs until the test lets it end (a real one takes up to 20 s)
                            soft_recv(b, &wait);
                            Some(1234)
                        })
                        .await
                })
            })
            .collect();
        skuld::wait_until("every read is asked", 30, || {
            (probes.load(Ordering::SeqCst) == N || devices.readings_waiting("CUDA7") == N)
                .then_some(())
        });
        for _ in 0..N {
            go.send(()).unwrap();
        }
        for r in readers {
            assert_eq!(r.await.unwrap(), Some(1234), "each read has the answer");
        }
        assert_eq!(probes.load(Ordering::SeqCst), 1, "one probe for {N} reads");
    });
}

/// The next message on a test's channel.
fn soft_recv(b: &saman::Blocking, rx: &Mutex<std::sync::mpsc::Receiver<()>>) {
    saman::recv(b, &saman::lock(rx)).unwrap();
}

/// The device's free memory as a native read (`nvidia-smi`, sysfs) says it: RIG's running servers take [`OWN_MIB`]
/// each, another program FOREIGN MiB.
fn free_read(
    rig: &std::sync::Arc<Rig>,
    foreign: &std::sync::Arc<std::sync::atomic::AtomicU64>,
) -> muninn::search::engine_hold::FreeFn {
    let (rig, foreign) = (rig.clone(), foreign.clone());
    std::sync::Arc::new(move |b: &saman::Blocking, _: &str| {
        Some(
            22212
                - OWN_MIB * servers_of(b, &rig)
                - foreign.load(std::sync::atomic::Ordering::SeqCst),
        )
    })
}

/// Two engines of ours on one device, its free memory read as [`free_read`] says.
fn two_of_ours(
    r: &std::sync::Arc<Rig>,
    foreign: &std::sync::Arc<std::sync::atomic::AtomicU64>,
) -> (std::sync::Arc<LocalEngine>, std::sync::Arc<LocalEngine>) {
    // the hub's one `Devices` (`Search::devices`), which every engine of it shares: an engine counts the memory of the
    // others there as ours, never as another program's
    let devices = std::sync::Arc::new(muninn::search::engine_hold::Devices::default());
    let spec = || {
        let mut s = r.spec();
        s.devices = devices.clone();
        s.device = Some("ROCm0".into());
        s.keep_warm = KeepWarm::Always;
        s.free = Some(free_read(r, foreign));
        s
    };
    (
        std::sync::Arc::new(LocalEngine::new(spec())),
        std::sync::Arc::new(LocalEngine::new(spec())),
    )
}

/// The video memory the hub counts for engine E (its need at its context).
fn need_of(e: &LocalEngine) -> u64 {
    match e.state() {
        EngineState::Ready { ctx, .. } => muninn::search::engine_limits::vram_need_mib(0, ctx),
        other => panic!("ready: {other:?}"),
    }
}

/// Pattern C. A second engine of ours started on the device takes its memory, and the first engine's next request is
/// not held by it: the hub's own engines never read as another program.
#[test]
fn our_own_second_engine_does_not_hold_the_first() {
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = std::sync::Arc::new(rig_with_devices(b, ROCM_ONE));
            let foreign = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
            let (a, b) = two_of_ours(&r, &foreign);
            a.embed_docs(&texts(&["a"]), &gate()).await.unwrap();
            b.embed_docs(&texts(&["b"]), &gate()).await.unwrap();
            let got = clock::real_timeout(
                Duration::from_secs(10),
                a.embed_docs(&texts(&["c"]), &gate()),
            )
            .await;
            assert!(
                matches!(got, Ok(Ok(_))),
                "not held by our own engine: {:?}",
                a.holding()
            );
            assert_eq!(a.holding(), None);
            a.close().await;
            b.close().await;
        })
    })
    .unwrap();
}

/// The engine's own video memory, as the device's driver counts it: what one of RIG's servers holds.
const OWN_MIB: u64 = 1748;

/// RIG's servers that run now (not its `--list-devices` probes), from `/proc`.
fn servers_of(b: &saman::Blocking, rig: &Rig) -> u64 {
    let log = rig.log.display().to_string();
    let Ok(dir) = eitri::fs::read_dir(b, "/proc") else {
        return 0;
    };
    dir.filter_map(Result::ok)
        .filter_map(|d| eitri::fs::read(b, d.path().join("cmdline")).ok())
        .map(|c| String::from_utf8_lossy(&c).replace('\0', " "))
        .filter(|c| c.contains(&log) && !c.contains("--list-devices"))
        .count() as u64
}

/// The second clue of the OOM of 2026-11-28: "1750 MiB of video memory was taken since the engine started", and the
/// engine itself held 1748 MiB. The baseline predated the engine's own memory (kept across "the engine died in a
/// request; starting it again"), so the engine read itself as another program, the hold never ended and every query
/// probed again.
///
/// Pattern C. The device's free memory is what the driver says, our servers' memory taken out while they run: the
/// baseline is read at every start, after the engine loaded, so neither its next request nor a start after it died is
/// held by its own memory.
#[test]
fn an_engine_restart_never_leaves_the_device_held_by_its_own_memory() {
    use draugr::reap::Signaller;
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = std::sync::Arc::new(rig_with_devices(b, ROCM_ONE));
            let mut spec = r.spec();
            spec.device = Some("ROCm0".into());
            spec.free = Some(free_read(
                &r,
                &std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            ));
            let e = &LocalEngine::new(spec);
            e.embed_docs(&texts(&["a"]), &gate()).await.unwrap();
            let in_time = |what: &'static str| async move {
                let got = clock::real_timeout(
                    Duration::from_secs(10),
                    e.embed_docs(&texts(&[what]), &gate()),
                )
                .await;
                assert!(
                    matches!(got, Ok(Ok(_))),
                    "{what}: not held by its own memory: {:?}",
                    e.holding()
                );
            };
            in_time("b").await;
            let pid = e.pid().expect("running");
            draugr::reap::RealSignaller.kill(pid, 9).unwrap();
            skuld::wait_until("the engine died", 30, || (!alive(pid)).then_some(()));
            in_time("c").await;
            assert_eq!(r.starts(b).len(), 2, "started again after it died");
            assert_eq!(e.holding(), None);
            e.close().await;
        })
    })
    .unwrap();
}

/// Pattern B. Another program's video memory holds the engine, and the hold ends when it is given back, our second
/// engine still up on the device; the owner looks again at its own pace (a poll interval), not a request's.
#[test]
fn the_hold_ends_when_the_other_program_goes_with_our_second_engine_up() {
    use std::sync::atomic::{AtomicU64, Ordering};
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = std::sync::Arc::new(rig_with_devices(b, ROCM_ONE));
            let foreign = std::sync::Arc::new(AtomicU64::new(0));
            let (a, b) = two_of_ours(&r, &foreign);
            a.embed_docs(&texts(&["a"]), &gate()).await.unwrap();
            b.embed_docs(&texts(&["b"]), &gate()).await.unwrap();
            foreign.store(need_of(&a), Ordering::SeqCst);
            let run = saman::spawn("embed", {
                let a = a.clone();
                async move { a.embed_docs(&several(), &gate()).await }
            });
            let why =
                skuld::wait_until_async("the engine says it is held", 30, || async { a.holding() })
                    .await;
            assert!(why.contains("taken"), "{why}");
            foreign.store(0, Ordering::SeqCst);
            clock::advance(muninn::search::engine_hold::HOLD_POLL).await;
            let out = clock::real_timeout(Duration::from_secs(10), run)
                .await
                .expect("the hold ended with the other program");
            assert_eq!(out.unwrap().unwrap().len(), 5);
            assert_eq!(a.holding(), None);
            a.close().await;
            b.close().await;
        })
    })
    .unwrap();
}

/// A lane whose batch waits until it is let go. It says when its request was dropped.
struct Waits {
    entered: tokio::sync::Notify,
    go: tokio::sync::Semaphore,
    gone: std::sync::atomic::AtomicBool,
}

/// Sets its flag when the request that holds it ends.
struct Gone<'a>(&'a std::sync::atomic::AtomicBool);

impl Drop for Gone<'_> {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

impl muninn::search::engine_pool::Lane for Waits {
    fn embed<'a>(
        &'a self,
        t: &'a [String],
        _gate: &'a Gate,
    ) -> urdr::graph::search::BoxFuture<'a, Result<Vec<Vec<f32>>, urdr::graph::search::EmbedError>>
    {
        Box::pin(async move {
            let _gone = Gone(&self.gone);
            self.entered.notify_one();
            // never closed
            if let Ok(go) = self.go.acquire().await {
                go.forget();
            }
            Ok(vec![vec![0.0]; t.len()])
        })
    }

    fn query<'a>(
        &'a self,
        _: &'a str,
        _: Option<&'a str>,
    ) -> urdr::graph::search::BoxFuture<'a, Result<Vec<f32>, urdr::graph::search::EmbedError>> {
        Box::pin(async { Ok(vec![0.0]) })
    }
}

/// The caller of a batch ends (its project closed): each member's request ends with it, and none goes on to send its
/// texts.
#[test]
fn a_pool_batch_ends_with_its_caller() {
    use muninn::search::engine_pool::{EnginePool, Lane};
    use std::sync::Arc;
    saman::entry(|b| {
        on_hub_runtime(async {
            let lane = Arc::new(Waits {
                entered: tokio::sync::Notify::new(),
                go: tokio::sync::Semaphore::new(0),
                gone: false.into(),
            });
            let identity = Rig::new(b, &[]).engine().identity();
            let own: Arc<dyn Lane> = lane.clone();
            let pool = Arc::new(EnginePool::new(
                vec![("g".to_string(), own, 1.0)],
                identity,
                None,
            ));
            let p = pool.clone();
            let caller = clock::spawn("test:caller", async move {
                p.embed_docs(&texts(&["a chunk"]), &gate()).await
            });
            lane.entered.notified().await;
            annall::done(caller.stop().await, "test caller");
            assert!(
                lane.gone.load(std::sync::atomic::Ordering::SeqCst),
                "the member's request goes on without its caller"
            );
        })
    })
    .unwrap();
}

/// The list moves while the engine starts: the batch that waits for it is not sent, and neither is a text to count.
#[test]
fn a_request_that_waited_asks_before_it_sends() {
    use muninn::search::sources::Sends;
    use std::sync::Arc;
    saman::entry(|b| {
        on_hub_runtime(async {
            let rig = Rig::new(b, &[]);
            let e = rig.engine();
            let deny = SharedDeny::empty();
            let project = Gate::of_project(Arc::new(Sends::new(deny.clone(), deny.held().now())));
            let batch = texts(&["a secret chunk"]);
            let embed = e.embed_docs(&batch, &project);
            let count = e.count_tokens("a secret line", &project);
            // a list that says something else: one that says the same is no move
            let home = tempfile::tempdir().unwrap();
            let other = Arc::new(norn::deny::DenyList::load(b, home.path(), home.path()));
            tokio::pin!(embed, count);
            // both are asked for, and the engine has not started yet
            tokio::select! {
                biased;
                got = &mut embed => panic!("answered with no engine: {got:?}"),
                got = &mut count => panic!("counted with no engine: {got:?}"),
                () = async {} => {}
            }
            deny.set(other);
            let (embedded, counted) = tokio::join!(embed, count);
            assert!(embedded.is_err(), "{embedded:?}");
            assert!(counted.is_err(), "{counted:?}");
            assert_eq!(rig.arrivals(b), Vec::<Vec<String>>::new());
            e.close().await;
        })
    })
    .unwrap();
}

/// A pass that a hold ends is no failed pass with a time to wait: it runs again when the hold ends, by that event. The
/// two events: the project follows a list that moved, and, after the user's bypass, its next open.
#[test]
fn a_held_pass_runs_again_when_the_hold_ends() {
    use muninn::search::engine_pool::{EnginePool, Lane};
    use muninn::search::project::{Project, ProjectSpec};
    use std::sync::Arc;
    saman::entry(|b| {
        on_hub_runtime(async {
            // what ends the hold: the bypass, a list that is followed, a look that answers again
            for (bypassed, answers) in [(false, false), (true, false), (false, true)] {
                let rig = Rig::new(b, &[]);
                let engine = Arc::new(rig.engine());
                let identity = engine.identity();
                let lane: Arc<dyn Lane> = engine.clone();
                let pool = Arc::new(EnginePool::new(
                    vec![("mock".into(), lane, 1.0)],
                    identity,
                    None,
                ));
                let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
                let root = home.path().join("src/p");
                eitri::fs::create_dir_all_async(&root).await.unwrap();
                let git = |args: &[&str]| {
                    let st = stofn::proc::Command::new("git")
                        .arg("-C")
                        .arg(&root)
                        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                        .args(args)
                        .env("GIT_CONFIG_GLOBAL", "/dev/null")
                        .status(b)
                        .unwrap();
                    assert!(st.success(), "git {args:?}");
                };
                git(&["init", "-q", "-b", "main"]);
                let config = home.path().join(".config/drgnx");
                eitri::fs::create_dir_all_async(&config).await.unwrap();
                if bypassed {
                    let file = config.join(norn::deny::DENY_FILE);
                    eitri::fs::write_async(file, "{").await.unwrap();
                }
                let open = async |deny: SharedDeny| {
                    let p = Project::open(ProjectSpec {
                        door: Arc::new(norn::project::Door::in_dir(b, state.path())),
                        root: root.clone(),
                        caches: muninn::search::caches::Caches::new(state.path()),
                        state: state.path().to_path_buf(),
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
                    p.set_token_count(Some(pool.clone()));
                    Arc::new(p)
                };
                let deny = SharedDeny::load(b, home.path(), &config);
                if let Err(broken) = deny.held().search() {
                    assert!(deny.bypass(broken.mark()));
                }
                let mut p = open(deny.clone()).await;
                // over the limit in bytes, so it is counted
                let long: String = (0..200)
                    .map(|i| format!("line {i} says alpha beta gamma delta\n"))
                    .collect();
                eitri::fs::write_async(root.join("long.txt"), long)
                    .await
                    .unwrap();
                git(&["add", "-A"]);
                git(&["commit", "-q", "-m", "one long file"]);
                let first = deny.held().now();
                if !bypassed {
                    // another list, which allows the project: `SharedDeny::empty` denies every path
                    let other = tempfile::tempdir().unwrap();
                    let list = norn::deny::DenyList::load(b, other.path(), other.path());
                    deny.set(Arc::new(list));
                }
                let held = p.refresh_now().await;
                assert!(held.is_err(), "bypassed {bypassed}: {held:?}");
                assert_eq!(p.failed_pass().await.unwrap(), None, "bypassed {bypassed}");
                if bypassed {
                    p.close().await;
                    drop(p);
                    let file = config.join(norn::deny::DENY_FILE);
                    eitri::fs::remove_file_async(file).await.unwrap();
                    p = open(SharedDeny::load(b, home.path(), &config)).await;
                    p.start_driver();
                } else {
                    p.start_driver();
                    if answers {
                        // the same list is in force again, and the project followed no other
                        deny.set(first);
                        p.list_answers();
                    } else {
                        p.follow_list(deny.held().now());
                    }
                }
                let cut = async {
                    loop {
                        let n: i64 = p
                            .store()
                            .handle()
                            .read(|c| {
                                Ok(c.query_row("select count(*) from chunk", [], |r| r.get(0))?)
                            })
                            .await
                            .unwrap();
                        if n > 0 {
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                };
                stund::real::timeout(Duration::from_secs(20), cut)
                    .await
                    .unwrap_or_else(|_| panic!("bypassed {bypassed}: the pass never ran again"));
                p.close().await;
            }
        })
    })
    .unwrap();
}

/// A text that ends the engine is found by cutting its request, and recorded; the other texts get their vectors, the
/// engine stays up and a question is answered. (Each of those deaths counted as a crash, and the engine was down until
/// the hub restarted before the text was found.)
#[test]
fn a_text_that_crashes_the_engine_is_found_and_questions_keep_their_vectors() {
    use muninn::search::DocEmbedder;
    use muninn::search::sources::{DocSource, FillOutcome, Sends, Source, SourceChain};
    use std::sync::Arc;
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = Rig::new(b, &["--crash-on", "poison"]);
            let e = Arc::new(r.engine());
            let identity = DocEmbedder::identity(&*e).unwrap();
            let state = tempfile::tempdir().unwrap();
            let cache = muninn::search::caches::Caches::new(state.path())
                .get(&identity)
                .await
                .unwrap();
            let deny = SharedDeny::empty();
            let judged = deny.held().now();
            let mut chain = SourceChain::new(
                identity.fp,
                vec![Arc::new(DocSource::new(e.clone())) as Arc<dyn Source>],
                Arc::new(Sends::new(deny, judged)),
            );
            let items: Vec<_> = (0..8)
                .map(|n| {
                    let text = if n == 5 {
                        "a poison text".to_owned()
                    } else {
                        format!("text {n}")
                    };
                    (hrafn::KeyKind::Chunk, hrafn::chunk_key(&text), text)
                })
                .collect();
            let out = chain.fill(&cache, &items, clock::now()).await;
            assert!(
                matches!(out, FillOutcome::Filled { n: 7, .. }),
                "{out:?}: {:?}",
                chain.status()
            );
            let skipped = chain.take_skipped();
            assert_eq!(skipped.len(), 1, "{skipped:?}");
            assert_eq!(skipped[0].1, hrafn::chunk_key("a poison text"));
            let question = e.embed_query("a question", None).await;
            assert!(question.is_ok(), "{question:?}");
            e.close().await;
        })
    })
    .unwrap();
}

/// An engine that ends at everything still stops: after [`DEATHS_IN_A_ROW`] requests in a row that each ended it twice
/// it is down, and starts no more.
#[test]
fn an_engine_that_ends_at_every_request_stays_down_at_its_limit() {
    use muninn::search::engine::DEATHS_IN_A_ROW;
    use saman::supervise::{ChildState, DownReason, How};
    saman::entry(|b| {
        on_hub_runtime(async {
            let r = Rig::new(b, &["--crash-on", "a"]);
            let e = r.engine();
            for n in 0..DEATHS_IN_A_ROW {
                let err = e.embed_docs(&texts(&["a"]), &gate()).await.unwrap_err();
                assert!(err.0.contains("died twice"), "request {n}: {err:?}");
            }
            assert_eq!(
                e.child_state(),
                ChildState::Down {
                    reason: DownReason::Handled {
                        ends: u32::from(DEATHS_IN_A_ROW),
                        how: How::Died,
                    }
                }
            );
            let err = e.embed_docs(&texts(&["a"]), &gate()).await.unwrap_err();
            assert!(err.0.contains("no progress"), "{err:?}");
            assert_eq!(r.starts(b).len(), 2 * usize::from(DEATHS_IN_A_ROW));
            e.close().await;
        })
    })
    .unwrap();
}
