//! The local engine (MP-8): `llama-server` of a pinned llama.cpp release ([`super::engine_install`]), a process the hub
//! starts when a request needs it and ends after [`IDLE`] without one, like the built-in model's worker; with
//! `search.engine.keep-warm = "always"` ([`KeepWarm::Always`]) it is started when the hub chooses it
//! ([`LocalEngine::warm`]) and stays up until the hub stops, except on battery ([`LocalEngine::rest`]).
//!
//! - **One owner.** Each engine is one task (its owner) that holds the process, the refusal, the queue and the hold;
//!   callers send it requests and read its state ([`EngineState`], written by the owner alone). A caller that gives up
//!   drops only its own answer: what the engine holds stays the owner's, so a hold, a start or a count is never left
//!   behind by a dropped request. A close ends a start in flight at once, and an engine dropped mid-start leaves no
//!   process: the process is killed when what holds it is dropped.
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
//!   tier 2, the entity vectors' pass) take turns in the owner's queue, one in flight, and none is sent while a
//!   question's is: a question is sent at once and waits for at most the one document request in flight. Its caller
//!   waits at most [`QUESTION_WAIT`] on the hub's clock in every state (a start, a self-check, a busy engine); a
//!   question on a held device is not sent. Either way it is an error that says why, and the search answers with its
//!   other lists.
//! - **The hold** ([`super::engine_hold`]): before each document batch the owner looks at the device; while it is held
//!   it says why and looks again after [`hold_wait`](super::engine_hold::hold_wait) (5 s, growing to 30 s while it stays held), in its own loop. The device's free
//!   memory is read by one probe at a time across the hub (concurrent readers share its answer, nothing is kept after
//!   it), without a GPU context where the machine allows it, and the hub's own engines never count as another program.
//! - It never truncates. A text's tokens are bounded by its bytes (a token is at least one byte) plus the special
//!   tokens; a text whose bound passes the fingerprint's `max_tokens` is counted by the engine (`/tokenize`), and one
//!   over the limit is an error that starts with [`TOO_LONG`] (the chunker splits long chunks; the source skips the
//!   key): no embeddings request is sent. The engine's own over-context answer is the same error.
//! - A request's texts are sent shortest first ([`by_length`]), in batches of at most `ubatch` tokens
//!   ([`Pacer::fixed`]); the vectors come back in the caller's order, L2-normalised.
//! - A process that dies inside a batch is started again and the batch sent again, once.
//! - After each start, the self-check: the reference text's vector must have a cosine of at least [`SELFCHECK_MIN`] to
//!   the stored F16 reference, or the engine is refused (its process ended) for [`REFUSED_RETRY`], and then tried
//!   again: a GGUF or a build whose vectors are off never writes a vector.
//! - Backend: the asset's own (Vulkan on Linux and Windows, Metal on macOS). With several Vulkan devices ggml takes its
//!   own default (the dedicated GPUs, else the first integrated one); a `GGML_VK_VISIBLE_DEVICES` of the user's is
//!   passed on.

use super::engine_hold;
use super::engine_limits::{self, Limits};
use super::send::{Gate, NotOfFiles};
use super::sources::SourceKind;
use hrafn_embed::fingerprint::{FingerprintRecord, Identity};
use hrafn_embed::pace::{Pacer, by_length};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, watch};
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
/// How long a question's caller waits, on the hub's clock, before the question is answered with an error (the
/// module's doc, "Questions first").
pub const QUESTION_WAIT: Duration = Duration::from_secs(1);
/// `-ngl` of an engine that holds the whole model on a GPU (more than any model's layers).
pub const ALL_LAYERS: u32 = 999;
/// The CPU threads a fully offloaded engine gets (`pool_args`).
const OFFLOAD_THREADS: &str = "2";

/// The requests in a row, with no answer between, that each end the engine twice, after which it stays down until the hub
/// restarts. A text that ends the engine is found by cutting its request: at most four such requests come before an
/// answer (both halves of a cut, and the halves' own), so this leaves room, and an engine that ends at everything stops.
pub const DEATHS_IN_A_ROW: u8 = 6;

/// The arguments for the engine's CPU thread pool, NGL layers on the GPU, THREADS the user's limit (`search.cpu-limit`).
/// llama.cpp starts one thread per core and each spin-waits between graph runs (`--poll`, 50 by default), so a server
/// that holds all its layers on the GPU kept a core hot for its main thread's launches and the others' spin: 24 to 28 % of
/// one CPU while the engine stood by (the user, 2026-12-12). With every layer on the GPU the CPU only launches kernels:
/// two threads feed it, and `--poll 0` makes a waiting thread sleep. A partial offload (or none) computes layers on the
/// CPU, so its pool stays as llama.cpp sizes it; the user's own thread limit always holds.
pub fn pool_args(ngl: u32, threads: Option<&str>) -> Vec<OsString> {
    let all_on_gpu = ngl >= ALL_LAYERS;
    let mut out = Vec::new();
    match threads {
        Some(t) => out.extend(["-t", t]),
        None if all_on_gpu => out.extend(["-t", OFFLOAD_THREADS]),
        None => {}
    }
    if all_on_gpu {
        out.extend(["--poll", "0"]);
    }
    out.into_iter().map(OsString::from).collect()
}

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
pub(super) const ENV_PREFIXES: &[&str] = &[
    "VK_", "MESA_", "GGML_", "RADV_", "__NV_", "__GLX_", "CUDA_", "HIP_", "HSA_", "ROCR_", "ROCM_",
];

/// How long the owner counts the requests of each caller before it says them in one line.
pub const REPORT_EVERY: Duration = Duration::from_secs(60);
/// The caller of a request whose task named none ([`as_caller`]).
pub const UNKNOWN_CALLER: &str = "unknown";

tokio::task_local! {
    /// Who asks: the name the engine counts each request under ([`as_caller`]).
    static CALLER: String;
}

/// Runs F as CALLER: each engine request F makes (an embed, a count) is counted under that name in the engine's
/// minute line ([`LocalEngine::callers_line`]). A task F starts has no caller of its own: it runs F's inner future under
/// [`as_caller`] again with [`caller_now`].
pub async fn as_caller<F: Future>(caller: impl Into<String>, f: F) -> F::Output {
    CALLER.scope(caller.into(), f).await
}

/// The caller of the task that asks now ([`UNKNOWN_CALLER`] when none was named).
pub fn caller_now() -> String {
    CALLER
        .try_with(String::clone)
        .unwrap_or_else(|_| UNKNOWN_CALLER.to_owned())
}

/// What each caller asked in a minute, as the line the engine logs: `CALLER requests R texts T`, the callers with the most
/// texts first. None when nobody asked.
pub fn callers_text(usage: &BTreeMap<String, (u64, u64)>) -> Option<String> {
    let mut rows: Vec<(&String, &(u64, u64))> = usage.iter().collect();
    rows.sort_by(|a, b| b.1.1.cmp(&a.1.1).then(a.0.cmp(b.0)));
    (!rows.is_empty()).then(|| {
        rows.iter()
            .map(|(who, (requests, texts))| format!("{who} requests {requests} texts {texts}"))
            .collect::<Vec<_>>()
            .join(", ")
    })
}

/// The lines of llama-server's stderr that say a warning or an error.
pub fn warning_lines(stderr: &str) -> Vec<String> {
    const WORDS: [&str; 6] = ["warn", "error", "fail", "fatal", "abort", "out of memory"];
    stderr
        .lines()
        .filter(|l| {
            let l = l.to_lowercase();
            WORDS.iter().any(|w| l.contains(w))
        })
        .map(str::to_owned)
        .collect()
}

/// How long a refused engine waits before it is started again (its settings changing makes a new engine at once).
pub const REFUSED_RETRY: Duration = Duration::from_secs(600);
/// The words an error over a text past the model's tokens starts with: the text is skipped, the engine is not down
/// ([`too_long`]).
pub const TOO_LONG: &str = "a text over the model's tokens";

/// Whether E says a text is over the model's tokens (a key to skip, not an engine to mark down).
pub fn too_long(e: &EmbedError) -> bool {
    e.0.starts_with(TOO_LONG)
}

/// llama-server's answers to a request over its context or its physical batch (`exceed_context_size_error`, and the
/// older "input is too large"): the texts' fault, not the engine's.
fn over_context(body: &str) -> bool {
    body.contains("exceed_context_size")
        || body.contains("exceeds the available context size")
        || body.contains("input is too large")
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
        retry_at: stund::Instant,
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
/// held, or none ([`super::engine_hold::Probe::foreign`] on this machine, a test's stand-in in the tests). It runs on a
/// blocking thread, whose token it gets.
pub type HoldFn = Arc<dyn Fn(&saman::Blocking, &str, &[i32]) -> Option<String> + Send + Sync>;

/// What an engine is for. Both are the same `llama-server`, started by the same owner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Serves {
    /// The vectors of the search.
    #[default]
    Vectors,
    /// The AI text at the cursor (`/infill`).
    Text,
}

impl Serves {
    /// The server's arguments for this use.
    pub(super) fn args(self) -> &'static [&'static str] {
        match self {
            Serves::Vectors => &["--embedding", "--pooling", "last"],
            // no prompt cache in main memory: without this the server takes several gigabytes of it
            Serves::Text => &["--cache-ram", "0"],
        }
    }
}

/// Ends an engine that gives its video memory to another one that is about to start.
pub type MakeRoom = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

/// What the engine runs.
pub struct EngineSpec {
    pub serves: Serves,
    /// Asked when the device has not the memory for the whole context at a start; none: nobody gives way to this one.
    pub make_room: Option<MakeRoom>,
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
    /// The read of the device's free video memory without a GPU context ([`engine_hold::free_native`] on this
    /// machine); none, or a read that cannot tell: the engine's own `--list-devices`.
    pub free: Option<engine_hold::FreeFn>,
    /// The hub's devices every engine shares: one read at a time, and our own engines' memory.
    pub devices: Arc<engine_hold::Devices>,
    /// Whether it stays up between requests (`search.engine.keep-warm`).
    pub keep_warm: KeepWarm,
}

/// `search.engine.keep-warm`: whether the engine stays up between requests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeepWarm {
    /// Started when the hub chooses it, before any request, and up until the hub stops (a question's vector in
    /// milliseconds, not a start's half second; it holds its video memory:
    /// [`super::engine_limits::vram_need_mib`] of its context, about 1.9 GB for the 0.6B model at 8,192 tokens). The
    /// default: Task 33 measured a start at 543 ms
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

/// A running engine's process: killed when this is dropped, unless [`end`] ended it.
struct Running {
    port: u16,
    pid: i32,
    ctx: u32,
    dead: Arc<AtomicBool>,
    /// Turns true once the process has exited and was reaped.
    reaped: watch::Receiver<bool>,
    /// The device's free memory just after the start with every engine of ours counted back in ([`free_of_ours`]):
    /// what the hold measures another program's grab against.
    baseline: Option<u64>,
    /// Its video memory counted as the hub's own while it lives.
    _ours: Option<engine_hold::Ours>,
    /// What it wrote to stderr (a tail): its warnings and errors go to the hub's log ([`Owner::report`]).
    stderr: draugr::StderrTail,
    armed: bool,
}

impl Drop for Running {
    fn drop(&mut self) {
        if self.armed {
            // SAFETY: kill(2) on the engine's own process group (draugr made it the leader of a new one); its exit task
            // reaps it
            unsafe { libc::kill(-self.pid, libc::SIGKILL) };
        }
    }
}

/// Ends R's process group and waits until it was reaped.
async fn end(mut r: Running) {
    // SAFETY: kill(2) on the engine's own process group (draugr made the engine the leader of a new one)
    unsafe { libc::kill(-r.pid, libc::SIGKILL) };
    r.armed = false;
    annall::done(
        crate::clock::real(r.reaped.wait_for(|done| *done)).await,
        "crate::clock::real",
    );
}

/// A refusal in force: why, in words and typed, and until when.
struct Refused {
    reason: Refusal,
    why: String,
    retry_at: stund::Instant,
}

/// What callers read, written by the owner alone.
#[derive(Clone, Debug, PartialEq)]
struct Seen {
    state: EngineState,
    /// Why the engine waits now (a program uses the GPU, or its video memory is short); none while it works.
    held: Option<String>,
    /// The engine's place under the supervisor ([`LocalEngine::child_state`]).
    child: saman::supervise::ChildState,
    /// It stays up between requests: kept warm, and not on battery ([`LocalEngine::rest`]).
    stay: bool,
}

/// What the engine's handle and its owner share: the owner writes both.
struct Shared {
    seen: watch::Sender<Seen>,
    /// The document requests waiting for their turn (the owner's queue, read by [`LocalEngine::docs_waiting`]).
    docs: Mutex<VecDeque<Job>>,
    /// The last minute's line of requests by caller, as the owner said it ([`LocalEngine::callers_line`]).
    callers: Mutex<Option<String>>,
}

/// A request to the owner.
enum Cmd {
    Embed {
        texts: Vec<String>,
        question: bool,
        /// Asked directly before each request that carries them.
        gate: Gate,
        /// Who asked ([`as_caller`]).
        caller: String,
        reply: oneshot::Sender<Result<Vec<Vec<f32>>, EmbedError>>,
    },
    /// The self-check's cosine, the engine started for it.
    Check {
        reply: oneshot::Sender<Result<f32, EmbedError>>,
    },
    /// TEXT's tokens as the engine's tokenizer counts them, the engine started for it.
    Count {
        text: String,
        gate: Gate,
        caller: String,
        reply: oneshot::Sender<Result<usize, EmbedError>>,
    },
    Close {
        reply: oneshot::Sender<()>,
    },
    /// The hub's stop: a close, then the owner ends.
    Stop {
        reply: oneshot::Sender<()>,
    },
    /// The engine is started now, with no request, so that the first question finds it up ([`LocalEngine::warm`]).
    Warm,
    /// The engine ends after its idle time from now on ([`LocalEngine::rest`]).
    Rest,
}

/// Where a job's answer goes.
enum Answer {
    Vectors(oneshot::Sender<Result<Vec<Vec<f32>>, EmbedError>>),
    Cosine(oneshot::Sender<Result<f32, EmbedError>>),
    /// The one text's tokens, as counted ([`Cmd::Count`]).
    Count(oneshot::Sender<Result<usize, EmbedError>>),
}

impl Answer {
    fn is_closed(&self) -> bool {
        match self {
            Answer::Vectors(t) => t.is_closed(),
            Answer::Cosine(t) => t.is_closed(),
            Answer::Count(t) => t.is_closed(),
        }
    }

    async fn closed(&mut self) {
        match self {
            Answer::Vectors(t) => t.closed().await,
            Answer::Cosine(t) => t.closed().await,
            Answer::Count(t) => t.closed().await,
        }
    }

    fn fail(self, e: EmbedError) {
        // a caller that gave up has no answer to get
        match self {
            Answer::Vectors(t) => drop(t.send(Err(e))),
            Answer::Cosine(t) => drop(t.send(Err(e))),
            Answer::Count(t) => drop(t.send(Err(e))),
        }
    }
}

/// One request in the owner's hands.
struct Job {
    texts: Vec<String>,
    question: bool,
    /// What [`Gate::may`] says directly before each request with a text: a job can wait for hours in the queue.
    gate: Gate,
    /// Who asked ([`as_caller`]): the name its requests are counted under.
    caller: String,
    answer: Answer,
    /// Each text's tokens: a bound from its bytes until the engine counted it.
    tokens: Vec<usize>,
    counted: Vec<bool>,
    /// The batches' order and the context they need, once every text is known to fit.
    order: Option<(Vec<usize>, u32)>,
    pacer: Pacer,
    /// The texts sent so far, in `order`.
    at: usize,
    out: Vec<Vec<f32>>,
    /// The device was looked at for the batch at `at` and is free.
    looked: bool,
    /// The device is held: the next step waits until this instant ([`engine_hold::hold_wait`] after the look), then looks
    /// again. Set before the word "held" is out, as [`idle_for`] has an instant: with the time left, a move of the virtual
    /// clock between that word and the wait's making would end the wait one move late.
    waits: Option<stund::Deadline>,
    /// The looks in a row that found the device held: the wait grows with them.
    hold_looks: u32,
    /// The batch at `at` was sent again after its process died.
    restarted: bool,
}

impl Job {
    fn new(
        texts: Vec<String>,
        question: bool,
        gate: Gate,
        caller: String,
        answer: Answer,
        ubatch: u32,
    ) -> Job {
        let n = texts.len();
        Job {
            tokens: texts.iter().map(|t| t.len() + SPECIAL_TOKENS).collect(),
            counted: vec![false; n],
            out: vec![Vec::new(); n],
            texts,
            question,
            gate,
            caller,
            answer,
            order: None,
            pacer: Pacer::fixed(ubatch as usize),
            at: 0,
            looked: false,
            waits: None,
            hold_looks: 0,
            restarted: false,
        }
    }
}

/// The hub's handle on its llama.cpp engine (the module's doc).
pub struct LocalEngine {
    spec: Arc<EngineSpec>,
    shared: Arc<Shared>,
    identity: Identity,
    /// The owner's queue; the owner starts with the first request.
    cmds: OnceLock<mpsc::UnboundedSender<Cmd>>,
    /// The owner's task, joined by [`LocalEngine::stop`].
    task: Mutex<Option<crate::clock::Spawned<()>>>,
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
pub(super) async fn http(
    port: u16,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Result<(u16, Vec<u8>), String> {
    http_after(port, method, path, body, None).await
}

/// [`http`] for a request that carries text: GATE is asked when the connection stands, and the request is written next
/// ([`super::send`]). Nothing is written when it says no.
pub(super) async fn http_text(
    port: u16,
    path: &str,
    body: &Value,
    gate: &Gate,
) -> Result<(u16, Vec<u8>), Wire> {
    match http_after(port, "POST", path, Some(body), Some(gate)).await {
        Ok(answer) => Ok(answer),
        Err(e) => match gate.may().await {
            Err(held) => Err(Wire::Held(held.0)),
            Ok(_) => Err(Wire::Broke(e)),
        },
    }
}

/// Why [`http_text`] has no answer.
pub(super) enum Wire {
    /// The gate said no: it is no fault of the engine or of the text.
    Held(String),
    /// The connection broke or never came.
    Broke(String),
}

async fn http_after(
    port: u16,
    method: &str,
    path: &str,
    body: Option<&Value>,
    gate: Option<&Gate>,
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
        if let Some(gate) = gate {
            // used up by the write below
            let _permit = gate.may().await.map_err(|held| held.0)?;
        }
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
    match crate::clock::timeout(REQUEST_WAIT, crate::clock::real(asked)).await {
        Ok(answer) => answer,
        // we stopped waiting; whether the engine died is read from its exit (`died` of the step), not from this
        Err(stund::Elapsed) => Err("gave up waiting for the engine to answer".into()),
    }
}

/// The vectors of TEXTS from the engine on PORT, in one request, normalised.
async fn post_embeddings(port: u16, texts: &[String], gate: &Gate) -> Result<Vec<Vec<f32>>, Fail> {
    let (status, body) = http_text(port, "/v1/embeddings", &json!({"input": texts}), gate)
        .await
        .map_err(|e| match e {
            // answered, so no crash is counted for it
            Wire::Held(why) => Fail::Answered(why),
            Wire::Broke(e) => Fail::Broke(e),
        })?;
    if status != 200 {
        let text = String::from_utf8_lossy(&body);
        let said: String = text.chars().take(200).collect();
        if over_context(&text) {
            return Err(Fail::Answered(format!(
                "{TOO_LONG}: the engine answered {status}: {said}"
            )));
        }
        return Err(Fail::Answered(format!(
            "the engine answered {status}: {said}"
        )));
    }
    #[derive(serde::Deserialize)]
    struct Row {
        index: usize,
        embedding: Vec<f32>,
    }
    #[derive(serde::Deserialize)]
    struct Reply {
        data: Vec<Row>,
    }
    let a: Reply = serde_json::from_slice(&body)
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
async fn count(port: u16, text: String, gate: Gate) -> Result<usize, EmbedError> {
    let (status, body) = http_text(port, "/tokenize", &json!({"content": text}), &gate)
        .await
        .map_err(|e| match e {
            Wire::Held(why) | Wire::Broke(why) => EmbedError(why),
        })?;
    let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    match (status, v["tokens"].as_array()) {
        (200, Some(t)) => Ok(t.len() + SPECIAL_TOKENS),
        _ => Err(EmbedError(format!(
            "the engine did not count a text's tokens (it answered {status})"
        ))),
    }
}

/// The model's size in bytes (0 when the file is not there: a test's engine).
async fn gguf_bytes(spec: &EngineSpec) -> u64 {
    let gguf = spec.gguf.clone();
    saman::blocking::FS
        .run("muninn-gguf-size", move |b| {
            eitri::fs::metadata(b, &gguf).map_or(0, |m| m.len())
        })
        .await
        .unwrap_or(0)
}

/// DEVICE's free memory in MiB: the spec's own read, else as the engine lists it (`--list-devices`); none when neither
/// says. One read at a time across the hub ([`engine_hold::reading`]).
async fn device_free(spec: &EngineSpec, device: &str) -> Option<u64> {
    free_memory(&spec.devices, &spec.exe, spec.free.clone(), device).await
}

/// [`device_free`] by the parts of a spec: for the reranking lane too.
async fn free_memory(
    devices: &Arc<engine_hold::Devices>,
    exe: &std::path::Path,
    native: Option<engine_hold::FreeFn>,
    device: &str,
) -> Option<u64> {
    let (exe, d) = (exe.to_owned(), device.to_owned());
    devices
        .reading(device, move |b| {
            if let Some(read) = native
                && let Some(free) = read(b, &d)
            {
                return Some(free);
            }
            let text = super::engine_doctor::list_devices(b, &exe);
            super::engine_pick::parse_devices(&text)
                .into_iter()
                .find(|x| x.id == d)
                .and_then(|x| x.free_mib)
        })
        .await
}

/// FREE with the video memory of every engine of ours on DEVICE counted back in: what the device would have free if the
/// hub ran none, so our own engines never read as another program.
fn free_of_ours(spec: &EngineSpec, device: &str, free: Option<u64>) -> Option<u64> {
    free.map(|f| f + spec.devices.ours(device))
}

/// Why DEVICE is held at this look: another program uses it, or its free video memory fell by half the engine's need
/// at CTX since the engine started (PID and BASELINE, when it runs).
async fn look(
    spec: Arc<EngineSpec>,
    device: String,
    running: Option<(i32, Option<u64>)>,
    ctx: u32,
) -> Option<String> {
    if let Some(look) = spec.hold.clone() {
        let own: Vec<i32> = running.map(|(p, _)| p).into_iter().collect();
        let d = device.clone();
        if let Ok(Some(why)) = crate::clock::blocking(move |b| look(b, &d, &own)).await {
            return Some(why);
        }
    }
    // before the engine runs, a start that does not fit is refused with the numbers (`start`); the signal is for the
    // memory another program takes while it runs
    let (_, baseline) = running?;
    let free = free_of_ours(&spec, &device, device_free(&spec, &device).await);
    let need = engine_limits::vram_need_mib(gguf_bytes(&spec).await, ctx);
    engine_hold::vram_taken(baseline, free, need)
}

/// What a start tells its owner as it goes, with the start's number (a word of a start that was dropped is not read).
enum Progress {
    Spawned(u64, i32, watch::Receiver<bool>),
    Checking(u64, i32),
}

/// Why a start gave no engine: with a refusal when its self-check failed.
struct StartFail {
    refusal: Option<Refusal>,
    why: String,
}

/// The process OLD ended, then a new one with a context of at least NEED, its port read and its model loaded, and its
/// self-check passed (its cosine). It takes the spec's whole context when the device's free memory (and
/// `search.vram-limit`) allow it, so a longer batch later is sent to it instead of costing a start; else NEED's.
/// Dropped midway, it leaves no process.
async fn start(
    s: Arc<EngineSpec>,
    old: Option<Running>,
    need: u32,
    progress: mpsc::UnboundedSender<Progress>,
    n: u64,
) -> Result<(Running, Option<f32>), StartFail> {
    let fail = |why: String| StartFail { refusal: None, why };
    if let Some(r) = old {
        end(r).await;
    }
    // the video memory is checked before the start: the device's free memory against what the context needs
    let gpu = s.device.as_deref().filter(|d| *d != "none");
    let mut before = match gpu {
        Some(d) => device_free(&s, d).await,
        None => None,
    };
    let full = s.ctx.max(need);
    let size = gguf_bytes(&s).await;
    let fits_in = |ctx: u32, free: Option<u64>| {
        let mib = engine_limits::vram_need_mib(size, ctx);
        engine_limits::vram_check(mib, free, s.limits.vram_mib)
    };
    if let (Some(d), Some(make_room)) = (gpu, &s.make_room)
        && fits_in(full, before).is_err()
    {
        make_room().await;
        before = device_free(&s, d).await;
    }
    let fits = |ctx: u32| fits_in(ctx, before);
    let ctx = if gpu.is_none() || fits(full).is_ok() {
        full
    } else {
        fits(need).map_err(|e| fail(e.to_string()))?;
        need
    };
    let ctx_arg = ctx.to_string();
    let ub_arg = PHYSICAL_BATCH.min(ctx).to_string();
    let ncpu = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
    let threads = s.limits.threads(ncpu).map(|t| t.to_string());
    let mut args: Vec<OsString> = [
        OsStr::new("-m"),
        s.gguf.as_os_str(),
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
    args.extend(s.serves.args().iter().map(OsString::from));
    let ngl = match s.device.as_deref() {
        Some("none") => {
            args.extend(["--device", "none", "-ngl", "0"].map(OsString::from));
            0
        }
        Some(d) => {
            args.extend(["--device", d, "--split-mode", "none", "-ngl", "999"].map(OsString::from));
            ALL_LAYERS
        }
        None => {
            args.extend(["-ngl", "999"].map(OsString::from));
            ALL_LAYERS
        }
    };
    args.extend(pool_args(ngl, threads.as_deref()));
    let (program, args, enforced) =
        engine_limits::wrap(&s.limits, ncpu, s.systemd.clone(), s.exe.clone(), args);
    for n in &enforced.notes {
        tracing::warn!("search: {n}");
    }
    let folder = s.exe.parent().map(PathBuf::from).unwrap_or_default();
    let libs = super::engine_doctor::lib_path_async(&s.exe).await;
    let spawn = draugr::Spec {
        program,
        args,
        // the release's libraries sit beside its server, and its runtime archive's in a folder next to its own
        env: draugr::env::build(ENV, ENV_PREFIXES, &[("LD_LIBRARY_PATH", libs.as_os_str())]),
        cwd: Some(folder),
        stdin_null: true,
        pass_fds: Vec::new(),
        new_session: false,
    };
    let mut child = draugr::spawn(spawn)
        .await
        .map_err(|e| fail(format!("the engine did not start: {e}")))?;
    let pid = child.id();
    let tail = child.stderr();
    let exit_tail = tail.clone();
    let dead = Arc::new(AtomicBool::new(false));
    let (reaped_tx, reaped) = watch::channel(false);
    let gone = dead.clone();
    // its exit marks it dead, so the next request starts another
    crate::clock::spawn("search:engine-exit", async move {
        let status = child.wait().await;
        gone.store(true, Ordering::SeqCst);
        tracing::debug!("search: the engine (pid {pid}) exited: {status:?}");
        // what it said of itself before it went
        for line in warning_lines(&exit_tail.get()) {
            tracing::warn!("search: llama-server (pid {pid}): {line}");
        }
        annall::done(reaped_tx.send(true), "reaped_tx send");
    });
    // from here the process is this value's: a start dropped midway kills it
    let mut r = Running {
        port: 0,
        pid,
        ctx,
        dead,
        reaped: reaped.clone(),
        baseline: None,
        _ours: None,
        stderr: tail.clone(),
        armed: true,
    };
    annall::done(
        progress.send(Progress::Spawned(n, pid, reaped)),
        "progress send",
    );
    let waited = crate::clock::real(async {
        let begun = crate::clock::real_now();
        let mut tick = crate::clock::real_interval(START_POLL);
        let mut port = None;
        loop {
            // timer: peer-may-vanish — whether a server that is starting accepts `/health` has no event: llama-server
            // sends none, and its stderr tail has no change notice. Its exit is an event (the exit task sets `dead`),
            // read at the same look; the wait is bound by START_WAIT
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
    r.port = match waited {
        Ok(p) => p,
        Err(why) => {
            end(r).await;
            return Err(fail(why));
        }
    };
    if let Some(d) = gpu {
        let after = device_free(&s, d).await;
        if let Some(why) = engine_limits::vram_over(before, after, s.limits.vram_mib) {
            end(r).await;
            return Err(fail(why));
        }
        // its own memory is the hub's from now on, as the device's free memory fell at its start (the estimate when
        // either read says nothing): the baseline is this start's, taken after the model loaded, with every engine of
        // ours counted back in, so neither this engine nor a restart of it reads as another program
        let own = match (before, after) {
            (Some(b), Some(a)) => b.saturating_sub(a),
            _ => engine_limits::vram_need_mib(size, ctx),
        };
        r._ours = Some(s.devices.claim(d, own));
        r.baseline = free_of_ours(&s, d, after);
    }
    let mut checked = None;
    if let Some(check) = &s.selfcheck {
        annall::done(progress.send(Progress::Checking(n, pid)), "progress send");
        let refused = match post_embeddings(
            r.port,
            std::slice::from_ref(&check.text),
            &Gate::not_of_files(NotOfFiles::Fixed),
        )
        .await
        {
            Ok(mut v) => {
                let c = cosine(&v.remove(0), &check.vector);
                checked = Some(c);
                (c < SELFCHECK_MIN).then(|| {
                    (
                        Refusal::Cosine(c),
                        format!(
                            "the engine's self-check: its vector has a cosine of {c:.4} to the reference, under \
                             {SELFCHECK_MIN}; the engine is not used for {} minutes",
                            REFUSED_RETRY.as_secs() / 60
                        ),
                    )
                })
            }
            Err(e) => {
                let e = e.text();
                Some((
                    Refusal::NoAnswer(e.clone()),
                    format!("the engine's self-check did not answer: {e}"),
                ))
            }
        };
        if let Some((reason, why)) = refused {
            end(r).await;
            return Err(StartFail {
                refusal: Some(reason),
                why,
            });
        }
    }
    tracing::info!(
        "search: the engine started (pid {pid}, port {}, context {ctx}, device {})",
        r.port,
        s.device.as_deref().unwrap_or("default")
    );
    Ok((r, checked))
}

/// What one step of a job came to.
enum Step {
    Counted(usize, Result<usize, EmbedError>),
    /// The device as looked at: why it is held, or none.
    Looked(Option<String>),
    /// A poll interval of a held device passed.
    Waited,
    /// A batch (the texts at IDS): its vectors, or how it failed and whether its process died.
    Batch(Vec<usize>, Result<Vec<Vec<f32>>, Fail>, bool),
}

type StepFuture = Pin<Box<dyn Future<Output = Step> + Send>>;
type StartFuture = Pin<Box<dyn Future<Output = Result<(Running, Option<f32>), StartFail>> + Send>>;

/// A job's next move.
enum Next {
    Step(StepFuture),
    /// It needs an engine with a context of at least this.
    Engine(u32),
    Done(Result<(), EmbedError>),
}

/// What the owner's loop woke for.
enum Woke {
    Cmd(Option<Cmd>),
    Started(Result<(Running, Option<f32>), StartFail>),
    Doc(Step),
    Ask(Step),
    DocGone,
    AskGone,
    Progress(Progress),
    Idle,
    /// The minute of counting ended.
    Report,
}

/// The work in flight: at most one start, one document job (and its step) and one question (and its step).
#[derive(Default)]
struct Slots {
    start: Option<StartFuture>,
    doc: Option<Job>,
    doc_step: Option<StepFuture>,
    ask: Option<Job>,
    ask_step: Option<StepFuture>,
}

async fn run_of<T>(f: &mut Option<Pin<Box<dyn Future<Output = T> + Send>>>) -> T {
    match f {
        Some(f) => f.as_mut().await,
        None => std::future::pending().await,
    }
}

async fn gone(j: &mut Option<Job>) {
    match j {
        Some(j) => j.answer.closed().await,
        None => std::future::pending().await,
    }
}

/// Until AT, none: never. The instant, not the time left: the owner works out its end from the last use, and an advance
/// of the virtual clock that comes between that and the wait's making would end it one advance late (a test saw the idle
/// stop never come).
async fn idle_for(at: Option<stund::Instant>) {
    match at {
        Some(at) => crate::clock::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// The engine's one owner (the module's doc): the only writer of its state.
struct Owner {
    spec: Arc<EngineSpec>,
    shared: Arc<Shared>,
    running: Option<Running>,
    refused: Option<Refused>,
    /// The last self-check's cosine.
    checked: Option<f32>,
    /// The questions (and self-checks) waiting: they go before any document request.
    questions: VecDeque<Job>,
    /// The process of the start in flight, once spawned: a close waits until it was reaped.
    starting: Option<watch::Receiver<bool>>,
    /// The starts begun: the number of the one in flight.
    starts: u64,
    last_use: stund::Instant,
    /// The process under the supervisor (transient: an idle stop is no crash). It counts the crashes; the engine's own
    /// retries (a request sent again once, a refusal's wait) stay as they are, each restart counting once.
    sup: saman::supervise::Supervised,
    /// What each caller sent since the minute began: its requests and its texts ([`Owner::note`]).
    usage: BTreeMap<String, (u64, u64)>,
    /// When the minute ends and its line is said (the hub's clock); none while nothing is counted.
    report_at: Option<stund::Instant>,
    /// The lines of llama-server's stderr that were said already.
    said: HashSet<String>,
    /// The answer of the start that [`Cmd::Warm`] asked for: kept so that the job it made stays alive (a job whose caller
    /// is gone is dropped); nobody reads it, the start's own log line says how it ended.
    warm: Option<oneshot::Receiver<Result<f32, EmbedError>>>,
}

impl Owner {
    /// A request of CALLER with TEXTS texts goes to the engine now: counted for the minute's line.
    fn note(&mut self, caller: &str, texts: usize) {
        let row = self.usage.entry(caller.to_owned()).or_default();
        row.0 += 1;
        row.1 += texts as u64;
        if self.report_at.is_none() {
            self.report_at = Some(crate::clock::now() + REPORT_EVERY);
        }
    }

    /// The minute's end: what each caller sent in one line, and the new warnings and errors of llama-server's stderr.
    /// Nothing counted since: nothing said and no further wake until a request comes.
    fn report(&mut self) {
        self.report_at = None;
        let line = callers_text(&std::mem::take(&mut self.usage));
        if let Some(text) = &line {
            tracing::info!("search: engine requests in the last minute: {text}");
        }
        *saman::lock(&self.shared.callers) = line;
        if let Some(r) = &self.running {
            for l in warning_lines(&r.stderr.get()) {
                if self.said.len() < 512 && self.said.insert(l.clone()) {
                    tracing::warn!("search: llama-server (pid {}): {l}", r.pid);
                }
            }
        }
    }

    /// A start was begun: the process is the supervised child's now.
    fn child_started(&mut self) {
        self.sup.started();
        self.publish_child();
    }

    /// The process ended: NORMAL when on purpose (an idle stop, a close, a refusal), else a crash.
    fn child_ended(&mut self, normal: bool) {
        self.sup.ended(normal);
        self.publish_child();
    }

    fn publish_child(&self) {
        let now = self.sup.state();
        self.publish(|s| s.child = now);
    }

    fn publish(&self, f: impl FnOnce(&mut Seen)) {
        self.shared.seen.send_if_modified(|s| {
            let was = s.clone();
            f(s);
            let moved = *s != was;
            if moved && s.state != was.state {
                tracing::debug!("search: the engine is {:?} (was {:?})", s.state, was.state);
            }
            moved
        });
    }

    /// The one writer of the engine's state.
    fn transition(&self, to: EngineState) {
        self.publish(|s| s.state = to);
    }

    fn set_held(&self, why: Option<String>) {
        self.publish(|s| s.held = why);
    }

    fn held(&self) -> Option<String> {
        self.shared.seen.borrow().held.clone()
    }

    /// The running engine's port when it is alive with a context of at least CTX.
    fn port_for(&self, ctx: u32) -> Option<u16> {
        self.running
            .as_ref()
            .filter(|r| !r.dead.load(Ordering::SeqCst) && r.ctx >= ctx)
            .map(|r| r.port)
    }

    async fn run(mut self, mut cmds: mpsc::UnboundedReceiver<Cmd>) {
        let (ptx, mut prx) = mpsc::unbounded_channel();
        let mut w = Slots::default();
        loop {
            self.schedule(&mut w, &ptx);
            let idle = self.idle_wait(&w);
            let report = self.report_at;
            let woke = tokio::select! {
                c = cmds.recv() => Woke::Cmd(c),
                s = run_of(&mut w.start) => Woke::Started(s),
                s = run_of(&mut w.doc_step) => Woke::Doc(s),
                s = run_of(&mut w.ask_step) => Woke::Ask(s),
                () = gone(&mut w.doc) => Woke::DocGone,
                () = gone(&mut w.ask) => Woke::AskGone,
                Some(p) = prx.recv() => Woke::Progress(p),
                () = idle_for(idle) => Woke::Idle,
                () = idle_for(report) => Woke::Report,
            };
            match woke {
                // the handle was dropped: what the owner holds goes with it (a process is killed as it drops)
                Woke::Cmd(None) => return,
                Woke::Cmd(Some(Cmd::Embed {
                    texts,
                    question,
                    gate,
                    caller,
                    reply,
                })) => {
                    let job = Job::new(
                        texts,
                        question,
                        gate,
                        caller,
                        Answer::Vectors(reply),
                        self.spec.ubatch,
                    );
                    if question {
                        self.questions.push_back(job);
                    } else {
                        saman::lock(&self.shared.docs).push_back(job);
                    }
                }
                Woke::Cmd(Some(Cmd::Check { reply })) => {
                    let job = Job::new(
                        Vec::new(),
                        true,
                        Gate::not_of_files(NotOfFiles::Fixed),
                        "self-check".to_owned(),
                        Answer::Cosine(reply),
                        self.spec.ubatch,
                    );
                    self.questions.push_back(job);
                }
                Woke::Cmd(Some(Cmd::Warm)) => {
                    self.publish(|s| s.stay = true);
                    // a self-check is the smallest job that needs the process: it starts it (with the spec's whole
                    // context when the device allows) and ends at once when it is up already
                    let (reply, rx) = oneshot::channel();
                    self.warm = Some(rx);
                    self.questions.push_back(Job::new(
                        Vec::new(),
                        true,
                        Gate::not_of_files(NotOfFiles::Fixed),
                        "warm-up".to_owned(),
                        Answer::Cosine(reply),
                        self.spec.ubatch,
                    ));
                }
                Woke::Cmd(Some(Cmd::Rest)) => self.publish(|s| s.stay = false),
                Woke::Cmd(Some(Cmd::Count {
                    text,
                    gate,
                    caller,
                    reply,
                })) => {
                    // a document request's turn: a question is never made to wait for a count
                    let job = Job::new(
                        vec![text],
                        false,
                        gate,
                        caller,
                        Answer::Count(reply),
                        self.spec.ubatch,
                    );
                    saman::lock(&self.shared.docs).push_back(job);
                }
                Woke::Cmd(Some(Cmd::Close { reply })) => {
                    // the start's process may have been spawned with its word not read yet: a close waits for it too
                    while let Ok(p) = prx.try_recv() {
                        self.progressed(p, &w);
                    }
                    self.close(&mut w).await;
                    annall::done(reply.send(()), "close reply");
                }
                // the hub's stop: the same end as a close, and the owner ends too
                Woke::Cmd(Some(Cmd::Stop { reply })) => {
                    while let Ok(p) = prx.try_recv() {
                        self.progressed(p, &w);
                    }
                    self.close(&mut w).await;
                    annall::done(reply.send(()), "stop reply");
                    return;
                }
                Woke::Started(s) => {
                    w.start = None;
                    self.started(s, &mut w);
                }
                Woke::Doc(s) => {
                    w.doc_step = None;
                    self.stepped(&mut w.doc, s);
                }
                Woke::Ask(s) => {
                    w.ask_step = None;
                    self.stepped(&mut w.ask, s);
                }
                Woke::DocGone => {
                    // its caller gave up: its step and its hold go with it
                    w.doc = None;
                    w.doc_step = None;
                    self.set_held(None);
                }
                Woke::AskGone => {
                    w.ask = None;
                    w.ask_step = None;
                }
                Woke::Progress(p) => self.progressed(p, &w),
                Woke::Report => self.report(),
                Woke::Idle => {
                    if let Some(r) = self.running.take() {
                        tracing::info!(
                            "search: the engine (pid {}) ends after {} s without a request",
                            r.pid,
                            self.spec.idle.as_secs()
                        );
                        self.transition(EngineState::Draining);
                        // an end on purpose, told before the process goes: no crash
                        self.child_ended(true);
                        end(r).await;
                        self.transition(EngineState::Absent);
                    }
                }
            }
        }
    }

    /// A word of the start in flight (one of a start that ended is not read).
    fn progressed(&mut self, p: Progress, w: &Slots) {
        let current = |n: u64| w.start.is_some() && n == self.starts;
        match p {
            Progress::Spawned(n, pid, reaped) if current(n) => {
                self.starting = Some(reaped);
                self.transition(EngineState::Starting { pid: Some(pid) });
            }
            Progress::Checking(n, pid) if current(n) => {
                self.note("self-check", 1);
                self.transition(EngineState::SelfChecking { pid });
            }
            _ => {}
        }
    }

    /// When an engine with nothing to do ends; none while it works or stays warm.
    fn idle_wait(&self, w: &Slots) -> Option<stund::Instant> {
        let quiet = w.start.is_none()
            && w.doc.is_none()
            && w.ask.is_none()
            && self.questions.is_empty()
            && saman::lock(&self.shared.docs).is_empty();
        (!self.shared.seen.borrow().stay && self.running.is_some() && quiet)
            .then(|| self.last_use + self.spec.idle)
    }

    /// Ends everything in flight (a start at once) and the process; the requests have their error. A refusal stays.
    async fn close(&mut self, w: &mut Slots) {
        let closed = || EmbedError(format!("{} was closed", self.spec.label));
        w.start = None;
        w.doc_step = None;
        w.ask_step = None;
        for j in [w.doc.take(), w.ask.take()].into_iter().flatten() {
            j.answer.fail(closed());
        }
        for j in self.questions.drain(..) {
            j.answer.fail(closed());
        }
        let docs: Vec<Job> = saman::lock(&self.shared.docs).drain(..).collect();
        for j in docs {
            j.answer.fail(closed());
        }
        self.set_held(None);
        if let Some(mut reaped) = self.starting.take() {
            // the start's process was killed as its future dropped
            self.transition(EngineState::Draining);
            annall::done(
                crate::clock::real(reaped.wait_for(|d| *d)).await.map(drop),
                "reaped wait",
            );
        }
        if let Some(r) = self.running.take() {
            self.transition(EngineState::Draining);
            end(r).await;
        }
        // whatever ran (a start dropped midway, a process) ended on purpose
        self.child_ended(true);
        self.settle_state();
    }

    /// The state with no process: refused while a refusal is in force, else absent.
    fn settle_state(&self) {
        match &self.refused {
            Some(r) => self.transition(EngineState::Refused {
                reason: r.reason.clone(),
                retry_at: r.retry_at,
            }),
            None => self.transition(EngineState::Absent),
        }
    }

    fn started(&mut self, s: Result<(Running, Option<f32>), StartFail>, w: &mut Slots) {
        self.starting = None;
        match s {
            Ok((r, checked)) => {
                self.checked = checked;
                self.last_use = crate::clock::now();
                self.transition(EngineState::Ready {
                    pid: r.pid,
                    port: r.port,
                    ctx: r.ctx,
                    held: None,
                });
                self.running = Some(r);
            }
            Err(f) => {
                tracing::warn!("search: {}", f.why);
                // a refusal (the self-check) is the engine's answer, not a crash; any other failed start is one
                self.child_ended(f.refusal.is_some());
                if let Some(reason) = f.refusal {
                    self.refused = Some(Refused {
                        reason,
                        why: f.why.clone(),
                        retry_at: crate::clock::now() + REFUSED_RETRY,
                    });
                }
                self.settle_state();
                // every request that waited on the engine has the start's error
                for j in [w.doc.take(), w.ask.take()].into_iter().flatten() {
                    j.answer.fail(EmbedError(f.why.clone()));
                }
                w.doc_step = None;
                w.ask_step = None;
                for j in self.questions.drain(..) {
                    j.answer.fail(EmbedError(f.why.clone()));
                }
                let docs: Vec<Job> = saman::lock(&self.shared.docs).drain(..).collect();
                for j in docs {
                    j.answer.fail(EmbedError(f.why.clone()));
                }
            }
        }
    }

    /// Fills the free slots until nothing more can move: a waiting question first, then the next document request
    /// while no question is in flight or waiting, and a start when a job needs one and no request is in flight.
    fn schedule(&mut self, w: &mut Slots, ptx: &mpsc::UnboundedSender<Progress>) {
        // the hold is the waiting document request's: one whose caller gave up leaves none, even when its going is
        // read after the next command (the select's order)
        if self.held().is_some() && !w.doc.as_ref().is_some_and(|d| !d.answer.is_closed()) {
            w.doc = None;
            w.doc_step = None;
            self.set_held(None);
        }
        loop {
            if w.start.is_some() {
                return;
            }
            let mut moved = false;
            if w.ask.is_none() {
                while let Some(q) = self.questions.pop_front() {
                    if q.answer.is_closed() {
                        continue;
                    }
                    if !q.texts.is_empty()
                        && let Some(why) = self.held()
                    {
                        q.answer.fail(EmbedError(format!(
                            "{} waits, so the question has no vector: {why}",
                            self.spec.label
                        )));
                        continue;
                    }
                    w.ask = Some(q);
                    break;
                }
            }
            if w.ask_step.is_none()
                && let Some(mut job) = w.ask.take()
            {
                match self.next(&mut job) {
                    Next::Step(f) => {
                        w.ask_step = Some(f);
                        w.ask = Some(job);
                    }
                    Next::Done(r) => {
                        self.finish(job, r);
                        moved = true;
                    }
                    Next::Engine(ctx) => {
                        w.ask = Some(job);
                        if w.doc_step.is_none() {
                            self.begin_start(w, ctx, ptx);
                            return;
                        }
                    }
                }
            }
            if w.doc.is_none() && w.ask.is_none() && self.questions.is_empty() {
                let mut docs = saman::lock(&self.shared.docs);
                while let Some(j) = docs.pop_front() {
                    if !j.answer.is_closed() {
                        w.doc = Some(j);
                        break;
                    }
                }
            }
            if w.doc_step.is_none()
                && w.ask.is_none()
                && let Some(mut job) = w.doc.take()
            {
                match self.next(&mut job) {
                    Next::Step(f) => {
                        w.doc_step = Some(f);
                        w.doc = Some(job);
                    }
                    Next::Done(r) => {
                        self.finish(job, r);
                        moved = true;
                    }
                    Next::Engine(ctx) => {
                        w.doc = Some(job);
                        self.begin_start(w, ctx, ptx);
                        return;
                    }
                }
            }
            if !moved {
                return;
            }
        }
    }

    /// A start with a context of at least CTX; a process that is dead or too small is ended first.
    fn begin_start(&mut self, w: &mut Slots, ctx: u32, ptx: &mpsc::UnboundedSender<Progress>) {
        let old = self.running.take();
        if let Some(o) = &old {
            // a process that died by itself is a crash; one ended for a larger context is not
            self.child_ended(!o.dead.load(Ordering::SeqCst));
        }
        self.child_started();
        self.transition(match old {
            Some(_) => EngineState::Draining,
            None => EngineState::Starting { pid: None },
        });
        self.starts += 1;
        w.start = Some(Box::pin(start(
            self.spec.clone(),
            old,
            ctx,
            ptx.clone(),
            self.starts,
        )));
    }

    /// JOB's next step, or its end.
    fn next(&mut self, job: &mut Job) -> Next {
        if let Some(r) = &self.refused {
            if crate::clock::now() < r.retry_at {
                return Next::Done(Err(EmbedError(r.why.clone())));
            }
            self.refused = None;
            self.transition(EngineState::Absent);
        }
        // down for its crashes: no start until the hub restarts, and the request has the reason
        if let Some(why) = self.sup.refusal() {
            return Next::Done(Err(EmbedError(why)));
        }
        // a copy of the handle: the counting below needs `self` for itself
        let spec = self.spec.clone();
        let s = &spec;
        let max = s.record.max_tokens as usize;
        let fits = |n: usize| round_ctx(n, s.ctx);
        if matches!(job.answer, Answer::Cosine(_)) {
            return match self.port_for(1) {
                Some(_) => Next::Done(Ok(())),
                None => Next::Engine(1),
            };
        }
        if job.texts.is_empty() {
            return Next::Done(Ok(()));
        }
        if matches!(job.answer, Answer::Count(_)) {
            // the text is counted whatever its bytes say, with no limit to hold it to: the caller fits it
            if job.counted[0] {
                return Next::Done(Ok(()));
            }
            let ctx = fits(1);
            return match self.port_for(ctx) {
                Some(port) => {
                    let text = job.texts[0].clone();
                    let gate = job.gate.clone();
                    self.note(&job.caller, 1);
                    Next::Step(Box::pin(async move {
                        Step::Counted(0, count(port, text, gate).await)
                    }))
                }
                None => Next::Engine(ctx),
            };
        }
        if let Some(i) = (0..job.texts.len()).find(|&i| job.tokens[i] > max && !job.counted[i]) {
            let known = job.tokens.iter().copied().filter(|&n| n <= max).max();
            let ctx = fits(known.unwrap_or(1));
            return match self.port_for(ctx) {
                Some(port) => {
                    let text = job.texts[i].clone();
                    let gate = job.gate.clone();
                    self.note(&job.caller, 1);
                    Next::Step(Box::pin(async move {
                        Step::Counted(i, count(port, text, gate).await)
                    }))
                }
                None => Next::Engine(ctx),
            };
        }
        if job.order.is_none() {
            let ctx = fits(job.tokens.iter().copied().max().unwrap_or(1));
            job.order = Some((by_length(&job.tokens), ctx));
        }
        let (order, ctx) = job.order.clone().unwrap_or_default();
        if job.at >= order.len() {
            return Next::Done(Ok(()));
        }
        // a document request looks at the device before each batch; a question never does (a look on NVIDIA reads
        // NVML in this process: no program is run)
        if !job.question
            && let Some(device) = s.device.clone().filter(|d| d != "none")
        {
            if let Some(next_look) = job.waits {
                return Next::Step(Box::pin(async move {
                    // timer: peer-may-vanish — another program's use of the GPU or its memory sends no event; one
                    // look after a wait that grows while the device stays held, and only while a request waits
                    crate::clock::sleep_until(next_look.moment()).await;
                    Step::Waited
                }));
            }
            if !job.looked {
                let running = self
                    .running
                    .as_ref()
                    .filter(|r| !r.dead.load(Ordering::SeqCst))
                    .map(|r| (r.pid, r.baseline));
                let s = s.clone();
                // a look is no request to the engine, but it is work the hub does for a caller: counted, with no text
                self.note("hold-look", 0);
                return Next::Step(Box::pin(async move {
                    Step::Looked(look(s, device, running, ctx).await)
                }));
            }
        }
        let Some(port) = self.port_for(ctx) else {
            return Next::Engine(ctx);
        };
        let lengths: Vec<usize> = order[job.at..].iter().map(|&i| job.tokens[i]).collect();
        let ids: Vec<usize> = order[job.at..job.at + job.pacer.take(&lengths)].to_vec();
        let batch: Vec<String> = ids.iter().map(|&i| job.texts[i].clone()).collect();
        let reaped = self.running.as_ref().map(|r| r.reaped.clone());
        let cap = s.limits.gpu_busy;
        self.note(&job.caller, batch.len());
        let gate = job.gate.clone();
        Next::Step(Box::pin(async move {
            let begun = crate::clock::real_now();
            let got = post_embeddings(port, &batch, &gate).await;
            let died = match (&got, reaped) {
                (Err(Fail::Broke(_)), Some(reaped)) => {
                    // the process's exit says whether it died: wait a while for that signal, then read it; the wait's
                    // end alone says nothing
                    let mut waiting = reaped.clone();
                    annall::done(
                        crate::clock::timeout(
                            REAP_WAIT,
                            crate::clock::real(async move {
                                waiting.wait_for(|d| *d).await.map(|_| ())
                            }),
                        )
                        .await,
                        "the engine's exit",
                    );
                    *reaped.borrow()
                }
                (Err(Fail::Broke(_)), None) => true,
                _ => false,
            };
            // the GPU busy cap: the engine rests so that busy over busy plus rest is the user's percent
            if got.is_ok()
                && let Some(cap) = cap
            {
                crate::clock::sleep(hrafn_embed::pace::rest_after(begun.elapsed(), cap)).await;
            }
            Step::Batch(ids, got, died)
        }))
    }

    /// What a step of the job in SLOT came to.
    fn stepped(&mut self, slot: &mut Option<Job>, step: Step) {
        let Some(mut job) = slot.take() else {
            return;
        };
        let max = self.spec.record.max_tokens;
        match step {
            Step::Counted(i, Ok(n)) => {
                job.tokens[i] = n;
                job.counted[i] = true;
                if n > max as usize && !matches!(job.answer, Answer::Count(_)) {
                    return self.finish(
                        job,
                        Err(EmbedError(format!(
                            "{TOO_LONG}: a text of {n} tokens is over the model's {max} tokens: the engine never cuts \
                             one (the chunker splits it)"
                        ))),
                    );
                }
            }
            Step::Counted(_, Err(e)) => return self.finish(job, Err(e)),
            Step::Looked(None) => {
                job.looked = true;
                job.hold_looks = 0;
                self.set_held(None);
            }
            Step::Looked(Some(why)) => {
                tracing::info!("search: {} waits: {why}", self.spec.label);
                job.hold_looks = job.hold_looks.saturating_add(1);
                let wait = engine_hold::hold_wait(job.hold_looks);
                job.waits = Some(stund::Deadline::after(crate::clock::now(), wait));
                self.set_held(Some(why));
            }
            Step::Waited => job.waits = None,
            Step::Batch(ids, Ok(v), _) => {
                for (&i, v) in ids.iter().zip(v) {
                    job.out[i] = v;
                }
                job.at += ids.len();
                job.looked = false;
                // the death before this answer was not of the request's texts: a crash, counted
                if std::mem::take(&mut job.restarted) {
                    self.child_ended(false);
                    self.child_started();
                }
                self.sup.progress();
                self.last_use = crate::clock::now();
            }
            Step::Batch(_, Err(Fail::Answered(e)), _) => {
                return self.finish(job, Err(EmbedError(e)));
            }
            Step::Batch(_, Err(Fail::Broke(e)), false) => {
                return self.finish(job, Err(EmbedError(e)));
            }
            Step::Batch(_, Err(Fail::Broke(e)), true) => {
                if let Some(r) = self.running.take() {
                    drop(r);
                    self.transition(EngineState::Absent);
                }
                if std::mem::take(&mut job.restarted) {
                    // twice on one request: its texts end the engine. The source finds which one by cutting the request,
                    // and records it, so these deaths count apart from the crashes ([`DEATHS_IN_A_ROW`])
                    self.sup.handled_end(saman::supervise::How::Died);
                    self.publish_child();
                    return self.finish(
                        job,
                        Err(EmbedError("the engine died twice in one request".into())),
                    );
                }
                tracing::warn!("search: the engine died in a request; starting it again: {e}");
                // counted when the request's next end says whether the texts did it
                self.child_ended(true);
                job.restarted = true;
            }
        }
        *slot = Some(job);
    }

    /// JOB answered: its vectors (or cosine), or R's error.
    fn finish(&mut self, job: Job, r: Result<(), EmbedError>) {
        self.last_use = crate::clock::now();
        // it died and the request ended before it was sent again: nothing says that its texts did it
        if job.restarted {
            self.child_ended(false);
        }
        match (job.answer, r) {
            (a, Err(e)) => a.fail(e),
            (Answer::Vectors(t), Ok(())) => drop(t.send(Ok(job.out))),
            (Answer::Cosine(t), Ok(())) => drop(
                t.send(
                    self.checked
                        .ok_or_else(|| EmbedError("the engine has no self-check".into())),
                ),
            ),
            (Answer::Count(t), Ok(())) => drop(t.send(Ok(job.tokens[0]))),
        }
    }
}

/// The state's word in an error (a question that waited on it).
fn state_word(s: &EngineState) -> &'static str {
    match s {
        EngineState::Absent => "absent",
        EngineState::Starting { .. } => "starting",
        EngineState::SelfChecking { .. } => "checking itself",
        EngineState::Ready { .. } => "busy with another request",
        EngineState::Draining => "ending",
        EngineState::Refused { .. } => "refused",
    }
}

impl LocalEngine {
    pub fn new(spec: EngineSpec) -> LocalEngine {
        let identity = Identity::new(spec.record.clone(), spec.label.as_str());
        let stay = spec.keep_warm == KeepWarm::Always;
        LocalEngine {
            spec: Arc::new(spec),
            shared: Arc::new(Shared {
                seen: watch::Sender::new(Seen {
                    state: EngineState::Absent,
                    held: None,
                    child: saman::supervise::ChildState::Starting,
                    stay,
                }),
                docs: Mutex::new(VecDeque::new()),
                callers: Mutex::new(None),
            }),
            identity,
            cmds: OnceLock::new(),
            task: Mutex::new(None),
        }
    }

    /// The owner's queue: the owner is started with the first request, on the runtime it comes from.
    fn send(&self, cmd: Cmd) {
        let tx = self.cmds.get_or_init(|| {
            let (tx, rx) = mpsc::unbounded_channel();
            let owner = Owner {
                spec: self.spec.clone(),
                shared: self.shared.clone(),
                running: None,
                refused: None,
                checked: None,
                questions: VecDeque::new(),
                starting: None,
                starts: 0,
                last_use: crate::clock::now(),
                sup: saman::supervise::Supervised::new(
                    "search-engine",
                    saman::supervise::Policy {
                        handled_in_a_row: DEATHS_IN_A_ROW,
                        ..saman::supervise::Policy::on_spawn(saman::supervise::Restart::Transient)
                    },
                ),
                usage: BTreeMap::new(),
                report_at: None,
                said: HashSet::new(),
                warm: None,
            };
            // untracked: its start waits on the process in real time, and an advance of the hub's clock must not wait
            // for it (each caller waits on its own answer)
            *saman::lock(&self.task) = Some(crate::clock::spawn_untracked(
                "search:engine",
                owner.run(rx),
            ));
            tx
        });
        // the owner ends only when this handle drops
        annall::done(tx.send(cmd).map_err(|_| "the owner ended"), "engine send");
    }

    /// The last minute's requests by caller, as the owner said them in the log (`CALLER requests R texts T, …`); none
    /// until a minute with a request ended ([`REPORT_EVERY`]).
    pub fn callers_line(&self) -> Option<String> {
        saman::lock(&self.shared.callers).clone()
    }

    /// Why the engine waits now: another program uses the GPU, or the video memory is short. None while it works.
    pub fn holding(&self) -> Option<String> {
        self.shared.seen.borrow().held.clone()
    }

    /// The document requests that wait for their turn (one whose caller gave up is not counted).
    pub fn docs_waiting(&self) -> usize {
        saman::lock(&self.shared.docs)
            .iter()
            .filter(|j| !j.answer.is_closed())
            .count()
    }

    /// The engine's state now (its `Ready`'s hold is the device's, as the last document request looked at it).
    pub fn state(&self) -> EngineState {
        let seen = self.shared.seen.borrow().clone();
        match seen.state {
            EngineState::Ready { pid, port, ctx, .. } => EngineState::Ready {
                pid,
                port,
                ctx,
                held: seen.held,
            },
            other => other,
        }
    }

    /// The engine's place under the supervisor (`saman::supervise`).
    pub fn child_state(&self) -> saman::supervise::ChildState {
        self.shared.seen.borrow().child
    }

    /// The running process's pid; none while none runs.
    pub fn pid(&self) -> Option<i32> {
        match self.shared.seen.borrow().state {
            EngineState::Starting { pid } => pid,
            EngineState::SelfChecking { pid } | EngineState::Ready { pid, .. } => Some(pid),
            _ => None,
        }
    }

    /// The fingerprint of its vectors, which it knows without a start.
    pub fn identity(&self) -> Identity {
        self.identity.clone()
    }

    /// The owner's answer, or why there is none.
    async fn answer<T>(
        &self,
        rx: oneshot::Receiver<Result<T, EmbedError>>,
    ) -> Result<T, EmbedError> {
        rx.await
            .unwrap_or_else(|_| Err(EmbedError(format!("{} has ended", self.spec.label))))
    }

    /// Vectors for TEXTS, in their order (the module's doc: never truncated, shortest first, one restart), in their
    /// turn after the questions.
    pub async fn embed_docs(
        &self,
        texts: &[String],
        gate: &Gate,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let (reply, rx) = oneshot::channel();
        self.send(Cmd::Embed {
            texts: texts.to_vec(),
            question: false,
            gate: gate.clone(),
            caller: caller_now(),
            reply,
        });
        self.answer(rx).await
    }

    /// The vector of query Q: with an INSTRUCTION, `Instruct: <instruction>\nQuery:<q>` (the Qwen3 embedding models'
    /// query form); documents go plain. Answered within [`QUESTION_WAIT`] in every state, or an error that says why.
    pub async fn embed_query(
        &self,
        q: &str,
        instruction: Option<&str>,
    ) -> Result<Vec<f32>, EmbedError> {
        let text = match instruction {
            Some(i) => format!("Instruct: {i}\nQuery:{q}"),
            None => q.to_owned(),
        };
        let (reply, rx) = oneshot::channel();
        self.send(Cmd::Embed {
            texts: vec![text],
            question: true,
            gate: Gate::not_of_files(NotOfFiles::Question),
            caller: "question".to_owned(),
            reply,
        });
        let mut v = crate::clock::timeout(QUESTION_WAIT, self.answer(rx))
            .await
            .map_err(|_| {
                EmbedError(format!(
                    "{} did not answer the question within {} ms ({})",
                    self.spec.label,
                    QUESTION_WAIT.as_millis(),
                    state_word(&self.shared.seen.borrow().state)
                ))
            })??;
        v.pop()
            .ok_or_else(|| EmbedError("the engine answered no vector".into()))
    }

    /// TEXT's tokens as the engine's tokenizer counts them (the model's own, special tokens included, as the never-cut
    /// check counts): the engine started if it is not running, in a document request's turn. An error says why there is
    /// no count (refused, held, ended).
    pub async fn count_tokens(&self, text: &str, gate: &Gate) -> Result<usize, EmbedError> {
        let (reply, rx) = oneshot::channel();
        self.send(Cmd::Count {
            text: text.to_owned(),
            gate: gate.clone(),
            caller: caller_now(),
            reply,
        });
        self.answer(rx).await
    }

    /// The self-check's cosine: the engine started (or running) and its check passed; an error says why it was refused.
    pub async fn selfcheck(&self) -> Result<f32, EmbedError> {
        let (reply, rx) = oneshot::channel();
        self.send(Cmd::Check { reply });
        self.answer(rx).await
    }

    /// The port of the running engine, started when it does not run; the call counts as a use for its idle time.
    pub async fn port(&self) -> Result<u16, EmbedError> {
        // a job that needs the process: it starts it, and answers at once when it is up. An engine with no self-check
        // answers that job with an error, so the state says whether it runs
        let asked = self.selfcheck().await;
        match self.state() {
            EngineState::Ready { port, .. } => Ok(port),
            other => Err(asked
                .err()
                .unwrap_or_else(|| EmbedError(format!("the engine is {}", state_word(&other))))),
        }
    }

    /// A kept-warm engine ([`KeepWarm::Always`]) is started now, with no request: a start takes 0.5 to 1.7 s, past a
    /// question's [`QUESTION_WAIT`], so a first search that had to start it went without vectors. An engine that is not
    /// kept warm starts with its first request, as before. The start's end is the engine's state, as for any start.
    pub fn warm(&self) {
        if self.spec.keep_warm == KeepWarm::Always {
            self.send(Cmd::Warm);
        }
    }

    /// The machine is on battery: a kept-warm engine ends after its idle time, as an on-demand one, and starts again with
    /// a request, until [`LocalEngine::warm`].
    pub fn rest(&self) {
        if self.spec.keep_warm == KeepWarm::Always {
            self.send(Cmd::Rest);
        }
    }

    /// What the engine's process does now, in a word, from the owner's state (never from the setting alone):
    /// `starting`, `kept warm` (up, and set to stay up), `up` (up, and ended after idle time), `stopping`, `refused`,
    /// `stopped`.
    pub fn warmth(&self) -> &'static str {
        match self.state() {
            EngineState::Starting { .. } | EngineState::SelfChecking { .. } => "starting",
            EngineState::Ready { .. } if self.shared.seen.borrow().stay => "kept warm",
            EngineState::Ready { .. } => "up",
            EngineState::Draining => "stopping",
            EngineState::Refused { .. } => "refused",
            EngineState::Absent => "stopped",
        }
    }

    /// The engine ends for good (the hub's stop): its process ends (as [`LocalEngine::close`] does), then its owner's
    /// task, and every request after it is answered "has ended". A second stop finds nothing to do.
    pub async fn stop(&self) {
        if let Some(tx) = self.cmds.get() {
            let (reply, rx) = oneshot::channel();
            if tx.send(Cmd::Stop { reply }).is_ok() {
                annall::done(rx.await, "engine stop");
            }
        }
        let task = saman::lock(&self.task).take();
        if let Some(t) = task {
            // the owner returned after its reply; an owner still in its last step is ended here
            let r = t.stop().await;
            if r.as_ref()
                .is_err_and(|e| e.kind() != villa::Kind::Cancelled)
            {
                annall::done(r, "engine stop");
            }
        }
    }

    /// Ends the process, if one runs, also one that is starting (at once: F3c). A refusal stays: it ends at its
    /// `retry_at`.
    pub async fn close(&self) {
        let Some(tx) = self.cmds.get() else {
            return; // never asked: nothing runs
        };
        let (reply, rx) = oneshot::channel();
        if tx.send(Cmd::Close { reply }).is_ok() {
            annall::done(rx.await, "engine close");
        }
    }
}

impl Drop for LocalEngine {
    fn drop(&mut self) {
        if let Some(pid) = self.pid() {
            // SAFETY: kill(2) on the engine's own process group; its exit task reaps it (the owner, its queue gone, drops
            // what it holds too)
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
        gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(LocalEngine::embed_docs(self, texts, gate))
    }
}

impl super::engine_pool::Lane for LocalEngine {
    fn warmth(&self) -> Option<&'static str> {
        Some(LocalEngine::warmth(self))
    }

    fn count<'a>(
        &'a self,
        text: &'a str,
        gate: &'a Gate,
    ) -> BoxFuture<'a, Result<usize, EmbedError>> {
        Box::pin(self.count_tokens(text, gate))
    }

    fn holding(&self) -> Option<String> {
        LocalEngine::holding(self)
    }

    fn warm(&self) {
        LocalEngine::warm(self);
    }

    fn rest(&self) {
        LocalEngine::rest(self);
    }

    fn stop(&self) -> BoxFuture<'_, ()> {
        Box::pin(LocalEngine::stop(self))
    }

    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(LocalEngine::embed_docs(self, texts, gate))
    }

    fn query<'a>(
        &'a self,
        q: &'a str,
        instruction: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Vec<f32>, EmbedError>> {
        Box::pin(LocalEngine::embed_query(self, q, instruction))
    }
}

impl crate::embed::RecordEmbedder for LocalEngine {
    fn embed_records<'a>(
        &'a self,
        texts: &'a [String],
        judged: &'a crate::embed::Judged,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(async move { LocalEngine::embed_docs(self, texts, &judged.gate()).await })
    }
}

impl Embedder for LocalEngine {
    fn embed_query<'a>(
        &'a self,
        q: &'a str,
        instruction: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Vec<f32>, EmbedError>> {
        Box::pin(LocalEngine::embed_query(self, q, instruction))
    }

    fn embed<'a>(&'a self, _: &'a [String]) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        crate::embed::no_list_to_ask()
    }

    /// The fingerprint's hex: the key of the entity vectors it makes.
    fn model(&self) -> String {
        self.identity.fp.hex()
    }
}

mod reranker;
pub use reranker::{GatedRerank, RerankEngine, RerankSpec};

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
    fn the_minute_line_names_each_caller_with_its_counts_most_texts_first() {
        let mut usage = BTreeMap::new();
        assert_eq!(callers_text(&usage), None);
        usage.insert("history p1".to_owned(), (3, 12));
        usage.insert("tier2 p1".to_owned(), (40, 160));
        usage.insert("question".to_owned(), (2, 2));
        assert_eq!(
            callers_text(&usage).as_deref(),
            Some(
                "tier2 p1 requests 40 texts 160, history p1 requests 3 texts 12, question requests 2 texts 2"
            )
        );
    }

    #[test]
    fn only_the_warnings_and_errors_of_llama_servers_stderr_reach_the_log() {
        let text = "srv  load_model: loading model\n\
                    common_init_from_params: warning: no pooling set\n\
                    request: POST /v1/embeddings 127.0.0.1 200\n\
                    ggml_cuda_init: failed to initialize CUDA: no device\n";
        assert_eq!(
            warning_lines(text),
            [
                "common_init_from_params: warning: no pooling set",
                "ggml_cuda_init: failed to initialize CUDA: no device"
            ]
        );
        assert!(warning_lines("").is_empty());
    }

    #[test]
    fn the_context_is_the_longest_text_rounded_up_to_512() {
        assert_eq!(round_ctx(13, 8192), 512);
        assert_eq!(round_ctx(512, 8192), 512);
        assert_eq!(round_ctx(513, 8192), 1024);
        assert_eq!(round_ctx(9000, 8192), 8192);
    }

    #[test]
    fn the_engines_over_context_answer_is_a_text_over_the_tokens() {
        assert!(over_context(
            r#"{"error":{"code":400,"message":"the request exceeds the available context size, try increasing it","type":"exceed_context_size_error"}}"#
        ));
        assert!(over_context(
            r#"{"error":{"message":"input is too large to process. increase the physical batch size"}}"#
        ));
        assert!(!over_context(r#"{"error":{"message":"loading model"}}"#));
    }
}
