//! The local engine (MP-8): `llama-server` of a pinned llama.cpp release ([`super::engine_install`]), a process the hub
//! starts when a request needs it and ends after [`IDLE`] without one, like the built-in model's worker; with
//! `search.engine.keep-warm = "always"` ([`KeepWarm::Always`]) it stays up from its first request until the hub stops.
//!
//! - It is started through `draugr` in a process group of its own, with an allowlisted environment, as `llama-server -m
//!   GGUF --embedding --pooling last -c CTX -b CTX -ub UB -ngl 999 --host 127.0.0.1 --port 0 --no-webui`: a free port
//!   on the loopback, read from its log line, and the whole model on the GPU. CTX is the spec's `ctx` when the
//!   device's free memory and `search.vram-limit` allow it, so a longer request later goes to the running process (a
//!   start costs the process, the model and the self-check: 543 ms on an RX 7900 XTX, against 22 ms for one text's
//!   embed). Else it is the longest text of the request rounded up to 512, and a request that needs more starts it again
//!   with more. UB, the physical batch, is [`PHYSICAL_BATCH`] real tokens, at most CTX: a physical batch of the whole
//!   context made the first index 1.8 times slower (13.9 s against 7.6 s for 277 chunks on the RX 7900 XTX). A request
//!   longer than UB, or one long text, is split over physical batches by llama.cpp (last-token pooling allows it). The
//!   hub's requests hold up to [`DOC_REQUEST_TOKENS`] (one physical batch, a token counted per byte), so a question
//!   waits for at most about one physical batch, not four: on a slow GPU a request of the whole context can pass
//!   [`QUESTION_WAIT`]. A first index costs about the same either way (an RTX 2060 Max-Q: 22.7 s at 2,048 a request,
//!   23.5 s at 8,192; the RX 7900 XTX: 7.2 s against 6.2 s).
//! - **Questions first.** The engine answers one request at a time, as one busy GPU does. Document requests (an index,
//!   tier 2, the entity vectors' pass) take turns, one in flight per engine, and none is sent while a question's is: a
//!   question waits for at most the one document request in flight, never for a queue of them, and for its answer at
//!   most [`QUESTION_WAIT`] on the hub's clock; a question on a held device is not sent. Either way it is an error that
//!   says why, and the search answers with its other lists.
//! - It never truncates. A text's tokens are bounded by its bytes (a token is at least one byte) plus the special
//!   tokens; a text whose bound passes the fingerprint's `max_tokens` is counted by the engine (`/tokenize`), and one
//!   over the limit is an error back to the caller (the chunker splits long chunks): no embeddings request is sent.
//! - A request's texts are sent shortest first ([`by_length`]), in batches of at most `ubatch` tokens
//!   ([`Pacer::fixed`]); the vectors come back in the caller's order, L2-normalised.
//! - A process that dies inside a request is started again and the request sent again, once.
//! - After each start, the self-check: the reference text's vector must have a cosine of at least [`SELFCHECK_MIN`] to
//!   the stored F16 reference, or the engine is refused (its process ended) and embeds nothing more: a GGUF or a build
//!   whose vectors are off never writes a vector.
//! - Backend: the asset's own (Vulkan on Linux and Windows, Metal on macOS). With several Vulkan devices ggml takes its
//!   own default (the dedicated GPUs, else the first integrated one); a `GGML_VK_VISIBLE_DEVICES` of the user's is
//!   passed on.

use super::engine_limits::{self, Limits};
use super::sources::SourceKind;
use hrafn_embed::fingerprint::{FingerprintRecord, Identity};
use hrafn_embed::pace::{Pacer, by_length};
use serde_json::{Value, json};
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use urdr::graph::search::{BoxFuture, EmbedError, Embedder};

/// How long the engine runs without a request before it is ended.
pub const IDLE: Duration = Duration::from_secs(300);
/// The texts one request to the engine carries (see [`super::DocEmbedder::max_batch`]).
pub const ENGINE_BATCH: usize = 32;
/// The context is a multiple of this.
const CTX_STEP: u32 = 512;
/// The engine's physical batch (`-ub`), in real tokens (the module's doc).
pub const PHYSICAL_BATCH: u32 = 2048;
/// The tokens of one document request of the hub's (the spec's `ubatch`; the module's doc): one physical batch.
pub const DOC_REQUEST_TOKENS: u32 = PHYSICAL_BATCH;
/// The least cosine of the self-check's vector to its reference.
pub const SELFCHECK_MIN: f32 = 0.99;
/// The tokens a text gets beyond its own (the end-of-text token that last-token pooling reads, and one spare).
const SPECIAL_TOKENS: usize = 2;
/// How long a start may take, its model loaded (real time: it is the process's own work).
const START_WAIT: Duration = Duration::from_secs(120);
/// How often a start looks for the port line and the loaded model.
const START_POLL: Duration = Duration::from_millis(20);
/// How long a question's request may take, on the hub's clock, before the question is answered with an error (the
/// module's doc, "Questions first").
pub const QUESTION_WAIT: Duration = Duration::from_secs(1);
/// How long one request may take.
const REQUEST_WAIT: Duration = Duration::from_secs(600);
/// After a request broke off, how long the process has to be seen gone before the break counts as the engine's answer.
const REAP_WAIT: Duration = Duration::from_secs(2);
/// The hub's variables the engine gets: the loader's, and the GPU drivers' (Vulkan, Mesa, NVIDIA) and ggml's by prefix.
const ENV: &[&str] = &[
    "PATH",
    stig::HOME_VAR,
    stig::SYSTEM_RUNTIME_VAR,
    "LANG",
    "LC_ALL",
];
const ENV_PREFIXES: &[&str] = &[
    "VK_", "MESA_", "GGML_", "RADV_", "__NV_", "__GLX_", "CUDA_", "HIP_", "HSA_", "ROCR_", "ROCM_",
];

/// How long a refused engine waits before it is started again (its settings changing ends the wait at once).
pub const REFUSED_RETRY: Duration = Duration::from_secs(600);
/// The words an error over a text past the model's tokens starts with: the text is skipped, the engine is not down
/// ([`too_long`]).
pub const TOO_LONG: &str = "a text over the model's tokens";

/// Whether E says a text is over the model's tokens (a key to skip, not an engine to mark down).
pub fn too_long(e: &EmbedError) -> bool {
    e.0.starts_with(TOO_LONG)
}

/// The engine's state, one value its owner task writes ([`LocalEngine::state`]).
#[derive(Clone, Debug, PartialEq)]
pub enum EngineState {
    /// No process; the next request starts one.
    Absent,
    /// A process was spawned (its pid, once known) and its port and model are awaited.
    Starting { pid: Option<i32> },
    /// The process answers; its self-check runs.
    SelfChecking { pid: i32 },
    /// It embeds. HELD: why it waits (another program on its device), looked at when a document request needs it.
    Ready {
        pid: i32,
        port: u16,
        ctx: u32,
        held: Option<String>,
    },
    /// Its process is being ended.
    Draining,
    /// It may not run, and why, until RETRY_AT (the hub's clock) or its settings change.
    Refused {
        reason: Refusal,
        retry_at: tokio::time::Instant,
    },
}

/// Why the engine is refused.
#[derive(Clone, Debug, PartialEq)]
pub enum Refusal {
    /// Its self-check's vector is off (the cosine to the reference, under [`SELFCHECK_MIN`]).
    Cosine(f32),
    /// It did not start or did not answer its self-check.
    NoAnswer(String),
    /// Its executable or model is not there.
    NotInstalled(String),
    /// Its device has not the video memory its context needs, or the user's limit is under it.
    Device(String),
}

/// The text and the reference vector of the engine's self-check (`hrafn-embed/data/*.selfcheck.json`).
#[derive(Clone, Debug, serde::Deserialize)]
pub struct SelfCheck {
    pub text: String,
    pub vector: Vec<f32>,
}

/// Looks at a device (a llama.cpp device id) for another program using it, given our own engines' pids: the reason it is
/// held, or none ([`super::engine_hold::Probe::foreign`] on this machine, a test's stand-in in the tests).
pub type HoldFn = Arc<dyn Fn(&str, &[i32]) -> Option<String> + Send + Sync>;

/// What the engine runs.
pub struct EngineSpec {
    /// `llama-server`.
    pub exe: PathBuf,
    pub gguf: PathBuf,
    /// The fingerprint of its vectors.
    pub record: FingerprintRecord,
    /// The name it goes by in a chain's status.
    pub label: String,
    /// The largest context it is started with.
    pub ctx: u32,
    /// The tokens of one request (one batch of texts), a token counted per byte; the hub's is the whole context (the
    /// module's doc). Not the engine's physical batch, which is [`PHYSICAL_BATCH`].
    pub ubatch: u32,
    pub idle: Duration,
    /// None: no check (a test's engine).
    pub selfcheck: Option<SelfCheck>,
    /// The device it is pinned to (`--device X --split-mode none`), `none` for the CPU engine; none: ggml's own choice
    /// (a test's engine).
    pub device: Option<String>,
    /// The user's limits ([`super::engine_limits`]).
    pub limits: Limits,
    /// `systemd-run`, when the user's manager is there to hold the CPU and memory limits.
    pub systemd: Option<PathBuf>,
    /// The look for another program on the device (a game, a training job); none: not looked for.
    pub hold: Option<HoldFn>,
    /// Whether it stays up between requests (`search.engine.keep-warm`).
    pub keep_warm: KeepWarm,
}

/// `search.engine.keep-warm`: whether the engine stays up between requests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeepWarm {
    /// Up from its first request until the hub stops (a question's vector in milliseconds, not a start's half second;
    /// it holds its video memory: [`super::engine_limits::vram_need_mib`] of its context, about 1.9 GB for the 0.6B
    /// model at 8,192 tokens). The default: Task 33 measured a start at 543 ms
    /// (RX 7900 XTX) and 1.7 s (RTX 2060), past a fresh query's whole time limit.
    #[default]
    Always,
    /// Started when a request needs it and ended after [`EngineSpec::idle`] without one.
    OnDemand,
}

impl KeepWarm {
    /// The setting's value: `always` or `on-demand`.
    pub fn name(self) -> &'static str {
        match self {
            KeepWarm::Always => "always",
            KeepWarm::OnDemand => "on-demand",
        }
    }
}

/// A running engine.
struct Running {
    port: u16,
    pid: i32,
    ctx: u32,
    dead: Arc<AtomicBool>,
    /// Turns true once the process has exited and was reaped.
    reaped: tokio::sync::watch::Receiver<bool>,
}

#[derive(Default)]
struct State {
    running: Option<Running>,
    /// Why the engine is refused (its self-check failed): it embeds nothing more.
    refused: Option<String>,
    /// The last self-check's cosine.
    checked: Option<f32>,
}

/// What the idle timer and the requests share.
struct Shared {
    state: tokio::sync::Mutex<State>,
    pid: Mutex<Option<i32>>,
    last_use: Mutex<tokio::time::Instant>,
    busy: AtomicUsize,
    /// Why the engine waits now (a program uses the GPU, or its video memory is short); none while it works.
    held: Mutex<Option<String>>,
    /// The device's free video memory as last asked, and when.
    free_seen: Mutex<Option<(tokio::time::Instant, Option<u64>)>>,
    /// The device's free memory just after the engine started (with the engine's own memory taken), when known.
    free_baseline: Mutex<Option<u64>>,
    /// Held by the one document request in flight (the module's doc, "Questions first").
    doc_turn: tokio::sync::Mutex<()>,
    /// The questions being embedded now: no document request is sent while it is above 0.
    questions: tokio::sync::watch::Sender<usize>,
    /// The document requests waiting for their turn.
    docs_waiting: AtomicUsize,
}

/// A question being embedded: document requests wait until it ends.
struct Question<'a>(&'a Shared);

impl<'a> Question<'a> {
    fn new(s: &'a Shared) -> Question<'a> {
        s.questions.send_modify(|n| *n += 1);
        Question(s)
    }
}

impl Drop for Question<'_> {
    fn drop(&mut self) {
        self.0.questions.send_modify(|n| *n -= 1);
    }
}

impl Shared {
    fn touch(&self) {
        *saman::lock(&self.last_use) = crate::clock::now();
    }

    fn set_pid(&self, was: Option<i32>, now: Option<i32>) {
        let mut p = saman::lock(&self.pid);
        if was.is_none() || *p == was {
            *p = now;
        }
    }
}

/// A request in flight: it keeps the idle timer away, and its end counts as the engine's last use.
struct Busy<'a>(&'a Shared);

impl<'a> Busy<'a> {
    fn new(s: &'a Shared) -> Busy<'a> {
        s.busy.fetch_add(1, Ordering::SeqCst);
        Busy(s)
    }
}

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.touch();
        self.0.busy.fetch_sub(1, Ordering::SeqCst);
    }
}

/// How a request failed.
enum Fail {
    /// The connection broke or never came: the process may have died.
    Broke(String),
    /// The engine answered, with an error or with what is not vectors.
    Answered(String),
}

impl Fail {
    fn text(self) -> String {
        match self {
            Fail::Broke(s) | Fail::Answered(s) => s,
        }
    }
}

/// TOKENS rounded up to a multiple of 512, at most MAX.
fn round_ctx(tokens: usize, max: u32) -> u32 {
    let t = u32::try_from(tokens).unwrap_or(u32::MAX).max(1);
    t.div_ceil(CTX_STEP).saturating_mul(CTX_STEP).min(max)
}

fn normalise(mut v: Vec<f32>) -> Vec<f32> {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 0.0 {
        v.iter_mut().for_each(|x| *x /= n);
    }
    v
}

/// The cosine of A and B.
fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let (a, b) = (normalise(a.to_vec()), normalise(b.to_vec()));
    a.iter().zip(&b).map(|(x, y)| x * y).sum()
}

/// The port in llama-server's log: `… listening on http://127.0.0.1:PORT …`, or `… HTTP server is listening,
/// hostname: 127.0.0.1, port: PORT, …`.
fn port_in(log: &str) -> Option<u16> {
    log.lines().find_map(|l| {
        if let Some((_, rest)) = l.split_once("listening on http://") {
            let hostport = rest.split_whitespace().next()?;
            return hostport
                .trim_end_matches('/')
                .rsplit_once(':')?
                .1
                .parse()
                .ok();
        }
        let (_, rest) = l.split_once("HTTP server is listening")?;
        let (_, p) = rest.split_once("port: ")?;
        p.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
    })
}

/// One HTTP/1.1 request to the engine on PORT: its status and body; an error when the connection broke.
async fn http(
    port: u16,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Result<(u16, Vec<u8>), String> {
    let body = body.map(Value::to_string).unwrap_or_default();
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let asked = async {
        let mut s = TcpStream::connect(("127.0.0.1", port))
            .await
            .map_err(|e| format!("the engine does not answer: {e}"))?;
        s.write_all(head.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        s.write_all(body.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        let mut raw = Vec::new();
        s.read_to_end(&mut raw).await.map_err(|e| e.to_string())?;
        crate::embed::split_response(&raw)
    };
    crate::clock::timeout(REQUEST_WAIT, crate::clock::real(asked))
        .await
        .unwrap_or_else(|_| Err("the engine did not answer in time".into()))
}

/// The hub's handle on its llama.cpp engine (the module's doc).
pub struct LocalEngine {
    spec: EngineSpec,
    shared: Arc<Shared>,
    identity: Identity,
}

impl LocalEngine {
    pub fn new(spec: EngineSpec) -> LocalEngine {
        let identity = Identity::new(spec.record.clone(), spec.label.as_str());
        LocalEngine {
            spec,
            shared: Arc::new(Shared {
                state: tokio::sync::Mutex::new(State::default()),
                pid: Mutex::new(None),
                last_use: Mutex::new(crate::clock::now()),
                busy: AtomicUsize::new(0),
                held: Mutex::new(None),
                free_seen: Mutex::new(None),
                free_baseline: Mutex::new(None),
                doc_turn: tokio::sync::Mutex::new(()),
                questions: tokio::sync::watch::Sender::new(0),
                docs_waiting: AtomicUsize::new(0),
            }),
            identity,
        }
    }

    /// Why the engine waits now: another program uses the GPU, or the video memory is short. None while it works.
    pub fn holding(&self) -> Option<String> {
        saman::lock(&self.shared.held).clone()
    }

    fn set_held(&self, why: Option<String>) {
        *saman::lock(&self.shared.held) = why;
    }

    /// Why the device is held at this look: another program uses it, or its free video memory is under the engine's
    /// need at context CTX.
    async fn hold_reason(&self, ctx: u32) -> Option<String> {
        let device = self.spec.device.clone().filter(|d| d != "none")?;
        if let Some(look) = self.spec.hold.clone() {
            let own: Vec<i32> = self.pid().into_iter().collect();
            let d = device.clone();
            if let Ok(Some(why)) = crate::clock::blocking(move || look(&d, &own)).await {
                return Some(why);
            }
        }
        // before the engine runs, a start that does not fit is refused with the numbers (`start`); the signal is for the
        // memory another program takes while it runs
        self.pid()?;
        // the device list is a process of its own (it loads the backends): asked once in a poll interval
        let cached = *saman::lock(&self.shared.free_seen);
        let free = match cached {
            Some((at, free))
                if crate::clock::now().saturating_duration_since(at)
                    < super::engine_hold::HOLD_POLL =>
            {
                free
            }
            _ => {
                let free = self.device_free(&device).await;
                *saman::lock(&self.shared.free_seen) = Some((crate::clock::now(), free));
                free
            }
        };
        let need = engine_limits::vram_need_mib(self.gguf_bytes(), ctx);
        let baseline = *saman::lock(&self.shared.free_baseline);
        super::engine_hold::vram_taken(baseline, free, need)
    }

    /// Returns when nothing holds the device; while something does, says why in [`holding`](Self::holding) and looks
    /// again every [`HOLD_POLL`](super::engine_hold::HOLD_POLL) on the hub's clock.
    async fn wait_while_held(&self, ctx: u32) {
        loop {
            let why = self.hold_reason(ctx).await;
            let held = why.is_some();
            if held {
                tracing::info!(
                    "search: {} waits: {}",
                    self.spec.label,
                    why.as_deref().unwrap_or_default()
                );
            }
            self.set_held(why);
            if !held {
                return;
            }
            crate::clock::sleep(super::engine_hold::HOLD_POLL).await;
        }
    }

    /// The document requests that wait for their turn.
    pub fn docs_waiting(&self) -> usize {
        self.shared.docs_waiting.load(Ordering::SeqCst)
    }

    /// A document request's turn: the one in flight has ended and no question is being embedded. Held until the request
    /// is answered. A wait that is dropped (its caller gave up) is no longer counted.
    async fn doc_turn(&self) -> tokio::sync::MutexGuard<'_, ()> {
        /// One waiting request counted while it lives.
        struct Waiting<'a>(&'a AtomicUsize);
        impl Drop for Waiting<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let s = &self.shared;
        s.docs_waiting.fetch_add(1, Ordering::SeqCst);
        let waiting = Waiting(&s.docs_waiting);
        let turn = s.doc_turn.lock().await;
        let mut questions = s.questions.subscribe();
        // the sender lives in Shared, beside this receiver: the wait ends only by a count of 0
        crate::soft::done(
            questions.wait_for(|n| *n == 0).await.map(drop),
            "questions wait_for",
        );
        drop(waiting);
        turn
    }

    /// The engine's state now.
    pub fn state(&self) -> EngineState {
        EngineState::Absent
    }

    /// The running process's pid; none while none runs.
    pub fn pid(&self) -> Option<i32> {
        *saman::lock(&self.shared.pid)
    }

    /// The fingerprint of its vectors, which it knows without a start.
    pub fn identity(&self) -> Identity {
        self.identity.clone()
    }

    /// The process with a context of at least CTX: the running one, or a new one whose self-check passed.
    async fn ensure(&self, ctx: u32) -> Result<u16, EmbedError> {
        let mut st = self.shared.state.lock().await;
        if let Some(why) = &st.refused {
            return Err(EmbedError(why.clone()));
        }
        if st
            .running
            .as_ref()
            .is_some_and(|r| r.dead.load(Ordering::SeqCst) || r.ctx < ctx)
            && let Some(r) = st.running.take()
        {
            end(&self.shared, r).await;
        }
        if let Some(r) = &st.running {
            return Ok(r.port);
        }
        let r = self.start(ctx).await?;
        let port = r.port;
        self.shared.set_pid(None, Some(r.pid));
        st.running = Some(r);
        if let Some(check) = &self.spec.selfcheck {
            let refused = match self
                .post_embeddings(port, std::slice::from_ref(&check.text))
                .await
            {
                Ok(mut v) => {
                    let c = cosine(&v.remove(0), &check.vector);
                    st.checked = Some(c);
                    (c < SELFCHECK_MIN).then(|| {
                        format!(
                            "the engine's self-check: its vector has a cosine of {c:.4} to the reference, under \
                             {SELFCHECK_MIN}; the engine is not used"
                        )
                    })
                }
                Err(e) => Some(format!(
                    "the engine's self-check did not answer: {}",
                    e.text()
                )),
            };
            if let Some(why) = refused {
                tracing::warn!("search: {why}");
                st.refused = Some(why.clone());
                if let Some(r) = st.running.take() {
                    end(&self.shared, r).await;
                }
                return Err(EmbedError(why));
            }
        }
        Ok(port)
    }

    /// A new process with a context of at least NEED, its port read and its model loaded, and its idle timer started.
    /// It takes the spec's whole context when the device's free memory (and `search.vram-limit`) allow it, so a longer
    /// batch later is sent to it instead of costing a start; else NEED's.
    async fn start(&self, need: u32) -> Result<Running, EmbedError> {
        let s = &self.spec;
        // the video memory is checked before the start: the device's free memory against what the context needs
        let gpu = s.device.as_deref().filter(|d| *d != "none");
        let before = match gpu {
            Some(d) => self.device_free(d).await,
            None => None,
        };
        let full = s.ctx.max(need);
        let fits = |ctx: u32| {
            let mib = engine_limits::vram_need_mib(self.gguf_bytes(), ctx);
            engine_limits::vram_check(mib, before, s.limits.vram_mib)
        };
        let ctx = if gpu.is_none() || fits(full).is_ok() {
            full
        } else {
            fits(need).map_err(|e| EmbedError(e.to_string()))?;
            need
        };
        let ctx_arg = ctx.to_string();
        let ub_arg = PHYSICAL_BATCH.min(ctx).to_string();
        let ncpu = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
        let threads = s.limits.threads(ncpu).map(|t| t.to_string());
        let mut args: Vec<OsString> = [
            OsStr::new("-m"),
            s.gguf.as_os_str(),
            OsStr::new("--embedding"),
            OsStr::new("--pooling"),
            OsStr::new("last"),
            OsStr::new("-c"),
            OsStr::new(&ctx_arg),
            OsStr::new("-b"),
            OsStr::new(&ctx_arg),
            OsStr::new("-ub"),
            OsStr::new(&ub_arg),
            OsStr::new("--host"),
            OsStr::new("127.0.0.1"),
            OsStr::new("--port"),
            OsStr::new("0"),
            OsStr::new("--no-webui"),
        ]
        .iter()
        .map(|a| a.to_os_string())
        .collect();
        match s.device.as_deref() {
            Some("none") => args.extend(["--device", "none", "-ngl", "0"].map(OsString::from)),
            Some(d) => args
                .extend(["--device", d, "--split-mode", "none", "-ngl", "999"].map(OsString::from)),
            None => args.extend(["-ngl", "999"].map(OsString::from)),
        }
        if let Some(t) = &threads {
            args.extend(["-t", t.as_str()].map(OsString::from));
        }
        let (program, args, enforced) =
            engine_limits::wrap(&s.limits, ncpu, s.systemd.clone(), s.exe.clone(), args);
        for n in &enforced.notes {
            tracing::warn!("search: {n}");
        }
        let folder = s.exe.parent().map(PathBuf::from).unwrap_or_default();
        let spec = draugr::Spec {
            program,
            args,
            // the release's libraries sit beside its server, and its runtime archive's in a folder next to its own
            env: draugr::env::build(
                ENV,
                ENV_PREFIXES,
                &[(
                    "LD_LIBRARY_PATH",
                    super::engine_doctor::lib_path(&s.exe).as_os_str(),
                )],
            ),
            cwd: Some(folder),
            stdin_null: true,
            pass_fds: Vec::new(),
            new_session: false,
        };
        let mut child = draugr::spawn(spec)
            .await
            .map_err(|e| EmbedError(format!("the engine did not start: {e}")))?;
        let pid = child.id();
        let tail = child.stderr();
        let dead = Arc::new(AtomicBool::new(false));
        let (reaped_tx, reaped) = tokio::sync::watch::channel(false);
        let gone = dead.clone();
        // its exit marks it dead, so the next request starts another
        crate::clock::spawn("search:engine-exit", async move {
            let status = child.wait().await;
            gone.store(true, Ordering::SeqCst);
            tracing::debug!("search: the engine (pid {pid}) exited: {status:?}");
            crate::soft::done(reaped_tx.send(true), "reaped_tx send");
        });
        let r = Running {
            port: 0,
            pid,
            ctx,
            dead,
            reaped,
        };
        let waited = crate::clock::real(async {
            let begun = crate::clock::real_now();
            let mut tick = crate::clock::real_interval(START_POLL);
            let mut port = None;
            loop {
                tick.tick().await;
                if r.dead.load(Ordering::SeqCst) {
                    return Err(format!(
                        "the engine exited while it started: {}",
                        tail.get()
                    ));
                }
                if begun.elapsed() > START_WAIT {
                    return Err(format!(
                        "the engine did not start within {} s: {}",
                        START_WAIT.as_secs(),
                        tail.get()
                    ));
                }
                if port.is_none() {
                    port = port_in(&tail.get());
                }
                if let Some(p) = port
                    && matches!(http(p, "GET", "/health", None).await, Ok((200, _)))
                {
                    return Ok(p);
                }
            }
        })
        .await;
        let port = match waited {
            Ok(p) => p,
            Err(why) => {
                end(&self.shared, r).await;
                return Err(EmbedError(why));
            }
        };
        if let Some(d) = gpu {
            let after = self.device_free(d).await;
            if let Some(why) = engine_limits::vram_over(before, after, s.limits.vram_mib) {
                end(&self.shared, Running { port, ..r }).await;
                return Err(EmbedError(why));
            }
            // the free memory with this engine in it: what the hold measures another program's grab against
            *saman::lock(&self.shared.free_baseline) = after;
        }
        tracing::info!(
            "search: the engine started (pid {pid}, port {port}, context {ctx}, device {})",
            s.device.as_deref().unwrap_or("default")
        );
        self.shared.touch();
        if s.keep_warm == KeepWarm::OnDemand {
            self.idle_timer(pid);
        }
        Ok(Running { port, ..r })
    }

    /// The model's size in bytes (0 when the file is not there: a test's engine).
    fn gguf_bytes(&self) -> u64 {
        std::fs::metadata(&self.spec.gguf).map_or(0, |m| m.len())
    }

    /// DEVICE's free memory in MiB, as the engine lists it (`--list-devices`); none when it does not say.
    async fn device_free(&self, device: &str) -> Option<u64> {
        let exe = self.spec.exe.clone();
        let text = crate::clock::blocking(move || super::engine_doctor::list_devices(&exe))
            .await
            .ok()?;
        super::engine_pick::parse_devices(&text)
            .into_iter()
            .find(|d| d.id == device)
            .and_then(|d| d.free_mib)
    }

    /// Ends process PID once it has had no request for the spec's idle time, on the hub's clock.
    fn idle_timer(&self, pid: i32) {
        let (shared, idle) = (Arc::downgrade(&self.shared), self.spec.idle);
        crate::clock::spawn("search:engine-idle", async move {
            loop {
                let wait = {
                    let Some(s) = shared.upgrade() else { return };
                    if s.busy.load(Ordering::SeqCst) > 0 {
                        idle
                    } else {
                        let last = *saman::lock(&s.last_use);
                        (last + idle).saturating_duration_since(crate::clock::now())
                    }
                };
                if !wait.is_zero() {
                    crate::clock::sleep(wait).await;
                    continue;
                }
                let Some(s) = shared.upgrade() else { return };
                let mut st = s.state.lock().await;
                if !st.running.as_ref().is_some_and(|r| r.pid == pid) {
                    return; // another process, or none: its own timer runs
                }
                if let Some(r) = st.running.take() {
                    tracing::info!(
                        "search: the engine (pid {pid}) ends after {} s without a request",
                        idle.as_secs()
                    );
                    end(&s, r).await;
                }
                return;
            }
        });
    }

    /// The vectors of TEXTS from the engine on PORT, in one request, normalised.
    async fn post_embeddings(&self, port: u16, texts: &[String]) -> Result<Vec<Vec<f32>>, Fail> {
        let (status, body) = http(
            port,
            "POST",
            "/v1/embeddings",
            Some(&json!({"input": texts})),
        )
        .await
        .map_err(Fail::Broke)?;
        if status != 200 {
            return Err(Fail::Answered(format!(
                "the engine answered {status}: {}",
                String::from_utf8_lossy(&body)
                    .chars()
                    .take(200)
                    .collect::<String>()
            )));
        }
        #[derive(serde::Deserialize)]
        struct Row {
            index: usize,
            embedding: Vec<f32>,
        }
        #[derive(serde::Deserialize)]
        struct Answer {
            data: Vec<Row>,
        }
        let a: Answer = serde_json::from_slice(&body)
            .map_err(|e| Fail::Answered(format!("the engine answered what is not vectors: {e}")))?;
        if a.data.len() != texts.len() {
            return Err(Fail::Answered(format!(
                "the engine answered {} vectors for {} texts",
                a.data.len(),
                texts.len()
            )));
        }
        let mut out = vec![Vec::new(); texts.len()];
        for row in a.data {
            let slot = out.get_mut(row.index).ok_or_else(|| {
                Fail::Answered(format!(
                    "the engine answered a vector for text {}",
                    row.index
                ))
            })?;
            *slot = normalise(row.embedding);
        }
        Ok(out)
    }

    /// The tokens of TEXT as the engine on PORT counts them, with the special tokens.
    async fn count(&self, port: u16, text: &str) -> Result<usize, EmbedError> {
        let (status, body) = http(port, "POST", "/tokenize", Some(&json!({"content": text})))
            .await
            .map_err(EmbedError)?;
        let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        match (status, v["tokens"].as_array()) {
            (200, Some(t)) => Ok(t.len() + SPECIAL_TOKENS),
            _ => Err(EmbedError(format!(
                "the engine did not count a text's tokens (it answered {status})"
            ))),
        }
    }

    /// Whether the process on PORT is gone (reaped within [`REAP_WAIT`]), after a request to it broke off.
    async fn died(&self, port: u16) -> bool {
        let reaped = {
            let st = self.shared.state.lock().await;
            match &st.running {
                Some(r) if r.port == port => r.reaped.clone(),
                _ => return true,
            }
        };
        let mut reaped = reaped;
        crate::clock::timeout(
            REAP_WAIT,
            crate::clock::real(async move { reaped.wait_for(|d| *d).await.is_ok() }),
        )
        .await
        .unwrap_or(false)
    }

    /// One batch, its process started first: a process that dies inside it is started again and the batch sent again,
    /// once. With a BOUND (a question's), the request is answered within it on the hub's clock or is an error; a start
    /// is not bounded by it (a start has its own wait).
    async fn batch(
        &self,
        ctx: u32,
        texts: &[String],
        bound: Option<Duration>,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        for attempt in 0..2 {
            let port = self.ensure(ctx).await?;
            let answer = match bound {
                None => self.post_embeddings(port, texts).await,
                Some(d) => crate::clock::timeout(d, self.post_embeddings(port, texts))
                    .await
                    .map_err(|_| {
                        EmbedError(format!(
                            "{} did not answer the question within {} ms (busy with another request)",
                            self.spec.label,
                            d.as_millis()
                        ))
                    })?,
            };
            match answer {
                Ok(v) => return Ok(v),
                Err(Fail::Answered(e)) => return Err(EmbedError(e)),
                Err(Fail::Broke(e)) => {
                    if !self.died(port).await {
                        return Err(EmbedError(e));
                    }
                    if attempt == 0 {
                        tracing::warn!(
                            "search: the engine died in a request; starting it again: {e}"
                        );
                    }
                }
            }
        }
        Err(EmbedError("the engine died twice in one request".into()))
    }

    /// Vectors for TEXTS, in their order (the module's doc: never truncated, shortest first, one restart); each request
    /// in its turn, after the questions.
    pub async fn embed_docs(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.embed(texts, false).await
    }

    /// TEXTS' vectors; a QUESTION's request is sent at once, a document request in its turn ([`Self::doc_turn`]).
    async fn embed(&self, texts: &[String], question: bool) -> Result<Vec<Vec<f32>>, EmbedError> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let _question = question.then(|| Question::new(&self.shared));
        let _busy = Busy::new(&self.shared);
        let max = self.spec.record.max_tokens as usize;
        let fits = |n: usize| round_ctx(n, self.spec.ctx);
        let mut tokens: Vec<usize> = texts.iter().map(|t| t.len() + SPECIAL_TOKENS).collect();
        for i in 0..texts.len() {
            if tokens[i] <= max {
                continue;
            }
            let known = tokens.iter().copied().filter(|&n| n <= max).max();
            let port = self.ensure(fits(known.unwrap_or(1))).await?;
            tokens[i] = self.count(port, &texts[i]).await?;
            if tokens[i] > max {
                return Err(EmbedError(format!(
                    "a text of {} tokens is over the model's {max} tokens: the engine never cuts one (the chunker \
                     splits it)",
                    tokens[i]
                )));
            }
        }
        let ctx = fits(tokens.iter().copied().max().unwrap_or(1));
        let order = by_length(&tokens);
        let mut pacer = Pacer::fixed(self.spec.ubatch as usize);
        let mut out = vec![Vec::new(); texts.len()];
        let mut at = 0;
        while at < order.len() {
            let lengths: Vec<usize> = order[at..].iter().map(|&i| tokens[i]).collect();
            let ids = &order[at..at + pacer.take(&lengths)];
            let batch: Vec<String> = ids.iter().map(|&i| texts[i].clone()).collect();
            // a question never waits on a held device, nor longer than QUESTION_WAIT for its answer: the search goes on
            // with its other lists. It reads the hold the document requests look at, and never looks itself (a look on
            // NVIDIA is `nvidia-smi pmon`, a second's sample)
            let (turn, bound) = match question {
                true => {
                    if let Some(why) = self.holding() {
                        return Err(EmbedError(format!(
                            "{} waits, so the question has no vector: {why}",
                            self.spec.label
                        )));
                    }
                    (None, Some(QUESTION_WAIT))
                }
                false => {
                    self.wait_while_held(ctx).await;
                    (Some(self.doc_turn().await), None)
                }
            };
            let begun = crate::clock::real_now();
            for (&i, v) in ids.iter().zip(self.batch(ctx, &batch, bound).await?) {
                out[i] = v;
            }
            drop(turn);
            // the GPU busy cap: the engine rests so that busy over busy plus rest is the user's percent
            if let Some(cap) = self.spec.limits.gpu_busy {
                crate::clock::sleep(hrafn_embed::pace::rest_after(begun.elapsed(), cap)).await;
            }
            at += ids.len();
        }
        Ok(out)
    }

    /// The vector of query Q: with an INSTRUCTION, `Instruct: <instruction>\nQuery:<q>` (the Qwen3 embedding models'
    /// query form); documents go plain.
    pub async fn embed_query(
        &self,
        q: &str,
        instruction: Option<&str>,
    ) -> Result<Vec<f32>, EmbedError> {
        let text = match instruction {
            Some(i) => format!("Instruct: {i}\nQuery:{q}"),
            None => q.to_owned(),
        };
        let mut v = self.embed(&[text], true).await?;
        v.pop()
            .ok_or_else(|| EmbedError("the engine answered no vector".into()))
    }

    /// The self-check's cosine: the engine started (or running) and its check passed; an error says why it was refused.
    pub async fn selfcheck(&self) -> Result<f32, EmbedError> {
        let _busy = Busy::new(&self.shared);
        self.ensure(1).await?;
        let st = self.shared.state.lock().await;
        st.checked
            .ok_or_else(|| EmbedError("the engine has no self-check".into()))
    }

    /// Ends the process, if one runs.
    pub async fn close(&self) {
        let mut st = self.shared.state.lock().await;
        if let Some(r) = st.running.take() {
            end(&self.shared, r).await;
        }
    }
}

/// Ends R's process group and waits until it was reaped.
async fn end(shared: &Shared, mut r: Running) {
    // SAFETY: kill(2) on the engine's own process group (draugr made the engine the leader of a new one)
    unsafe { libc::kill(-r.pid, libc::SIGKILL) };
    crate::soft::done(
        crate::clock::real(r.reaped.wait_for(|done| *done)).await,
        "crate::clock::real",
    );
    shared.set_pid(Some(r.pid), None);
}

impl Drop for LocalEngine {
    fn drop(&mut self) {
        if let Some(pid) = self.pid() {
            // SAFETY: kill(2) on the engine's own process group; its exit task reaps it
            unsafe { libc::kill(-pid, libc::SIGKILL) };
        }
    }
}

impl super::DocEmbedder for LocalEngine {
    fn identity(&self) -> Option<Identity> {
        Some(self.identity.clone())
    }

    /// The engine knows its model from its table row: no start.
    fn probe(&self) -> BoxFuture<'_, Result<Identity, EmbedError>> {
        Box::pin(async move { Ok(self.identity.clone()) })
    }

    fn source_id(&self) -> String {
        "llama".into()
    }

    fn holding(&self) -> Option<String> {
        LocalEngine::holding(self)
    }

    fn source_kind(&self) -> SourceKind {
        SourceKind::LocalEngine
    }

    fn max_batch(&self) -> usize {
        ENGINE_BATCH
    }

    fn embed_docs<'a>(
        &'a self,
        texts: &'a [String],
        _overriding: bool,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(LocalEngine::embed_docs(self, texts))
    }
}

impl super::engine_pool::Lane for LocalEngine {
    fn holding(&self) -> Option<String> {
        LocalEngine::holding(self)
    }

    fn embed<'a>(
        &'a self,
        texts: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(LocalEngine::embed_docs(self, texts))
    }

    fn query<'a>(
        &'a self,
        q: &'a str,
        instruction: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Vec<f32>, EmbedError>> {
        Box::pin(LocalEngine::embed_query(self, q, instruction))
    }
}

impl Embedder for LocalEngine {
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(LocalEngine::embed_docs(self, texts))
    }

    /// The fingerprint's hex: the key of the entity vectors it makes.
    fn model(&self) -> String {
        self.identity.fp.hex()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_port_comes_from_either_log_line() {
        assert_eq!(
            port_in(
                "x\nmain: server is listening on http://127.0.0.1:41234 - starting the main loop\n"
            ),
            Some(41234)
        );
        assert_eq!(
            port_in(
                "main: HTTP server is listening, hostname: 127.0.0.1, port: 40001, http threads: 7\n"
            ),
            Some(40001)
        );
        assert_eq!(port_in("srv  load_model: loading model\n"), None);
    }

    #[test]
    fn the_context_is_the_longest_text_rounded_up_to_512() {
        assert_eq!(round_ctx(13, 8192), 512);
        assert_eq!(round_ctx(512, 8192), 512);
        assert_eq!(round_ctx(513, 8192), 1024);
        assert_eq!(round_ctx(9000, 8192), 8192);
    }
}
