//! The hub's search methods and the projects they hold (`search/*`; docs/develop/runtime.md, "Hrafn").
//!
//! - **Projects.** [`Hub`] opens a project (its store, tier 1, tier 2) the first time a method names its root, keeps it
//!   while its embedders stay the same, and runs its driver: a task that gives tier 1 its tick (`Project::tick`) twice a
//!   second until the project is dropped. The watcher is the host's (`notify`); without one a query diffs the blobs.
//! - **Rules.** What is indexed follows three layers (`hrafn::rules`): the built-in defaults, the repo's
//!   `.drgnx/search.toml` (read as data by tier 1 at every listing, not here; one that does not read is an error the
//!   listing reports, never the defaults) and the user's `search.rules` for the project (the editor sends them
//!   per project; read here when the project opens). `search/why` says which layer decided a file.
//! - **A query** refreshes tier 1 when the files changed, picks the model (`search::prefer`: a server that answers and
//!   covers 95 % of the chunks, else the built-in model), embeds the question with it and asks `hrafn::search`. With no
//!   model the answer is keyword, symbol and path results at once, and says why.
//! - **The embedders** of a project are the local engine (when the `embed` role names it and its download was
//!   consented and its install row says installed), the servers the gateway has, and the built-in model's worker (when
//!   `search.builtin` is on and its install row says installed). A change in that set opens the project again.
//! - **Installs** go through the one owner ([`super::install::Installs`]): a download and an import of a model each begin
//!   with its `Start` and end with `Done` or `Fail`; a second one while one runs joins it (`started: false`) or, for an
//!   import, is refused.

mod denied;
mod embedder;
mod engine;
mod models;
mod serve;
mod slots;
mod transfer;
mod user;

use super::engine_owner::{Purpose, Reason};
use super::engine_pool::EnginePool;
use super::install::{Event, Refused};
use super::manage::{PauseWhy, RootState};
use super::project::{Project, ProjectError, ProjectSpec, Tier2, ViewOf, Wait, project_id};
use super::saved::Saved;
use super::worker::WorkerEmbedder;
use super::{DocEmbedder, Search, download, power, prefer, saved, scope};
use crate::clock;
use crate::dispatch::Caller;
use crate::embed::ProviderEmbedder;
use crate::front::Front;
use embedder::{device_of, text_of};
pub use embedder::{embedder_of, embedder_of_plan};
use hrafn::{Config, Lag, Query, Scope, VectorCache};
use hrafn_embed::default_model;
use hrafn_embed::fingerprint::{Fingerprint, Identity};
use runstav::methods::Params;
use runstav::methods::search as w;
use runstav::page::{Page, after_key, cursor_after};
use runstav::paths::{self, Env};
use runstav::wire::{Error, ErrorCode};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

/// What the hub needs to open a project.
struct Dirs {
    env: Env,
    /// The hub's deny-list, the one its doors share: read at each question, and followed ([`Hub::follow_deny`]).
    deny: norn::deny::SharedDeny,
    /// `search.db`: the user's consents, the install rows and the server pins (`muninn::search::kept`).
    kept: urdr::Handle,
    /// The state's vector caches, shared by every project and the embed server.
    caches: Arc<super::caches::Caches>,
    /// The parser set holder every project of the hub opens its store with (the hub's one).
    parsers: Arc<hrafn::chunk::Parsers>,
}

/// A running download's progress: bytes held and bytes in all. Whether it runs, and how it ended, is the install row's.
#[derive(Clone, Copy, Default)]
struct Progress {
    have: u64,
    total: u64,
}

/// The downloads' progress, by model.
type Downloads = Arc<Mutex<HashMap<String, Progress>>>;

struct Open {
    project: Arc<Project>,
    /// Its base checkout: another base is another project.
    sig: String,
    /// What its sources are (the models' fingerprints and the engine's wait): another set is a transition of the same
    /// project ([`Project::set_sources`]), never a reopen.
    sources: String,
    /// The deny-list that its stores hold to: a list that differs about a file of it opens the project again.
    deny: Arc<norn::deny::DenyList>,
    _watch: Arc<hrafn::ProjectWatch>,
    /// Keeps the entry of `Hub::watches` alive as long as the project is open.
    _watch_state: Arc<Mutex<hrafn::WatchState>>,
}

/// `max_user_watches`: the user's inotify budget.
const MAX_USER_WATCHES: &str = "/proc/sys/fs/inotify/max_user_watches";

/// The open projects, one slot each: a project's open, close or delete holds its own slot, never the others'.
type Projects = Arc<slots::Slots<Open>>;

/// Every open project ended, its store closed and awaited: the roots they had.
async fn close_all(projects: &Projects) -> Vec<PathBuf> {
    let mut ended: Vec<Open> = Vec::new();
    for slot in projects.all() {
        // the project's own turn: after the open or the delete that runs now
        if let Ok(held) = slot.turn(|held| async move { (None, held) }).await {
            ended.extend(held);
        }
    }
    let roots: Vec<PathBuf> = ended
        .iter()
        .map(|o| o.project.root().to_path_buf())
        .collect();
    for o in ended {
        let Open {
            project, _watch, ..
        } = o;
        project.close().await;
        // the watcher's last handle: its thread is joined on the blocking pool, never on a worker
        annall::done(
            crate::clock::blocking(move |_b| drop(_watch)).await,
            "search: a project's watcher",
        );
    }
    roots
}

/// The hub's stop for search: every open project ends, then the vector caches (the projects hold them, so they end
/// after the projects), each with what is queued to it written.
async fn end_search(projects: &Projects, caches: Option<&super::caches::Caches>) {
    close_all(projects).await;
    if let Some(caches) = caches {
        caches.close().await;
    }
}

/// An install has finished: the open projects are dropped (their embedders are formed again) and each root is opened
/// again at once, so tier 2 starts with the new engine or model rather than at the next call that names the root.
async fn reopen(projects: &Projects, front: Option<Weak<Front>>) {
    // each project ends (its store closed and awaited) before any root is opened again: the new project never meets the
    // old connection on the file, whoever still holds a clone of the old one
    let roots = close_all(projects).await;
    let Some(front) = front.and_then(|f| f.upgrade()) else {
        return;
    };
    for root in roots {
        // a root that cannot be opened now is opened (and its error told) by the call that names it
        annall::done(
            front.search.project(&front, &root).await,
            "search: reopen a project",
        );
    }
}

/// Hrafn's state in the hub: the built-in model's worker, the open projects, the model download.
pub struct Hub {
    front: OnceLock<Weak<Front>>,
    dirs: OnceLock<Dirs>,
    search: OnceLock<Arc<Search>>,
    /// The Search view's recent and saved searches (`search/recent`, `search/saved/*`).
    saved: OnceLock<Arc<Saved>>,
    projects: Projects,
    /// Each open project's watch state, for `status.watch` (a closed project's entry dies with its watcher).
    watches: Mutex<Vec<(PathBuf, Weak<Mutex<hrafn::WatchState>>)>>,
    download: Downloads,
    /// The entity embedder's chain and the wake of its owner task (`crate::server`).
    pub embed: Arc<crate::embed::Shared>,
    /// Each server's probe in flight ([`Hub::probed`]): its answer when it comes (`Err` inside: why it did not answer).
    probes: Probes,
    /// The vector server (`embed/serve-start`), while it runs.
    serve: Mutex<Option<crate::embed_serve::Running>>,
    /// The owner of the one-shot tasks of search in the hub's stop tree (a recent search's file, the install rows): given
    /// at construction, so a search without a tree cannot be built.
    shots: clock::Shots,
    /// The task that follows the engine owner's snapshots was started ([`Hub::follow_engine`]).
    following: OnceLock<()>,
    /// The task that follows the deny-list was started ([`Hub::follow_deny`]).
    following_deny: OnceLock<()>,
    /// The hub's stop tree: the search's owners of turns start in it ([`Hub::configure`]).
    owners: saman::tree::Tree,
}

/// What [`Hub::project`] worked out before the project's turn, which its open needs.
struct OpenWith {
    real: PathBuf,
    base: Option<PathBuf>,
    sig: String,
    sources_sig: String,
    tokens: Option<Arc<dyn hrafn::TokenCount>>,
    embedders: Vec<Arc<dyn DocEmbedder>>,
    remotes: Vec<muninn::host::VectorsProvider>,
    /// The `embed` chain names the local engine.
    names_engine: bool,
}

/// The end of MODEL's install: done at SHA with ASSETS, or failed with FAILED's words.
fn install_end(sha: &str, assets: Vec<String>, failed: Option<String>) -> Event {
    match failed {
        None => Event::Done {
            sha: sha.to_owned(),
            assets,
        },
        Some(detail) => Event::Fail { detail },
    }
}

/// The refusal of an install while another of the same model runs.
fn install_refused(model: &str, r: Refused) -> Error {
    error(
        ErrorCode::NotAllowed,
        format!("{model}: {r}: one install of a model at a time"),
        Some("model"),
    )
}

/// The servers' probes in flight, by server.
type Probes =
    Mutex<HashMap<String, Arc<tokio::sync::watch::Sender<Option<Result<Identity, String>>>>>>;

/// A probe in flight: its entry goes when it ends, answered or dropped.
struct Flight<'a> {
    probes: &'a Probes,
    key: String,
}

impl Drop for Flight<'_> {
    fn drop(&mut self) {
        saman::lock(self.probes).remove(&self.key);
    }
}

fn error(code: ErrorCode, message: impl ToString, path: Option<&str>) -> Error {
    Error::new(code, message.to_string()).with_path_opt(path.map(str::to_owned))
}

fn internal(message: impl ToString) -> Error {
    error(ErrorCode::Internal, message.to_string(), None)
}

fn pack_error(e: super::packs::PackError) -> Error {
    match e {
        super::packs::PackError::Refused(m) => error(ErrorCode::InvalidParams, m, None),
        other => internal(other),
    }
}

fn project_error(e: ProjectError) -> Error {
    match e {
        ProjectError::Denied(why) => error(
            ErrorCode::NotAllowed,
            format!("the project root is refused: {why}"),
            Some("root"),
        ),
        ProjectError::NoDenyList(why) => denied::stopped(&why),
        other => internal(other),
    }
}

fn wire_lag(l: &Lag) -> w::Lag {
    w::Lag {
        model: l.model.clone(),
        chunks_total: l.chunks_total,
        chunks_behind: l.chunks_behind,
        files_behind: l.files_behind,
        dirty_files: l.dirty_files,
        built_from: l.built_from.clone(),
    }
}

/// Which view answered, as the wire has it.
fn wire_view(of: &ViewOf, a: &hrafn::Answer) -> w::QueryView {
    w::QueryView {
        worktree: of.worktree.clone(),
        differing_files: a.lag.differing_files.unwrap_or(0),
        state: of
            .state
            .map_or("base", hrafn::TreeState::as_str)
            .to_string(),
        at: of.fresh.at.clone(),
        base: of.fresh.base.clone(),
        lags: wire_lags(&of.fresh),
    }
}

/// What lags in a view, as the wire has it.
pub fn wire_lags(f: &hrafn::Freshness) -> Vec<w::QueryViewLag> {
    f.lags
        .iter()
        .map(|l| w::QueryViewLag {
            why: l.why.as_str().to_string(),
            files: l.files.clone(),
            more: l.more,
        })
        .collect()
}

/// An answer as the wire has it, with the view VIEW that answered.
pub fn wire_answer(a: &hrafn::Answer, view: w::QueryView) -> w::QueryAnswer {
    w::QueryAnswer {
        hits: a
            .hits
            .iter()
            .map(|h| w::Hit {
                path: h.path.clone(),
                line_start: h.line_start,
                line_end: h.line_end,
                symbol: h.symbol.clone(),
                score: h.score,
                preview: h.preview.clone(),
                routes: h.routes.iter().map(|r| (*r).to_string()).collect(),
                reanchored: h.reanchored,
            })
            .collect(),
        lag: wire_lag(&a.lag),
        model: a.model.clone(),
        label: None,
        // a `not-asked` note is the answer's own (no line about vectors is printed for it): the caller chose a mode that
        // asks for none, so the wire says nothing about a part that did not answer (conformance
        // `search/answer-names-the-part-that-did-not-answer`: "the exact modes carry no notice")
        notices: a
            .notices
            .iter()
            .filter(|n| **n != hrafn::VectorsWhy::NotAsked)
            .map(|n| w::QueryNotice {
                kind: n.kind().as_str().to_owned(),
                detail: n.detail(),
            })
            .collect(),
        lag_line: a.lag_line(),
        view,
        epoch: 0,
        complete: false,
        exact: Vec::new(),
        moved: Vec::new(),
    }
}

/// EX, the exact group, put into OUT: its hits, its epoch, and whether it is complete (never while OF's view lags: a
/// seeding worktree's base answered, a check that did not end, a pass that waits).
fn put_exact(out: &mut w::QueryAnswer, ex: hrafn::exact::ExactAnswer, of: &ViewOf) {
    out.epoch = ex.epoch;
    out.complete = ex.complete && of.fresh.exact();
    out.exact = ex
        .hits
        .into_iter()
        .map(|h| w::ExactHit {
            path: h.path,
            line: h.line,
            start: h.range.start as u64,
            end: h.range.end as u64,
            text: h.text,
        })
        .collect();
    out.moved = ex.moved;
}

/// A path or glob an agent names: relative to the root and inside it (no leading `/`, no `..` part), 1 to 500
/// characters.
fn check_rel(p: &str, field: &str) -> Result<(), Error> {
    let bad = p.is_empty()
        || p.len() > 500
        || p.starts_with('/')
        || p.contains('\0')
        || p.split('/').any(|c| c == "..");
    if bad {
        return Err(error(
            ErrorCode::InvalidParams,
            "a path relative to the project root, inside it (no leading /, no ..), 1 to 500 characters",
            Some(field),
        ));
    }
    Ok(())
}

/// The most names one `search/symbols` or `search/usages` call takes.
pub const NAMES_MAX: usize = 20;

/// The names a call asks about, and whether it named one (NAME) rather than a list (NAMES): one of them, each 1 to 200
/// characters, NAMES 1 to [`NAMES_MAX`] long.
fn names_of(
    name: Option<String>,
    names: Option<Vec<String>>,
) -> Result<(Vec<String>, bool), Error> {
    let bad = |n: &str| n.trim().is_empty() || n.chars().count() > 200;
    match (name, names) {
        (Some(_), Some(_)) => Err(error(
            ErrorCode::InvalidParams,
            "name or names, not both",
            Some("names"),
        )),
        (Some(n), None) if !bad(&n) => Ok((vec![n], true)),
        (_, None) => Err(error(
            ErrorCode::InvalidParams,
            "a name of 1 to 200 characters",
            Some("name"),
        )),
        (None, Some(list))
            if !list.is_empty() && list.len() <= NAMES_MAX && !list.iter().any(|n| bad(n)) =>
        {
            Ok((list, false))
        }
        (None, Some(_)) => Err(error(
            ErrorCode::InvalidParams,
            "1 to 20 names of 1 to 200 characters",
            Some("names"),
        )),
    }
}

fn wire_hunk(h: super::history::HunkHit) -> w::CommitHunk {
    w::CommitHunk {
        path: h.path,
        line_start: h.line_start,
        line_end: h.line_end,
        text: h.text,
    }
}

fn wire_hit(h: hrafn::symbols::SymbolHit) -> w::SymbolHit {
    w::SymbolHit {
        path: h.path,
        name: h.name,
        kind: h.kind,
        line_start: h.line_start,
        line_end: h.line_end,
        sig: h.sig,
        doc1: h.doc1,
        container: h.container,
        class: h.class,
    }
}

fn wire_entry(e: hrafn::symbols::OutlineEntry) -> w::OutlineEntry {
    w::OutlineEntry {
        name: e.name,
        kind: e.kind,
        line_start: e.line_start,
        line_end: e.line_end,
        sig: e.sig,
        doc1: e.doc1,
        depth: e.depth,
    }
}

fn symbols_error(e: hrafn::symbols::SymbolsError) -> Error {
    match e {
        hrafn::symbols::SymbolsError::BadRegex(_) => {
            error(ErrorCode::InvalidParams, e.to_string(), Some("name"))
        }
        hrafn::symbols::SymbolsError::NotIndexed => {
            error(ErrorCode::InvalidParams, e.to_string(), Some("path"))
        }
        hrafn::symbols::SymbolsError::Store(e) => internal(e),
    }
}

fn scope_of(s: Option<w::Scope>) -> Scope {
    match s {
        Some(w::Scope::Tests) => Scope::Tests,
        Some(w::Scope::Docs) => Scope::Docs,
        Some(w::Scope::All) => Scope::All,
        Some(w::Scope::Code) | None => Scope::Code,
    }
}

/// `.drgnx/search.toml` of ROOT as a layer ([`hrafn::files::read_repo`], at most 64 KiB, read as data). No file is an
/// empty layer; a file that does not read is an `Err`.
pub fn config_file(b: &saman::Blocking, root: &Path) -> villa::Result<hrafn::rules::RuleSet> {
    hrafn::files::read_repo(b, root).map_err(|e| villa::Error::invalid(e.to_string()))
}

impl Hub {
    /// Hrafn's state in the hub whose one-shot tasks are owned by TREE (the hub's stop tree).
    pub fn new(tree: &saman::tree::Tree) -> Hub {
        Hub {
            front: OnceLock::new(),
            dirs: OnceLock::new(),
            search: OnceLock::new(),
            saved: OnceLock::new(),
            projects: Arc::new(slots::Slots::new(tree)),
            watches: Mutex::default(),
            download: Downloads::default(),
            embed: Arc::default(),
            probes: Probes::default(),
            serve: Mutex::new(None),
            shots: clock::Shots::new(tree, "search:shots"),
            following: OnceLock::new(),
            following_deny: OnceLock::new(),
            owners: tree.clone(),
        }
    }

    /// The front, once it is in its `Arc` (the MCP tool reaches the hub through it).
    pub fn bind(&self, front: &Arc<Front>) {
        annall::done(self.front.set(Arc::downgrade(front)), "methods");
        self.follow_engine();
        self.follow_deny();
    }

    /// The hub is stopping: every open project ends and its store is closed and awaited, so no code store's write is
    /// dropped at the exit.
    pub async fn close_projects(&self) {
        end_search(&self.projects, self.dirs.get().map(|d| &*d.caches)).await;
        self.projects.end();
        // the projects were the engines' users: now the engine's processes, the reranker and the embed worker end
        if let Some(search) = self.search.get() {
            search.stop().await;
        }
    }

    /// The front the hub was bound to, while it lives.
    pub fn front(&self) -> Option<Arc<Front>> {
        self.front.get()?.upgrade()
    }

    /// Where things are, once the server knows: ENV for the state and cache folders, DENY the hub's one deny-list, KEPT
    /// (`search.db`) for the consents, the install rows and the server pins.
    pub fn configure(
        &self,
        env: &Env,
        deny: norn::deny::SharedDeny,
        kept: urdr::Handle,
        parsers: Arc<hrafn::chunk::Parsers>,
        disks: urdr::disk::Disks,
    ) {
        let search = Arc::new(Search::new(
            env,
            kept.clone(),
            parsers.clone(),
            self.owners.clone(),
        ));
        // the owners of its turns, before any request
        search.start();
        annall::done(self.search.set(search), "methods");
        // the installs' restart story: one an earlier hub run left running has failed (the row's, never the files');
        // one this run began meanwhile goes on, so its order with an early download does not matter
        if let Some(search) = self.search.get() {
            let installs = search.installs().clone();
            // a model that is installed now, or gone, is another chain for the entity embedder
            let (mut rows, embed) = (installs.changes(), self.embed.clone());
            self.shots.spawn("search:installs-follow", async move {
                while rows.changed().await.is_ok() {
                    embed.moved();
                }
            });
            self.shots.spawn("search:install-rows", async move {
                installs
                    .at_start(&[default_model().id, hrafn_embed::default_gguf().id])
                    .await;
            });
            // the machine's GPUs read once, at the hub's start: `status.embedder` plans from them
            let machine = search.clone();
            self.shots.spawn("search:machine", async move {
                machine.read_machine().await;
            });
        }
        self.follow_engine();
        annall::done(
            self.saved.set(Arc::new(Saved::new(
                paths::state_dir(env).join("hub").join("search"),
            ))),
            "methods",
        );
        annall::done(
            self.dirs.set(Dirs {
                caches: super::caches::Caches::with_disks(&paths::state_dir(env), disks),
                env: env.clone(),
                deny,
                kept,
                parsers,
            }),
            "methods",
        );
        self.follow_deny();
    }

    /// The hub's disks (made at the server's start, given to [`Methods::configure`]): every store of the hub joins them, so
    /// the pressure of a disk is one state for all. Before `configure`, a private one.
    pub fn disks(&self) -> urdr::disk::Disks {
        self.dirs
            .get()
            .map(|d| d.caches.disks().clone())
            .unwrap_or_default()
    }

    /// `search.db`'s handle (test-hooks): the door of `__test_sql` into that store while the hub runs, through its one
    /// writer. None before [`Methods::configure`].
    #[cfg(feature = "test-hooks")]
    pub(crate) fn kept(&self) -> Option<urdr::Handle> {
        self.dirs.get().map(|d| d.kept.clone())
    }

    /// `status.degraded`'s rows from search: the built-in embedder on the CPU path after a lost GPU.
    pub fn degraded(&self) -> Vec<runstav::methods::hub::Degraded> {
        self.search
            .get()
            .and_then(|s| s.cpu_fallback())
            .map(|why| runstav::methods::hub::Degraded {
                part: "search/embed".to_string(),
                kind: "cpu-fallback".to_string(),
                why: format!("the built-in model lost its GPU and runs on the CPU: {why}"),
            })
            .into_iter()
            .collect()
    }

    /// The built-in model's worker, once its install row says it is installed. Everybody that embeds with it takes it here,
    /// so it knows what the settings say of the GPU on battery now.
    pub async fn builtin(&self) -> Option<Arc<WorkerEmbedder>> {
        let worker = self.search.get()?.builtin().await?;
        if let Some(front) = self.front() {
            worker.set_gpu_on_battery(crate::search::engine_setup::builtin_gpu_on_battery(
                &front.settings.current().loaded.values,
            ));
        }
        Some(worker)
    }

    /// `search/extra-gpus`: the answer to that notice. It is stored in the settings (the global overrides, as the editor's
    /// own sets are), and the notice is taken away.
    async fn extra_gpus(
        &self,
        front: &Front,
        p: w::ExtraGpusParams,
    ) -> Result<w::ExtraGpusAnswer, Error> {
        use super::engine_notice::{Answer, answer_overrides, clear_notice, gpu_set_key};
        let extra = self
            .search
            .get()
            .map(|s| s.extra_gpus())
            .unwrap_or_default();
        if extra.is_empty() {
            return Ok(w::ExtraGpusAnswer {
                gpus: Vec::new(),
                changed: false,
            });
        }
        let answer = match p.answer {
            w::ExtraGpusChoice::Use => Answer::Use,
            w::ExtraGpusChoice::Dismiss => Answer::Dismiss,
        };
        let list = answer_overrides(
            front.settings.global_overrides(),
            answer,
            &gpu_set_key(&extra),
        );
        front.settings.set_overrides(None, list).await?;
        front.broadcast("notice", clear_notice());
        Ok(w::ExtraGpusAnswer {
            gpus: extra.iter().map(|d| d.id.clone()).collect(),
            changed: true,
        })
    }

    /// `status.watch`: the inotify budget and each open project's watches.
    pub fn watch_status(&self) -> runstav::methods::hub::WatchStatus {
        use runstav::methods::hub::{ProjectWatch, WatchStatus};
        let mut projects = Vec::new();
        {
            let mut rows = saman::lock(&self.watches);
            rows.retain(|(_, w)| w.strong_count() > 0);
            for (root, w) in rows.iter() {
                if let Some(s) = w.upgrade().map(|s| saman::lock(&s).clone()) {
                    projects.push(ProjectWatch {
                        root: root.to_string_lossy().into_owned(),
                        watched: s.watched as u64,
                        error: s.error,
                    });
                }
            }
        }
        WatchStatus {
            // a `/proc` read never waits on a disk (the concurrency standard): no token
            max_user_watches: eitri::read_under_string(
                Path::new("/proc"),
                Path::new(MAX_USER_WATCHES),
                64,
            )
            .ok()
            .and_then(|t| t.trim().parse().ok()),
            projects,
        }
    }

    /// The Search view ran SPEC in ROOT (`search/run`): a recent search once it stands for the typing pause. Nothing
    /// before the hub has its folders. The file is written on a thread of its own, never on the search's path (a
    /// write and its sync took a key's search past the next key).
    pub fn offer_recent(
        &self,
        b2: &saman::Blocking,
        root: &std::path::Path,
        view: &str,
        spec: w::SearchSpec,
    ) {
        let Some(s) = self.saved.get() else { return };
        if s.offer(b2, root, view, spec, crate::clock::now()) {
            let (s, root) = (Arc::clone(s), root.to_path_buf());
            self.shots.spawn("search-recent", async move {
                annall::done(
                    clock::blocking(move |b| annall::done(s.flush(b, &root), "methods")).await,
                    "search-recent",
                );
            });
        }
    }

    /// `search/symbol-at`. The name of a definition is text of its file, so a file on the deny-list is refused.
    async fn symbol_at(&self, a: w::SymbolAtParams) -> Result<w::SymbolAt, Error> {
        self.refuse_denied(Path::new(a.root.as_str()).join(&a.file), "file")
            .await?;
        symbol_at(&self.parsers().current(), a).await
    }

    /// F with the recent and saved searches, on a blocking thread (their files are read and written there).
    async fn on_saved<R: Send + 'static>(
        &self,
        f: impl FnOnce(&saman::Blocking, &Saved) -> Result<R, Error> + Send + 'static,
    ) -> Result<R, Error> {
        let s = self
            .saved
            .get()
            .cloned()
            .ok_or_else(|| internal("search is not set up in this hub (no folders yet)"))?;
        clock::blocking(move |b| f(b, &s)).await.map_err(internal)?
    }

    /// `search/recent`: ROOT's recent searches, newest first.
    pub(crate) async fn recent(&self, r: &w::RootParams) -> Result<w::RecentAnswer, Error> {
        let root = PathBuf::from(r.root.as_str());
        self.on_saved(move |b, s| {
            Ok(w::RecentAnswer {
                recent: s.recent(b, &root, crate::clock::now()),
            })
        })
        .await
    }

    /// `search/saved/list`: ROOT's saved searches, then the project's.
    pub(crate) async fn saved_list(&self, r: &w::RootParams) -> Result<w::SavedList, Error> {
        let root = PathBuf::from(r.root.as_str());
        self.on_saved(move |b, s| {
            let (saved, problems) = s.list(b, &root);
            Ok(w::SavedList { saved, problems })
        })
        .await
    }

    /// `search/scope-bases`: the Branch scope's menu of ROOT.
    pub(crate) async fn scope_bases(&self, r: &w::RootParams) -> Result<w::ScopeBases, Error> {
        let root = PathBuf::from(r.root.as_str());
        crate::clock::blocking(move |b| scope::bases(b, &root))
            .await
            .map_err(internal)?
            .map_err(|e| error(ErrorCode::InvalidParams, e.to_string(), Some("root")))
    }

    /// The hub's parser set holder; a text-only one while search is not set up (nothing then parses).
    pub fn parsers(&self) -> Arc<hrafn::chunk::Parsers> {
        match self.dirs.get() {
            Some(d) => d.parsers.clone(),
            None => Arc::new(hrafn::chunk::Parsers::text_only()),
        }
    }

    fn dirs(&self) -> Result<&Dirs, Error> {
        self.dirs
            .get()
            .ok_or_else(|| internal("search is not set up in this hub (no folders yet)"))
    }

    /// The servers that can embed, in the gateway's order, with the model each embeds with.
    fn servers(&self, front: &Front) -> Vec<ProviderEmbedder> {
        self.servers_why(front).0
    }

    /// [`Hub::servers`], and why there are none when the gateway cannot say (it is not listening): a query puts that in
    /// its answer instead of reading it as "no server is set up".
    fn servers_why(&self, front: &Front) -> (Vec<ProviderEmbedder>, Option<String>) {
        let current = front.settings.current();
        let chain = crate::settings::providers::role_chain(
            &current.loaded.values.ai_roles,
            &crate::settings::defaults().roles,
            "embed",
        );
        match front.gate.embedders(&chain) {
            Ok(v) => (v, None),
            Err(e) => (Vec::new(), Some(e.message)),
        }
    }

    /// What server S proves of its model now: a probe of it, read at need. Calls that ask while one is in flight take
    /// its answer (which S then takes as its own), so concurrent queries cost the server one probe; nothing is kept
    /// after it answers. None: it does not answer.
    async fn probed(&self, s: &ProviderEmbedder) -> Option<Identity> {
        self.probed_why(s).await.ok()
    }

    /// [`Hub::probed`] with the reason a server does not answer: the probe's own error, kept for the answer's notice.
    async fn probed_why(&self, s: &ProviderEmbedder) -> Result<Identity, String> {
        let key = s.cache_key();
        let (mut rx, mine) = {
            let mut p = saman::lock(&self.probes);
            match p.get(&key) {
                Some(tx) => (tx.subscribe(), None),
                None => {
                    let tx = Arc::new(tokio::sync::watch::channel(None).0);
                    p.insert(key.clone(), tx.clone());
                    (tx.subscribe(), Some(tx))
                }
            }
        };
        if let Some(tx) = mine {
            // the entry goes with this call, answered or dropped: a waiter of a dropped probe probes itself
            let flight = Flight {
                probes: &self.probes,
                key,
            };
            let got = DocEmbedder::probe(s).await.map_err(|e| e.0);
            drop(flight);
            tx.send_replace(Some(got.clone()));
            return got;
        }
        // the answer taken out of the watch's guard before any await
        let answered = crate::clock::real(rx.wait_for(Option::is_some))
            .await
            .map(|v| v.clone());
        match answered {
            Ok(Some(got)) => {
                if let Ok(i) = &got {
                    s.seed(i.clone());
                }
                got
            }
            // the probe of the call it waited on was dropped: this call probes itself
            Ok(None) | Err(_) => DocEmbedder::probe(s).await.map_err(|e| e.0),
        }
    }

    fn builtin_on(front: &Front) -> bool {
        front.settings.current().loaded.values.search_builtin
    }

    /// The names the editor's per-project settings of ROOT's project are under (its id and slug).
    async fn project_names(front: &Front, root: &Path) -> Result<Vec<String>, String> {
        // git runs (up to 3 s): not on a runtime worker; a git that cannot answer is an error, never the global
        // settings in the project's place
        front.project_names(root).await.map_err(|e| e.to_string())
    }

    /// The checkout `search.base` names for ROOT's project, when it does; `Err` (naming git) when the project
    /// cannot be read.
    async fn base_for(front: &Front, root: &Path) -> Result<Option<PathBuf>, String> {
        let names = Self::project_names(front, root).await?;
        Ok(names
            .iter()
            .find_map(|p| {
                front
                    .settings
                    .effective("search.base", Some(p))
                    .filter(|(_, seen)| *seen)
                    .map(|(v, _)| v)
            })
            .and_then(|v| v.as_str().map(PathBuf::from)))
    }

    /// The project's user layer (`search.rules`) and `search.off`, as the editor sent them for the project;
    /// `Err` (naming git) when the project cannot be read: never the global settings in its place. The repo's layer
    /// (`.drgnx/search.toml`, in the base checkout) is not read here: tier 1 reads it at every listing.
    async fn config_for(&self, front: &Front, root: &Path) -> Result<Config, String> {
        let mut cfg = Config::default();
        let names = Self::project_names(front, root).await?;
        let get = |name: &str| -> Option<Value> {
            names.iter().find_map(|p| {
                front
                    .settings
                    .effective(name, Some(p))
                    .filter(|(_, seen)| *seen)
                    .map(|(v, _)| v)
            })
        };
        cfg.user = get("search.rules")
            .and_then(|v| {
                serde_json::from_value::<std::collections::BTreeMap<String, Vec<String>>>(v).ok()
            })
            .and_then(|m| crate::settings::search_rules(m.into_iter().collect()).ok())
            .unwrap_or_default();
        if get("search.off").and_then(|v| v.as_bool()) == Some(true) {
            cfg.off = true;
        }
        Ok(cfg)
    }

    /// Tier 2's sources: the EMBEDDERS, then the `vectors` providers REMOTES (another machine's `embed serve`).
    fn sources_of(
        &self,
        front: &Front,
        embedders: Vec<Arc<dyn DocEmbedder>>,
        remotes: Vec<muninn::host::VectorsProvider>,
    ) -> Vec<Arc<dyn super::sources::Source>> {
        let db = self.dirs().ok().map(|d| d.kept.clone());
        let docs = embedders.into_iter().map(|e| {
            Arc::new(super::sources::DocSource::new(e)) as Arc<dyn super::sources::Source>
        });
        let remote = remotes.into_iter().map(|v| {
            let muninn::host::VectorsProvider {
                id,
                url,
                token,
                trusted,
            } = v;
            let pins: Arc<dyn super::remote::Pins> = match &db {
                Some(db) => Arc::new(super::remote::KvPins {
                    db: db.clone(),
                    provider: id.clone(),
                }),
                None => Arc::new(super::remote::MemPins::default()),
            };
            Arc::new(super::remote::RemoteVectors::new(
                super::remote::RemoteSpec {
                    id,
                    url,
                    token,
                    trusted,
                    pins,
                    ledger: Some(front.gate.ledger()),
                },
            )) as Arc<dyn super::sources::Source>
        });
        docs.chain(remote).collect()
    }

    /// The open project whose id is ID, without opening one (a reader of its watcher, `search/files`). None when it is
    /// not open (or opening now), or while another call holds the map of slots.
    pub fn opened(&self, id: &str) -> Option<Arc<Project>> {
        self.projects.find(id)?.peek(|o| o.project.clone())
    }

    /// How many projects were ended since the hub started (test-hooks: `__test_projects_ended`).
    #[cfg(feature = "test-hooks")]
    pub fn projects_ended(&self) -> u64 {
        self.dirs().map_or(0, |d| d.caches.ended())
    }

    /// The project of ROOT, opened if it is not (and opened again when its embedders changed).
    pub async fn project(&self, front: &Front, root: &Path) -> Result<Arc<Project>, Error> {
        let dirs = self.dirs()?;
        // `search.cache-cap` as it is now, for the caches' next sweep (a change applies at once); held to the end,
        // so a project opened below shares these caches
        let caches = dirs.caches.clone();
        caches.set_cap(front.settings.current().loaded.values.search_cache_cap);
        let (real, id) = project_id(&front.door(), root).await.map_err(|e| {
            error(
                ErrorCode::InvalidParams,
                format!("{}: {e}", root.display()),
                Some("root"),
            )
        })?;
        let mut embedders: Vec<Arc<dyn DocEmbedder>> = Vec::new();
        // what each embedder proves now: the project is another one when a fingerprint changes (a server swapped for
        // another model), and a server that does not answer has none
        let mut fingerprints: Vec<String> = Vec::new();
        // the local engine first, when the role names it and it may run (it knows its fingerprint without a start)
        // and its tokenizer, which Hrafn fits the chunks to (none without the engine)
        let mut tokens: Option<Arc<dyn hrafn::TokenCount>> = None;
        // the chain names the engine, and the access it has now (its kind and cause, typed, are part of the sources'
        // sig); why it is no source is read by the project from the owner's view, never kept here
        let mut names_engine = false;
        let mut engine_sig = String::new();
        if let Some((_, access)) = self.engine_access(front, Purpose::Bulk).await {
            names_engine = true;
            engine_sig = access.sig();
            if let Some(e) = access.pool() {
                fingerprints.push(e.identity().fp.hex());
                tokens = Some(Arc::new(super::engine_pool::PoolTokens(e.clone())));
                embedders.push(e.clone());
            }
        }
        for (i, s) in self.servers(front).into_iter().enumerate() {
            fingerprints.push(
                self.probed(&s)
                    .await
                    .map_or_else(|| format!("down:{i}"), |id| id.fp.hex()),
            );
            embedders.push(Arc::new(s));
        }
        if Self::builtin_on(front)
            && let Some(b) = self.builtin().await
        {
            fingerprints
                .push(DocEmbedder::identity(b.as_ref()).map_or_else(String::new, |id| id.fp.hex()));
            embedders.push(b);
        }
        // the `vectors` providers (another machine's `embed serve`): lookup sources, embedders when trusted (MP-18)
        // the stamp first: a key that lands between the two is in the sources and not yet in the stamp, so the next
        // call opens the project once more, never the reverse
        fingerprints.extend(front.gate.vectors_stamp());
        let remotes = front.gate.vectors();
        // a project that cannot be read is an error the user sees (the Search view's state line), never a search
        // with the global settings or off; nothing is opened, the next call asks git again
        let unread = |e: String| internal(format!("search: {e}"));
        let base = Self::base_for(front, &real).await.map_err(unread)?;
        // another base is another project: it is opened again (and its base rebuilt). Other sources are the same
        // project's: one transition, tier 2 kept
        let sig = base
            .iter()
            .map(|b| format!("base={}", b.display()))
            .collect::<Vec<_>>()
            .join(",");
        let sources_sig = format!("{}|{engine_sig}", fingerprints.join(","));
        // this project's own turn, for its whole open: no other project waits for it
        let slot = self.projects.slot(&id);
        let Some(bound) = self.front() else {
            return Err(internal("search: the hub is not bound to its front"));
        };
        // the job owns its hub: the bound front holds the one the hub is in
        let (me, given) = (
            bound.search.clone(),
            OpenWith {
                real,
                base,
                sig,
                sources_sig,
                tokens,
                embedders,
                remotes,
                names_engine,
            },
        );
        let held = slot.clone();
        slot.turn(move |mut open| async move {
            let opened = me.open_project(&bound, given, &held, &mut open).await;
            (open, opened)
        })
        .await
        .map_err(|e| internal(format!("search: the project's turn: {e}")))?
    }

    /// The part of [`Hub::project`] that is one turn of the project's SLOT: OPEN is the state the slot kept (none: not
    /// open), and what it holds after is what the slot keeps.
    async fn open_project(
        &self,
        front: &Front,
        given: OpenWith,
        slot: &slots::Slot<Open>,
        open: &mut Option<Open>,
    ) -> Result<Arc<Project>, Error> {
        let OpenWith {
            real,
            base,
            sig,
            sources_sig,
            tokens,
            embedders,
            remotes,
            names_engine,
        } = given;
        let dirs = self.dirs()?;
        let unread = |e: String| internal(format!("search: {e}"));
        // `search.battery-engine` as it is now: a change counts from the next pass of tier 2
        let battery_engine = front.settings.current().loaded.values.search_battery_engine;
        // read before the open reads it: a list that comes between the two opens the project once more, never the reverse
        let deny = self.deny()?;
        let stays = match open.as_ref() {
            Some(o) => o.sig == sig && !denied::touched(o, &deny).await,
            None => false,
        };
        if let Some(o) = open.as_mut()
            && stays
        {
            o.deny = deny;
            o.project.set_battery_engine(battery_engine);
            o.project.set_token_count(tokens);
            if o.sources != sources_sig {
                o.project
                    .set_sources(self.sources_of(front, embedders, remotes), names_engine);
                o.sources = sources_sig;
            }
            return Ok(o.project.clone());
        }
        slot.doing("the project opens");
        let begun = clock::now();
        let config = self
            .config_for(front, base.as_deref().unwrap_or(&real))
            .await
            .map_err(unread)?;
        // another base, or a list that names other files of it: the old project ends (its work joined, its store closed and
        // awaited) before the new one opens the file and takes out what the list names
        if let Some(old) = open.take() {
            old.project.close().await;
        }
        let project = Arc::new(
            Project::open(ProjectSpec {
                root: real.clone(),
                state: paths::state_dir(&dirs.env),
                caches: dirs.caches.clone(),
                deny: dirs.deny.clone(),
                parsers: dirs.parsers.clone(),
                door: front.door(),
                config,
                // its sources come with the transition below, as every change of them does
                embedders: Vec::new(),
                power_root: power::root(),
                base,
                #[cfg(feature = "test-hooks")]
                test_permits: None,
                #[cfg(feature = "test-hooks")]
                test_pressure: None,
            })
            .await
            .map_err(project_error)?,
        );
        // the index's snapshots are changes on the hub's bus from now on
        if let Err(e) = project.publish_to(front.bus.bus().clone()).await {
            tracing::warn!(
                "search: {} is not published on the bus: {e}",
                real.display()
            );
        }
        project.set_token_count(tokens);
        // tier 2's state follows the engine owner's snapshots from now on
        if let Some(search) = self.search.get() {
            project.set_engine_view(search.engine_owner().view());
            let (moved, watched) = search.host_view();
            project.watch_host(moved, watched);
        }
        project.set_sources(self.sources_of(front, embedders, remotes), names_engine);
        let common = real.join(".git");
        let watch = Arc::new(hrafn::ProjectWatch::new(move || {
            hrafn::HostWatch::new(&common).map(|w| Arc::new(w) as Arc<dyn hrafn::Watch>)
        }));
        // the base checkout's events arm tier 1: it is the watcher's main tree
        let base_root = project.base_root().to_path_buf();
        let at = real.clone();
        // reads the git files: on the blocking pool, not on a runtime worker
        let main = clock::blocking(move |b| match stofn::gitdirs::git_dirs(b, &base_root) {
            Some((gitdir, _)) if base_root != at => hrafn::TreeSpec {
                key: hrafn::MAIN_TREE.into(),
                root: base_root,
                gitdir,
            },
            _ => hrafn::TreeSpec::main(&at),
        })
        .await
        .map_err(internal)?;
        let (w2, p2) = (watch.clone(), project.clone());
        let added = crate::clock::blocking(move |b| {
            let added = w2.add_tree(b, main);
            if w2.is_up() {
                p2.watch(b, w2.clone());
            }
            added
        })
        .await
        .map_err(internal)?;
        let state = hrafn::Watch::shared_state(&*watch);
        if let Err(e) = added {
            let mut s = saman::lock(&state);
            if s.error.is_none() {
                tracing::warn!("search: no file watch for {}: {e}", real.display());
                s.error = Some(e.to_string());
            }
        }
        let error = saman::lock(&state).error.clone();
        if let Some(e) = error {
            tracing::warn!("search: {} runs unwatched: {e}", real.display());
        }
        {
            let mut rows = saman::lock(&self.watches);
            rows.retain(|(_, w)| w.strong_count() > 0);
            rows.push((real.clone(), Arc::downgrade(&state)));
        }
        project.set_battery_engine(battery_engine);
        project.start_tier2();
        let weak = Arc::downgrade(&project);
        let mut arrivals = project.arrivals();
        // the project's own task: its close ends it
        project.own_task(clock::spawn("search:driver", async move {
            // tier 1 takes what the file watch noted when the watcher says so (an event), and when the quiet period
            // of a save or a git change that was taken is over (a deadline each new event moves), never by looking again
            loop {
                let Some(p) = weak.upgrade() else { return };
                if let Err(e) = p.run_due().await {
                    tracing::warn!("search: tier 1 of {}: {e}", p.root().display());
                }
                let wait = p.tick_in().await.ok().flatten();
                drop(p);
                tokio::select! {
                    changed = arrivals.changed() => {
                        // the project is gone
                        if changed.is_err() {
                            return;
                        }
                    }
                    () = async {
                        match wait {
                            // timer: deadline — the quiet period of a taken save or git change; a new event moves it
                            Some(d) => clock::sleep(d).await,
                            None => std::future::pending().await,
                        }
                    } => {}
                }
            }
        }));
        *open = Some(Open {
            project: project.clone(),
            sig,
            sources: sources_sig,
            deny,
            _watch: watch,
            _watch_state: state,
        });
        // the longest turn of the slot: every other call on this project waited for it
        tracing::info!(
            "search: {} opened in {} ms",
            project.root().display(),
            clock::now().saturating_duration_since(begun).as_millis()
        );
        Ok(project)
    }

    async fn builtin_reason(&self, front: &Front) -> String {
        if !Self::builtin_on(front) {
            return "the built-in model is off (search.builtin)".into();
        }
        let Some(search) = self.search.get() else {
            return "the built-in model is not set up".into();
        };
        if search.builtin_ready().await.is_some() {
            return "the built-in model did not answer".into();
        }
        match search.installs().row(default_model().id).await {
            None => "built-in model not downloaded".into(),
            Some(row) => format!("the built-in model: {}", row.text()),
        }
    }

    /// The answer to Q about its root's code (the MCP tool's and `search/query`'s), from the root's view (a linked
    /// worktree's rows over the base), or from the base with `base`. The planner (one-engine design §3): `text`,
    /// `regex` and `pattern` are the exact group alone, complete over one snapshot; `auto` and `name` put the exact
    /// group (the text as it is; as a whole word for `name`) before the ranked hits; `meaning` is the ranked hits
    /// alone. Every answer carries the epoch it was read at, and is complete only when its exact group is the view's
    /// whole answer (a seeding worktree's is not).
    pub async fn query(&self, front: &Front, q: &w::QueryParams) -> Result<w::QueryAnswer, Error> {
        self.told(|| self.query_once(front, q)).await
    }

    async fn query_once(&self, front: &Front, q: &w::QueryParams) -> Result<w::QueryAnswer, Error> {
        let mode = q.mode.unwrap_or_default();
        let narrow = Arc::new(narrow_of(q).await?);
        let (p, of) = self
            .view_of(front, Path::new(q.root.as_str()), q.base == Some(true))
            .await?;
        if matches!(
            mode,
            w::QueryMode::Text | w::QueryMode::Regex | w::QueryMode::Pattern
        ) {
            let ex = self.exact_group(front, &p, &of, q, mode, &narrow).await?;
            let lag = p.lag_in(None, of.view).await.map_err(project_error)?;
            let a = hrafn::Answer {
                hits: Vec::new(),
                lag,
                model: None,
                // a text, regex or pattern question never asks for vectors: nothing is missing, and no vectors line
                notices: vec![hrafn::VectorsWhy::NotAsked],
            };
            let mut out = wire_answer(&a, wire_view(&of, &a));
            put_exact(&mut out, ex, &of);
            return Ok(out);
        }
        let mut out = if !narrow.is_empty() {
            // the top 100 of the fused list, then the files in scope, then the k asked for
            let mut wide = q.clone();
            wide.k = Some(100);
            let mut o = self.ranked(front, &wide, &p, &of).await?;
            o.hits.retain(|h| narrow.allows(&h.path));
            o.hits.truncate(q.k.unwrap_or(10).clamp(1, 100) as usize);
            o
        } else {
            self.ranked(front, q, &p, &of).await?
        };
        if mode == w::QueryMode::Meaning {
            out.epoch = p.store().epoch().await.map_err(internal)?;
        } else {
            let ex = self.exact_group(front, &p, &of, q, mode, &narrow).await?;
            put_exact(&mut out, ex, &of);
        }
        Ok(out)
    }

    /// Q's exact group in MODE over the snapshot of OF's view, read under OF's root: the text as it is (`auto`,
    /// `text`), as a whole word (`name`), a regular expression (`regex`, across lines when it has a `\n`) or a
    /// structural pattern in `lang` (`pattern`). The wire's caller is an agent's admission: a secret-looking name is
    /// never answered, `include_ignored` or not (`hrafn::files::visible_name`).
    async fn exact_group(
        &self,
        front: &Front,
        p: &Arc<Project>,
        of: &ViewOf,
        q: &w::QueryParams,
        mode: w::QueryMode,
        cut: &Arc<hrafn::files::PathGlobs>,
    ) -> Result<hrafn::exact::ExactAnswer, Error> {
        use hrafn::exact::{Case, ExactError, ExactQuery};
        let text = q.text.as_str().to_string();
        let eq = ExactQuery {
            regex: mode == w::QueryMode::Regex,
            case: match q.case {
                None | Some(w::QueryCase::Smart) => Case::Smart,
                Some(w::QueryCase::Sensitive) => Case::Sensitive,
                Some(w::QueryCase::Insensitive) => Case::Insensitive,
            },
            word: q.word == Some(true) || mode == w::QueryMode::Name,
            multiline: mode == w::QueryMode::Regex && text.contains("\\n"),
            include_ignored: q.include_ignored == Some(true),
            caller: hrafn::files::Caller::Agent,
            paths: (!cut.is_empty()).then(|| Arc::clone(cut)),
            pattern: text.clone(),
            ..ExactQuery::default()
        };
        let pattern = if mode == w::QueryMode::Pattern {
            let name = q.lang.as_deref().unwrap_or("");
            let lang = hrafn::Lang::parse(name);
            if lang == hrafn::Lang::Text {
                return Err(error(
                    ErrorCode::InvalidParams,
                    format!("a pattern names its language (rust, python, …); not {name:?}"),
                    Some("lang"),
                ));
            }
            Some(
                hrafn::structural::Pattern::new(&self.parsers().current(), lang, &text, None)
                    .map_err(|e| error(ErrorCode::InvalidParams, e, Some("text")))?,
            )
        } else {
            None
        };
        // plain git never runs where a sandboxed agent worked: such a tree gets the gix door
        let touched = of.worktree.is_some()
            && front
                .core
                .runs
                .git()
                .is_touched(Path::new(q.root.as_str()))
                .await
                .unwrap_or(true);
        // the index narrows which files are read, never what they answer (a file it does not hold is read anyway)
        let need = match &pattern {
            Some(pat) => hrafn::ngram::need_of_pattern(pat.literals()),
            None => hrafn::exact::need(&eq),
        };
        let (snap, narrow) = p
            .store()
            .snapshot_narrowed(of.view, need)
            .await
            .map_err(internal)?;
        let root = of.root.clone();
        let project = Arc::clone(p);
        let found = crate::clock::blocking(move |b| {
            let door = hrafn::door::door(hrafn::DoorKind::for_tree(touched));
            // the deny-list holds for the ignored files too (one-engine design §3a rule 2)
            let allow = |b: &saman::Blocking, rel: &str| project.allowed_under(b, &root, rel);
            match &pattern {
                Some(pat) => hrafn::exact::scan_pattern(
                    b,
                    &hrafn::exact::Reads {
                        snap: &snap,
                        root: &root,
                        door: door.as_ref(),
                        allow: &allow,
                        narrow: narrow.as_ref(),
                    },
                    pat,
                    &eq,
                ),
                None => hrafn::exact::scan_with(
                    b,
                    &snap,
                    &root,
                    door.as_ref(),
                    &allow,
                    &eq,
                    narrow.as_ref(),
                ),
            }
        })
        .await
        .map_err(internal)?;
        found.map_err(|e| match e {
            ExactError::Pattern(e) => error(ErrorCode::InvalidParams, e, Some("text")),
            e => internal(e),
        })
    }

    /// The ranked hits of Q over OF's view of P (names, keywords, paths and vectors fused).
    async fn ranked(
        &self,
        front: &Front,
        q: &w::QueryParams,
        p: &Arc<Project>,
        of: &ViewOf,
    ) -> Result<w::QueryAnswer, Error> {
        let (text, scope, k) = (q.text.as_str(), scope_of(q.scope), q.k.unwrap_or(10));
        let builtin = if Self::builtin_on(front) {
            self.builtin().await
        } else {
            None
        };
        let builtin_id = builtin
            .as_ref()
            .and_then(|b| DocEmbedder::identity(b.as_ref()));
        let builtin_lag = match &builtin_id {
            Some(id) => Some(p.lag(Some(id)).await.map_err(project_error)?),
            None => None,
        };
        let covers = |l: &Lag| {
            u64::from(l.chunks_total.saturating_sub(l.chunks_behind)) * 100
                >= u64::from(l.chunks_total) * 95
        };
        let mut infos: Vec<(Fingerprint, Lag, bool)> = Vec::new();
        let mut qvecs: HashMap<Fingerprint, Vec<f32>> = HashMap::new();
        let mut labels: HashMap<Fingerprint, String> = HashMap::new();
        let mut ids: HashMap<Fingerprint, Identity> = HashMap::new();
        // each part asked that did not answer, with its reason: they reach the answer whether another part answered or not
        let mut notices: Vec<hrafn::VectorsWhy> = Vec::new();
        // the local engine is asked as a server is: first, when it covers enough or is the only way to vectors
        // this query's own access: its reason and its pool (the reranker's too) come from the one snapshot it was made from
        let engine_access = self.engine_access(front, Purpose::Question).await;
        let engine_why: Option<Reason> = engine_access.as_ref().and_then(|(_, a)| a.reason());
        let engine_pool: Option<Arc<EnginePool>> =
            engine_access.as_ref().and_then(|(_, a)| a.pool().cloned());
        if let Some(e) = engine_pool.clone() {
            let id = e.identity();
            let lag = p.lag(Some(&id)).await.map_err(project_error)?;
            ids.insert(id.fp, id.clone());
            let up = if covers(&lag) || builtin_id.is_none() {
                match e.embed_query(text, Some(scope.instruction())).await {
                    Ok(v) => {
                        qvecs.insert(id.fp, v);
                        true
                    }
                    Err(why) => {
                        tracing::debug!(
                            "search: the local engine did not answer the question: {}",
                            why.0
                        );
                        notices.push(hrafn::VectorsWhy::EmbedDown {
                            part: hrafn::Part::Named(id.label.clone()),
                            error: why.0.to_string(),
                        });
                        false
                    }
                }
            } else {
                false
            };
            labels.insert(id.fp, id.label);
            infos.push((id.fp, lag, up));
        }
        let (servers, gate_down) = self.servers_why(front);
        if let Some(why) = gate_down {
            notices.push(hrafn::VectorsWhy::EmbedDown {
                part: hrafn::Part::Gateway,
                error: why.to_string(),
            });
        }
        for s in servers {
            // a server states its model now (a probe of the last few seconds counts): another model under the same
            // URL is another fingerprint, with its own vectors
            let id = match self.probed_why(&s).await {
                Ok(id) => id,
                Err(why) => {
                    notices.push(hrafn::VectorsWhy::EmbedDown {
                        part: hrafn::Part::Named(s.provider().to_string()),
                        error: why.to_string(),
                    });
                    continue;
                }
            };
            let lag = p.lag(Some(&id)).await.map_err(project_error)?;
            ids.insert(id.fp, id.clone());
            // only a server that could win is asked: one that covers enough, or the only way to vectors
            let up = if covers(&lag) || builtin_id.is_none() {
                match s.embed_query(text, Some(scope.instruction())).await {
                    Ok(v) => {
                        qvecs.insert(id.fp, v);
                        true
                    }
                    Err(e) => {
                        tracing::debug!(
                            "search: {} did not answer the question: {}",
                            id.label,
                            e.0
                        );
                        notices.push(hrafn::VectorsWhy::EmbedDown {
                            part: hrafn::Part::Named(id.label.clone()),
                            error: e.0.to_string(),
                        });
                        false
                    }
                }
            } else {
                false
            };
            labels.insert(id.fp, id.label);
            infos.push((id.fp, lag, up));
        }
        let chosen = prefer(
            builtin_id
                .as_ref()
                .zip(builtin_lag.as_ref())
                .map(|(i, l)| (&i.fp, l)),
            &infos,
        );
        if let Some(i) = &builtin_id {
            labels.insert(i.fp, i.label.clone());
            ids.insert(i.fp, i.clone());
        }
        let mut no_model = None;
        let qvec: Option<(Fingerprint, Vec<f32>)> = match chosen {
            Some(m) if qvecs.contains_key(&m) => qvecs.remove(&m).map(|v| (m, v)),
            Some(m) => match &builtin {
                Some(b) => match b.embed_query(text, None).await {
                    Ok(v) => {
                        // the built-in worker answered: on the CPU, after a lost GPU, it says so in the answer
                        notices.extend(cpu_fallback_notice(&b.facts()));
                        Some((m, v))
                    }
                    Err(e) => {
                        notices.push(hrafn::VectorsWhy::EmbedDown {
                            part: hrafn::Part::Builtin,
                            error: e.0.to_string(),
                        });
                        None
                    }
                },
                None => None,
            },
            None => {
                let builtin_why = self.builtin_reason(front).await;
                no_model = Some(no_vectors_reason(engine_why.as_ref(), || builtin_why));
                None
            }
        };
        let q = Query {
            text: text.to_string(),
            scope,
            k: k.clamp(1, 100),
            path_weight: hrafn::query::PATH_WEIGHT,
            dir_weight: hrafn::query::DIR_WEIGHT,
        };
        // the chosen fingerprint's cache (its identity is the one a server or the built-in model proved above)
        let qvec = match qvec {
            Some((m, v)) => match ids.get(&m) {
                Some(id) => Some((p.cache(id).await.map_err(project_error)?, v)),
                None => None,
            },
            None => None,
        };
        // the dirty set (an edit's chunks) embedded before the vector list, within `search.fresh-ms` (Hrafn Task 34);
        // what does not fit is named in the lag line
        let mut newer = 0;
        if let Some((cache, _)) = &qvec {
            let within = front
                .settings
                .current()
                .loaded
                .values
                .search_fresh_ms
                .map_or(super::project::FRESH_MS, Duration::from_millis);
            if !within.is_zero() {
                let fresh = p.embed_dirty(cache, within).await.map_err(project_error)?;
                newer = fresh.left;
                // a time limit is the budget, and the lag line counts what it left; a source that is down is a notice
                if let Some(super::project::FreshWhy::SourceDown(why)) = fresh.why {
                    notices.push(hrafn::VectorsWhy::EmbedDown {
                        part: hrafn::Part::NewerChunks,
                        error: why.to_string(),
                    });
                }
            }
        }
        // `search.rerank`: the local reranker (the engine's GPU lane) reorders the top 30; without it installed or its
        // GPU the answer is the fused one, with a notice
        let reranker = if front.settings.current().loaded.values.search_rerank {
            match engine_pool.as_ref().and_then(|pool| pool.reranker()) {
                Some(r) => Some(r),
                None => {
                    notices.push(hrafn::VectorsWhy::Rerank(hrafn::RerankWhy::NotInstalled));
                    None
                }
            }
        } else {
            None
        };
        let (pr, at) = (p.clone(), of.root.clone());
        let mut a = hrafn::rerank::search_reranked(
            p.store(),
            &q,
            of.view,
            qvec.as_ref().map(|(c, v)| (c.as_ref(), v.as_slice())),
            &hrafn::now_with(move |b, rel| pr.read_now_in(b, &at, rel)),
            reranker
                .as_deref()
                .map(|r| r as &dyn hrafn::rerank::Reranker),
        )
        .await
        .map_err(internal)?;
        // an answer with no vectors says why, always: the reason the engine's wait or the built-in model gave, else the
        // reason of a part that was asked and did not answer (its notice), else the built-in model's own state
        if a.model.is_none() {
            let explained = a.notices.iter().chain(&notices).any(|n| {
                matches!(
                    n.kind(),
                    hrafn::NoticeKind::NoModel | hrafn::NoticeKind::EmbedDown
                )
            });
            let why = match no_model {
                Some(why) => Some(why),
                None if !explained => {
                    Some(hrafn::NoModelWhy::Builtin(self.builtin_reason(front).await))
                }
                None => None,
            };
            if let Some(why) = why {
                a.notices.insert(0, hrafn::VectorsWhy::NoModel(why));
            }
        }
        for n in notices {
            a.say(n);
        }
        let view = wire_view(of, &a);
        let mut out = wire_answer(&a, view);
        if newer > 0 {
            out.lag_line
                .push_str(&format!("; pending: {newer} chunks newer than the vectors"));
        }
        // clients print the label, not the 64 hex characters
        if let Some(hex) = &a.model
            && let Some(label) = Fingerprint::parse(hex).and_then(|fp| labels.get(&fp))
        {
            out.lag_line = out.lag_line.replace(hex.as_str(), label);
            out.label = Some(label.clone());
        }
        Ok(out)
    }

    /// ROOT's project, with tier 1 current, and the view its questions answer from: the base when BASE, else the
    /// worktree's own (H16).
    async fn view_of(
        &self,
        front: &Front,
        root: &Path,
        base: bool,
    ) -> Result<(Arc<Project>, ViewOf), Error> {
        let p = self.project(front, root).await?;
        // the gate of the base and of the tree runs inside: the view is exact, or says what lags
        let of = if base {
            p.base_view().await.map_err(project_error)?
        } else {
            // plain git never runs where a sandboxed agent worked: such a tree gets the gix door
            let touched = front.core.runs.git().is_touched(root).await.unwrap_or(true);
            p.view_for(root, touched).await.map_err(project_error)?
        };
        Ok((p, of))
    }

    /// How current a structural answer from OF is, once LIVE closed what it could: the owed files LIVE read are no lag
    /// (their answer is of their bytes now); the ones it did not read are the `owed` lag (their rows are out of the answer).
    async fn fresh(
        &self,
        p: &Project,
        of: &ViewOf,
        live: &hrafn::live::Live,
    ) -> Result<w::Fresh, Error> {
        let lag = p.lag_in(None, of.view).await.map_err(project_error)?;
        let mut view_fresh = of.fresh.clone();
        view_fresh.lags.retain(|l| l.why != hrafn::LagWhy::Owed);
        // a hub whose grammars are not built has no definitions from those languages: the answer says so, never `exact`
        view_fresh
            .lags
            .extend(hrafn::Lagging::no_grammar(&self.parsers().current()));
        if !live.unread.is_empty() {
            view_fresh.lags.push(hrafn::Lagging::with_files(
                hrafn::LagWhy::Owed,
                live.unread.clone(),
            ));
        }
        Ok(w::Fresh {
            files_pending: lag.dirty_files,
            view: w::QueryView {
                worktree: of.worktree.clone(),
                differing_files: lag.differing_files.unwrap_or(0),
                state: of
                    .state
                    .map_or("base", hrafn::TreeState::as_str)
                    .to_string(),
                at: of.fresh.at.clone(),
                base: of.fresh.base.clone(),
                lags: wire_lags(&view_fresh),
            },
        })
    }

    /// The definitions that A asks for, for a caller in the hub that goes on with them (`search/read` of a symbol).
    pub(crate) async fn definitions(
        &self,
        front: &Front,
        a: w::SymbolsParams,
    ) -> Result<w::SymbolsAnswer, Error> {
        self.steady(|| self.symbols(front, a.clone())).await
    }

    /// `search/symbols`: NAME, or each of NAMES on its own (Task 29: one call for several names, `exact` by default).
    async fn symbols(&self, front: &Front, a: w::SymbolsParams) -> Result<w::SymbolsAnswer, Error> {
        let (asked, one) = names_of(a.name.clone(), a.names.clone())?;
        if a.k.is_some_and(|k| !(1..=100).contains(&k)) {
            return Err(error(ErrorCode::InvalidParams, "1 to 100", Some("k")));
        }
        if a.kind.as_ref().is_some_and(|k| k.len() > 12) {
            return Err(error(
                ErrorCode::InvalidParams,
                "at most 12 kinds",
                Some("kind"),
            ));
        }
        if let Some(g) = &a.path {
            check_rel(g, "path")?;
        }
        let (p, of) = self
            .view_of(front, Path::new(a.root.as_str()), a.base == Some(true))
            .await?;
        let matched = |m: hrafn::symbols::Match| match m {
            hrafn::symbols::Match::Exact => w::NameMatch::Exact,
            hrafn::symbols::Match::Prefix => w::NameMatch::Prefix,
            hrafn::symbols::Match::Contains => w::NameMatch::Contains,
            hrafn::symbols::Match::Regex => w::NameMatch::Regex,
            hrafn::symbols::Match::Auto => w::NameMatch::Auto,
        };
        let mode = match a.mode {
            Some(w::NameMatch::Exact) => hrafn::symbols::Match::Exact,
            Some(w::NameMatch::Prefix) => hrafn::symbols::Match::Prefix,
            Some(w::NameMatch::Contains) => hrafn::symbols::Match::Contains,
            Some(w::NameMatch::Regex) => hrafn::symbols::Match::Regex,
            Some(w::NameMatch::Auto) => hrafn::symbols::Match::Auto,
            None if one => hrafn::symbols::Match::Auto,
            None => hrafn::symbols::Match::Exact,
        };
        let mut f = hrafn::symbols::Find {
            name: String::new(),
            mode,
            kinds: a.kind.unwrap_or_default(),
            glob: a.path,
            scope: a.scope.map_or(Scope::All, |s| scope_of(Some(s))),
            k: a.k.unwrap_or(20) as usize,
        };
        let live = p.live_of(&of).await.map_err(project_error)?;
        let mut groups = Vec::new();
        for name in asked {
            f.name = name.clone();
            let found = hrafn::symbols::find_in(p.store(), of.view, &f, &live)
                .await
                .map_err(symbols_error)?;
            groups.push(w::SymbolsOfName {
                name,
                matched: matched(found.matched),
                symbols: found.hits.into_iter().map(wire_hit).collect(),
            });
        }
        let fresh = self.fresh(&p, &of, &live).await?;
        if one {
            let g = groups.pop().expect("one name");
            return Ok(w::SymbolsAnswer {
                matched: g.matched,
                symbols: g.symbols,
                by_name: None,
                fresh,
                notice: None,
            });
        }
        Ok(w::SymbolsAnswer {
            matched: matched(mode),
            symbols: groups.iter().flat_map(|g| g.symbols.clone()).collect(),
            by_name: Some(groups),
            fresh,
            notice: None,
        })
    }

    /// `search/outline`.
    async fn outline(&self, front: &Front, a: w::OutlineParams) -> Result<w::OutlineAnswer, Error> {
        check_rel(&a.path, "path")?;
        let (p, of) = self
            .view_of(front, Path::new(a.root.as_str()), a.base == Some(true))
            .await?;
        let live = p.live_of(&of).await.map_err(project_error)?;
        let o = hrafn::symbols::outline_in(p.store(), of.view, &a.path, &live)
            .await
            .map_err(symbols_error)?;
        let docs = a.docs != Some(false);
        Ok(w::OutlineAnswer {
            path: o.path,
            lang: o.lang,
            entries: o
                .entries
                .into_iter()
                .map(|e| w::OutlineEntry {
                    doc1: e.doc1.clone().filter(|_| docs),
                    ..wire_entry(e)
                })
                .collect(),
            fresh: self.fresh(&p, &of, &live).await?,
            notice: None,
        })
    }

    /// `search/why`: the layer and rule that decide whether PATH is indexed, from the project's base checkout, its
    /// `.drgnx/search.toml` as it is now and the project's user layer. Asks nothing of the index.
    async fn why(&self, front: &Front, a: w::WhyParams) -> Result<w::WhyAnswer, Error> {
        check_rel(&a.path, "path")?;
        let given = PathBuf::from(a.root.as_str());
        let (real, _) = project_id(&front.door(), &given).await.map_err(|e| {
            error(
                ErrorCode::InvalidParams,
                format!("not a project folder: {e}"),
                Some("root"),
            )
        })?;
        let unread = |e: String| internal(format!("search: {e}"));
        let base = Self::base_for(front, &real).await.map_err(unread)?;
        let base = base.unwrap_or(real);
        let config = self.config_for(front, &base).await.map_err(unread)?;
        let (root, path, deny) = (base.clone(), a.path.clone(), self.deny()?);
        let d = crate::clock::blocking(move |b| {
            let allow = |b: &saman::Blocking, p: &str| {
                deny.check(b, &root.join(p)) == norn::deny::Verdict::Allowed
            };
            hrafn::files::why(b, &root, &hrafn::GitCli, &config, &allow, &path)
        })
        .await
        .map_err(internal)?
        .map_err(|e| internal(format!("search: {e}")))?;
        use hrafn::rules::{Layer, List, Verdict};
        Ok(w::WhyAnswer {
            verdict: match d.verdict {
                Verdict::Index => w::WhyVerdict::Index,
                Verdict::NoEmbed => w::WhyVerdict::NoEmbed,
                Verdict::Ignored => w::WhyVerdict::Ignored,
            },
            layer: match d.layer {
                Layer::Builtin => w::WhyLayer::Builtin,
                Layer::Repo => w::WhyLayer::Repo,
                Layer::User => w::WhyLayer::User,
            },
            list: match d.list {
                List::Include => w::WhyList::Include,
                List::Ignore => w::WhyList::Ignore,
                List::NoEmbed => w::WhyList::NoEmbed,
                List::Default => w::WhyList::Default,
            },
            rule: d.rule,
            notice: None,
        })
    }

    /// `search/map`.
    async fn map(&self, front: &Front, a: w::MapParams) -> Result<w::MapAnswer, Error> {
        let budget = a.budget.unwrap_or(2_000);
        if !(256..=32_000).contains(&budget) {
            return Err(error(
                ErrorCode::InvalidParams,
                "256 to 32,000 tokens",
                Some("budget"),
            ));
        }
        let focus = a.focus.unwrap_or_default();
        if focus.len() > 50 {
            return Err(error(
                ErrorCode::InvalidParams,
                "at most 50 files",
                Some("focus"),
            ));
        }
        for f in &focus {
            check_rel(f, "focus")?;
        }
        let names = a.names.unwrap_or_default();
        if names.len() > 50
            || names
                .iter()
                .any(|n| n.is_empty() || n.chars().count() > 200)
        {
            return Err(error(
                ErrorCode::InvalidParams,
                "at most 50 names of 1 to 200 characters",
                Some("names"),
            ));
        }
        let (p, of) = self
            .view_of(front, Path::new(a.root.as_str()), a.base == Some(true))
            .await?;
        let ask = hrafn::map::MapAsk {
            budget: budget as usize,
            focus,
            names,
            all: a.scope == Some(w::MapScope::All),
        };
        let m = hrafn::map::repo_map(p.store(), of.view, &ask)
            .await
            .map_err(internal)?;
        Ok(w::MapAnswer {
            text: m.text,
            files: m
                .files
                .into_iter()
                .map(|f| w::MapFile {
                    path: f.path,
                    rank: f.rank,
                    defs: f.defs.into_iter().map(wire_entry).collect(),
                })
                .collect(),
            tokens: m.tokens as u32,
            files_total: m.files_total as u32,
            // the map is the index's ranking: the owed files are the lag it says, none of them closed
            fresh: self.fresh(&p, &of, &hrafn::live::Live::default()).await?,
            notice: None,
        })
    }

    /// `search/usages`.
    async fn usages(&self, front: &Front, a: w::UsagesParams) -> Result<w::UsagesAnswer, Error> {
        let (asked, one) = names_of(a.name.clone(), a.names.clone())?;
        // the cursor is scoped by what the question is: another question's cursor is refused
        let scope = format!(
            "search/usages|{}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
            a.root.as_str(),
            a.name,
            a.names,
            a.scope,
            a.base,
            a.include,
            a.exclude
        );
        let shared = Page::resolve(
            a.limit,
            a.cursor.as_ref(),
            w::USAGES_DEFAULT_LIMIT,
            w::USAGES_MAX_LIMIT,
            &scope,
        )?;
        let (p, of) = self
            .view_of(front, Path::new(a.root.as_str()), a.base == Some(true))
            .await?;
        // a page goes on where the one before it ended, at the epoch that one was read at: the key is `[epoch, offset]`
        let epoch = p.store().epoch().await.map_err(internal)?;
        let bad_cursor = |why: &str| error(ErrorCode::InvalidParams, why, Some("cursor"));
        let from = match after_key::<(u64, usize)>(&shared)? {
            None => 0,
            Some(_) if !one => return Err(bad_cursor("a cursor pages one name")),
            Some((e, o)) if e == epoch => o,
            Some(_) => {
                return Err(bad_cursor(
                    "the index moved since this cursor's page: ask again from the first page",
                ));
            }
        };
        let page = shared.limit;
        let globs = path_globs(a.include.as_deref(), a.exclude.as_deref())?;
        // a glob cuts the list after it is read: the places are read in full (the most the index answers), then paged
        let read = if globs.is_empty() {
            from + page + 1
        } else {
            USAGES_READ_ALL
        };
        let live = p.live_of(&of).await.map_err(project_error)?;
        let mut next = None;
        let mut groups = Vec::new();
        for name in asked {
            let mut u = hrafn::map::usages_in(
                p.store(),
                of.view,
                &name,
                a.scope.map_or(Scope::All, |s| scope_of(Some(s))),
                read,
                &live,
            )
            .await
            .map_err(symbols_error)?;
            u.usages.retain(|x| globs.allows(&x.path));
            if one {
                let rest: Vec<_> = u.usages.drain(..).skip(from).collect();
                if rest.len() > page {
                    next = Some(cursor_after(&json!([epoch, from + page]), &scope));
                }
                u.usages = rest.into_iter().take(page).collect();
            } else {
                u.usages.truncate(page);
            }
            groups.push(w::UsagesOfName {
                name,
                defined: u.defined.into_iter().map(wire_hit).collect(),
                usages: u
                    .usages
                    .into_iter()
                    .map(|x| w::Usage {
                        path: x.path,
                        line: x.line,
                        lines: x.lines,
                        n: x.n,
                        enclosing: x.enclosing,
                        rank: x.rank,
                    })
                    .collect(),
            });
        }
        let fresh = self.fresh(&p, &of, &live).await?;
        if one {
            let g = groups.pop().expect("one name");
            return Ok(w::UsagesAnswer {
                defined: g.defined,
                usages: g.usages,
                by_name: None,
                fresh,
                next,
                notice: None,
            });
        }
        // each group holds its own `defined` and `usages`: a flat copy of them all would be a list with no page
        Ok(w::UsagesAnswer {
            defined: Vec::new(),
            usages: Vec::new(),
            by_name: Some(groups),
            fresh,
            next: None,
            notice: None,
        })
    }

    /// ROOT's project with its history read up to the refs as they are now (§11B): what `search/commits` and
    /// `search/commit` answer from.
    async fn history_of(
        &self,
        front: &Front,
        root: &Path,
    ) -> Result<(Arc<Project>, Arc<super::history::History>), Error> {
        let p = self.project(front, root).await?;
        p.history_sync().await.map_err(project_error)?;
        let h = p.history().await.map_err(project_error)?;
        Ok((p, h))
    }

    /// A query vector for history's vector route, from the first model that answers (the local engine, a server, the
    /// built-in model when it is on), with its cache; none: the keyword and path routes answer alone.
    async fn history_qvec(
        &self,
        front: &Front,
        p: &Project,
        text: &str,
    ) -> Option<(Arc<VectorCache>, Vec<f32>)> {
        if let Some((_, e)) = self.engine(front).await
            && let Ok(v) = e.embed_query(text, None).await
        {
            return Some((p.cache(&e.identity()).await.ok()?, v));
        }
        for s in self.servers(front) {
            if let Some(id) = self.probed(&s).await
                && let Ok(v) = s.embed_query(text, None).await
            {
                return Some((p.cache(&id).await.ok()?, v));
            }
        }
        if Self::builtin_on(front)
            && let Some(b) = self.builtin().await
            && let Some(id) = DocEmbedder::identity(b.as_ref())
            && let Ok(v) = b.embed_query(text, None).await
        {
            return Some((p.cache(&id).await.ok()?, v));
        }
        None
    }

    /// The work graph's task, plan and session of SHAS (none when work.db has no graph or the read fails: a hit
    /// stands without them).
    async fn commit_links(
        front: &Front,
        shas: Vec<String>,
    ) -> HashMap<String, super::history::graph::CommitLinks> {
        front
            .work_db
            .read(move |c| match c {
                Some(c) => super::history::graph::links(c, &shas),
                None => Ok(HashMap::new()),
            })
            .await
            .unwrap_or_default()
    }

    /// `search/commits`.
    async fn commits(&self, front: &Front, a: w::CommitsParams) -> Result<w::CommitsAnswer, Error> {
        if a.k.is_some_and(|k| !(1..=100).contains(&k)) {
            return Err(error(ErrorCode::InvalidParams, "1 to 100", Some("k")));
        }
        if let Some(path) = &a.path {
            check_rel(path, "path")?;
        }
        let exact = a.exact == Some(true);
        if exact && a.symbol.is_none() {
            return Err(error(
                ErrorCode::InvalidParams,
                "exact needs a symbol",
                Some("exact"),
            ));
        }
        let root = Path::new(a.root.as_str());
        let (p, h) = self.history_of(front, root).await?;
        let unread = |e: villa::Error| internal(format!("search: {e}"));
        let mut only: Option<std::collections::HashSet<String>> = match &a.git_ref {
            Some(r) => Some(h.reachable_from(r).await.map_err(unread)?),
            None => None,
        };
        let (mut path, mut symbol) = (a.path.clone(), a.symbol.clone());
        if exact {
            // git's line history of the definition, in the file named or the one it last was in
            let name = symbol.take().unwrap_or_default();
            let file = match path.take() {
                Some(f) => Some(f),
                None => h.symbol_file(&name).await.map_err(unread)?,
            };
            let shas: std::collections::HashSet<String> = match file {
                Some(f) => h
                    .exact_symbol(&name, &f)
                    .await
                    .map_err(unread)?
                    .into_iter()
                    .collect(),
                None => Default::default(),
            };
            only = Some(match only {
                Some(o) => o.intersection(&shas).cloned().collect(),
                None => shas,
            });
        }
        let q = super::history::CommitsQuery {
            query: a.query.clone().filter(|q| !q.trim().is_empty()),
            path,
            symbol,
            author: a.author.clone(),
            since: a.since,
            until: a.until,
            only,
            k: a.k.unwrap_or(10) as usize,
        };
        let qvec = match &q.query {
            Some(text) => self.history_qvec(front, &p, text).await,
            None => None,
        };
        let hits = h
            .commits(&q, qvec.as_ref().map(|(c, v)| (c.as_ref(), v.as_slice())))
            .await
            .map_err(|e| internal(format!("search: {e}")))?;
        let mut links =
            Self::commit_links(front, hits.iter().map(|c| c.sha.clone()).collect()).await;
        let st = p.history_status().await.map_err(project_error)?;
        Ok(w::CommitsAnswer {
            commits: hits
                .into_iter()
                .map(|c| {
                    let l = links.remove(&c.sha).unwrap_or_default();
                    w::CommitHitWire {
                        sha: c.sha,
                        subject: c.subject,
                        time: c.time,
                        author: c.author,
                        score: c.score,
                        routes: c.routes.into_iter().map(str::to_owned).collect(),
                        hunk: c.hunk.map(wire_hunk),
                        change: c.change,
                        path: c.path,
                        task: l.task,
                        plan: l.plan,
                        session: l.session,
                    }
                })
                .collect(),
            history: w::HistoryState {
                commits: st.commits,
                missing: st.missing,
                waiting: st.waiting,
            },
            notice: None,
        })
    }

    /// `search/commit`.
    async fn commit(&self, front: &Front, a: w::CommitParams) -> Result<w::CommitAnswer, Error> {
        let (_, h) = self.history_of(front, Path::new(a.root.as_str())).await?;
        let Some(c) = h
            .commit(&a.sha, a.query.as_deref())
            .await
            .map_err(|e| internal(format!("search: {e}")))?
        else {
            return Err(error(
                ErrorCode::InvalidParams,
                format!(
                    "the history has no commit {}: give a sha (or a prefix of four or more characters that names one commit) of a branch or tag",
                    a.sha
                ),
                Some("sha"),
            ));
        };
        Ok(w::CommitAnswer {
            sha: c.sha,
            subject: c.subject,
            body: c.body,
            author: c.author,
            time: c.time,
            merge: c.merge,
            cut: c.cut,
            files: c
                .files
                .into_iter()
                .map(|f| w::CommitFile {
                    path: f.path,
                    old_path: f.old_path,
                    status: f.status,
                    treat: f.treat.as_str().to_owned(),
                })
                .collect(),
            hunks: c.hunks.into_iter().map(wire_hunk).collect(),
            notice: None,
        })
    }

    pub(crate) async fn status(
        &self,
        front: &Front,
        root: &Path,
    ) -> Result<w::StatusAnswer, Error> {
        let p = self.project(front, root).await?;
        let per_class = p
            .store()
            .handle()
            .read(|c| Ok(hrafn::class_counts(c)?))
            .await
            .map_err(internal)?
            .into_iter()
            .map(|(class, files, chunks)| w::ClassCount {
                class,
                files,
                chunks,
            })
            .collect::<Vec<_>>();
        // the vectors of this project's keys in each cache the hub has open (one per fingerprint)
        let mut models: Vec<w::ModelCount> = Vec::new();
        for cache in p.caches().opened().await {
            let n: i64 = p
                .store()
                .attach_cache(cache.path(), |c| {
                    Ok(c.query_row(
                        "select (select count(*) from vc.chunk_vec v
                                  where exists (select 1 from chunk c where c.key = v.key and c.embed = 1))
                              + (select count(*) from vc.path_vec v
                                  where exists (select 1 from path_key p where p.key = v.key))",
                        [],
                        |r| r.get(0),
                    )?)
                })
                .await
                .map_err(internal)?;
            if n > 0 {
                models.push(w::ModelCount {
                    model: cache.fp_hex().to_string(),
                    // the name in the cache's own record, for a model no embedder states now
                    label: cache.model_id().await,
                    vectors: n.try_into().unwrap_or(0),
                });
            }
        }
        models.sort_by(|a, b| a.model.cmp(&b.model));
        let builtin = self.builtin().await;
        let builtin_id = builtin
            .as_ref()
            .and_then(|b| DocEmbedder::identity(b.as_ref()));
        let lag = p.lag(builtin_id.as_ref()).await.map_err(project_error)?;
        // the labels of the fingerprints that have vectors: the models this hub's embedders state now
        let mut known: HashMap<String, String> = HashMap::new();
        if let Some(i) = &builtin_id {
            known.insert(i.fp.hex(), i.label.clone());
        }
        for s in self.servers(front) {
            if let Some(i) = self.probed(&s).await {
                known.insert(i.fp.hex(), i.label);
            }
        }
        let models: Vec<w::ModelCount> = models
            .into_iter()
            .map(|m| w::ModelCount {
                label: known.get(&m.model).cloned().or(m.label),
                ..m
            })
            .collect();
        let coverage_errors = p.coverage_errors().await.map_err(project_error)?;
        let st = p.status().borrow().clone();
        let trees: Vec<w::TreeInfo> = p
            .tree_status()
            .await
            .map_err(project_error)?
            .into_iter()
            .map(|t| w::TreeInfo {
                worktree: t.key,
                root: t.root,
                state: t.state.as_str().to_string(),
                door: t.door.as_str().to_string(),
                differing_files: t.rows,
                watched: t.watched,
            })
            .collect();
        let used = saman::lock(&self.watches)
            .iter()
            .find(|(r, _)| r == p.root())
            .and_then(|(_, w)| w.upgrade())
            .map_or(0, |s| saman::lock(&s).watched as u64);
        let limit: Option<u64> = eitri::fs::read_to_string_async(MAX_USER_WATCHES)
            .await
            .ok()
            .and_then(|t| t.trim().parse().ok());
        let watch = w::SearchWatch {
            used,
            budget: limit.map(|l| l / 2),
            limit,
            unwatched: trees.iter().filter(|t| !t.watched).count() as u64,
        };
        Ok(w::StatusAnswer {
            id: p.id().to_owned(),
            files: per_class.iter().map(|c| c.files).sum(),
            chunks: per_class.iter().map(|c| c.chunks).sum(),
            per_class,
            coverage_errors,
            lag: wire_lag(&lag),
            models,
            sources: p
                .chains()
                .into_iter()
                .map(|(model, entries)| w::ChainStatus {
                    model,
                    entries: entries
                        .into_iter()
                        .map(|e| w::SourceEntry {
                            id: e.id,
                            kind: e.kind.to_string(),
                            state: e.state.to_string(),
                            why: e.why,
                        })
                        .collect(),
                })
                .collect(),
            worker: worker_status(builtin.as_deref()),
            tier2: tier2_name(&st.tier2).to_string(),
            stores: p.store_pressures().await,
            state: (&p.state()).into(),
            embedded: st.embedded,
            trees,
            watch,
        })
    }

    async fn typing(&self) {
        for slot in self.projects.all() {
            // a project that opens now has no typing to note yet (its state is out of the slot), and its call must
            // not wait for the open
            if let Some(project) = slot.peek(|o| o.project.clone()) {
                project.note_typing();
            }
        }
    }

    /// The view of the tree checked out on BRANCH in P's store: a linked worktree's overlay, or the base when the main
    /// checkout is on it.
    async fn branch_view(p: &Project, branch: &str) -> Result<hrafn::View, Error> {
        let trees = p.store().trees().await.map_err(internal)?;
        if let Some(t) = trees.iter().find(|t| t.branch.as_deref() == Some(branch)) {
            return Ok(hrafn::View::Tree(t.id));
        }
        let base = p.base_root().to_path_buf();
        let current = clock::blocking(move |b| scope::bases(b, &base))
            .await
            .map_err(internal)?
            .ok()
            .and_then(|b| b.current);
        if current.as_deref() == Some(branch) {
            return Ok(hrafn::View::Base);
        }
        Err(error(
            ErrorCode::InvalidParams,
            format!("no indexed checkout is on branch {branch:?}"),
            Some("branch"),
        ))
    }

    async fn index(&self, front: &Front, i: w::IndexParams) -> Result<w::Started, Error> {
        let p = self.project(front, Path::new(i.root.as_str())).await?;
        if i.now == Some(true) {
            p.index_now().await.map_err(project_error)?;
        }
        if i.rebuild == Some(true) {
            p.rebuild().await.map_err(project_error)?;
        } else {
            p.refresh_now().await.map_err(project_error)?;
        }
        if i.now == Some(true) {
            // a look before the pass may have ended the ask: it is for what the pass found too
            p.index_now().await.map_err(project_error)?;
        }
        // `search/index` goes on from a stop (a pause holds until `resume`)
        p.go_on().await.map_err(project_error)?;
        p.start_tier2();
        Ok(w::Started { started: true })
    }

    /// Every root with a store in this state, as `search/list` shows it.
    pub(crate) async fn list(&self) -> Result<w::ListAnswer, Error> {
        let dirs = self.dirs()?;
        let state = paths::state_dir(&dirs.env);
        let ids = dirs.caches.stores_async().await.map_err(internal)?;
        let mut roots = Vec::new();
        for id in ids {
            if let Some(r) = self.root_info(&state, &id, self.opened(&id)).await {
                roots.push(r);
            }
        }
        Ok(w::ListAnswer { roots })
    }

    /// Store ID's row: its counts read-only, its state from OPEN, its open project, or (none) from what the user set.
    async fn root_info(
        &self,
        state: &Path,
        id: &str,
        open: Option<Arc<Project>>,
    ) -> Option<w::RootInfo> {
        let path = hrafn::CodeStore::path_of(state, id);
        let mut bytes = 0u64;
        for f in super::manage::store_files(state, id) {
            bytes += eitri::fs::metadata_async(f).await.map_or(0, |m| m.len());
        }
        let p2 = path.clone();
        let (root, user, files, chunks) = crate::clock::blocking(move |_b| {
            let c = urdr::open_probe(&p2).ok()?;
            let root = urdr::meta(&c, super::project::META_BASE_ROOT).ok()??;
            let user = urdr::meta(&c, super::manage::META_STATE).ok().flatten();
            let counts = hrafn::class_counts(&c).unwrap_or_default();
            let files: u64 = counts.iter().map(|(_, f, _)| f).sum();
            let chunks: u64 = counts.iter().map(|(_, _, n)| n).sum();
            Some((root, user, files, chunks))
        })
        .await
        .ok()??;
        let st = match &open {
            Some(p) => p.state(),
            None => match super::manage::UserSet::parse(user.as_deref()).state {
                super::manage::UserState::Paused => RootState::Paused(PauseWhy::User),
                super::manage::UserState::Stopped => RootState::Stopped,
                super::manage::UserState::On => RootState::Idle,
            },
        };
        Some(w::RootInfo {
            root,
            id: id.to_owned(),
            state: (&st).into(),
            open: open.is_some(),
            files,
            chunks,
            bytes,
        })
    }

    /// `search/delete`: the root's project closed, then its store, packs and unshared vectors removed; the deletion is
    /// recorded in `runtime.db` (`search.deleted.<id>`) with its reason.
    async fn delete(&self, front: &Front, p: w::DeleteParams) -> Result<w::DeleteAnswer, Error> {
        if !p.confirm {
            return Err(error(
                ErrorCode::InvalidParams,
                "a delete needs confirm: true (the user's answer)",
                Some("confirm"),
            ));
        }
        let dirs = self.dirs()?;
        let state = paths::state_dir(&dirs.env);
        let given = PathBuf::from(p.root.as_str());
        let (real, id) = project_id(&front.door(), &given).await.map_err(|e| {
            error(
                ErrorCode::InvalidParams,
                format!("{}: {e}", p.root.as_str()),
                Some("root"),
            )
        })?;
        if !eitri::fs::present_async(&hrafn::CodeStore::path_of(&state, &id)).await {
            return Err(error(
                ErrorCode::InvalidParams,
                "no index of this root",
                Some("root"),
            ));
        }
        let gone = self
            .delete_index(front, &id, &real, true, "the user's search/delete")
            .await?;
        Ok(w::DeleteAnswer {
            root: real.to_string_lossy().into_owned(),
            bytes: gone.bytes,
            vectors: gone.vectors,
            packs: gone.packs,
        })
    }

    /// The index ID of the project REAL deleted, with its PACKS or without them, and recorded with REASON.
    async fn delete_index(
        &self,
        front: &Front,
        id: &str,
        real: &Path,
        packs: bool,
        reason: &str,
    ) -> Result<super::manage::Deleted, Error> {
        // closed first: its tier 2 ends with it
        let slot = self.projects.slot(id);
        let caches = self.dirs()?.caches.clone();
        let (at, named) = (real.to_path_buf(), id.to_owned());
        // the project's own turn: its close, its files' removal and nothing else of it run between
        let held = slot.clone();
        let gone = slot
            .turn(move |open| async move {
                held.doing("the index is deleted");
                let base = match open {
                    Some(o) => {
                        let base = o.project.base_root().to_path_buf();
                        if let Err(e) = o.project.stop().await {
                            return (None, Err(project_error(e)));
                        }
                        // its store closed and awaited before the files go
                        o.project.close().await;
                        base
                    }
                    None => at,
                };
                let base = packs.then_some(base.as_path());
                let gone = super::manage::delete_root(&caches, &named, base)
                    .await
                    .map_err(internal);
                (None, gone)
            })
            .await
            .map_err(|e| internal(format!("search: the project's turn: {e}")))??;
        let record = json!({
            "root": real, "reason": reason, "at": clock::wall_secs() as i64,
            "bytes": gone.bytes, "vectors": gone.vectors, "packs": gone.packs,
        });
        tracing::info!(root = %real.display(), bytes = gone.bytes, vectors = gone.vectors, "search: an index deleted");
        if let Some(db) = front.gate.runtime_db() {
            crate::gateway::kv_set(&db, &format!("search.deleted.{id}"), &record.to_string()).await;
        }
        Ok(gone)
    }

    /// `search/packs-reload`: the lock, `active.toml` and the grammar libraries read again, and the hub's parser set
    /// replaced by what they name now (the only way a running hub takes new packs: nothing watches them). Whether the
    /// set parses differently: each store's language stamp then differs, so its next pass parses its files again.
    async fn packs_reload(&self) -> Result<bool, Error> {
        let dirs = self.dirs()?;
        let env = dirs.env.clone();
        let next = crate::clock::blocking(move |b| crate::parse_worker::load(b, &env))
            .await
            .map_err(internal)?;
        let replaced = dirs.parsers.replace(next);
        tracing::info!(
            before = %replaced.before,
            after = %replaced.after,
            "search: the parser set was reloaded"
        );
        Ok(replaced.moved())
    }

    /// `search/forget-pin`: the provider's pinned certificate forgotten (the next answer pins anew).
    async fn forget_pin(&self, _front: &Front, p: w::ForgetPinParams) -> Result<bool, Error> {
        let db = self.dirs()?.kept.clone();
        Ok(super::kept::del_pin(&db, &p.provider).await)
    }
}

/// The notice of an answer the built-in worker's vectors took part in, when that worker lost its GPU and runs on the CPU
/// path ([`WorkerFacts::fallback`]): none while it runs on the device it chose.
pub fn cpu_fallback_notice(
    facts: &muninn::search::worker::WorkerFacts,
) -> Option<hrafn::VectorsWhy> {
    let reason = facts.fallback_reason()?;
    Some(hrafn::VectorsWhy::CpuFallback { reason })
}

/// What a query's `vectors: not used` notice says: the engine's own wait when the chain names it (it is the source
/// that would have answered), else the built-in model's state. A server that did not answer is a notice of its own.
pub fn no_vectors_reason(
    engine: Option<&Reason>,
    builtin: impl FnOnce() -> String,
) -> hrafn::NoModelWhy {
    match engine {
        Some(why) => hrafn::NoModelWhy::EngineWaits(why.text().to_string()),
        None => hrafn::NoModelWhy::Builtin(builtin()),
    }
}

fn tier2_name(t: &Tier2) -> &'static str {
    match t {
        Tier2::Idle => "idle",
        Tier2::Running => "running",
        Tier2::Waiting(Wait::User) => "paused",
        Tier2::Waiting(Wait::Typing) => "typing",
        Tier2::Waiting(Wait::Battery) => "battery",
        Tier2::Waiting(Wait::Load) => "load",
        Tier2::Waiting(Wait::DiskFloor) => "disk-floor",
        Tier2::Waiting(Wait::StoreSlow(_)) => "store-slow",
        Tier2::Waiting(Wait::DenyList) => "deny-list",
        Tier2::Waiting(Wait::NoSource(_)) => "no-source",
        Tier2::Failed { .. } => "failed",
    }
}

fn worker_status(b: Option<&WorkerEmbedder>) -> w::WorkerStatus {
    let Some(b) = b else {
        return w::WorkerStatus::default();
    };
    let f = b.facts();
    w::WorkerStatus {
        device: device_of(&f),
        fallback: f.fallback.as_ref().and_then(|v| text_of(v, "reason")),
        spawns: f.spawns,
        crashes: f.crashes,
    }
}

/// The largest file `search/symbol-at` reads.
const SYMBOL_AT_MAX: u64 = 2_000_000;

/// `search/symbol-at`: FILE read and outlined off the runtime's threads; a file that is missing, too large or outside
/// ROOT names nothing.
async fn symbol_at(
    set: &Arc<hrafn::chunk::ParserSet>,
    a: w::SymbolAtParams,
) -> Result<w::SymbolAt, Error> {
    let rel = Path::new(&a.file);
    if a.file.is_empty()
        || rel.is_absolute()
        || rel
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Err(Error::new(
            ErrorCode::InvalidParams,
            "a path relative to root, inside it",
        )
        .with_path("file"));
    }
    let path = Path::new(a.root.as_str()).join(rel);
    let set = set.clone();
    let name = crate::clock::blocking(move |b| {
        let small =
            eitri::fs::metadata(b, &path).is_ok_and(|m| m.is_file() && m.len() <= SYMBOL_AT_MAX);
        let bytes = if small {
            eitri::fs::read(b, &path).ok()?
        } else {
            return None;
        };
        hrafn::chunk::symbol_at_line(b, &set, &a.file, &String::from_utf8_lossy(&bytes), a.line)
    })
    .await
    .unwrap_or(None);
    Ok(w::SymbolAt { name, notice: None })
}

/// The paths `search/files` answers when the call does not say, and the most it answers.
const FILES_N: u32 = 100;
const FILES_MAX: u32 = 200;

/// `search/files` (MCP tiers design §5): ROOT's names ranked for QUERY off the runtime's threads, as an agent sees them
/// (no dot path, no secret-looking name), less the `ignore` globs of ROOT's `.drgnx/search.toml` and the files that
/// DENY keeps out. The view path's fields (`view`, `exclude`, `ignore`) are refused: no compiled view takes rows.
async fn files(
    deny: Arc<norn::deny::DenyList>,
    p: w::FilesParams,
) -> Result<w::FilesAnswer, Error> {
    let refused = |path: &str| {
        Err(error(
            ErrorCode::InvalidParams,
            "rows for a view come back with the Living Document UI: leave it out for the paths",
            Some(path),
        ))
    };
    if p.view.is_some() {
        return refused("view");
    }
    if p.exclude.is_some() {
        return refused("exclude");
    }
    if p.ignore.is_some() {
        return refused("ignore");
    }
    let n = p.n.unwrap_or(FILES_N);
    if !(1..=FILES_MAX).contains(&n) {
        return Err(error(ErrorCode::InvalidParams, "1 to 200", Some("n")));
    }
    let root = PathBuf::from(p.root.as_str());
    if !eitri::fs::is_dir_async(&root).await {
        return Err(error(
            ErrorCode::InvalidParams,
            "an existing folder",
            Some("root"),
        ));
    }
    let (query, by_name) = (p.query, p.name.unwrap_or(false));
    crate::clock::blocking(move |b| {
        let exclude = config_file(b, &root).map(|c| c.ignore).unwrap_or_default();
        let mut list = hrafn::rank::names(b, &root, false, hrafn::files::Caller::Agent, &exclude)
            .map_err(internal)?;
        // out before the ranking, so a denied name takes no place of another one
        let real = eitri::fs::canonicalize(b, &root).map_err(internal)?;
        list.retain(|name| denied::may_name(&deny, b, &real, name));
        let list = hrafn::rank::NameList::new(list);
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let top = if by_name {
            list.top_names(&query, n as usize, &cancel)
        } else {
            list.top(&query, n as usize, &cancel)
        };
        Ok(w::FilesAnswer {
            files: top
                .unwrap_or_default()
                .into_iter()
                .map(|r| r.path)
                // a link to a denied file is near no entry by its own name
                .filter(|name| deny.refusal(b, &real.join(name)).is_none())
                .collect(),
            notice: None,
        })
    })
    .await
    .map_err(internal)?
}

/// How many places `search/usages` reads of a name when a glob cuts the list.
const USAGES_READ_ALL: usize = 5_000;

/// The globs of a question (`include` and `exclude`): at most 20 each, 1 to 200 characters, no NUL.
fn path_globs(
    include: Option<&[String]>,
    exclude: Option<&[String]>,
) -> Result<hrafn::files::PathGlobs, Error> {
    for (name, list) in [("include", include), ("exclude", exclude)] {
        let list = list.unwrap_or_default();
        if list.len() > 20
            || list
                .iter()
                .any(|g| g.trim().is_empty() || g.chars().count() > 200 || g.contains('\0'))
        {
            return Err(error(
                ErrorCode::InvalidParams,
                "at most 20 globs of 1 to 200 characters",
                Some(name),
            ));
        }
    }
    Ok(hrafn::files::PathGlobs::new(
        include.unwrap_or_default(),
        exclude.unwrap_or_default(),
    ))
}

/// What narrows a query's files: its globs, and the files of its git scope (relative to the root). The exact group
/// reads only the files that stay (`ExactQuery::paths`), and the ranked hits are cut to them.
async fn narrow_of(q: &w::QueryParams) -> Result<hrafn::files::PathGlobs, Error> {
    let globs = path_globs(q.include.as_deref(), q.exclude.as_deref())?;
    if q.git_base.is_some() && q.git_scope != Some(w::GitScopeKind::Branch) {
        return Err(error(
            ErrorCode::InvalidParams,
            "a base goes with `git_scope: branch`",
            Some("git_base"),
        ));
    }
    let Some(kind) = q.git_scope else {
        return Ok(globs);
    };
    let root = PathBuf::from(q.root.as_str());
    let scope_kind = match kind {
        w::GitScopeKind::Changed => w::ScopeKind::Changed,
        w::GitScopeKind::Staged => w::ScopeKind::Staged,
        w::GitScopeKind::Branch => w::ScopeKind::Branch,
    };
    let (at, base) = (root.clone(), q.git_base.clone());
    let list = crate::clock::blocking(move |b| scope::files(b, &at, scope_kind, base.as_deref()))
        .await
        .map_err(internal)?
        .map_err(|e| {
            let path = match &e {
                scope::ScopeError::NeedsBase(_) => "git_base",
                _ if kind == w::GitScopeKind::Branch && q.git_base.is_some() => "git_base",
                _ => "git_scope",
            };
            error(ErrorCode::InvalidParams, e.to_string(), Some(path))
        })?;
    // git names files under its canonical top level
    let real = eitri::fs::canonicalize_async(&root).await.unwrap_or(root);
    Ok(globs.only(
        list.files
            .iter()
            .filter_map(|f| f.strip_prefix(&real).ok())
            .map(|r| r.to_string_lossy().into_owned())
            .collect(),
    ))
}

/// A saved search's name: 1 to 200 characters, one line.
fn saved_name(name: &str) -> Result<(), Error> {
    let n = name.chars().count();
    if n == 0 || n > 200 || name.contains('\n') {
        return Err(error(
            ErrorCode::InvalidParams,
            "a name of 1 to 200 characters on one line",
            Some("name"),
        ));
    }
    Ok(())
}

/// P served by the search methods, or handed back (not one of theirs).  Every arm that awaits is an [`arm!`]: its
/// future is made on the heap, never in this frame, where a debug build gives each arm's future a slot of its own (the
/// slots of all the arms add up, and a request on a small stack overflowed it).
pub async fn serve(
    front: &Front,
    _caller: &Caller,
    p: Params,
) -> Result<Result<Value, Error>, Box<Params>> {
    answer(front, p).await
}

/// [`serve`] for the wire and for the MCP tools of the hub: one place, so each question that shows a file goes through
/// the door of the deny-list ([`Hub::steady`]) whoever asks it.
pub(crate) async fn answer(front: &Front, p: Params) -> Result<Result<Value, Error>, Box<Params>> {
    use stofn::arm;
    let hub = &front.search;
    /// A question: its answer is of one deny-list, and an answer that shows files (`ask!`) says when the user bypasses a
    /// problem of the list.
    macro_rules! ask {
        ($a:ident => $ask:expr) => {
            ask!(told, $a => $ask)
        };
        ($door:ident, $a:ident => $ask:expr) => {
            arm!(
                hub.$door(|| {
                    let $a = $a.clone();
                    $ask
                })
                .await
                .map(|x| json!(x))
            )
        };
    }
    Ok(match p {
        Params::SearchQuery(q) => arm!(hub.query(front, &q).await.map(|a| json!(a))),
        // its lag names files; its state says the bypass
        Params::SearchStatus(r) => ask!(steady, r => async move {
            hub.status(front, Path::new(r.root.as_str())).await
        }),
        Params::SearchIndex(i) => arm!(hub.index(front, i).await.map(|s| json!(s))),
        Params::SearchEmbedders(_) => arm!(hub.embedders(front).await.map(|e| json!(e))),
        Params::SearchEmbedRetry(_) => {
            hub.embed.retry_now();
            Ok(json!(true))
        }
        Params::SearchModelDownload(d) => {
            arm!(hub.model_download(front, d).await.map(|s| json!(s)))
        }
        Params::SearchModelImport(i) => arm!(hub.model_import(front, i).await.map(|s| json!(s))),
        Params::SearchSymbolAt(a) => ask!(a => hub.symbol_at(a)),
        Params::SearchSymbols(a) => ask!(a => hub.symbols(front, a)),
        Params::SearchOutline(a) => ask!(a => hub.outline(front, a)),
        Params::SearchWhy(a) => ask!(a => hub.why(front, a)),
        // a read is noted in the agent's ledger, so it is never asked twice: it looks at the list itself
        Params::SearchRead(a) => arm!(crate::workbench::read(front, a).await.map(|o| json!(o))),
        Params::SearchMap(a) => ask!(a => hub.map(front, a)),
        Params::SearchUsages(a) => ask!(a => hub.usages(front, a)),
        Params::SearchCommits(a) => ask!(a => hub.commits(front, a)),
        Params::SearchCommit(a) => ask!(a => hub.commit(front, a)),
        Params::SearchRecent(r) => arm!(hub.recent(&r).await.map(|a| json!(a))),
        Params::SearchSavedList(r) => arm!(hub.saved_list(&r).await.map(|a| json!(a))),
        Params::SearchSavedPut(p) => match saved_name(&p.name) {
            Err(e) => Err(e),
            Ok(()) => arm!({
                hub.on_saved(move |b, s| {
                    s.put(
                        b,
                        Path::new(p.root.as_str()),
                        &p.name,
                        p.search,
                        p.pinned.unwrap_or(false),
                    )
                    .map(|()| json!(true))
                    .map_err(internal)
                })
                .await
            }),
        },
        Params::SearchSavedDelete(p) => arm!({
            hub.on_saved(move |b, s| {
                s.delete(b, Path::new(p.root.as_str()), &p.name)
                    .map(|gone| json!(gone))
                    .map_err(internal)
            })
            .await
        }),
        Params::SearchSavedShare(p) => arm!({
            hub.on_saved(
                move |b, s| match s.share(b, Path::new(p.root.as_str()), &p.name) {
                    Ok(path) => runstav::types::AbsPath::new(path.to_string_lossy().into_owned())
                        .map(|path| json!(w::SavedShared { path }))
                        .map_err(internal),
                    Err(e @ saved::ShareError::Io(_)) => Err(internal(e)),
                    Err(e) => Err(error(ErrorCode::InvalidParams, e.to_string(), Some("name"))),
                },
            )
            .await
        }),
        Params::SearchScopeBases(r) => arm!(hub.scope_bases(&r).await.map(|b| json!(b))),
        Params::SearchFiles(p) => ask!(p => async move { files(hub.deny()?, p).await }),
        Params::SearchExport(p) => ask!(steady, p => hub.export(front, p)),
        Params::SearchImport(p) => arm!(hub.import(front, p).await.map(|a| json!(a))),
        Params::SearchTyping(_) => arm!({
            hub.typing().await;
            Ok(json!({}))
        }),
        Params::SearchList(_) => arm!(hub.list().await.map(|a| json!(a))),
        Params::SearchPause(p) => arm!(hub.manage(front, "pause", p).await.map(|a| json!(a))),
        Params::SearchExtraGpus(p) => arm!(hub.extra_gpus(front, p).await.map(|a| json!(a))),
        Params::SearchBypassDeny(p) => hub.bypass_deny(&p).map(|a| json!(a)),
        Params::SearchResume(p) => arm!(hub.manage(front, "resume", p).await.map(|a| json!(a))),
        Params::SearchStop(p) => arm!(hub.manage(front, "stop", p).await.map(|a| json!(a))),
        Params::SearchDelete(p) => arm!(hub.delete(front, p).await.map(|a| json!(a))),
        Params::SearchForgetPin(p) => arm!(hub.forget_pin(front, p).await.map(|a| json!(a))),
        Params::SearchPacksReload(_) => arm!(hub.packs_reload().await.map(|a| json!(a))),
        Params::EmbedServeStart(p) => arm!(hub.serve_start(front, p).await.map(|a| json!(a))),
        Params::EmbedServeStop(_) => arm!(Ok(json!(hub.serve_stop().await))),
        Params::EmbedServeToken(_) => arm!(hub.serve_token().await.map(|a| json!(a))),
        other => return Err(Box::new(other)),
    })
}

#[cfg(all(test, feature = "test-hooks"))]
mod end_tests {
    use super::{Projects, end_search};
    use crate::search::caches::Caches;
    use crate::search::{TEST_TINY, builtin_identity};

    /// Pattern D. The hub's stop for search ends the vector caches: a cache opened before it is closed after it. Without
    /// the caches' end the cache is open still (its thread runs to the process's exit).
    #[test]
    fn the_stop_for_search_ends_the_vector_caches() {
        saman::block_on_current(async move {
            let state = tempfile::tempdir().unwrap();
            let caches = Caches::new(state.path());
            let c = caches.get(&builtin_identity(&TEST_TINY)).await.unwrap();
            assert!(!c.is_closed());
            let tree = saman::tree::Tree::strict("search-end-test", saman::tree::Mode::Together);
            let projects: Projects = std::sync::Arc::new(super::slots::Slots::new(&tree));
            end_search(&projects, Some(&caches)).await;
            assert!(c.is_closed(), "the stop ended the cache");
        })
    }
}
