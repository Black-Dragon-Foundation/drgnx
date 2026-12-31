//! The reranking lane (one-engine design §3 Layer 3, item 4): the same `llama-server` the embedder runs, started with
//! `--reranking --pooling rank` on the embedder's own GPU, answering `POST /v1/rerank` through [`LlamaRerank`].
//!
//! - **GPU only.** A lane with no GPU device (the CPU engine, or none) is refused with the reason; there is no CPU
//!   fallback.
//! - **One owner.** The process is [`RerankEngine`]'s alone, one turn at a time (an ordered owner): a request starts it when it is not running
//!   (or died), and it is killed with the hub or when this is dropped. It keeps its video memory while it lives.
//! - **Proved before use.** Each start asks the install check ([`hrafn::rerank::check_installable`]): a GGUF without its
//!   rerank template scores every pair alike and is refused for good (until the hub restarts), never used.

use super::{
    ENV, ENV_PREFIXES, Ordering, PathBuf, Running, START_POLL, START_WAIT, end, http, port_in,
};
use crate::search::engine_hold;
use crate::search::engine_limits::{self, Limits};
use crate::search::rerank::LlamaRerank;
use crate::search::send::{Gate, NotOfFiles};
use hrafn::rerank::{BoxFuture, RerankError, Reranker, check_installable};
use std::ffi::OsString;
use std::sync::{Arc, Mutex};

/// The lane's context in tokens.
const CONTEXT: u32 = 8192;

/// What the reranking lane runs.
pub struct RerankSpec {
    /// `llama-server`.
    pub exe: PathBuf,
    pub gguf: PathBuf,
    /// The GPU it is pinned to (a llama.cpp device id); none or `none`: refused.
    pub device: Option<String>,
    pub limits: Limits,
    /// `systemd-run`, when the user's manager is there to hold the CPU and memory limits.
    pub systemd: Option<PathBuf>,
    /// The stop tree the lane's owner of turns starts in.
    pub owners: saman::tree::Tree,
    /// Asked when the device has not the memory for the lane at a start, as [`super::EngineSpec::make_room`].
    pub make_room: Option<super::MakeRoom>,
    /// The read of the device's free video memory, as [`super::EngineSpec::free`].
    pub free: Option<engine_hold::FreeFn>,
    /// The GPU facts every engine shares.
    pub devices: Arc<engine_hold::Devices>,
}

/// The reranking lane's handle.
pub struct RerankEngine {
    spec: Arc<RerankSpec>,
    /// The server, in its slot between the turns of `turns`: a turn (a start, a check, an end) takes it out, works on
    /// it, and puts it back.
    live: Arc<Mutex<Option<Running>>>,
    /// Runs the turns on the server, one at a time.
    turns: saman::ordered::Ordered,
    /// Why the lane is not used (no GPU, the install check refused the file); kept until the hub restarts.
    refused: Arc<Mutex<Option<String>>>,
}

impl RerankEngine {
    /// The lane of SPEC, its owner of turns started in `spec.owners` (on the runtime the caller runs in) before the
    /// first request.
    pub fn new(spec: RerankSpec) -> RerankEngine {
        let turns = saman::ordered::Ordered::new("reranker");
        turns.start(&spec.owners);
        RerankEngine {
            spec: Arc::new(spec),
            live: Arc::new(Mutex::new(None)),
            turns,
            refused: Arc::new(Mutex::new(None)),
        }
    }

    /// The port of the running server, started (and proved) when it is not running.
    async fn port(&self) -> Result<u16, RerankError> {
        if let Some(why) = saman::lock(&self.refused).clone() {
            return Err(RerankError(why));
        }
        let (spec, live, refused) = (self.spec.clone(), self.live.clone(), self.refused.clone());
        self.turns
            .run(async move {
                let mut running = saman::lock(&live).take();
                let port = serve(&spec, &refused, &mut running).await;
                *saman::lock(&live) = running;
                port
            })
            .await
            .map_err(|e| RerankError(e.to_string()))?
    }

    /// The lane ends for good (the hub's stop): its server ends, and no request starts one again.
    pub async fn stop(&self) {
        *saman::lock(&self.refused) = Some("the reranker has ended with the hub".into());
        self.close().await;
    }

    /// Ends the server (a test's, or the hub's stop).
    pub async fn close(&self) {
        let live = self.live.clone();
        let ended = self
            .turns
            .run(async move {
                let running = saman::lock(&live).take();
                if let Some(r) = running {
                    end(r).await;
                }
            })
            .await;
        if let Err(e) = ended {
            tracing::debug!("the reranker's end was not run: {e}");
        }
    }
}

/// The server in LIVE running and proved: the one it has when it lives, else a new one started and checked. One turn
/// of the lane ([`RerankEngine::port`]).
async fn serve(
    spec: &RerankSpec,
    refused: &Mutex<Option<String>>,
    live: &mut Option<Running>,
) -> Result<u16, RerankError> {
    if let Some(r) = live.as_ref()
        && !r.dead.load(Ordering::SeqCst)
    {
        return Ok(r.port);
    }
    if let Some(old) = live.take() {
        end(old).await;
    }
    let r = match start(spec).await {
        Ok(r) => r,
        Err(why) => {
            // a lane that has no GPU stays refused; a start that failed is asked again at the next request
            if why.contains("GPU") {
                *saman::lock(refused) = Some(why.clone());
            }
            return Err(RerankError(why));
        }
    };
    let fixed = Gate::not_of_files(NotOfFiles::Fixed);
    if let Err(refused_why) = check_installable(&LlamaRerank::new(r.port, fixed)).await {
        end(r).await;
        let why = format!("{refused_why}");
        *saman::lock(refused) = Some(why.clone());
        return Err(RerankError(why));
    }
    let port = r.port;
    *live = Some(r);
    Ok(port)
}

impl RerankEngine {
    /// The lane as a reranker of texts that GATE allows.
    pub fn gated(&self, gate: Gate) -> GatedRerank<'_> {
        GatedRerank { engine: self, gate }
    }
}

/// [`RerankEngine::gated`].
pub struct GatedRerank<'a> {
    engine: &'a RerankEngine,
    gate: Gate,
}

impl Reranker for GatedRerank<'_> {
    fn score<'a>(
        &'a self,
        query: &'a str,
        docs: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<f32>, RerankError>> {
        Box::pin(async move {
            // the server's start is a long wait: the gate is asked after it, at the request
            let port = self.engine.port().await?;
            LlamaRerank::new(port, self.gate.clone())
                .score(query, docs)
                .await
        })
    }
}

/// The server started on the spec's GPU, its port read and its model loaded.
async fn start(s: &RerankSpec) -> Result<Running, String> {
    let Some(device) = s.device.as_deref().filter(|d| *d != "none") else {
        return Err(
            "the reranker runs on a GPU only: this engine has none (there is no CPU fallback)"
                .into(),
        );
    };
    if let Some(make_room) = &s.make_room {
        let gguf = s.gguf.clone();
        let size = crate::clock::blocking(move |b| eitri::fs::metadata(b, gguf))
            .await
            .map_or(0, |m| m.map_or(0, |m| m.len()));
        let free = super::free_memory(&s.devices, &s.exe, s.free.clone(), device).await;
        let need = engine_limits::vram_need_mib(size, CONTEXT);
        if engine_limits::vram_check(need, free, s.limits.vram_mib).is_err() {
            make_room().await;
        }
    }
    let ncpu = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
    let threads = s.limits.threads(ncpu).map(|t| t.to_string());
    let mut args: Vec<OsString> = [
        "-m",
        &s.gguf.to_string_lossy(),
        "--reranking",
        "--pooling",
        "rank",
        "-c",
        "8192",
        "-b",
        "8192",
        "-ub",
        "8192",
        "-np",
        "1",
        "--host",
        "127.0.0.1",
        "--port",
        "0",
        "--no-webui",
        "--device",
        device,
        "--split-mode",
        "none",
        "-ngl",
        "999",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    // every layer is on the GPU: the engine's CPU pool rule (`engine::pool_args`)
    args.extend(super::pool_args(super::ALL_LAYERS, threads.as_deref()));
    let (program, args, enforced) =
        engine_limits::wrap(&s.limits, ncpu, s.systemd.clone(), s.exe.clone(), args);
    for n in &enforced.notes {
        tracing::warn!("search: {n}");
    }
    let folder = s.exe.parent().map(PathBuf::from).unwrap_or_default();
    let libs = crate::search::engine_doctor::lib_path_async(&s.exe).await;
    let spawn = draugr::Spec {
        program,
        args,
        env: draugr::env::build(ENV, ENV_PREFIXES, &[("LD_LIBRARY_PATH", libs.as_os_str())]),
        cwd: Some(folder),
        stdin_null: true,
        pass_fds: Vec::new(),
        new_session: false,
    };
    let mut child = draugr::spawn(spawn)
        .await
        .map_err(|e| format!("the reranker did not start: {e}"))?;
    let pid = child.id();
    let tail = child.stderr();
    let dead = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (reaped_tx, reaped) = tokio::sync::watch::channel(false);
    let gone = dead.clone();
    crate::clock::spawn("search:rerank-exit", async move {
        let status = child.wait().await;
        gone.store(true, Ordering::SeqCst);
        tracing::debug!("search: the reranker (pid {pid}) exited: {status:?}");
        annall::done(reaped_tx.send(true), "reaped_tx send");
    });
    let mut r = Running {
        port: 0,
        pid,
        ctx: 8192,
        dead,
        reaped,
        baseline: None,
        _ours: None,
        stderr: tail.clone(),
        armed: true,
    };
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
                    "the reranker exited while it started: {}",
                    tail.get()
                ));
            }
            if begun.elapsed() > START_WAIT {
                return Err(format!(
                    "the reranker did not start within {} s: {}",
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
    match waited {
        Ok(p) => r.port = p,
        Err(why) => {
            end(r).await;
            return Err(why);
        }
    }
    tracing::info!(
        "search: the reranker started (pid {pid}, port {}, device {device})",
        r.port
    );
    Ok(r)
}
