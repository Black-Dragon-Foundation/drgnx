//! The embed worker: `ratatoskr embed-worker`, a child process, the only one that opens a GPU; and the hub's side of
//! it, [`WorkerEmbedder`].
//!
//! The child reads JSON lines `{"id", "kind", "texts"[, "instruction"]}` (`kind` is `doc` or `query`) and writes
//! `{"id", "vectors"}` or `{"id", "error"}`. Its first line is `{"ready": {"device", "name", "why"}}`; a fallback to
//! the CPU path after a lost device writes `{"fallback": {"from", "reason"}}`. A `doc` request is tokenised first and
//! split into batches by the pacer's budget; a thread reads stdin, so a query that arrives during a request is
//! answered before that request's next batch. It runs at nice 10, caps its address space at 2 GiB once its model is
//! loaded on the CPU path, and on the GPU path (no cap can stand there) reads its peak resident memory (`getrusage`, on Linux and macOS) before
//! each batch: over 1.5 GiB it answers the request with the reason and `"exit": true` and exits, and the hub starts
//! a fresh worker for the next request. It exits after `--idle-ms` (300 s) without a request and at the end of its stdin, so a dead hub leaves no worker.
//!
//! Its device: `--device cpu`, or `auto` (`hrafn_embed::device`: a cached choice, otherwise measured, and the choice
//! written to `--device-cache`; one measured on battery has a mark and counts only there). With the `test-hooks` feature `gpu:NAME`
//! names an adapter and destroys that device after the first batch, `--test-park` announces `{"parked": n}` before
//! each later batch of a request and waits for a line, `--test-crash-once FILE` and `--test-crash-always` abort inside
//! a request, and `--test-power-root DIR` stands for `/sys`.

use super::power;
use super::send::{Gate, NotOfFiles};
use hrafn_embed::device::{self, Choice};
use hrafn_embed::fingerprint::Identity;
use hrafn_embed::pace::Pacer;
use hrafn_embed::{Device, EmbedFail, LocalEmbedder, ModelSpec, adapters};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;
use urdr::graph::search::{BoxFuture, EmbedError, Embedder};

/// How long the worker waits for a request before it exits and frees its model.
pub const IDLE: Duration = Duration::from_secs(300);

/// The address space the worker allows itself once its model is loaded on the CPU path.
const ADDRESS_CAP: u64 = 2 << 30;

/// The peak resident memory the worker allows itself on the GPU path, where no address-space cap can stand.
const RSS_CAP: u64 = 3 << 29;

/// The worker's priority.
const NICE: i32 = 10;

/// `--device`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceArg {
    Auto,
    Cpu,
    /// `gpu:NAME` (test-hooks only): that adapter, its device destroyed after the first batch.
    Gpu(String),
}

/// `embed-worker`'s arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerArgs {
    pub model: String,
    pub dir: PathBuf,
    pub threads: usize,
    pub device: DeviceArg,
    pub device_cache: PathBuf,
    pub idle_ms: Option<u64>,
    pub test: WorkerTest,
}

/// The test-hooks switches (all off in a release build).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkerTest {
    pub park: bool,
    pub crash_once: Option<PathBuf>,
    pub crash_always: bool,
    pub power_root: Option<PathBuf>,
    /// The resident-memory cap in MiB, in place of 1.5 GiB.
    pub rss_cap_mb: Option<u64>,
}

/// Half the cores, at least one: the CPU path's threads.
pub fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).max(1))
}

enum Msg {
    Line(Value),
    Bad(String),
    End,
}

struct Request {
    id: Value,
    query: bool,
    texts: Vec<String>,
    instruction: Option<String>,
}

fn request(v: Value) -> Result<Request, (Value, String)> {
    let id = v.get("id").cloned().unwrap_or(Value::Null);
    let query = match v.get("kind").and_then(Value::as_str) {
        Some("doc") => false,
        Some("query") => true,
        _ => return Err((id, "kind is doc or query".into())),
    };
    let texts = v
        .get("texts")
        .and_then(Value::as_array)
        .and_then(|a| {
            a.iter()
                .map(|t| t.as_str().map(str::to_string))
                .collect::<Option<Vec<_>>>()
        })
        .ok_or((id.clone(), "texts is a list of strings".to_string()))?;
    Ok(Request {
        id,
        query,
        texts,
        instruction: v
            .get("instruction")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

/// stdout, one JSON line at a time; a write that fails means the hub is gone.
struct Out(std::sync::Mutex<Box<dyn Write + Send>>);

impl Out {
    fn line(&self, v: &Value) -> bool {
        let mut o = saman::lock(&self.0);
        writeln!(o, "{v}").and_then(|()| o.flush()).is_ok()
    }
}

fn cap_address_space() {
    let lim = libc::rlimit {
        rlim_cur: ADDRESS_CAP,
        rlim_max: ADDRESS_CAP,
    };
    // SAFETY: setrlimit reads the struct it is given and changes only this process's limit.
    if unsafe { libc::setrlimit(libc::RLIMIT_AS, &lim) } != 0 {
        annall::err_line(&format!(
            "embed-worker: the address-space cap was refused: {}",
            std::io::Error::last_os_error()
        ));
    }
}

/// This process's peak resident memory in bytes: `getrusage`'s `ru_maxrss`, which is the kernel's high-water mark
/// (Linux's `VmHWM`) in KiB on Linux and in bytes on macOS.
fn peak_rss() -> Option<u64> {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: getrusage fills the struct it is given and reads nothing else.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: the call succeeded, so the struct is filled.
    let max = u64::try_from(unsafe { usage.assume_init() }.ru_maxrss).ok()?;
    Some(if cfg!(target_os = "macos") {
        max
    } else {
        max << 10
    })
}

fn lower_priority() {
    // SAFETY: setpriority changes only this process's nice value.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, NICE);
    }
}

/// The device `auto` chooses, and the cache written when it was measured.
fn auto(b: &saman::Blocking, spec: &'static ModelSpec, args: &WorkerArgs) -> Choice {
    let root = args
        .test
        .power_root
        .clone()
        .unwrap_or_else(|| PathBuf::from(power::SYS));
    let battery = power::on_battery(b, &root);
    let cached = eitri::fs::read_to_string(b, &args.device_cache)
        .ok()
        .and_then(|t| Choice::parse(&t))
        .filter(|c| battery || !c.battery);
    let order = device::order(&adapters());
    let mut probe = |d: &Device| device::probe(b, spec, &args.dir, d);
    let mut choice = device::choose(spec.id, &order, cached.as_ref(), &mut probe, args.threads);
    let measured = cached.as_ref().is_none_or(|c| c.key != choice.key);
    if measured {
        choice.battery = battery;
    }
    // no usable device on battery (a GPU that did not wake) is no answer to keep: the next start looks again
    if measured && (choice.usable || !battery) {
        let tmp = args.device_cache.with_extension("json.tmp");
        let written = args
            .device_cache
            .parent()
            .map_or(Ok(()), |p| eitri::fs::create_dir_all(b, p))
            .and_then(|()| eitri::fs::write(b, &tmp, choice.to_json()))
            .and_then(|()| eitri::fs::rename(b, &tmp, &args.device_cache));
        if let Err(e) = written {
            annall::err_line(&format!(
                "embed-worker: the device choice was not cached: {e}"
            ));
        }
    }
    choice
}

fn device_name(d: &Device) -> (&'static str, String) {
    match d {
        Device::Cpu { threads } => ("cpu", format!("CPU, {threads} threads")),
        Device::Gpu { adapter } => ("gpu", adapter.clone()),
    }
}

/// The worker: what `main` runs for `embed-worker`, before any tokio runtime. Its exit code.
pub fn run(b2: &saman::Blocking, args: WorkerArgs) -> i32 {
    lower_priority();
    let Some(spec) = super::model(&args.model) else {
        annall::err_line(&format!("embed-worker: no model {:?}", args.model));
        return 2;
    };
    let out = Out(std::sync::Mutex::new(Box::new(annall::raw_out())));
    let cpu = Device::Cpu {
        threads: args.threads.max(1),
    };
    let (mut choice, lose_after_first) = match &args.device {
        DeviceArg::Cpu => (
            Choice {
                device: cpu.clone(),
                key: String::new(),
                why: "the CPU path, as asked".into(),
                usable: true,
                battery: false,
            },
            false,
        ),
        DeviceArg::Gpu(name) => (
            Choice {
                device: Device::Gpu {
                    adapter: name.clone(),
                },
                key: String::new(),
                why: "the adapter the test named".into(),
                usable: true,
                battery: false,
            },
            true,
        ),
        DeviceArg::Auto => (auto(b2, spec, &args), false),
    };
    let mut embedder = if choice.usable {
        match LocalEmbedder::load(b2, spec, &args.dir, &choice.device) {
            Ok(e) => Some(e),
            Err(e) if choice.device != cpu => {
                choice.why = format!(
                    "{}; {} did not load ({e}): the CPU path",
                    choice.why,
                    device_name(&choice.device).1
                );
                choice.device = cpu.clone();
                LocalEmbedder::load(b2, spec, &args.dir, &cpu)
                    .map_err(|e| {
                        choice.why = format!("{}; the CPU path did not load: {e}", choice.why)
                    })
                    .ok()
            }
            Err(e) => {
                choice.why = format!("{}; the CPU path did not load: {e}", choice.why);
                None
            }
        }
    } else {
        None
    };
    // On the CPU path only: a Vulkan driver maps far more address space than it uses (llvmpipe could not start a
    // thread under the cap), so the GPU path runs uncapped until a measured rule replaces this
    if embedder.is_some() && !matches!(choice.device, Device::Gpu { .. }) {
        cap_address_space();
    }
    let (kind, name) = device_name(&choice.device);
    if !out.line(&json!({"ready": {"device": kind, "name": name, "why": choice.why}})) {
        return 0;
    }

    let (tx, rx) = channel();
    annall::done(
        saman::spawn_thread("ratatoskr:worker", move |_b| {
            for line in BufReader::new(std::io::stdin()).lines() {
                let Ok(line) = line else { break };
                let msg = match serde_json::from_str::<Value>(&line) {
                    Ok(v) => Msg::Line(v),
                    Err(e) => Msg::Bad(e.to_string()),
                };
                if tx.send(msg).is_err() {
                    return;
                }
            }
            annall::done(tx.send(Msg::End), "tx send");
        }),
        "thread",
    );

    let mut w = Work {
        spec,
        dir: &args.dir,
        cpu,
        on_gpu: matches!(choice.device, Device::Gpu { .. }),
        lose_after_first,
        lost: false,
        over_cap: false,
        embedder: embedder.take(),
        refusal: choice.why.clone(),
        pacer: Pacer::new(),
        queue: VecDeque::new(),
        rx,
        out,
        test: args.test.clone(),
    };
    let idle = args.idle_ms.map_or(IDLE, Duration::from_millis);
    loop {
        let next = match w.queue.iter().position(|r| r.query) {
            Some(i) => w.queue.remove(i),
            None => w.queue.pop_front(),
        };
        let r = match next {
            Some(r) => r,
            None => match saman::recv_timeout(b2, &w.rx, idle) {
                Ok(m) => match w.take(m) {
                    Some(()) => continue,
                    None => return 0,
                },
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return 0,
            },
        };
        if !w.serve(b2, r) {
            return 0;
        }
    }
}

struct Work<'a> {
    spec: &'static ModelSpec,
    dir: &'a Path,
    cpu: Device,
    on_gpu: bool,
    lose_after_first: bool,
    lost: bool,
    /// The GPU path's memory passed its cap: the request in hand is answered with the reason and the worker exits.
    over_cap: bool,
    embedder: Option<LocalEmbedder>,
    /// Why there is no embedder, when there is none.
    refusal: String,
    pacer: Pacer,
    queue: VecDeque<Request>,
    rx: Receiver<Msg>,
    out: Out,
    test: WorkerTest,
}

impl Work<'_> {
    /// One message into the queue; none at the end of stdin.
    fn take(&mut self, m: Msg) -> Option<()> {
        match m {
            Msg::Line(v) => match request(v) {
                Ok(r) => self.queue.push_back(r),
                Err((id, e)) => {
                    self.out.line(&json!({"id": id, "error": e}));
                }
            },
            Msg::Bad(e) => {
                self.out
                    .line(&json!({"id": null, "error": format!("not JSON: {e}")}));
            }
            Msg::End => return None,
        }
        Some(())
    }

    /// Serves one request; false when the hub is gone.
    fn serve(&mut self, b: &saman::Blocking, r: Request) -> bool {
        if !r.query {
            self.crash_hooks(b);
        }
        let answer = match self.vectors(b, &r) {
            Ok(Some(v)) => json!({"id": r.id, "vectors": v}),
            Ok(None) => return false,
            // "exit": the hub starts the next worker at once, not after this one's pipe closes
            Err(e) if self.over_cap => json!({"id": r.id, "error": e, "exit": true}),
            Err(e) => json!({"id": r.id, "error": e}),
        };
        self.out.line(&answer) && !self.over_cap
    }

    fn crash_hooks(&self, b: &saman::Blocking) {
        if self.test.crash_always {
            std::process::abort();
        }
        if let Some(marker) = &self.test.crash_once
            && !eitri::fs::present(b, marker)
        {
            annall::done(
                eitri::fs::write(b, marker, b"crashed\n"),
                "eitri::fs::write",
            );
            std::process::abort();
        }
    }

    /// R's vectors, in order; `Ok(None)` when the hub went away in between.
    fn vectors(
        &mut self,
        b: &saman::Blocking,
        r: &Request,
    ) -> Result<Option<Vec<Vec<f32>>>, String> {
        let Some(e) = self.embedder.as_ref() else {
            return Err(format!("no device can embed: {}", self.refusal));
        };
        let lists: Vec<Vec<u32>> = r
            .texts
            .iter()
            .map(|t| {
                if r.query {
                    e.encode_query(t, r.instruction.as_deref())
                } else {
                    e.encode_doc(t)
                }
            })
            .collect();
        let mut out = Vec::with_capacity(lists.len());
        let (mut at, mut batch_no) = (0, 0u64);
        while at < lists.len() {
            if !r.query {
                if batch_no > 0 && !self.between_batches(b, batch_no) {
                    return Ok(None);
                }
                if let Some(msg) = self.rss_over_cap() {
                    self.over_cap = true;
                    return Err(msg);
                }
            }
            let lens: Vec<usize> = lists[at..].iter().map(Vec::len).collect();
            // On the CPU path one text is a batch of its own: a pass takes long there, and a waiting question is served
            // before the next text. On the GPU path the pacer sizes the batch by the stall limit.
            let n = match (r.query, self.on_gpu) {
                (true, _) => lens.len(),
                (false, true) => self.pacer.take(&lens),
                (false, false) => 1,
            };
            let batch = &lists[at..at + n];
            let e = self.embedder.as_mut().expect("checked above");
            match e.embed_ids(batch) {
                Ok(f) => {
                    self.pacer.observe(f.worst_submit);
                    out.extend(f.vectors);
                    at += n;
                    batch_no += 1;
                    if self.lose_after_first && !self.lost {
                        self.lost = true;
                        e.lose_device();
                    }
                }
                Err(EmbedFail::DeviceLost(reason)) if self.on_gpu => {
                    if !self.fall_back(b, &reason) {
                        return Err(format!(
                            "the GPU was lost ({reason}) and the CPU path did not load"
                        ));
                    }
                }
                Err(EmbedFail::DeviceLost(m) | EmbedFail::Other(m)) => return Err(m),
            }
        }
        Ok(Some(out))
    }

    /// Between two batches of a doc request: the queries that arrived meanwhile are answered first. False when the hub
    /// went away.
    fn between_batches(&mut self, b: &saman::Blocking, batch_no: u64) -> bool {
        if self.test.park {
            if !self.out.line(&json!({ "parked": batch_no })) {
                return false;
            }
            match saman::recv(b, &self.rx) {
                Ok(m) => {
                    if self.take(m).is_none() {
                        return false;
                    }
                }
                Err(_) => return false,
            }
        }
        while let Ok(m) = self.rx.try_recv() {
            if self.take(m).is_none() {
                return false;
            }
        }
        while let Some(i) = self.queue.iter().position(|q| q.query) {
            let q = self.queue.remove(i).expect("found");
            if !self.serve(b, q) {
                return false;
            }
        }
        true
    }

    /// On the GPU path, the reason to stop when the peak resident memory is over the cap.
    fn rss_over_cap(&self) -> Option<String> {
        let cap = self.test.rss_cap_mb.map_or(RSS_CAP, |mb| mb << 20);
        let peak = peak_rss().filter(|p| self.on_gpu && *p > cap)?;
        Some(format!(
            "the embed worker's memory ({} MiB) is over its {} MiB cap on the GPU path; it exits and the next request starts a fresh one",
            peak >> 20,
            cap >> 20
        ))
    }

    /// The GPU is gone: the CPU path from now on, said first.
    fn fall_back(&mut self, b: &saman::Blocking, reason: &str) -> bool {
        self.on_gpu = false;
        self.embedder = None;
        match LocalEmbedder::load(b, self.spec, self.dir, &self.cpu) {
            Ok(e) => {
                self.embedder = Some(e);
                self.out
                    .line(&json!({"fallback": {"from": "gpu", "reason": reason}}));
                true
            }
            Err(e) => {
                self.refusal =
                    format!("the GPU was lost ({reason}) and the CPU path did not load: {e}");
                false
            }
        }
    }
}

// ---- the hub's side ----

/// What the hub starts a worker with.
#[derive(Clone, Debug)]
pub struct WorkerSpec {
    /// The `ratatoskr` binary.
    pub exe: PathBuf,
    pub model: String,
    /// The model's directory in the cache.
    pub dir: PathBuf,
    /// `<cache>/models/device.json`.
    pub device_cache: PathBuf,
    pub threads: usize,
    pub idle_ms: Option<u64>,
    /// The sysfs root (`/sys`): on battery the worker starts with `--device cpu` when the settings keep it off the GPU
    /// ([`Core::set_gpu_on_battery`]).
    pub power_root: PathBuf,
    /// Arguments after the hub's own (test-hooks switches); the last `--device` counts.
    pub test_args: Vec<String>,
    /// The stop tree the worker's owner of turns starts in.
    pub owners: saman::tree::Tree,
}

/// Which worker a request wants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Auto,
    Cpu,
}

impl Mode {
    fn arg(self) -> &'static str {
        match self {
            Mode::Auto => "auto",
            Mode::Cpu => "cpu",
        }
    }
}

/// What the hub knows of its worker, for `search/status` and the doctor.
#[derive(Clone, Debug, Default)]
pub struct WorkerFacts {
    pub spawns: u32,
    pub crashes: u32,
    /// The `--device` the last worker was started with.
    pub device_arg: Option<String>,
    /// The last worker's `ready` object.
    pub ready: Option<Value>,
    /// The fallback the last worker reported: set by its `fallback` line, gone when the next worker says `ready` (a worker
    /// that starts again chooses its device anew, so the fact must not outlive the worker it is about).
    pub fallback: Option<Value>,
}

impl WorkerFacts {
    /// Takes the worker's line V when it is about the worker itself (`ready` or `fallback`); false for any other line.
    pub fn note(&mut self, v: &Value) -> bool {
        if let Some(r) = v.get("ready") {
            self.ready = Some(r.clone());
            self.fallback = None;
            return true;
        }
        if let Some(fb) = v.get("fallback") {
            self.fallback = Some(fb.clone());
            return true;
        }
        false
    }

    /// Why the worker runs on the CPU path after a lost device; none while it runs on the device it chose.
    pub fn fallback_reason(&self) -> Option<String> {
        let fb = self.fallback.as_ref()?;
        Some(
            fb.get("reason")
                .and_then(Value::as_str)
                .unwrap_or("no reason given")
                .to_owned(),
        )
    }
}

enum Reply {
    Vectors(Vec<Vec<f32>>),
    Error(String),
    Crashed,
}

#[derive(Default)]
struct Pending {
    waiting: HashMap<u64, oneshot::Sender<Reply>>,
    dead: bool,
    /// The worker said it is leaving (its idle time is over): its end is no crash.
    left: bool,
    /// The supervisor was told how this worker ended.
    told: bool,
}

/// A running worker: its stdin, and the answers its reader thread hands out.
struct Live {
    stdin: Option<std::process::ChildStdin>,
    pending: Arc<Mutex<Pending>>,
    mode: Mode,
    /// The worker's process id: the hub's stop ends it ([`WorkerEmbedder::stop`]).
    pid: u32,
    /// The reader thread, which ends with the child: joined by the stop.
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Live {
    fn dead(&self) -> bool {
        {
            let p = saman::lock(&self.pending);
            p.dead
        }
    }
}

/// The hub's handle on its embed worker: started on demand, one request line at a time, answers matched by id, so a
/// query can go while a doc request is in flight. A worker that dies inside a request is started again and the request
/// sent again, once.
pub struct WorkerEmbedder {
    core: Arc<Core>,
    /// Runs each attach (the check, the start and the send of one request) and each end of the worker, one at a time.
    turns: saman::ordered::Ordered,
}

impl std::ops::Deref for WorkerEmbedder {
    type Target = Core;

    fn deref(&self) -> &Core {
        &self.core
    }
}

/// The worker's state: what a turn of [`WorkerEmbedder`] works on.
pub struct Core {
    spec: WorkerSpec,
    /// The worker, in its slot between the turns: a turn takes it out and puts it back.
    live: Mutex<Option<Live>>,
    facts: Arc<Mutex<WorkerFacts>>,
    next: AtomicU64,
    /// Whether a worker on battery takes the measured device ([`Core::set_gpu_on_battery`]).
    gpu_on_battery: std::sync::atomic::AtomicBool,
    /// [`WorkerEmbedder::stop`] ran: no request starts a worker again.
    stopped: std::sync::atomic::AtomicBool,
    /// The worker's process under the supervisor (transient: an idle exit is no crash). Each crash is one restart; the
    /// retry of a request once stays as it is. Its state is written by [`WorkerEmbedder::spawned`] and
    /// [`WorkerEmbedder::ended`] only.
    sup: Arc<Mutex<saman::supervise::Supervised>>,
}

impl WorkerEmbedder {
    /// The handle on the worker of SPEC, its owner of turns started in `spec.owners` (on the runtime the caller runs
    /// in) before the first request.
    pub fn new(spec: WorkerSpec) -> WorkerEmbedder {
        let turns = saman::ordered::Ordered::new("embed-worker-turns");
        turns.start(&spec.owners);
        WorkerEmbedder {
            core: Arc::new(Core {
                spec,
                live: Mutex::new(None),
                facts: Arc::new(Mutex::new(WorkerFacts::default())),
                next: AtomicU64::new(1),
                gpu_on_battery: std::sync::atomic::AtomicBool::new(true),
                stopped: std::sync::atomic::AtomicBool::new(false),
                sup: Arc::new(Mutex::new(saman::supervise::Supervised::new(
                    "embed-worker",
                    saman::supervise::Policy::on_spawn(saman::supervise::Restart::Transient),
                ))),
            }),
            turns,
        }
    }
}

impl Core {
    /// A worker process was started.
    fn spawned(&self) {
        saman::lock(&self.sup).started();
    }

    /// The supervisor is told how the worker of PENDING ended: [`tell_end`].
    fn ended(&self, pending: &Mutex<Pending>) {
        tell_end(&self.sup, pending);
    }

    pub fn model(&self) -> &str {
        &self.spec.model
    }

    /// The worker's place under the supervisor (`saman::supervise`).
    pub fn child_state(&self) -> saman::supervise::ChildState {
        saman::lock(&self.sup).state()
    }

    pub fn facts(&self) -> WorkerFacts {
        {
            let f = saman::lock(&self.facts);
            f.clone()
        }
    }

    /// Whether a worker that starts on battery takes the measured device, as on AC (ON, the default), or the CPU path
    /// ([`super::engine_setup::builtin_gpu_on_battery`] reads it from the settings). Applies at the next request.
    pub fn set_gpu_on_battery(&self, on: bool) {
        self.gpu_on_battery.store(on, Ordering::Relaxed);
    }

    /// The power rule's mode: the battery is read on a blocking thread (a read it cannot make counts as mains), and only
    /// when the settings keep the worker off the GPU there.
    async fn power_mode(&self) -> Mode {
        if self.gpu_on_battery.load(Ordering::Relaxed) {
            return Mode::Auto;
        }
        let root = self.spec.power_root.clone();
        let battery = crate::clock::blocking(move |b| power::on_battery(b, &root))
            .await
            .unwrap_or(false);
        if battery { Mode::Cpu } else { Mode::Auto }
    }

    async fn spawn(&self, mode: Mode) -> Result<Live, EmbedError> {
        let s = &self.spec;
        let mut cmd = crate::proc::Command::new(&s.exe);
        cmd.arg("embed-worker")
            .args(["--model", &s.model, "--device", mode.arg()])
            .arg("--dir")
            .arg(&s.dir)
            .arg("--threads")
            .arg(s.threads.to_string())
            .arg("--device-cache")
            .arg(&s.device_cache);
        if let Some(ms) = s.idle_ms {
            cmd.arg("--idle-ms").arg(ms.to_string());
        }
        #[cfg(feature = "test-hooks")]
        cmd.arg("--test-power-root").arg(&s.power_root);
        cmd.args(&s.test_args);
        self.spawned();
        // the start waits for the child to exec: on the FS class, never this task's thread
        let started = crate::clock::blocking(move |b| {
            cmd.spawn(
                b,
                crate::proc::Io::Pipe,
                crate::proc::Io::Pipe,
                crate::proc::Io::Inherit,
            )
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r.map_err(|e| e.to_string()));
        let mut child = started.map_err(|e| {
            // a start that gave no process is a crash of the child
            saman::lock(&self.sup).ended(false);
            EmbedError(format!("the embed worker did not start: {e}"))
        })?;
        {
            let mut f = saman::lock(&self.facts);
            f.spawns += 1;
            f.device_arg = Some(mode.arg().into());
            f.ready = None;
        }
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("piped");
        let pid = child.id();
        let pending = Arc::new(Mutex::new(Pending::default()));
        let (theirs, facts, sup) = (pending.clone(), self.facts.clone(), self.sup.clone());
        // A thread, not a task: it waits on the child's pipe, outside the hub's clock, and ends with the child.
        let thread = match saman::spawn_thread("ratatoskr:worker", move |_b| {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let Ok(v) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                answer(&theirs, &facts, v);
            }
            // its pipe is closed: it is going or gone. Its status says how: 0 is its own end (the idle time), anything
            // else (a signal, a code) a crash. The supervisor is told before any waiting request hears of it.
            let status = child.wait();
            let clean = status.as_ref().is_ok_and(|s| s.success());
            annall::done(status, "worker");
            {
                let mut p = saman::lock(&theirs);
                p.dead = true;
                p.left |= clean;
            }
            tell_end(&sup, &theirs);
            {
                let mut p = saman::lock(&theirs);
                for (_, w) in p.waiting.drain() {
                    annall::done(w.send(Reply::Crashed), "w send");
                }
            }
        }) {
            Ok(t) => Some(t),
            Err(e) => {
                tracing::warn!("search: the embed worker's reader thread did not start: {e}");
                None
            }
        };
        Ok(Live {
            stdin,
            pending,
            mode,
            pid,
            thread,
        })
    }

    /// The worker in the slot taken out for one turn ([`Core::attached`]) and put back after it.
    async fn attach(
        &self,
        id: u64,
        line: &str,
        mode: Option<Mode>,
        gate: &Gate,
    ) -> Result<(oneshot::Receiver<Reply>, Arc<Mutex<Pending>>), EmbedError> {
        let mut live = saman::lock(&self.live).take();
        let out = self.attached(&mut live, id, line, mode, gate).await;
        *saman::lock(&self.live) = live;
        out
    }

    /// The worker LIVE running (started first when none runs or the running one is of another mode) and the request LINE
    /// sent to it: the reply's receiver and the worker's pending map.
    async fn attached(
        &self,
        live: &mut Option<Live>,
        id: u64,
        line: &str,
        mode: Option<Mode>,
        gate: &Gate,
    ) -> Result<(oneshot::Receiver<Reply>, Arc<Mutex<Pending>>), EmbedError> {
        if self.stopped.load(Ordering::SeqCst) {
            return Err(EmbedError("the embed worker has ended with the hub".into()));
        }
        if live
            .as_ref()
            .is_some_and(|l| l.dead() || mode.is_some_and(|m| m != l.mode))
        {
            if let Some(l) = live.as_ref() {
                self.ended(&l.pending);
            }
            *live = None; // its stdin closes: that worker exits after what it is doing
        }
        if live.is_none() {
            // down for its crashes: no start until the hub restarts, and the request has the reason
            if let Some(why) = saman::lock(&self.sup).refusal() {
                return Err(EmbedError(why));
            }
            let m = match mode {
                Some(m) => m,
                None => self.power_mode().await,
            };
            *live = Some(self.spawn(m).await?);
        }
        let l = live.as_mut().expect("started");
        // the last look, after the wait for a turn and for the worker's start: the line is written next. The worker is
        // the hub's own child, and what waits in its input is not asked about again.
        let _permit = gate.may().await.map_err(|held| EmbedError(held.0))?;
        let (tx, rx) = oneshot::channel();
        {
            let mut p = saman::lock(&l.pending);
            p.waiting.insert(id, tx);
        }
        let sent = l.stdin.as_mut().is_some_and(|s| {
            s.write_all(line.as_bytes())
                .and_then(|()| s.flush())
                .is_ok()
        });
        if !sent {
            let mut p = saman::lock(&l.pending);
            p.dead = true;
            if let Some(w) = p.waiting.remove(&id) {
                annall::done(w.send(Reply::Crashed), "w send");
            }
        }
        Ok((rx, l.pending.clone()))
    }
}

impl WorkerEmbedder {
    /// One request, its worker started first when none runs or the running one is of another mode (MODE none: any
    /// running worker will do). A crash inside the request starts another worker and sends it again, once.
    async fn call(
        &self,
        query: bool,
        texts: &[String],
        instruction: Option<&str>,
        mode: Option<Mode>,
        gate: &Gate,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let line = json!({"id": id, "kind": if query { "query" } else { "doc" }, "texts": texts, "instruction": instruction})
            .to_string()
            + "\n";
        for _ in 0..2 {
            let (core, line, gate) = (self.core.clone(), line.clone(), gate.clone());
            let attached = self
                .turns
                .run(async move { core.attach(id, &line, mode, &gate).await })
                .await
                .map_err(|e| EmbedError(e.to_string()))??;
            let (reply, pending) = attached;
            match crate::clock::real(reply).await {
                Ok(Reply::Vectors(v)) => return Ok(v),
                Ok(Reply::Error(e)) => return Err(EmbedError(e)),
                Ok(Reply::Crashed) | Err(_) => {
                    {
                        let mut f = saman::lock(&self.facts);
                        f.crashes += 1;
                    }
                    // a crash is one restart of the supervised child, told when it happens
                    self.ended(&pending);
                    tracing::warn!(
                        "search: the embed worker of {} crashed in a request",
                        self.spec.model
                    );
                }
            }
        }
        Err(EmbedError(format!(
            "the embed worker of {} crashed twice in one request",
            self.spec.model
        )))
    }

    /// Document vectors, by the power rule ([`Core::power_mode`]); OVERRIDING (`search/index` with `now`) takes `--device
    /// auto` whatever the rule says.
    pub async fn embed_docs(
        &self,
        texts: &[String],
        overriding: bool,
        gate: &Gate,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        let mode = if overriding {
            Mode::Auto
        } else {
            self.power_mode().await
        };
        self.call(false, texts, None, Some(mode), gate).await
    }

    /// A query's vector: a running worker answers it, whatever its device; otherwise one is started by the power rule
    /// ([`Core::power_mode`]).
    pub async fn embed_query(
        &self,
        q: &str,
        instruction: Option<&str>,
    ) -> Result<Vec<f32>, EmbedError> {
        let gate = Gate::not_of_files(NotOfFiles::Question);
        let mut v = self
            .call(true, &[q.to_string()], instruction, None, &gate)
            .await?;
        v.pop()
            .ok_or_else(|| EmbedError("the worker gave no vector".into()))
    }

    /// The worker ends for good (the hub's stop): its process is killed (what it embeds now is lost with the hub), and
    /// its reader thread is joined. No request starts one again that the caller does not ask for. Nothing to do when no
    /// worker runs.
    pub async fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        // after the attach that runs now: it puts its worker in the slot, and the stop takes it from there
        let core = self.core.clone();
        let live = self
            .turns
            .run(async move { saman::lock(&core.live).take() })
            .await
            .unwrap_or(None);
        let Some(mut l) = live else { return };
        self.ended(&l.pending);
        if !l.dead() {
            // SAFETY: SIGKILL to the pid of the worker this handle started, which its reader thread has not reaped (it
            // sets `dead` after the wait); that thread reaps it.
            unsafe { libc::kill(l.pid as libc::pid_t, libc::SIGKILL) };
        }
        drop(l.stdin.take());
        if let Some(t) = l.thread.take() {
            annall::done(
                crate::clock::blocking(move |b| annall::done(saman::join(b, t), "worker")).await,
                "worker stop",
            );
        }
    }

    /// Ends the worker (its stdin closes): a power change, or the project's end.
    pub async fn close(&self) {
        let core = self.core.clone();
        let ended = self
            .turns
            .run(async move {
                let old = saman::lock(&core.live).take();
                if let Some(l) = &old {
                    core.ended(&l.pending);
                }
                // its stdin closes: that worker exits after what it is doing
                drop(old);
            })
            .await;
        if let Err(e) = ended {
            tracing::debug!("search: the embed worker's end was not run: {e}");
        }
    }
}

/// The supervisor is told how the worker of PENDING ended, once: on purpose when it said it is leaving or left with
/// status 0 (its idle time), or when it still lives and is replaced or closed; else a crash.
fn tell_end(sup: &Mutex<saman::supervise::Supervised>, pending: &Mutex<Pending>) {
    let normal = {
        let mut p = saman::lock(pending);
        if p.told {
            return;
        }
        p.told = true;
        p.left || !p.dead
    };
    saman::lock(sup).ended(normal);
}

fn answer(pending: &Mutex<Pending>, facts: &Mutex<WorkerFacts>, v: Value) {
    if saman::lock(facts).note(&v) {
        if let Some(fb) = v.get("fallback") {
            tracing::warn!("search: the embed worker fell back to the CPU path: {fb}");
        }
        return;
    }
    let Some(id) = v.get("id").and_then(Value::as_u64) else {
        return;
    };
    if v.get("exit").and_then(Value::as_bool) == Some(true) {
        // the worker is leaving (on purpose): the next request starts another
        {
            let mut p = saman::lock(pending);
            p.dead = true;
            p.left = true;
        }
    }
    let reply = match (v.get("vectors"), v.get("error")) {
        (Some(vs), _) => serde_json::from_value::<Vec<Vec<f32>>>(vs.clone()).map_or_else(
            |e| Reply::Error(format!("bad vectors: {e}")),
            Reply::Vectors,
        ),
        (None, Some(e)) => Reply::Error(e.as_str().unwrap_or("error").to_string()),
        (None, None) => Reply::Error("an answer with neither vectors nor error".into()),
    };
    if let Some(w) = saman::lock(pending).waiting.remove(&id) {
        annall::done(w.send(reply), "w send");
    }
}

impl WorkerEmbedder {
    /// The built-in model's identity: its table row's record, which it knows without asking the worker.
    pub fn identity(&self) -> Option<Identity> {
        super::model(&self.spec.model).map(super::builtin_identity)
    }
}

impl super::DocEmbedder for WorkerEmbedder {
    fn identity(&self) -> Option<Identity> {
        WorkerEmbedder::identity(self)
    }

    /// The built-in worker is started on demand and always answers.
    fn probe(&self) -> BoxFuture<'_, Result<Identity, EmbedError>> {
        Box::pin(async move {
            WorkerEmbedder::identity(self)
                .ok_or_else(|| EmbedError(format!("no model {}", self.spec.model)))
        })
    }

    fn source_id(&self) -> String {
        "builtin".into()
    }

    fn source_kind(&self) -> super::sources::SourceKind {
        super::sources::SourceKind::Builtin
    }

    fn embed_docs<'a>(
        &'a self,
        texts: &'a [String],
        overriding: bool,
        gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(WorkerEmbedder::embed_docs(self, texts, overriding, gate))
    }
}

impl crate::embed::RecordEmbedder for WorkerEmbedder {
    fn embed_records<'a>(
        &'a self,
        texts: &'a [String],
        judged: &'a crate::embed::Judged,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(async move { self.embed_docs(texts, false, &judged.gate()).await })
    }
}

impl Embedder for WorkerEmbedder {
    fn embed_query<'a>(
        &'a self,
        q: &'a str,
        instruction: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Vec<f32>, EmbedError>> {
        Box::pin(WorkerEmbedder::embed_query(self, q, instruction))
    }

    fn embed<'a>(&'a self, _: &'a [String]) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        crate::embed::no_list_to_ask()
    }

    /// The fingerprint's hex: the key of the entity vectors the built-in model makes.
    fn model(&self) -> String {
        WorkerEmbedder::identity(self).map_or_else(|| self.spec.model.clone(), |i| i.fp.hex())
    }
}
