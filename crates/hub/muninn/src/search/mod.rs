//! Hrafn in the hub: where models live, the user's consent and the download; the embed worker and the hub's handle on
//! it (`worker`); the machine-wide vector caches (`caches`); one project's index, its tiers and gates (`project`); and
//! the battery rule (`power`).
//!
//! The `search/*` and `embed/*` method handlers (`methods`, the hub's `Hub`) and the MCP server (`mcp`) stay in
//! `ratatoskr`'s `search`, which re-exports this module.

pub mod caches;
pub mod checkout;
pub mod context;
pub mod download;
pub mod engine;
pub mod engine_doctor;
pub mod engine_hold;
pub mod engine_install;
pub mod engine_limits;
pub mod engine_notice;
pub mod engine_owner;
pub mod engine_pick;
pub mod engine_pool;
pub mod engine_setup;
mod held;
pub mod history;
pub mod host;
pub mod host_watch;
pub mod install;
pub mod kept;
pub mod key;
pub mod manage;
pub mod meaning;
pub mod mem_rank;
pub mod mem_vectors;
pub mod methods;
pub mod needs;
pub mod packs;
pub mod parts;
pub mod power;
pub mod project;
pub mod reads;
pub mod remote;
pub mod rerank;
pub mod saved;
pub mod scope;
pub mod send;
pub mod sources;
pub mod tei_support;
pub mod text_engine;
pub mod worker;

pub use download::{Consent, DownloadError, download, download_gguf, download_pin};
pub use methods::Hub;

/// The bytes of the unsaved texts and their vectors that the searches of this process keep.
#[must_use]
pub fn overlay_bytes() -> u64 {
    mem_vectors::OVERLAY_BYTES.bytes()
}

use bifrost::Uri;
use hrafn::Lag;
use hrafn_embed::cache::model_dir;
use hrafn_embed::fingerprint::{Fingerprint, Identity, builtin_record};
use hrafn_embed::{MODELS, ModelSpec, default_model};
use runstav::paths::{Env, cache_dir};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use urdr::graph::search::{BoxFuture, EmbedError};

/// What a server's vectors must cover of the live chunks, in percent, for a query to use the server's model.
const SERVER_COVERAGE: u64 = 95;

/// The embed-text version of a chunk's embedded text (a field of every fingerprint): hrafn's, which its chunk keys
/// hash too.
pub use hrafn::chunk::EMBED_TEXT_VERSION;

/// The identity of the built-in model SPEC: its record at [`EMBED_TEXT_VERSION`], labelled with its id.
pub fn builtin_identity(spec: &ModelSpec) -> Identity {
    Identity::new(builtin_record(spec, EMBED_TEXT_VERSION), spec.id)
}

/// Which model a query uses: BUILTIN is the built-in model's fingerprint and lag (none: the model is off in the
/// settings or not downloaded), SERVERS each server's fingerprint, lag and whether it answers now.  A server that
/// answers and covers at least [`SERVER_COVERAGE`] percent of the live chunks wins (the first such one); else the
/// built-in model; with no built-in model, the answering server that covers most.  None: no vector model can answer, so
/// the answer is keyword and symbol results with the lag said.
pub fn prefer(
    builtin: Option<(&Fingerprint, &Lag)>,
    servers: &[(Fingerprint, Lag, bool)],
) -> Option<Fingerprint> {
    let covered = |l: &Lag| u64::from(l.chunks_total.saturating_sub(l.chunks_behind));
    let answering = servers.iter().filter(|(_, _, up)| *up);
    match builtin {
        Some((b, _)) => answering
            .clone()
            .find(|(_, l, _)| covered(l) * 100 >= u64::from(l.chunks_total) * SERVER_COVERAGE)
            .map(|(m, _, _)| *m)
            .or(Some(*b)),
        None => answering
            .max_by_key(|(_, l, _)| covered(l))
            .map(|(m, _, _)| *m),
    }
}

/// Something tier 2 sends document texts to: the built-in model's worker, or a server through the gateway.
pub trait DocEmbedder: Send + Sync {
    /// What the last [`probe`](Self::probe) proved of its model; none before the first answer (or when it never
    /// answered). The `model` of its `vec` rows is `identity().fp.hex()`.
    fn identity(&self) -> Option<Identity>;

    /// Asks the embedder what its model is now: a TEI or Ollama server states it (`/info`, `/api/show` and one probe
    /// embed for the dims), the built-in worker knows it. A server that does not answer is an error; one whose model
    /// changed answers another fingerprint, and the next write goes under that one.
    fn probe(&self) -> BoxFuture<'_, Result<Identity, EmbedError>>;

    /// The id its source goes by in a chain and its status: a provider's id, `builtin` for the worker.
    fn source_id(&self) -> String {
        "embed".into()
    }

    /// Why it waits now (a game or a job uses its GPU); none while it works.
    fn holding(&self) -> Option<String> {
        None
    }

    /// What kind of source it is in a chain ([`sources::SourceKind`]).
    fn source_kind(&self) -> sources::SourceKind {
        sources::SourceKind::Embed
    }

    /// Whether it may be sent document text: the built-in model and a server on this machine; a remote only when its
    /// entry says so.
    fn trusted(&self) -> bool {
        true
    }

    /// The most texts one request to it carries; the built-in model's eight unless it says more (the engine's batch
    /// keeps a GPU fed: one pass of the chain costs a store read and a write however many keys it carries).
    fn max_batch(&self) -> usize {
        project::REQUEST_KEYS as usize
    }

    /// Vectors for TEXTS, in order. OVERRIDING (`search/index` with `now`) lets the built-in worker run on battery.
    fn embed_docs<'a>(
        &'a self,
        texts: &'a [String],
        overriding: bool,
        gate: &'a send::Gate,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>>;

    /// Whether it answers now ([`probe`](Self::probe) succeeds). One that does not (a server that is not running) gets
    /// no request in a pass of tier 2 and does not mark tier 2 failed; it is asked again when the next change wakes
    /// tier 2. The built-in worker, started on demand, always does.
    fn answers(&self) -> BoxFuture<'_, bool> {
        Box::pin(async move { self.probe().await.is_ok() })
    }
}

/// The hub's Hrafn state that is not one project's: the built-in model's worker and the local engine, each shared by
/// every project and by the entity embedder.
pub struct Search {
    owners: saman::tree::Tree,
    /// `<cache>/models`.
    models: PathBuf,
    exe: PathBuf,
    /// The models' installs: whether a model may be used is its row's.
    installs: Arc<install::Installs>,
    builtin: Mutex<Option<Arc<worker::WorkerEmbedder>>>,
    /// The kernel's announcements of a change of the GPUs or of the power ([`host_watch`]), while the search runs.
    host: Mutex<Option<host_watch::HostWatch>>,
    /// Changes with each power event of the host: a project's tier 2 reads the host's facts again ([`Search::host_view`]).
    host_moved: tokio::sync::watch::Sender<u64>,
    /// The local engine's one state and its one writer (`engine_owner`): every reader gets its own access from it.
    engine: Arc<engine_owner::EngineOwner<EngineResolver>>,
    offer: engine_notice::Offer,
    /// The parser set every project, history and view of the hub parses with: the one owner of it.
    parsers: Arc<hrafn::chunk::Parsers>,
    /// The engine of the AI text ([`text_engine`]).
    text: text_engine::TextSlot,
    /// The GPU facts every engine shares.
    devices: Arc<engine_hold::Devices>,
    /// [`Search::stop`] ran: no engine and no worker is made again.
    stopped: std::sync::atomic::AtomicBool,
}

impl Search {
    /// Hrafn's hub state for ENV, its installs' rows in RUNTIME, parsing with PARSERS.
    pub fn new(
        env: &Env,
        runtime: urdr::Handle,
        parsers: Arc<hrafn::chunk::Parsers>,
        owners: saman::tree::Tree,
    ) -> Search {
        let models = models_root(env);
        let devices: Arc<engine_hold::Devices> = Arc::default();
        let text: text_engine::TextSlot = Arc::default();
        Search {
            engine: engine_owner::EngineOwner::new(EngineResolver {
                models: models.clone(),
                owners: owners.clone(),
                devices: devices.clone(),
                text: text.clone(),
                #[cfg(test)]
                fixed: Arc::default(),
            }),
            owners,
            parsers,
            models,
            exe: std::env::current_exe().unwrap_or_else(|_| PathBuf::from("drgnx")),
            installs: Arc::new(install::Installs::new(runtime)),
            builtin: Mutex::new(None),
            host: Mutex::new(None),
            host_moved: tokio::sync::watch::channel(0).0,
            offer: engine_notice::Offer::new(),
            text,
            devices,
            stopped: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// The owner of the search's engine state, started in its stop tree, on the runtime the caller runs in: the hub's
    /// configuration of the search does it, before any request.
    pub fn start(&self) {
        self.engine.start(&self.owners);
        self.watch_host();
    }

    /// Starts the host watch: a change of the GPUs or of the power is one event of the engine's owner, so the owner is
    /// told when it happens and nothing asks the host on an interval. No watch on a host that has no uevent socket.
    fn watch_host(&self) {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        // the thread only forwards: a send to an unbounded channel never waits
        let Some(watch) = host_watch::HostWatch::start("search-host", move |e| {
            annall::done(
                tx.send(e).map_err(|e| villa::Error::io(e.to_string())),
                "search: host event",
            );
        }) else {
            return;
        };
        *saman::lock(&self.host) = Some(watch);
        let engine = self.engine.clone();
        let moved = self.host_moved.clone();
        crate::clock::spawn_in(&self.owners, "search:host-events", async move {
            while let Some(event) = rx.recv().await {
                match event {
                    host_watch::HostEvent::Devices => engine.devices_changed().await,
                    host_watch::HostEvent::Power => {
                        // the projects' tier 2 reads the power again (a hold on the battery ends by this event)
                        moved.send_modify(|n| *n += 1);
                        let on_battery =
                            crate::clock::blocking(|b| power::on_battery(b, &power::root()))
                                .await
                                .unwrap_or(false);
                        engine.power_changed(on_battery).await;
                    }
                }
            }
        });
    }

    /// Changes with each power event of the host, and whether the host sends them (a host with no uevent socket does
    /// not): a project follows it ([`project::Project::watch_host`]).
    pub fn host_view(&self) -> (tokio::sync::watch::Receiver<u64>, bool) {
        let watched = saman::lock(&self.host).is_some();
        (self.host_moved.subscribe(), watched)
    }

    /// The stop tree the search's owners (the worker's and the reranker's turns, a project's tier 1) are started in.
    pub fn owners(&self) -> &saman::tree::Tree {
        &self.owners
    }

    /// Every process of the hub's search ends for good (the hub's stop): the engine's members and the reranking lane
    /// (each process, then its owner), and the built-in model's worker (its process and its reader thread). No request
    /// after it starts one again. A second stop finds nothing to do.
    pub async fn stop(&self) {
        self.stopped
            .store(true, std::sync::atomic::Ordering::SeqCst);
        // the host watch first: no event reaches the owner after its stop
        let watch = saman::lock(&self.host).take();
        if let Some(w) = watch {
            annall::done(
                crate::clock::blocking(move |b| w.stop(b)).await,
                "search: host watch",
            );
        }
        // the owner stops the pool that serves, and any pool that a later resolve makes
        self.engine.stop().await;
        self.stop_text().await;
        let worker = saman::lock(&self.builtin).take();
        if let Some(w) = worker {
            w.stop().await;
        }
    }

    /// The hub's parser set holder.
    pub fn parsers(&self) -> &Arc<hrafn::chunk::Parsers> {
        &self.parsers
    }

    /// The installs' owner.
    pub fn installs(&self) -> &Arc<install::Installs> {
        &self.installs
    }

    /// `<cache>/models`.
    pub fn models(&self) -> &std::path::Path {
        &self.models
    }

    /// The engine's GGUF as installed: its row's, with every file it describes there.
    pub async fn engine_ready(&self) -> Option<install::Ready> {
        let cache = self.models.parent()?.to_path_buf();
        let models = self.models.clone();
        self.installs
            .ready(hrafn_embed::default_gguf().id, |assets| {
                engine_files(&models, &cache, assets)
            })
            .await
    }

    /// The built-in model as installed: its row's, with every file it describes there.
    pub async fn builtin_ready(&self) -> Option<install::Ready> {
        let spec = default_model();
        let dir = model_dir(&self.models, spec);
        self.installs
            .ready(spec.id, |_| model_files(spec, &dir))
            .await
    }

    /// The usable GPUs beyond the chosen one, as the last resolve found them.
    pub fn extra_gpus(&self) -> Vec<engine_pick::EngineDevice> {
        self.engine.snapshot().extra.clone()
    }

    /// The one-time notice's state for this run.
    pub fn offer(&self) -> &engine_notice::Offer {
        &self.offer
    }

    /// This machine's GPUs and drivers, read now, on a blocking thread (a read that did not finish gives an empty machine).
    /// The engine's owner reads them on its own, and again on a device event; this is for a caller that wants its own
    /// look (the download's consent).
    pub async fn machine(&self) -> engine_pick::Machine {
        read_machine().await
    }

    /// The machine is read again for the engine's owner (the hub's start does it, so `status.embedder` plans from it;
    /// a device event does it later).
    pub async fn read_machine(&self) {
        self.engine.devices_changed().await;
    }

    /// The engine's access for PURPOSE: the engine's owner takes the inputs (CONSENTED, SETTINGS, ON_BATTERY and the
    /// install row, as they are now: equal inputs are no event), and the answer is made from the snapshot at its start.
    /// It names why there is no pool when there is none, and a chain that names the engine falls through. Never a
    /// download.
    pub async fn access(
        &self,
        consented: bool,
        settings: &engine_setup::EngineSettings,
        on_battery: bool,
        purpose: engine_owner::Purpose,
    ) -> engine_owner::Access<Arc<engine_pool::EnginePool>> {
        let install = self
            .engine_ready()
            .await
            .map(|r| engine_owner::InstallView {
                version: r.version,
                assets: r.assets,
            });
        self.engine
            .set_inputs(engine_owner::Inputs {
                consented,
                settings: settings.clone(),
                on_battery,
                install,
            })
            .await;
        self.engine.access(purpose).await
    }

    /// The engine's owner, for a reader that follows its snapshots.
    pub fn engine_owner(&self) -> &Arc<engine_owner::EngineOwner<EngineResolver>> {
        &self.engine
    }
}

/// This machine's GPUs and drivers, read now (`DRGNX_TEST_SYS` names a stand-in tree in a `test-hooks` build).
async fn read_machine() -> engine_pick::Machine {
    match crate::clock::blocking(engine_pick::Machine::read_here).await {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!("search: this machine's GPUs were not read: {e}");
            engine_pick::Machine::default()
        }
    }
}

/// What the engine's owner asks of the hub for its effects: the machine, and the plan with a pool for it.
#[derive(Clone)]
pub struct EngineResolver {
    /// `<cache>/models`.
    models: PathBuf,
    owners: saman::tree::Tree,
    /// The devices every engine of the hub shares.
    devices: Arc<engine_hold::Devices>,
    /// The text engine, which gives way to the vectors engine.
    text: text_engine::TextSlot,
    /// A unit test's machine, read in place of this one.
    #[cfg(test)]
    fixed: Arc<Mutex<Option<engine_pick::Machine>>>,
}

impl engine_owner::Resolver for EngineResolver {
    type Pool = Arc<engine_pool::EnginePool>;

    fn read_machine(&self) -> BoxFuture<'static, engine_pick::Machine> {
        #[cfg(test)]
        if let Some(m) = saman::lock(&self.fixed).clone() {
            return Box::pin(async move { m });
        }
        Box::pin(read_machine())
    }

    fn resolve(
        &self,
        inputs: engine_owner::Inputs,
        machine: Arc<engine_pick::Machine>,
        serving: Option<(String, Self::Pool)>,
    ) -> BoxFuture<
        'static,
        (
            engine_owner::Outcome<Self::Pool>,
            Vec<engine_pick::EngineDevice>,
        ),
    > {
        let me = self.clone();
        Box::pin(async move { me.run(inputs, machine, serving).await })
    }
}

impl EngineResolver {
    /// One resolve: the plan for the inputs and the machine, and a pool for it (the pool that serves stays when its
    /// device set is the plan's).
    async fn run(
        &self,
        inputs: engine_owner::Inputs,
        machine: Arc<engine_pick::Machine>,
        serving: Option<(String, Arc<engine_pool::EnginePool>)>,
    ) -> (
        engine_owner::Outcome<Arc<engine_pool::EnginePool>>,
        Vec<engine_pick::EngineDevice>,
    ) {
        use engine_owner::{OffWhy, Outcome, WaitWhy};
        let (Some(install), Some(cache)) = (
            inputs.install.clone(),
            self.models.parent().map(std::path::Path::to_path_buf),
        ) else {
            return (Outcome::Off(OffWhy::NotInstalled), Vec::new());
        };
        let settings = inputs.settings.clone();
        let (c, st, assets, on_battery) = (
            cache,
            settings.clone(),
            install.assets.clone(),
            inputs.on_battery,
        );
        let resolved = match crate::clock::blocking(move |b| {
            engine_setup::resolve(
                b,
                &c,
                &machine,
                &engine_pick::Visible::from_env(),
                &st,
                on_battery,
                &assets,
            )
        })
        .await
        {
            Ok(r) => r,
            Err(e) => {
                let why = WaitWhy {
                    cause: engine_pick::WaitCause::Listing,
                    text: format!("the engine's setup did not finish: {e}"),
                };
                return (Outcome::Wait(why), Vec::new());
            }
        };
        for e in &settings.errors {
            tracing::warn!("search: {e}");
        }
        let extra = engine_setup::more_gpus(&resolved.plan, &settings.cfg);
        let (members, notes): (
            Vec<(&'static hrafn_embed::EngineAsset, String)>,
            Vec<String>,
        ) = match &resolved.plan {
            engine_pick::Plan::Gpu { members, notes, .. } => (
                members
                    .iter()
                    .map(|m| (m.asset, m.device.id.clone()))
                    .collect(),
                notes.clone(),
            ),
            engine_pick::Plan::Cpu { asset, notes, .. } => {
                (vec![(*asset, "none".to_string())], notes.clone())
            }
            engine_pick::Plan::Wait { cause, .. } => {
                let why = WaitWhy {
                    cause: *cause,
                    text: resolved.plan.wait_text().unwrap_or_default(),
                };
                let outcome = match cause {
                    engine_pick::WaitCause::NoGpuChoice | engine_pick::WaitCause::PackOnly => {
                        Outcome::Refused(why)
                    }
                    _ => Outcome::Wait(why),
                };
                return (outcome, extra);
            }
        };
        for n in notes {
            tracing::info!("search: {n}");
        }
        // one pool per device set: a resolve that picks the same devices (the power state moved, the plan did not) keeps
        // the pool and its engines
        let devices = format!(
            "{}|{}",
            settings.key(),
            members
                .iter()
                .map(|(a, d)| format!("{}@{d}", a.id()))
                .collect::<Vec<_>>()
                .join(",")
        );
        if let Some((held, pool)) = &serving
            && *held == devices
        {
            return (
                Outcome::Ready {
                    pool: pool.clone(),
                    devices,
                },
                extra,
            );
        }
        match self.build_pool(&settings, &resolved, members).await {
            Ok(pool) => (Outcome::Ready { pool, devices }, extra),
            Err(why) => (Outcome::Wait(why), extra),
        }
    }

    /// The pool for MEMBERS: one engine for each, the reranking lane on the first one's GPU, the rates kept in the pin.
    async fn build_pool(
        &self,
        settings: &engine_setup::EngineSettings,
        resolved: &engine_setup::Resolved,
        members: Vec<(&'static hrafn_embed::EngineAsset, String)>,
    ) -> Result<Arc<engine_pool::EnginePool>, engine_owner::WaitWhy> {
        let not_installed = || engine_owner::WaitWhy {
            cause: engine_pick::WaitCause::AssetMissing,
            text: "the engine is not installed".into(),
        };
        let gguf = hrafn_embed::default_gguf();
        let ncpu_systemd = engine_systemd().await;
        let pin = Arc::new(Mutex::new((
            resolved.pin.clone(),
            resolved.pin_path.clone(),
        )));
        let mut lanes: Vec<(String, Arc<dyn engine_pool::Lane>, f64)> = Vec::new();
        let mut identity = None;
        let ready_devices = self.devices.clone();
        // the reranking lane: the first member's engine build and GPU, when the reranker's GGUF is installed (at its size)
        let mut reranker = None;
        for (asset, device) in members {
            let exe = resolved
                .assets
                .iter()
                .find(|s| s.asset == asset)
                .and_then(|s| s.exe.clone())
                .ok_or_else(not_installed)?;
            if reranker.is_none() {
                let rr = hrafn_embed::RERANK_MODEL;
                let path = self.models.join(rr.id).join(rr.file);
                let at = path.clone();
                let whole = crate::clock::blocking(move |b| eitri::fs::metadata(b, at))
                    .await
                    .is_ok_and(|m| m.is_ok_and(|m| m.len() == rr.bytes));
                if whole {
                    reranker = Some(Arc::new(engine::RerankEngine::new(engine::RerankSpec {
                        exe: exe.clone(),
                        gguf: path,
                        device: Some(device.clone()),
                        limits: settings.limits,
                        systemd: ncpu_systemd.clone(),
                        owners: self.owners.clone(),
                        make_room: Some(text_engine::make_room(&self.text)),
                        free: Some(Arc::new(engine_hold::free_native)),
                        devices: ready_devices.clone(),
                    })));
                }
            }
            let engine = Arc::new(engine::LocalEngine::new(engine::EngineSpec {
                serves: engine::Serves::Vectors,
                make_room: Some(text_engine::make_room(&self.text)),
                exe,
                gguf: engine_install::gguf_path(&self.models, gguf),
                record: (gguf.record)(EMBED_TEXT_VERSION),
                // what the process does now is added by the pool's identity, from the engine's own state
                label: format!("the engine ({} on {device})", gguf.id),
                ctx: hrafn_embed::models::QWEN3_MAX_TOKENS,
                ubatch: engine::DOC_REQUEST_TOKENS,
                idle: engine::IDLE,
                selfcheck: gguf
                    .selfcheck()
                    .map(|(text, vector)| engine::SelfCheck { text, vector }),
                device: Some(device.clone()),
                limits: settings.limits,
                systemd: ncpu_systemd.clone(),
                hold: Some({
                    let probe = Arc::new(engine_hold::Probe::new());
                    Arc::new(move |b: &saman::Blocking, d: &str, own: &[i32]| {
                        probe.foreign(b, d, own)
                    })
                }),
                free: Some(Arc::new(engine_hold::free_native)),
                devices: ready_devices.clone(),
                keep_warm: settings.keep_warm,
            }));
            identity.get_or_insert_with(|| engine.identity());
            let rate = resolved.pin.rates.get(&device).copied().unwrap_or(0.0);
            lanes.push((device, engine, rate));
        }
        let identity = identity.ok_or_else(not_installed)?;
        // the rates are written in the order they were measured, on the blocking pool (never on the task that measured)
        let saves = eykt::disk::Ordered::reporting("search:engine-rates", |_, e| {
            tracing::warn!("search: the engine's rates were not saved: {e}");
        });
        let on_rate: engine_pool::OnRate = Box::new(move |id, rate| {
            let mut p = saman::lock(&pin);
            let old = p.0.rates.insert(id.to_owned(), rate);
            // kept when it moved by a fifth, not at every batch
            if old.is_none_or(|o| (o - rate).abs() > o * 0.2) {
                let (now, path) = (p.0.clone(), p.1.clone());
                saves.push("the engine's rates", move |b| now.save(b, &path));
            }
        });
        let pool = Arc::new(
            engine_pool::EnginePool::new(lanes, identity, Some(on_rate)).with_reranker(reranker),
        );
        Ok(pool)
    }
}

impl Search {
    /// Why the built-in worker, when there is one, runs on the CPU path after a lost GPU; none while it runs on the device
    /// it chose (or is not started). Read from the worker's own facts when asked.
    pub fn cpu_fallback(&self) -> Option<String> {
        self.worker_facts()?.fallback_reason()
    }

    /// The GPU the engine is planned on, from the machine the owner read (none until that read is in, or when no GPU is
    /// visible): the reading `doctor`'s `vendors` come from, cheap enough for every `status`.
    pub fn planned_gpu(&self) -> Option<engine_pick::PlannedGpu> {
        let snapshot = self.engine.snapshot();
        engine_pick::planned_gpu(
            snapshot.machine.as_deref()?,
            &engine_pick::Visible::from_env(),
        )
    }

    /// The machine's GPUs have been read (the hub's start does it): before that `status.embedder` says nothing.
    pub fn machine_read(&self) -> bool {
        self.engine.snapshot().machine.is_some()
    }

    /// The engine's pool is up: a resolve made it, and it has not ended.
    pub fn engine_up(&self) -> bool {
        self.engine
            .snapshot()
            .access(engine_owner::Purpose::Question)
            .pool()
            .is_some()
    }

    /// What the built-in worker last said of itself (its device, its fallback), read from the worker when asked; none
    /// while no worker has started.
    pub fn worker_facts(&self) -> Option<worker::WorkerFacts> {
        let worker = saman::lock(&self.builtin).clone()?;
        Some(worker.facts())
    }

    /// The built-in model's worker, once its install row says it is installed (and its files are there); never a
    /// download. None while it is not.
    pub async fn builtin(&self) -> Option<Arc<worker::WorkerEmbedder>> {
        let spec = default_model();
        let dir = model_dir(&self.models, spec);
        self.builtin_ready().await?;
        if self.stopped.load(std::sync::atomic::Ordering::SeqCst) {
            return None;
        }
        let mut held = saman::lock(&self.builtin);
        Some(
            held.get_or_insert_with(|| {
                Arc::new(worker::WorkerEmbedder::new(worker::WorkerSpec {
                    exe: self.exe.clone(),
                    model: spec.id.to_string(),
                    dir,
                    device_cache: self.models.join("device.json"),
                    threads: worker::threads(),
                    idle_ms: None,
                    power_root: power::root(),
                    test_args: Vec::new(),
                    owners: self.owners.clone(),
                }))
            })
            .clone(),
        )
    }
}

const HOST: &str = "https://huggingface.co";

/// `<cache>/models`.
pub fn models_root(env: &Env) -> PathBuf {
    cache_dir(env).join("models")
}

/// Where models come from: `search.model-mirror`, else the Hugging Face host.
pub fn model_base(mirror: Option<&str>) -> villa::Result<Uri> {
    let text = mirror.unwrap_or(HOST).trim_end_matches('/');
    let uri: Uri = text.parse().map_err(|e| {
        villa::Error::invalid(format!("the model mirror {text:?} is not a URL: {e}"))
    })?;
    match uri.scheme_str() {
        Some("http" | "https") => Ok(uri),
        _ => Err(villa::Error::invalid(format!(
            "the model mirror {text:?} is neither http nor https"
        ))),
    }
}

/// The consent the user gave, if any (DB is `search.db`'s handle, [`kept`]).
pub async fn stored_consent(db: &urdr::Handle) -> Option<Consent> {
    let text = kept::consent(db, "model").await?;
    serde_json::from_str(&text).ok()
}

pub async fn store_consent(db: &urdr::Handle, consent: &Consent) {
    match serde_json::to_string(consent) {
        Ok(text) => kept::put_consent(db, "model", &text).await,
        Err(e) => tracing::warn!("the consent does not encode: {e}"),
    }
}

/// The consent the user gave to the engine's download (its GGUF and this machine's asset), if any.
pub async fn stored_engine_consent(db: &urdr::Handle) -> Option<Consent> {
    let text = kept::consent(db, "engine").await?;
    serde_json::from_str(&text).ok()
}

pub async fn store_engine_consent(db: &urdr::Handle, consent: &Consent) {
    match serde_json::to_string(consent) {
        Ok(text) => kept::put_consent(db, "engine", &text).await,
        Err(e) => tracing::warn!("the engine's consent does not encode: {e}"),
    }
}

/// The consent to the text model's download.
pub async fn store_text_consent(db: &urdr::Handle, consent: &Consent) {
    match serde_json::to_string(consent) {
        Ok(text) => kept::put_consent(db, "text", &text).await,
        Err(e) => tracing::warn!("the text model's consent does not encode: {e}"),
    }
}

/// The files an `Installed` row of the built-in model SPEC describes, in DIR, at their sizes.
pub fn model_files(spec: &ModelSpec, dir: &std::path::Path) -> Vec<install::Described> {
    spec.files
        .iter()
        .map(|f| (dir.join(f.name), Some(f.bytes)))
        .collect()
}

/// An engine asset by its id.
pub fn engine_asset(id: &str) -> Option<&'static hrafn_embed::EngineAsset> {
    hrafn_embed::models::ENGINES.iter().find(|a| a.id() == id)
}

/// The files an `Installed` row of the engine's GGUF describes: the GGUF at its size under MODELS, and each of ASSETS'
/// `llama-server` under CACHE.
pub fn engine_files(
    models: &std::path::Path,
    cache: &std::path::Path,
    assets: &[String],
) -> Vec<install::Described> {
    let gguf = hrafn_embed::default_gguf();
    let mut files = vec![(engine_install::gguf_path(models, gguf), Some(gguf.bytes))];
    for id in assets {
        match engine_asset(id) {
            Some(a) => files.push((
                engine_install::exe_path(a, &engine_install::dir_for(cache, a)),
                None,
            )),
            // an asset this build does not pin: its row describes nothing this hub can run
            None => files.push((cache.join("engines").join(id), None)),
        }
    }
    files
}

/// A row of the model table, or `test-tiny` in a test-hooks build.
pub fn model(id: &str) -> Option<&'static ModelSpec> {
    #[cfg(any(test, feature = "test-hooks"))]
    if id == TEST_TINY.id {
        return Some(&TEST_TINY);
    }
    MODELS.iter().find(|m| m.id == id)
}

/// No weights: a model for the flows that need no inference (consent, download), served from `test/fixtures/test-tiny/`,
/// so the Lisp tests need no model volume.
#[cfg(any(test, feature = "test-hooks"))]
pub static TEST_TINY: ModelSpec = ModelSpec {
    id: "test-tiny",
    repo: "drgnx/test-tiny",
    revision: "0000000000000000000000000000000000000000",
    files: &[
        hrafn_embed::ModelFile {
            name: "model.safetensors",
            sha256: "5840923b3c1276517aead8c01e20f920882692ac51cc2f8a4ce57a78ca2055b9",
            bytes: 36,
        },
        hrafn_embed::ModelFile {
            name: "tokenizer.json",
            sha256: "23f89e1cac70471c20604d6808013a2ba8ffde18bbe686cf7f9303781d60d9c4",
            bytes: 34,
        },
        hrafn_embed::ModelFile {
            name: "config.json",
            sha256: "379ec29dcdcacc4cafd1984602bf2f655ca30f781487fec4af7a78e0e49bb3a9",
            bytes: 28,
        },
    ],
    dims: 8,
    max_tokens: 16,
    query_prefix: "",
    doc_prefix: "",
    arch: hrafn_embed::Arch::ModernBert,
    licence: "Apache-2.0",
};

/// `systemd-run`, when the user's systemd manager is there to hold the engine's CPU and memory limits.
async fn engine_systemd() -> Option<PathBuf> {
    let runtime = stig::system_runtime_dir()?;
    eitri::fs::is_dir_async(runtime.join("systemd"))
        .await
        .then_some(())?;
    for d in stig::Env::process().path_dirs()? {
        let program = d.join("systemd-run");
        if eitri::fs::is_file_async(&program).await {
            return Some(program);
        }
    }
    None
}

#[cfg(test)]
mod shape_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use hrafn_embed::cache::{ModelState, state};
    use std::path::Path;

    #[test]
    fn test_tiny_is_what_its_row_says() {
        saman::entry(|b| {
            let fixtures =
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../test/fixtures/test-tiny");
            assert_eq!(state(b, &TEST_TINY, &fixtures), ModelState::Ready);
            assert_eq!(model("test-tiny").unwrap().id, "test-tiny");
            assert_eq!(model(MODELS[0].id).unwrap().id, MODELS[0].id);
            assert!(model("no-such-model").is_none());
        })
        .unwrap();
    }

    #[test]
    fn models_live_under_the_cache() {
        let env = Env::new(&[(stig::HOME_VAR, "/hm")], 1);
        assert_eq!(
            models_root(&env),
            Path::new("/hm/.cache/drgnx/models"),
            "<cache>/models"
        );
    }

    #[test]
    fn the_base_is_the_host_or_the_mirror() {
        assert_eq!(model_base(None).unwrap().to_string(), format!("{HOST}/"));
        let mirror = model_base(Some("https://models.example/hf/")).unwrap();
        assert_eq!(mirror.to_string(), "https://models.example/hf");
        assert!(model_base(Some("ftp://models.example")).is_err());
        assert!(model_base(Some("not a url")).is_err());
    }

    #[test]
    fn the_consent_survives_a_restart() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let consent = Consent {
                model: "m".into(),
                bytes: 302,
                at: 1.5,
            };
            {
                let (store, db) = kept::open_test(dir.path()).await;
                assert!(stored_consent(&db).await.is_none());
                store_consent(&db, &consent).await;
                // the first store ends, thread joined, before the file is opened again: a dropped store only
                // queues its stop, so its thread could still hold the file when the next open reads it
                kept::end_test(store).await;
            }
            let (_store, db) = kept::open_test(dir.path()).await;
            assert_eq!(stored_consent(&db).await, Some(consent));
        })
    }

    /// B4 (Hrafn repair, F3). The engine's device listing fails once, as a passing fault does (a driver that was busy),
    /// and answers the next time. The settings, the power and the install row are the same, and the next question must
    /// look again: it lists the devices a second time. A wait kept until an unrelated input changes lists them once.
    #[test]
    fn a_resolve_that_waited_on_a_passing_fault_lists_the_devices_again_for_the_next_question() {
        use std::os::unix::fs::PermissionsExt;
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let env = Env::new(&[(stig::HOME_VAR, dir.path().to_str().unwrap())], 1);
            let models = models_root(&env);
            let cache = models.parent().unwrap().to_path_buf();
            let gguf = hrafn_embed::default_gguf();
            let asset = hrafn_embed::engine_for(std::env::consts::OS, std::env::consts::ARCH)
                .expect("an engine for this machine");
            let calls = dir.path().join("list-devices-calls");
            let exe = engine_install::exe_path(asset, &engine_install::dir_for(&cache, asset));
            let (file, script, log) = (
                engine_install::gguf_path(&models, gguf),
                exe.clone(),
                calls.clone(),
            );
            crate::clock::blocking(move |b| {
                eitri::fs::create_dir_all(b, file.parent().unwrap()).unwrap();
                eitri::create_exclusive(b, &file, 0o666)
                    .map_err(std::io::Error::from)
                    .unwrap()
                    .set_len(gguf.bytes)
                    .unwrap();
                eitri::fs::create_dir_all(b, script.parent().unwrap()).unwrap();
                // `--list-devices` answers from its second call on: the first one is the passing fault
                let body = format!(
                    "#!/bin/sh\n[ \"$1\" = --list-devices ] || exit 1\necho x >> '{log}'\n\
                     [ \"$(wc -l < '{log}')\" -ge 2 ] && echo '  Vulkan0: Intel UHD (8192 MiB, 8000 MiB free)'\nexit 0\n",
                    log = log.display()
                );
                eitri::fs::write(b, &script, body).unwrap();
                eitri::fs::set_permissions(b, &script, std::fs::Permissions::from_mode(0o755))
                    .unwrap();
            })
            .await
            .unwrap();
            let (store, db) = kept::open_test(dir.path()).await;
            let owners = saman::tree::Tree::new("test-search", saman::tree::Mode::InOrder);
            let search = Arc::new(Search::new(
                &env,
                db,
                Arc::new(hrafn::chunk::Parsers::text_only()),
                owners,
            ));
            search.start();
            // an Intel GPU: the portable engine lists it; no other GPU of this machine is read
            let gpu = engine_pick::HostGpu {
                vendor: engine_pick::Vendor::Intel,
                name: "Intel UHD".into(),
                vram_mib: None,
                integrated: true,
                gfx: None,
            };
            let machine = engine_pick::Machine {
                os: std::env::consts::OS.into(),
                arch: std::env::consts::ARCH.into(),
                gpus: vec![gpu],
                ..engine_pick::Machine::default()
            };
            *saman::lock(&search.engine.resolver().fixed) = Some(machine);
            // the clock the test moves: an ask inside the gap of a failed listing is no new look
            let clock = stund::Manual::default();
            let _on = clock.on_this_thread();
            let installs = search.installs();
            installs
                .apply(gguf.id, install::Event::Start(install::By::Download))
                .await
                .unwrap();
            installs
                .apply(
                    gguf.id,
                    install::Event::Done {
                        sha: "ab".into(),
                        assets: vec![asset.id()],
                    },
                )
                .await
                .unwrap();
            let settings = engine_setup::EngineSettings::default();
            let question = engine_owner::Purpose::Question;
            let first = search.access(true, &settings, false, question).await;
            assert!(
                matches!(first, engine_owner::Access::Wait { .. }),
                "the failed listing leaves the plan waiting: {:?}",
                first.reason()
            );
            clock.advance(engine_owner::ASK_GAP);
            // what the second question gets does not matter here (the stand-in is no engine): that it listed again does
            let second = stund::real::timeout(
                std::time::Duration::from_secs(10),
                search.access(true, &settings, false, question),
            )
            .await;
            drop(second);
            let read = calls.clone();
            let listed = crate::clock::blocking(move |b| {
                eitri::fs::read_to_string(b, &read).map_or(0, |t| t.lines().count())
            })
            .await
            .unwrap();
            search.stop().await;
            kept::end_test(store).await;
            // the engine that the second question starts can list them once more, for its free video memory
            assert!(
                listed >= 2,
                "the second question did not list the devices again after a passing fault: {listed}"
            );
        })
    }
}
