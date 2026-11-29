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

use super::engine_pool::EnginePool;
use super::install::{By, Event, ImportError, Install, Refused};
use super::manage::{PauseWhy, RootState};
use super::project::{Project, ProjectError, ProjectSpec, Tier2, ViewOf, Wait, project_id};
use super::saved::Saved;
use super::worker::WorkerEmbedder;
use super::{DocEmbedder, Search, download, power, prefer, saved, scope};
use crate::clock;
use crate::dispatch::Caller;
use crate::embed::ProviderEmbedder;
use crate::front::Front;
use hrafn::{Config, Lag, Query, Scope, VectorCache};
use hrafn_embed::cache::model_dir;
use hrafn_embed::fingerprint::{Fingerprint, Identity};
use hrafn_embed::{default_model, download_bytes};
use runstav::methods::Params;
use runstav::methods::gateway::ProviderKind;
use runstav::methods::search as w;
use runstav::paths::{self, Env};
use runstav::wire::{Error, ErrorCode};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

/// How often a project's driver looks at its watcher.
pub const DRIVER_TICK: Duration = Duration::from_millis(500);

/// What the hub needs to open a project.
struct Dirs {
    env: Env,
    home: PathBuf,
    config: PathBuf,
    runtime: urdr::Handle,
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
    _watch: Arc<hrafn::ProjectWatch>,
    /// Keeps the entry of `Hub::watches` alive as long as the project is open.
    _watch_state: Arc<Mutex<hrafn::WatchState>>,
}

/// `max_user_watches`: the user's inotify budget.
const MAX_USER_WATCHES: &str = "/proc/sys/fs/inotify/max_user_watches";

type Projects = Arc<tokio::sync::Mutex<HashMap<String, Open>>>;

/// An install has finished: the open projects are dropped (their embedders are formed again) and each root is opened
/// again at once, so tier 2 starts with the new engine or model rather than at the next call that names the root.
async fn reopen(projects: &Projects, front: Option<Weak<Front>>) {
    let roots: Vec<PathBuf> = {
        let mut open = projects.lock().await;
        let roots = open
            .values()
            .map(|o| o.project.root().to_path_buf())
            .collect();
        open.clear();
        roots
    };
    let Some(front) = front.and_then(|f| f.upgrade()) else {
        return;
    };
    for root in roots {
        // a root that cannot be opened now is opened (and its error told) by the call that names it
        crate::soft::done(
            front.search.project(&front, &root).await,
            "search: reopen a project",
        );
    }
}

/// Hrafn's state in the hub: the built-in model's worker, the open projects, the model download.
#[derive(Default)]
pub struct Hub {
    front: OnceLock<Weak<Front>>,
    dirs: OnceLock<Dirs>,
    search: OnceLock<Search>,
    /// The Search view's recent and saved searches (`search/recent`, `search/saved/*`).
    saved: OnceLock<Arc<Saved>>,
    projects: Projects,
    /// Each open project's watch state, for `status.watch` (a closed project's entry dies with its watcher).
    watches: Mutex<Vec<(PathBuf, Weak<Mutex<hrafn::WatchState>>)>>,
    download: Downloads,
    /// The entity embedder's chain and its driver (`crate::server`'s tick steps it; Task 192).
    pub embed: Arc<crate::embed::Shared>,
    /// Each server's probe in flight ([`Hub::probed`]): its answer when it comes (`None` inside: it did not answer).
    probes: Probes,
    /// The vector server (`embed/serve-start`), while it runs.
    serve: tokio::sync::Mutex<Option<crate::embed_serve::Running>>,
    /// Why the local engine is no source now, while the `embed` chain names it ([`Hub::engine`] sets it): a project's
    /// pause and a query's notice say it.
    engine_wait: Mutex<Option<String>>,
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
type Probes = Mutex<HashMap<String, Arc<tokio::sync::watch::Sender<Option<Option<Identity>>>>>>;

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
    Error {
        code,
        message: message.to_string(),
        path: path.map(str::to_owned),
    }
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
    }
}

/// An answer as the wire has it, with the view VIEW that answered.
pub fn wire_answer(a: &hrafn::Answer, view: w::QueryView) -> w::QueryAnswer {
    // a worktree's view says when its rows are being built or checked
    let note = match view.state.as_str() {
        "seeding" => "worktree being indexed (the base answered); ",
        "stale" | "unwatched" if view.worktree.is_some() => "worktree being checked; ",
        _ => "",
    };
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
        notice: a.notice.clone(),
        lag_line: format!("{note}{}", a.lag_line()),
        view,
        epoch: 0,
        complete: false,
        exact: Vec::new(),
        moved: Vec::new(),
    }
}

/// EX, the exact group, put into OUT: its hits, its epoch, and whether it is complete (never while OF's worktree is
/// seeding: the base answered).
fn put_exact(out: &mut w::QueryAnswer, ex: hrafn::exact::ExactAnswer, of: &ViewOf) {
    let seeding = of.state.is_some_and(|s| s.seeding());
    out.epoch = ex.epoch;
    out.complete = ex.complete && !seeding;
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
pub fn config_file(root: &Path) -> villa::Result<hrafn::rules::RuleSet> {
    hrafn::files::read_repo(root).map_err(|e| villa::Error::invalid(e.to_string()))
}

impl Hub {
    /// The front, once it is in its `Arc` (the MCP tool reaches the hub through it).
    pub fn bind(&self, front: &Arc<Front>) {
        crate::soft::done(self.front.set(Arc::downgrade(front)), "methods");
    }

    /// The front the hub was bound to, while it lives.
    pub fn front(&self) -> Option<Arc<Front>> {
        self.front.get()?.upgrade()
    }

    /// Where things are, once the server knows: ENV for the state and cache folders, HOME and CONFIG for the deny-list,
    /// RUNTIME for the model consent.
    pub fn configure(&self, env: &Env, home: PathBuf, config: PathBuf, runtime: urdr::Handle) {
        crate::soft::done(
            self.search.set(Search::new(env, runtime.clone())),
            "methods",
        );
        // the installs' restart story: one an earlier hub run left running has failed (the row's, never the files');
        // one this run began meanwhile goes on, so its order with an early download does not matter
        if let Some(search) = self.search.get() {
            let installs = search.installs().clone();
            clock::spawn("search:install-rows", async move {
                installs
                    .at_start(&[default_model().id, hrafn_embed::default_gguf().id])
                    .await;
            });
        }
        crate::soft::done(
            self.saved.set(Arc::new(Saved::new(
                paths::state_dir(env).join("hub").join("search"),
            ))),
            "methods",
        );
        crate::soft::done(
            self.dirs.set(Dirs {
                env: env.clone(),
                home,
                config,
                runtime,
            }),
            "methods",
        );
    }

    /// The built-in model's worker, once its install row says it is installed.
    pub async fn builtin(&self) -> Option<Arc<WorkerEmbedder>> {
        self.search.get()?.builtin().await
    }

    /// The local engine and the provider id its step goes by, when the `embed` role names a provider of kind `llama`
    /// and the engine may run: its download was consented and its files are in the cache. None otherwise, so a chain
    /// that names it falls through.
    pub async fn engine(&self, front: &Front) -> Option<(String, Arc<EnginePool>)> {
        *saman::lock(&self.engine_wait) = None;
        let id = {
            let current = front.settings.current();
            let values = &current.loaded.values;
            let defaults = crate::settings::defaults();
            let steps =
                crate::settings::providers::role_chain(&values.ai_roles, &defaults.roles, "embed");
            let providers =
                crate::settings::providers::effective(&defaults.presets, &values.ai_providers);
            steps.into_iter().find_map(|s| {
                providers
                    .iter()
                    .any(|p| p.id == s.provider && p.kind == Some(ProviderKind::Llama))
                    .then_some(s.provider)
            })?
        };
        let dirs = self.dirs().ok()?;
        let gguf = hrafn_embed::default_gguf();
        let consented = super::stored_engine_consent(&dirs.runtime)
            .await
            .is_some_and(|c| c.model == gguf.id);
        let settings = super::engine_setup::EngineSettings::from_values(
            &front.settings.current().loaded.values,
        );
        let on_battery = super::power::on_battery(&super::power::root());
        match self
            .search
            .get()?
            .engine(consented, &settings, on_battery)
            .await
        {
            Ok(e) => {
                self.offer_extra_gpus(front);
                Some((id, e))
            }
            Err(why) => {
                tracing::debug!("search: no local engine: {}", why.0);
                *saman::lock(&self.engine_wait) = Some(why.0);
                None
            }
        }
    }

    /// The one-time notice for GPUs beyond the chosen one: sent once per set, never when it was answered.
    fn offer_extra_gpus(&self, front: &Front) {
        let Some(search) = self.search.get() else {
            return;
        };
        let answered = front
            .settings
            .effective(super::engine_notice::NOTICED, None)
            .and_then(|(v, _)| v.as_str().map(str::to_owned));
        if let Some(n) = search
            .offer()
            .notice(&search.extra_gpus(), answered.as_deref())
        {
            front.broadcast("notice", n);
        }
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
            max_user_watches: crate::fsio::read_to_string(MAX_USER_WATCHES)
                .ok()
                .and_then(|t| t.trim().parse().ok()),
            projects,
        }
    }

    /// The Search view ran SPEC in ROOT (`search/run`): a recent search once it stands for the typing pause. Nothing
    /// before the hub has its folders. The file is written on a thread of its own, never on the search's path (a
    /// write and its sync took a key's search past the next key).
    pub fn offer_recent(&self, root: &std::path::Path, view: &str, spec: w::SearchSpec) {
        let Some(s) = self.saved.get() else { return };
        if s.offer(root, view, spec, crate::clock::now()) {
            let (s, root) = (Arc::clone(s), root.to_path_buf());
            crate::soft::done(
                saman::spawn_thread("search-recent", move || {
                    crate::soft::done(s.flush(&root), "methods");
                }),
                "search-recent",
            );
        }
    }

    fn saved(&self) -> Result<&Saved, Error> {
        self.saved
            .get()
            .map(Arc::as_ref)
            .ok_or_else(|| internal("search is not set up in this hub (no folders yet)"))
    }

    fn dirs(&self) -> Result<&Dirs, Error> {
        self.dirs
            .get()
            .ok_or_else(|| internal("search is not set up in this hub (no folders yet)"))
    }

    /// The servers that can embed, in the gateway's order, with the model each embeds with.
    fn servers(&self, front: &Front) -> Vec<ProviderEmbedder> {
        let current = front.settings.current();
        let chain = crate::settings::providers::role_chain(
            &current.loaded.values.ai_roles,
            &crate::settings::defaults().roles,
            "embed",
        );
        front.gate.embedders(&chain).unwrap_or_default()
    }

    /// What server S proves of its model now: a probe of it, read at need. Calls that ask while one is in flight take
    /// its answer (which S then takes as its own), so concurrent queries cost the server one probe; nothing is kept
    /// after it answers. None: it does not answer.
    async fn probed(&self, s: &ProviderEmbedder) -> Option<Identity> {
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
            let got = DocEmbedder::probe(s).await.ok();
            drop(flight);
            tx.send_replace(Some(got.clone()));
            return got;
        }
        // the answer taken out of the watch's guard before any await
        let answered = crate::clock::real(rx.wait_for(Option::is_some))
            .await
            .map(|v| v.clone().flatten());
        match answered {
            Ok(got) => {
                if let Some(i) = &got {
                    s.seed(i.clone());
                }
                got
            }
            Err(_) => DocEmbedder::probe(s).await.ok(),
        }
    }

    fn builtin_on(front: &Front) -> bool {
        front.settings.current().loaded.values.search_builtin
    }

    /// The names the editor's per-project settings of ROOT's project are under (its id and slug).
    async fn project_names(root: &Path) -> Result<Vec<String>, String> {
        // git runs (up to 3 s): not on a runtime worker; a git that cannot answer is an error, never the global
        // settings in the project's place
        let project = eykt::project::project_of(root)
            .await
            .map_err(|e| e.to_string())?;
        Ok(project
            .iter()
            .flat_map(|p| [p.id.clone(), p.slug.clone()])
            .collect())
    }

    /// The checkout `search.base` names for ROOT's project, when it does; `Err` (naming git) when the project
    /// cannot be read.
    async fn base_for(front: &Front, root: &Path) -> Result<Option<PathBuf>, String> {
        let names = Self::project_names(root).await?;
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
        let names = Self::project_names(root).await?;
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
        remotes: Vec<(String, String, Option<String>, bool)>,
    ) -> Vec<Arc<dyn super::sources::Source>> {
        let db = front.gate.runtime_db();
        let docs = embedders.into_iter().map(|e| {
            Arc::new(super::sources::DocSource::new(e)) as Arc<dyn super::sources::Source>
        });
        let remote = remotes.into_iter().map(|(id, url, token, trusted)| {
            let pins: Arc<dyn super::remote::Pins> = match &db {
                Some(db) => Arc::new(super::remote::KvPins {
                    db: db.clone(),
                    key: super::remote::pin_key(&id),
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
    /// not open, or while another call holds the list.
    pub fn opened(&self, id: &str) -> Option<Arc<Project>> {
        Some(self.projects.try_lock().ok()?.get(id)?.project.clone())
    }

    /// The project of ROOT, opened if it is not (and opened again when its embedders changed).
    pub async fn project(&self, front: &Front, root: &Path) -> Result<Arc<Project>, Error> {
        let dirs = self.dirs()?;
        // `search.cache-cap` as it is now, for the caches' next sweep (a change applies at once); held to the end,
        // so a project opened below shares these caches
        let caches = super::caches::Caches::shared(&paths::state_dir(&dirs.env));
        caches.set_cap(front.settings.current().loaded.values.search_cache_cap);
        let given = root.to_path_buf();
        let (real, id) = crate::clock::blocking(move || project_id(&given))
            .await
            .map_err(internal)?
            .map_err(|e| {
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
        if let Some((_, e)) = self.engine(front).await {
            fingerprints.push(e.identity().fp.hex());
            embedders.push(e);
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
        let wait = saman::lock(&self.engine_wait).clone();
        let sources_sig = format!(
            "{}|{}",
            fingerprints.join(","),
            wait.as_deref().unwrap_or_default()
        );
        let mut open = self.projects.lock().await;
        // `search.battery-engine` as it is now: a change counts from the next pass of tier 2
        let battery_engine = front.settings.current().loaded.values.search_battery_engine;
        if let Some(o) = open.get_mut(&id)
            && o.sig == sig
        {
            o.project.set_battery_engine(battery_engine);
            if o.sources != sources_sig {
                o.project
                    .set_sources(self.sources_of(front, embedders, remotes), wait);
                o.sources = sources_sig;
            }
            return Ok(o.project.clone());
        }
        let config = self
            .config_for(front, base.as_deref().unwrap_or(&real))
            .await
            .map_err(unread)?;
        let project = Arc::new(
            Project::open(ProjectSpec {
                root: real.clone(),
                state: paths::state_dir(&dirs.env),
                home: dirs.home.clone(),
                config_dir: dirs.config.clone(),
                config,
                // its sources come with the transition below, as every change of them does
                embedders: Vec::new(),
                power_root: power::root(),
                base,
                #[cfg(feature = "test-hooks")]
                test_permits: None,
            })
            .await
            .map_err(project_error)?,
        );
        project.set_sources(self.sources_of(front, embedders, remotes), wait);
        let common = real.join(".git");
        let watch = Arc::new(hrafn::ProjectWatch::new(move || {
            hrafn::HostWatch::new(&common).map(|w| Arc::new(w) as Arc<dyn hrafn::Watch>)
        }));
        // the base checkout's events arm tier 1: it is the watcher's main tree
        let base_root = project.base_root().to_path_buf();
        let main = match crate::history::wire::git_dirs(&base_root) {
            Some((gitdir, _)) if base_root != real => hrafn::TreeSpec {
                key: hrafn::MAIN_TREE.into(),
                root: base_root,
                gitdir,
            },
            _ => hrafn::TreeSpec::main(&real),
        };
        let w2 = watch.clone();
        let added = crate::clock::blocking(move || w2.add_tree(main))
            .await
            .map_err(internal)?;
        if watch.is_up() {
            project.watch(watch.clone());
        }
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
        clock::spawn("search:driver", async move {
            loop {
                let Some(p) = weak.upgrade() else { return };
                if let Err(e) = p.tick().await {
                    tracing::warn!("search: tier 1 of {}: {e}", p.root().display());
                }
                drop(p);
                clock::sleep(DRIVER_TICK).await;
            }
        });
        open.insert(
            id,
            Open {
                project: project.clone(),
                sig,
                sources: sources_sig,
                _watch: watch,
                _watch_state: state,
            },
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
        let mode = q.mode.unwrap_or_default();
        let (p, of) = self
            .view_of(front, Path::new(q.root.as_str()), q.base == Some(true))
            .await?;
        if matches!(
            mode,
            w::QueryMode::Text | w::QueryMode::Regex | w::QueryMode::Pattern
        ) {
            let ex = self.exact_group(front, &p, &of, q, mode).await?;
            let lag = p.lag_in(None, of.view).await.map_err(project_error)?;
            let a = hrafn::Answer {
                hits: Vec::new(),
                lag,
                model: None,
                notice: None,
            };
            let mut out = wire_answer(&a, wire_view(&of, &a));
            put_exact(&mut out, ex, &of);
            return Ok(out);
        }
        let mut out = self.ranked(front, q, &p, &of).await?;
        if mode == w::QueryMode::Meaning {
            out.epoch = p.store().epoch().await.map_err(internal)?;
        } else {
            let ex = self.exact_group(front, &p, &of, q, mode).await?;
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
                hrafn::structural::Pattern::new(lang, &text, None)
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
        let found = crate::clock::blocking(move || {
            let door = hrafn::door::door(hrafn::DoorKind::for_tree(touched));
            // the deny-list holds for the ignored files too (one-engine design §3a rule 2)
            let allow = |rel: &str| project.allowed_under(&root, rel);
            match &pattern {
                Some(pat) => hrafn::exact::scan_pattern(
                    &snap,
                    &root,
                    door.as_ref(),
                    &allow,
                    pat,
                    &eq,
                    narrow.as_ref(),
                ),
                None => hrafn::exact::scan_with(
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
        let mut down: Vec<String> = Vec::new();
        // the local engine is asked as a server is: first, when it covers enough or is the only way to vectors
        if let Some((_, e)) = self.engine(front).await {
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
                        down.push(id.label.clone());
                        false
                    }
                }
            } else {
                false
            };
            labels.insert(id.fp, id.label);
            infos.push((id.fp, lag, up));
        }
        for s in self.servers(front) {
            // a server states its model now (a probe of the last few seconds counts): another model under the same
            // URL is another fingerprint, with its own vectors
            let Some(id) = self.probed(&s).await else {
                down.push(s.provider().to_owned());
                continue;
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
                        down.push(id.label.clone());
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
        let mut notice = None;
        let qvec: Option<(Fingerprint, Vec<f32>)> = match chosen {
            Some(m) if qvecs.contains_key(&m) => qvecs.remove(&m).map(|v| (m, v)),
            Some(m) => match &builtin {
                Some(b) => match b.embed_query(text, None).await {
                    Ok(v) => Some((m, v)),
                    Err(e) => {
                        notice = Some(format!("the built-in model did not answer: {}", e.0));
                        None
                    }
                },
                None => None,
            },
            None => {
                let engine_wait = saman::lock(&self.engine_wait).clone();
                let builtin_why = self.builtin_reason(front).await;
                notice = Some(no_vectors_reason(
                    engine_wait.as_deref(),
                    || builtin_why,
                    &down,
                ));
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
                newer = p
                    .embed_dirty(cache, within)
                    .await
                    .map_err(project_error)?
                    .left;
            }
        }
        let (pr, at) = (p.clone(), of.root.clone());
        let mut a = hrafn::search(
            p.store(),
            &q,
            of.view,
            qvec.as_ref().map(|(c, v)| (c.as_ref(), v.as_slice())),
            &move |rel: &str| pr.read_now_in(&at, rel),
        )
        .await
        .map_err(internal)?;
        if a.model.is_none() {
            a.notice = notice.or(a.notice);
        }
        let view = wire_view(of, &a);
        let mut out = wire_answer(&a, view);
        if newer > 0 {
            out.lag_line
                .push_str(&format!("; {newer} chunks newer than the vectors"));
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
        p.fresh_for_query().await.map_err(project_error)?;
        let of = if base {
            ViewOf {
                view: hrafn::View::Base,
                worktree: None,
                root: p.root().to_path_buf(),
                state: None,
                checking: false,
            }
        } else {
            // plain git never runs where a sandboxed agent worked: such a tree gets the gix door
            let touched = front.core.runs.git().is_touched(root).await.unwrap_or(true);
            p.view_for(root, touched).await.map_err(project_error)?
        };
        Ok((p, of))
    }

    /// How current a structural answer from OF is.
    async fn fresh(&self, p: &Project, of: &ViewOf) -> Result<w::Fresh, Error> {
        let lag = p.lag_in(None, of.view).await.map_err(project_error)?;
        Ok(w::Fresh {
            files_pending: lag.dirty_files,
            view: w::QueryView {
                worktree: of.worktree.clone(),
                differing_files: lag.differing_files.unwrap_or(0),
                state: of
                    .state
                    .map_or("base", hrafn::TreeState::as_str)
                    .to_string(),
            },
        })
    }

    /// `search/symbols`: NAME, or each of NAMES on its own (Task 29: one call for several names, `exact` by default).
    pub async fn symbols(
        &self,
        front: &Front,
        a: w::SymbolsParams,
    ) -> Result<w::SymbolsAnswer, Error> {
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
        let mut groups = Vec::new();
        for name in asked {
            f.name = name.clone();
            let found = hrafn::symbols::find(p.store(), of.view, &f)
                .await
                .map_err(symbols_error)?;
            groups.push(w::SymbolsOfName {
                name,
                matched: matched(found.matched),
                symbols: found.hits.into_iter().map(wire_hit).collect(),
            });
        }
        let fresh = self.fresh(&p, &of).await?;
        if one {
            let g = groups.pop().expect("one name");
            return Ok(w::SymbolsAnswer {
                matched: g.matched,
                symbols: g.symbols,
                by_name: None,
                fresh,
            });
        }
        Ok(w::SymbolsAnswer {
            matched: matched(mode),
            symbols: groups.iter().flat_map(|g| g.symbols.clone()).collect(),
            by_name: Some(groups),
            fresh,
        })
    }

    /// `search/outline`.
    pub async fn outline(
        &self,
        front: &Front,
        a: w::OutlineParams,
    ) -> Result<w::OutlineAnswer, Error> {
        check_rel(&a.path, "path")?;
        let (p, of) = self
            .view_of(front, Path::new(a.root.as_str()), a.base == Some(true))
            .await?;
        let o = hrafn::symbols::outline(p.store(), of.view, &a.path)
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
            fresh: self.fresh(&p, &of).await?,
        })
    }

    /// `search/why`: the layer and rule that decide whether PATH is indexed, from the project's base checkout, its
    /// `.drgnx/search.toml` as it is now and the project's user layer. Asks nothing of the index.
    pub async fn why(&self, front: &Front, a: w::WhyParams) -> Result<w::WhyAnswer, Error> {
        check_rel(&a.path, "path")?;
        let dirs = self.dirs()?;
        let given = PathBuf::from(a.root.as_str());
        let (real, _) = crate::clock::blocking(move || project_id(&given))
            .await
            .map_err(internal)?
            .map_err(|e| {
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
        let deny = norn::deny::DenyList::load(&dirs.home, &dirs.config);
        let (root, path) = (base.clone(), a.path.clone());
        let d = crate::clock::blocking(move || {
            let allow = |p: &str| deny.check(&root.join(p)) == norn::deny::Verdict::Allowed;
            hrafn::files::why(&root, &hrafn::GitCli, &config, &allow, &path)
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
        })
    }

    /// `search/map`.
    pub async fn map(&self, front: &Front, a: w::MapParams) -> Result<w::MapAnswer, Error> {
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
            fresh: self.fresh(&p, &of).await?,
        })
    }

    /// `search/usages`.
    pub async fn usages(
        &self,
        front: &Front,
        a: w::UsagesParams,
    ) -> Result<w::UsagesAnswer, Error> {
        let (asked, one) = names_of(a.name.clone(), a.names.clone())?;
        if a.k.is_some_and(|k| !(1..=100).contains(&k)) {
            return Err(error(ErrorCode::InvalidParams, "1 to 100", Some("k")));
        }
        let (p, of) = self
            .view_of(front, Path::new(a.root.as_str()), a.base == Some(true))
            .await?;
        // a page goes on where the one before it ended, at the epoch that one was read at: `<epoch>:<offset>`
        let epoch = p.store().epoch().await.map_err(internal)?;
        let bad_cursor = |why: &str| error(ErrorCode::InvalidParams, why, Some("cursor"));
        let from = match &a.cursor {
            None => 0,
            Some(_) if !one => return Err(bad_cursor("a cursor pages one name")),
            Some(c) => match c
                .split_once(':')
                .map(|(e, o)| (e.parse::<u64>(), o.parse::<usize>()))
            {
                Some((Ok(e), Ok(o))) if e == epoch => o,
                Some((Ok(_), Ok(_))) => {
                    return Err(bad_cursor(
                        "the index moved since this cursor's page: ask again from the first page",
                    ));
                }
                _ => return Err(bad_cursor("not a cursor this method gave")),
            },
        };
        let page = a.k.unwrap_or(20) as usize;
        let mut next = None;
        let mut groups = Vec::new();
        for name in asked {
            let mut u = hrafn::map::usages(
                p.store(),
                of.view,
                &name,
                a.scope.map_or(Scope::All, |s| scope_of(Some(s))),
                from + page + 1,
            )
            .await
            .map_err(symbols_error)?;
            if one {
                let rest: Vec<_> = u.usages.drain(..).skip(from).collect();
                if rest.len() > page {
                    next = Some(format!("{epoch}:{}", from + page));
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
        let fresh = self.fresh(&p, &of).await?;
        if one {
            let g = groups.pop().expect("one name");
            return Ok(w::UsagesAnswer {
                defined: g.defined,
                usages: g.usages,
                by_name: None,
                fresh,
                next,
            });
        }
        Ok(w::UsagesAnswer {
            defined: groups.iter().flat_map(|g| g.defined.clone()).collect(),
            usages: groups.iter().flat_map(|g| g.usages.clone()).collect(),
            by_name: Some(groups),
            fresh,
            next: None,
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
    pub async fn commits(
        &self,
        front: &Front,
        a: w::CommitsParams,
    ) -> Result<w::CommitsAnswer, Error> {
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
        })
    }

    /// `search/commit`.
    pub async fn commit(
        &self,
        front: &Front,
        a: w::CommitParams,
    ) -> Result<w::CommitAnswer, Error> {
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
            .read(|c| {
                let mut st = c.prepare(
                    "select f.class, count(*), coalesce(sum(n.n), 0) from file f
                     left join (select path, blob, count(*) as n from chunk group by path, blob) n
                       on n.path = f.path and n.blob = f.blob
                     where f.tree = 0 group by f.class order by f.class",
                )?;
                let classes = st
                    .query_map([], |r| {
                        Ok(w::ClassCount {
                            class: r.get(0)?,
                            files: r.get::<_, i64>(1)?.try_into().unwrap_or(0),
                            chunks: r.get::<_, i64>(2)?.try_into().unwrap_or(0),
                        })
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(classes)
            })
            .await
            .map_err(internal)?;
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
                    label: None,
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
                label: known.get(&m.model).cloned(),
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
        let limit: Option<u64> = crate::fsio::read_to_string(MAX_USER_WATCHES)
            .ok()
            .and_then(|t| t.trim().parse().ok());
        let watch = w::SearchWatch {
            used,
            budget: limit.map(|l| l / 2),
            limit,
            unwatched: trees.iter().filter(|t| !t.watched).count() as u64,
        };
        Ok(w::StatusAnswer {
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
            state: p.state().name().to_owned(),
            why: wire_why(p.state()),
            embedded: st.embedded,
            trees,
            watch,
        })
    }

    async fn embedders(&self, front: &Front) -> Result<w::EmbeddersAnswer, Error> {
        let spec = default_model();
        let search = self.search.get().ok_or_else(|| internal("search"))?;
        // the install row's state: its files only checked for an installed one
        let ready = search.builtin_ready().await.is_some();
        let row = search.installs().row(spec.id).await;
        let progress = saman::lock(&self.download)
            .get(spec.id)
            .copied()
            .unwrap_or_default();
        let (st, held, failed) = match &row {
            _ if ready => ("ready", download_bytes(spec), None),
            Some(Install::Installing {
                by: By::Download, ..
            }) => ("downloading", progress.have.min(progress.total), None),
            Some(Install::Installing { by: By::Import, .. }) => ("importing", 0, None),
            Some(r @ Install::Failed { .. }) => ("failed", 0, Some(r.text())),
            Some(r @ Install::NotInstalled { .. }) => ("gone", 0, Some(r.text())),
            Some(Install::Installed { .. }) | None => ("missing", 0, None),
        };
        let builtin = self.builtin().await;
        let mut servers = Vec::new();
        let mut preferred = None;
        for s in self.servers(front) {
            let url = front.gate.base_of(s.provider()).unwrap_or_default();
            let family = crate::embed::answered_family(&url).await;
            let id = if family.is_some() {
                self.probed(&s).await
            } else {
                None
            };
            if let Some(i) = &id
                && preferred.is_none()
            {
                preferred = Some(i.fp.hex());
            }
            servers.push(w::ServerInfo {
                kind: s.kind().to_string(),
                url,
                fingerprint: id.as_ref().map(|i| i.fp.hex()),
                label: id
                    .as_ref()
                    .map_or_else(|| s.provider().to_owned(), |i| i.label.clone()),
                answering: family.is_some(),
                family: family.map(str::to_string),
            });
        }
        let builtin_id = super::builtin_identity(spec);
        if preferred.is_none() && Self::builtin_on(front) && builtin.is_some() {
            preferred = Some(builtin_id.fp.hex());
        }
        let facts = worker_status(builtin.as_deref());
        Ok(w::EmbeddersAnswer {
            builtin: w::BuiltinInfo {
                model: spec.id.to_string(),
                fingerprint: builtin_id.fp.hex(),
                label: builtin_id.label,
                state: st.to_string(),
                bytes: download_bytes(spec),
                downloaded: held,
                error: failed,
                device: facts.device,
            },
            servers,
            prefer: preferred,
            chain: self.chain_entries(),
        })
    }

    /// The entity embedder's chain as its last step left it, each entry's state; a wait as wall-clock seconds.
    fn chain_entries(&self) -> Vec<w::ChainEntry> {
        let (now, wall) = (crate::clock::now(), crate::clock::wall());
        let view = saman::lock(&self.embed.view);
        view.iter()
            .map(|(l, h)| {
                let (state, until, why) = match h {
                    crate::embed::Health::Answering => ("answering", None, None),
                    crate::embed::Health::Down { until, why, .. } => (
                        "backing-off",
                        (wall + until.saturating_duration_since(now))
                            .duration_since(std::time::UNIX_EPOCH)
                            .ok()
                            .map(|d| d.as_secs()),
                        Some(why.clone()),
                    ),
                };
                w::ChainEntry {
                    model: l.model.clone(),
                    label: l.label.clone(),
                    state: state.to_owned(),
                    until,
                    why,
                }
            })
            .collect()
    }

    async fn model_download(
        &self,
        front: &Front,
        p: w::DownloadParams,
    ) -> Result<w::Started, Error> {
        let dirs = self.dirs()?;
        if p.model.as_str() == hrafn_embed::default_gguf().id {
            return self.engine_download(front, p).await;
        }
        let spec = super::model(p.model.as_str()).ok_or_else(|| {
            error(
                ErrorCode::InvalidParams,
                format!("no model {}", p.model.as_str()),
                Some("model"),
            )
        })?;
        let consent = super::Consent {
            model: spec.id.to_string(),
            bytes: p.consent.bytes,
            at: clock::wall_secs(),
        };
        if p.consent.bytes != download_bytes(spec) {
            let items: Vec<(String, u64)> = spec
                .files
                .iter()
                .map(|f| (f.name.to_string(), f.bytes))
                .collect();
            let (_, text) = super::engine_setup::consent_text(spec.id, p.consent.bytes, &items);
            return Err(error(ErrorCode::InvalidParams, text, Some("consent.bytes")));
        }
        let base = super::model_base(
            front
                .settings
                .current()
                .loaded
                .values
                .search_model_mirror
                .as_deref(),
        )
        .map_err(|m| error(ErrorCode::InvalidParams, m, None))?;
        let installs = self
            .search
            .get()
            .ok_or_else(|| internal("search"))?
            .installs()
            .clone();
        // one install of a model at a time: a second download while one runs joins it
        if installs
            .transition(spec.id, Event::Start(By::Download))
            .await
            .is_err()
        {
            return Ok(w::Started { started: false });
        }
        super::store_consent(&dirs.runtime, &consent).await;
        let total = download_bytes(spec);
        saman::lock(&self.download).insert(spec.id.to_owned(), Progress { have: 0, total });
        let (progress_state, projects) = (self.download.clone(), self.projects.clone());
        let front_weak = self.front.get().cloned();
        let root = super::models_root(&dirs.env);
        clock::spawn("search:download", async move {
            let progress = {
                let state = progress_state.clone();
                move |have: u64, total: u64| {
                    saman::lock(&state).insert(spec.id.to_owned(), Progress { have, total });
                }
            };
            let result = download(spec, &root, &base, &consent, &progress).await;
            let failed = result.as_ref().err().map(|e| format!("{e:?}"));
            saman::lock(&progress_state).remove(spec.id);
            crate::soft::done(
                installs
                    .transition(spec.id, install_end(spec.revision, Vec::new(), failed))
                    .await,
                "search: install",
            );
            if result.is_ok() {
                reopen(&projects, front_weak).await;
            }
        });
        Ok(w::Started { started: true })
    }

    /// `search/model-download` of the engine's GGUF: the GGUF and this machine's engine asset under one consent, whose
    /// bytes are their sum. The consent is stored first (the engine runs only with it), then both are fetched, the
    /// GGUF from the model host (or the mirror), the asset from its pinned URL.
    async fn engine_download(
        &self,
        front: &Front,
        p: w::DownloadParams,
    ) -> Result<w::Started, Error> {
        let dirs = self.dirs()?;
        let gguf = hrafn_embed::default_gguf();
        // the assets the settings and this machine's GPUs name: the vendor's build per GPU (CUDA, ROCm, Metal, else Vulkan)
        let settings = super::engine_setup::EngineSettings::from_values(
            &front.settings.current().loaded.values,
        );
        let search = self.search.get().ok_or_else(|| internal("search"))?;
        let machine = search.machine();
        let installs = search.installs().clone();
        let cache = paths::cache_dir(&dirs.env);
        // the assets the install row names: what an earlier install holds (the download skips what it holds)
        let held = match installs.row(gguf.id).await {
            Some(Install::Installed { assets, .. }) => assets,
            _ => Vec::new(),
        };
        let resolved = {
            let (cache, st) = (cache.clone(), settings.clone());
            clock::blocking(move || {
                super::engine_setup::resolve(
                    &cache,
                    &machine,
                    &super::engine_pick::Visible::from_env(),
                    &st,
                    false,
                    &held,
                )
            })
            .await
            .map_err(internal)?
        };
        let assets: Vec<&'static hrafn_embed::EngineAsset> =
            resolved.assets.iter().map(|s| s.asset).collect();
        if assets.is_empty() {
            return Err(error(
                ErrorCode::NotAllowed,
                format!(
                    "no GPU engine to download for this machine (no usable GPU, or no build pinned for it). Options:\n  {}",
                    super::engine_pick::no_gpu_options().join("\n  ")
                ),
                Some("model"),
            ));
        }
        let mut items: Vec<(String, u64)> = vec![(gguf.id.to_string(), gguf.bytes)];
        for a in &assets {
            items.push((a.id(), a.bytes));
            if let Some(rt) = a.runtime {
                items.push((rt.dir_name().to_string(), rt.bytes));
            }
        }
        let (total, text) = super::engine_setup::consent_text(gguf.id, p.consent.bytes, &items);
        if p.consent.bytes != total {
            return Err(error(ErrorCode::InvalidParams, text, Some("consent.bytes")));
        }
        let base = super::model_base(
            front
                .settings
                .current()
                .loaded
                .values
                .search_model_mirror
                .as_deref(),
        )
        .map_err(|m| error(ErrorCode::InvalidParams, m, None))?;
        // one install of a model at a time: a second download while one runs joins it
        if installs
            .transition(gguf.id, Event::Start(By::Download))
            .await
            .is_err()
        {
            return Ok(w::Started { started: false });
        }
        saman::lock(&self.download).insert(gguf.id.to_owned(), Progress { have: 0, total });
        let consent = super::Consent {
            model: gguf.id.to_string(),
            bytes: total,
            at: clock::wall_secs(),
        };
        super::store_engine_consent(&dirs.runtime, &consent).await;
        let (state, projects) = (self.download.clone(), self.projects.clone());
        let front_weak = self.front.get().cloned();
        let models = super::models_root(&dirs.env);
        let engine_dirs: Vec<PathBuf> = assets
            .iter()
            .map(|a| super::engine_install::dir_for(&cache, a))
            .collect();
        clock::spawn("search:download", async move {
            let held = |have: u64| {
                saman::lock(&state).insert(gguf.id.to_owned(), Progress { have, total });
            };
            let mut result = super::download_gguf(gguf, &models, &base, &held).await;
            let mut before = gguf.bytes;
            for (asset, dir) in assets.iter().zip(&engine_dirs) {
                if result.is_err() {
                    break;
                }
                let asset_consent = super::Consent {
                    model: asset.id(),
                    bytes: asset.total_bytes(),
                    at: consent.at,
                };
                result = super::engine_install::install_with(asset, &asset_consent, dir, &|have| {
                    held(before + have)
                })
                .await
                .map(|_| ());
                before += asset.total_bytes();
            }
            let failed = result.as_ref().err().map(|e| format!("{e:?}"));
            saman::lock(&state).remove(gguf.id);
            let ids = assets.iter().map(|a| a.id()).collect();
            crate::soft::done(
                installs
                    .transition(gguf.id, install_end(gguf.sha256, ids, failed))
                    .await,
                "search: install",
            );
            if result.is_ok() {
                reopen(&projects, front_weak).await;
            }
        });
        Ok(w::Started { started: true })
    }

    /// `search/model-import`: a model's files from a folder on this machine (an air-gapped install), through the same
    /// install transition as a download: the built-in model's files, or the engine's GGUF with this machine's engine
    /// assets (their archives as the download names them). Every file's sum is checked first; it is linked on the same
    /// filesystem, copied across. A missing or wrong file fails the import and names it; an import while an install of
    /// the model runs is refused.
    async fn model_import(
        &self,
        front: &Front,
        p: w::ModelImportParams,
    ) -> Result<w::ModelImportAnswer, Error> {
        let dirs = self.dirs()?;
        let search = self.search.get().ok_or_else(|| internal("search"))?;
        let installs = search.installs().clone();
        let model = p.model.as_str().to_owned();
        let from = PathBuf::from(p.from.as_str());
        if !from.is_dir() {
            return Err(error(
                ErrorCode::InvalidParams,
                format!("{} is not a folder", from.display()),
                Some("from"),
            ));
        }
        let gguf = hrafn_embed::default_gguf();
        let cache = paths::cache_dir(&dirs.env);
        let engine = model == gguf.id;
        let (spec, assets) = if engine {
            let settings = super::engine_setup::EngineSettings::from_values(
                &front.settings.current().loaded.values,
            );
            let machine = search.machine();
            let c = cache.clone();
            let resolved = clock::blocking(move || {
                super::engine_setup::resolve(
                    &c,
                    &machine,
                    &super::engine_pick::Visible::from_env(),
                    &settings,
                    false,
                    &[],
                )
            })
            .await
            .map_err(internal)?;
            let assets: Vec<&'static hrafn_embed::EngineAsset> =
                resolved.assets.iter().map(|s| s.asset).collect();
            if assets.is_empty() {
                return Err(error(
                    ErrorCode::NotAllowed,
                    "no GPU engine for this machine (no usable GPU, or no build pinned for it)",
                    Some("model"),
                ));
            }
            (None, assets)
        } else {
            let spec = super::model(&model).ok_or_else(|| {
                error(
                    ErrorCode::InvalidParams,
                    format!("no model {model}"),
                    Some("model"),
                )
            })?;
            (Some(spec), Vec::new())
        };
        installs
            .transition(&model, Event::Start(By::Import))
            .await
            .map_err(|r| install_refused(&model, r))?;
        let models = super::models_root(&dirs.env);
        let placed: Result<(String, Vec<String>), ImportError> = match spec {
            Some(spec) => {
                let (from, dir) = (from.clone(), model_dir(&models, spec));
                clock::blocking(move || {
                    for f in spec.files {
                        super::install::place(&from, &dir, f)?;
                    }
                    Ok((spec.revision.to_owned(), Vec::new()))
                })
                .await
                .unwrap_or_else(|e| Err(ImportError::Io(e.to_string())))
            }
            None => {
                let (f, dir) = (from.clone(), models.join(gguf.id));
                let mut got = clock::blocking(move || {
                    super::install::place(&f, &dir, &gguf.model_file()).map(|_| ())
                })
                .await
                .unwrap_or_else(|e| Err(ImportError::Io(e.to_string())));
                for a in &assets {
                    if got.is_err() {
                        break;
                    }
                    let dir = super::engine_install::dir_for(&cache, a);
                    got = super::engine_install::import(a, &from, &dir)
                        .await
                        .map(|_| ());
                }
                got.map(|()| {
                    (
                        gguf.sha256.to_owned(),
                        assets.iter().map(|a| a.id()).collect(),
                    )
                })
            }
        };
        let (sha, ids) = match placed {
            Ok(done) => done,
            Err(e) => {
                crate::soft::done(
                    installs
                        .transition(
                            &model,
                            Event::Fail {
                                detail: e.to_string(),
                            },
                        )
                        .await,
                    "search: install",
                );
                return Err(error(
                    ErrorCode::InvalidParams,
                    format!("{model} was not imported: {e}"),
                    Some("from"),
                ));
            }
        };
        if engine {
            // the import is the user's act: the engine may run, as after a consented download
            let bytes = gguf.bytes + assets.iter().map(|a| a.total_bytes()).sum::<u64>();
            let consent = super::Consent {
                model: gguf.id.to_string(),
                bytes,
                at: clock::wall_secs(),
            };
            super::store_engine_consent(&dirs.runtime, &consent).await;
        }
        installs
            .transition(
                &model,
                Event::Done {
                    sha: sha.clone(),
                    assets: ids.clone(),
                },
            )
            .await
            .map_err(|r| internal(format!("{model}: {r}")))?;
        reopen(&self.projects, self.front.get().cloned()).await;
        Ok(w::ModelImportAnswer {
            model,
            sha,
            assets: ids,
        })
    }

    async fn typing(&self) {
        for o in self.projects.lock().await.values() {
            o.project.note_typing();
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
        let current = clock::blocking(move || scope::bases(&base))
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

    /// `search/export`: the vectors of ROOT's tree (or BRANCH's, or every tree's) as a vector pack.
    async fn export(&self, front: &Front, p: w::ExportParams) -> Result<w::ExportAnswer, Error> {
        let all = p.all_trees == Some(true);
        if all && p.branch.is_some() {
            return Err(error(
                ErrorCode::InvalidParams,
                "a branch or all trees, not both",
                Some("branch"),
            ));
        }
        let root = PathBuf::from(p.root.as_str());
        let (project, of) = self.view_of(front, &root, false).await?;
        let scope = if all {
            hrafn::ExportScope::AllTrees
        } else if let Some(b) = &p.branch {
            hrafn::ExportScope::View(Self::branch_view(&project, b).await?)
        } else {
            hrafn::ExportScope::View(of.view)
        };
        // without `out` the pack goes into the repo's own `.drgnx/packs/`, under a temporary name until its sha is known
        let given = p.out.as_ref().map(|o| PathBuf::from(o.as_str()));
        let write_to = match &given {
            Some(o) => o.clone(),
            None => {
                let dir = project.base_root().join(".drgnx/packs");
                let d = dir.clone();
                clock::blocking(move || std::fs::create_dir_all(d))
                    .await
                    .map_err(internal)?
                    .map_err(internal)?;
                dir.join(format!("pending-{}.vpack", std::process::id()))
            }
        };
        let created = clock::wall_secs() as i64;
        let history = if p.wants_history() {
            project.history_sync().await.map_err(project_error)?;
            Some(project.history().await.map_err(project_error)?)
        } else {
            None
        };
        let done = super::packs::export_with(
            project.caches(),
            project.store(),
            scope,
            &write_to,
            created,
            (None, None),
            history.as_deref(),
        )
        .await
        .map_err(pack_error)?;
        let mut path = done.path.clone();
        if given.is_none() {
            let to = write_to.with_file_name(format!("{}.vpack", &done.sha256[..16]));
            let (from, dest) = (write_to.clone(), to.clone());
            clock::blocking(move || crate::fsio::rename(from, dest))
                .await
                .map_err(internal)?
                .map_err(internal)?;
            path = to;
        }
        Ok(w::ExportAnswer {
            path: runstav::types::AbsPath::new(path.to_string_lossy().into_owned())
                .map_err(internal)?,
            sha256: done.sha256,
            keys: done.keys,
            warning: super::packs::WARNING.to_string(),
        })
    }

    /// `search/import`: FILE's vectors merged into the caches, for the keys a repo store of this machine references.
    async fn import(&self, front: &Front, p: w::ImportParams) -> Result<w::ImportAnswer, Error> {
        let dirs = self.dirs()?;
        let caches = super::caches::Caches::shared(&paths::state_dir(&dirs.env));
        if let Some(root) = &p.root {
            let project = self.project(front, Path::new(root.as_str())).await?;
            project.fresh_for_query().await.map_err(project_error)?;
        }
        // what this machine can make query vectors for: the servers that answer, and the built-in model
        let mut known: Vec<Fingerprint> = Vec::new();
        for s in self.servers(front) {
            if let Some(id) = self.probed(&s).await {
                known.push(id.fp);
            }
        }
        if Self::builtin_on(front) {
            known.push(super::builtin_identity(default_model()).fp);
        }
        // the local engine (Wave 7), when the embed role names it and it may run: its vectors are this machine's too
        if let Some((_, engine)) = self.engine(front).await {
            known.push(engine.identity().fp);
        }
        let projects: Vec<Arc<Project>> = self
            .projects
            .lock()
            .await
            .values()
            .map(|o| o.project.clone())
            .collect();
        let open: Vec<super::packs::HeldStore<'_>> = projects
            .iter()
            .map(|p| super::packs::HeldStore {
                store: p.store(),
                root: p.base_root(),
            })
            .collect();
        // the open projects' histories as read so far (no read here: a first one of a large repo takes minutes): a
        // pack's history row of a commit none of them has is dropped
        let mut histories = Vec::new();
        for pr in &projects {
            histories.push(pr.history().await.map_err(project_error)?);
        }
        let hist: Vec<&super::history::History> = histories.iter().map(|h| h.as_ref()).collect();
        let now_ms = (clock::wall_secs() * 1000.0) as i64;
        let got = super::packs::import_with(
            &caches,
            Path::new(p.file.as_str()),
            &open,
            &hist,
            &known,
            p.keep_all == Some(true),
            now_ms,
        )
        .await
        .map_err(pack_error)?;
        Ok(w::ImportAnswer {
            fingerprint: got.fingerprint,
            label: got.label,
            keys_in_pack: got.keys_in_pack,
            kept: got.kept,
            skipped_unreferenced: got.skipped_unreferenced,
            already_had: got.already_had,
        })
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
        // `search/index` goes on from a stop (a pause holds until `resume`)
        if p.state() == RootState::Stopped {
            p.resume().await.map_err(project_error)?;
        }
        p.start_tier2();
        Ok(w::Started { started: true })
    }

    /// Every root with a store in this state, as `search/list` shows it.
    pub(crate) async fn list(&self) -> Result<w::ListAnswer, Error> {
        let dirs = self.dirs()?;
        let state = paths::state_dir(&dirs.env);
        let ids = super::caches::Caches::shared(&state).stores();
        let mut roots = Vec::new();
        for id in ids {
            if let Some(r) = self.root_info(&state, &id).await {
                roots.push(r);
            }
        }
        Ok(w::ListAnswer { roots })
    }

    /// Store ID's row: its counts read-only, its state from the open project or from what the user set.
    async fn root_info(&self, state: &Path, id: &str) -> Option<w::RootInfo> {
        let path = super::project::store_path(state, id);
        let bytes: u64 = super::manage::store_files(state, id)
            .iter()
            .filter_map(|f| std::fs::metadata(f).ok())
            .map(|m| m.len())
            .sum();
        let p2 = path.clone();
        let (root, user, files, chunks) = crate::clock::blocking(move || {
            let c = urdr::open_readonly(&p2).ok()?;
            let root = urdr::meta(&c, super::project::META_BASE_ROOT).ok()??;
            let user = urdr::meta(&c, super::manage::META_STATE).ok().flatten();
            let count = |sql: &str| {
                c.query_row(sql, [], |r| r.get::<_, i64>(0))
                    .unwrap_or(0)
                    .max(0) as u64
            };
            let files = count("select count(*) from file where tree = 0");
            let chunks = count("select count(*) from chunk");
            Some((root, user, files, chunks))
        })
        .await
        .ok()??;
        let open = self.opened(id);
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
            state: st.name().to_owned(),
            why: wire_why(st),
            open: open.is_some(),
            files,
            chunks,
            bytes,
        })
    }

    /// `search/pause`, `resume`, `stop` of P's root, or of every root with `all`. A closed root's state is written to
    /// its store; it holds when the root is next opened.
    async fn manage(
        &self,
        front: &Front,
        verb: &str,
        p: w::ManageParams,
    ) -> Result<w::ManageAnswer, Error> {
        let all = p.all == Some(true);
        if all == p.root.is_some() {
            return Err(error(
                ErrorCode::InvalidParams,
                "a root or all, one of them",
                Some("root"),
            ));
        }
        let dirs = self.dirs()?;
        let state = paths::state_dir(&dirs.env);
        let ids: Vec<String> = match &p.root {
            Some(r) => vec![
                self.project(front, Path::new(r.as_str()))
                    .await?
                    .id()
                    .to_owned(),
            ],
            None => super::caches::Caches::shared(&state).stores(),
        };
        let user = match verb {
            "pause" => super::manage::UserState::Paused,
            "stop" => super::manage::UserState::Stopped,
            _ => super::manage::UserState::On,
        };
        let mut roots = Vec::new();
        for id in ids {
            match self.opened(&id) {
                Some(project) => match verb {
                    "pause" => project.pause().await,
                    "stop" => project.stop().await,
                    _ => project.resume().await,
                }
                .map_err(project_error)?,
                None => {
                    let store = hrafn::CodeStore::open(&super::project::store_path(&state, &id))
                        .map_err(internal)?;
                    // the user's state written, `index now` kept
                    let was = store
                        .meta_get(super::manage::META_STATE)
                        .await
                        .map_err(internal)?;
                    let set = super::manage::UserSet {
                        state: user,
                        ..super::manage::UserSet::parse(was.as_deref())
                    };
                    store
                        .meta_set(super::manage::META_STATE, &set.as_string())
                        .await
                        .map_err(internal)?;
                }
            }
            if let Some(r) = self.root_info(&state, &id).await {
                roots.push(r);
            }
        }
        Ok(w::ManageAnswer { roots })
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
        let (real, id) = crate::clock::blocking(move || project_id(&given))
            .await
            .map_err(internal)?
            .map_err(|e| {
                error(
                    ErrorCode::InvalidParams,
                    format!("{}: {e}", p.root.as_str()),
                    Some("root"),
                )
            })?;
        if !super::project::store_path(&state, &id).exists() {
            return Err(error(
                ErrorCode::InvalidParams,
                "no index of this root",
                Some("root"),
            ));
        }
        // closed first: its tier 2 ends with it
        let base = match self.projects.lock().await.remove(&id) {
            Some(o) => {
                let base = o.project.base_root().to_path_buf();
                o.project.stop().await.map_err(project_error)?;
                base
            }
            None => real.clone(),
        };
        let caches = super::caches::Caches::shared(&state);
        let gone = super::manage::delete_root(&caches, &id, Some(&base))
            .await
            .map_err(internal)?;
        let record = json!({
            "root": real, "reason": "the user's search/delete", "at": clock::wall_secs() as i64,
            "bytes": gone.bytes, "vectors": gone.vectors, "packs": gone.packs,
        });
        tracing::info!(root = %real.display(), bytes = gone.bytes, vectors = gone.vectors, "search: an index deleted");
        if let Some(db) = front.gate.runtime_db() {
            crate::gateway::kv_set(&db, &format!("search.deleted.{id}"), &record.to_string()).await;
        }
        Ok(w::DeleteAnswer {
            root: real.to_string_lossy().into_owned(),
            bytes: gone.bytes,
            vectors: gone.vectors,
            packs: gone.packs,
        })
    }

    /// `search/forget-pin`: the provider's pinned certificate forgotten (the next answer pins anew).
    async fn forget_pin(&self, front: &Front, p: w::ForgetPinParams) -> Result<bool, Error> {
        let db = front
            .gate
            .runtime_db()
            .ok_or_else(|| internal("runtime.db is not open"))?;
        Ok(crate::gateway::kv_del(&db, &super::remote::pin_key(&p.provider)).await)
    }

    /// `embed/serve-start`: this machine's caches and its local embedders (the engine, the built-in model) served.
    async fn serve_start(
        &self,
        front: &Front,
        p: w::ServeStartParams,
    ) -> Result<w::ServeAnswer, Error> {
        let listen: std::net::SocketAddr = p.listen.parse().map_err(|e| {
            error(
                ErrorCode::InvalidParams,
                format!("ADDR:PORT: {e}"),
                Some("listen"),
            )
        })?;
        let mut serving = self.serve.lock().await;
        if let Some(r) = serving.take() {
            r.stop();
        }
        let dirs = self.dirs()?;
        let state = paths::state_dir(&dirs.env);
        let mut embedders: Vec<Arc<dyn DocEmbedder>> = Vec::new();
        if let Some((_, e)) = self.engine(front).await {
            embedders.push(e);
        }
        if Self::builtin_on(front)
            && let Some(b) = self.builtin().await
        {
            embedders.push(b);
        }
        let serve = Arc::new(
            crate::embed_serve::CacheServe::new(super::caches::Caches::shared(&state), embedders)
                .with_ledger(front.gate.ledger()),
        );
        let (running, token) = crate::embed_serve::start(
            crate::embed_serve::ServeSpec {
                listen,
                plain: p.plain == Some(true),
                no_embed: p.no_embed == Some(true),
                dir: state.join("embed-serve"),
            },
            serve,
        )
        .await
        .map_err(|e| error(ErrorCode::InvalidParams, e, Some("listen")))?;
        let answer = w::ServeAnswer {
            url: running.url().to_owned(),
            cert_sha256: running.cert_sha256().map(str::to_owned),
            token,
        };
        *serving = Some(running);
        Ok(answer)
    }

    async fn serve_stop(&self) -> bool {
        match self.serve.lock().await.take() {
            Some(r) => {
                r.stop();
                true
            }
            None => false,
        }
    }

    async fn serve_token(&self) -> Result<w::ServeToken, Error> {
        let serving = self.serve.lock().await;
        let r = serving.as_ref().ok_or_else(|| {
            error(
                ErrorCode::InvalidParams,
                "no vector server runs: embed serve --listen first",
                None,
            )
        })?;
        Ok(w::ServeToken {
            token: hulda::Secret::new(r.new_token().map_err(internal)?),
        })
    }
}

/// What a query's `vectors: not used` notice says: the engine's own wait when the chain names it (it is the source
/// that would have answered), else the built-in model's state; then the servers that did not answer.
pub fn no_vectors_reason(
    engine_wait: Option<&str>,
    builtin: impl FnOnce() -> String,
    down: &[String],
) -> String {
    let mut why = match engine_wait {
        Some(w) => format!("the engine waits: {w}"),
        None => builtin(),
    };
    if !down.is_empty() {
        why = format!("{why}; servers that did not answer: {}", down.join("; "));
    }
    why
}

/// Why a root waits, as the wire has it.
fn wire_why(st: RootState) -> Option<w::PauseReason> {
    st.why().map(|why| w::PauseReason {
        name: why.name().to_owned(),
        text: why.text(),
    })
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
        Tier2::Waiting(Wait::NoSource(_)) => "no-source",
        Tier2::Failed { .. } => "failed",
    }
}

fn worker_status(b: Option<&WorkerEmbedder>) -> w::WorkerStatus {
    let Some(b) = b else {
        return w::WorkerStatus::default();
    };
    let f = b.facts();
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    w::WorkerStatus {
        device: f.ready.as_ref().map(|r| w::Device {
            kind: text(r, "device").unwrap_or_default(),
            name: text(r, "name").unwrap_or_default(),
            why: text(r, "why").unwrap_or_default(),
        }),
        fallback: f.fallback.as_ref().and_then(|v| text(v, "reason")),
        spawns: f.spawns,
        crashes: f.crashes,
    }
}

/// The largest file `search/symbol-at` reads.
const SYMBOL_AT_MAX: u64 = 2_000_000;

/// `search/symbol-at`: FILE read and outlined off the runtime's threads; a file that is missing, too large or outside
/// ROOT names nothing.
async fn symbol_at(a: w::SymbolAtParams) -> Result<w::SymbolAt, Error> {
    let rel = Path::new(&a.file);
    if a.file.is_empty()
        || rel.is_absolute()
        || rel
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Err(Error {
            code: ErrorCode::InvalidParams,
            message: "a path relative to root, inside it".into(),
            path: Some("file".into()),
        });
    }
    let path = Path::new(a.root.as_str()).join(rel);
    let name = crate::clock::blocking(move || {
        let small = std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= SYMBOL_AT_MAX);
        let bytes = if small {
            std::fs::read(&path).ok()?
        } else {
            return None;
        };
        hrafn::chunk::symbol_at_line(&a.file, &String::from_utf8_lossy(&bytes), a.line)
    })
    .await
    .unwrap_or(None);
    Ok(w::SymbolAt { name })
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

/// P served by the search methods, or handed back (not one of theirs).
pub async fn serve(
    front: &Front,
    _caller: &Caller,
    p: Params,
) -> Result<Result<Value, Error>, Box<Params>> {
    let hub = &front.search;
    Ok(match p {
        Params::SearchQuery(q) => hub.query(front, &q).await.map(|a| json!(a)),
        Params::SearchStatus(r) => hub
            .status(front, Path::new(r.root.as_str()))
            .await
            .map(|s| json!(s)),
        Params::SearchIndex(i) => hub.index(front, i).await.map(|s| json!(s)),
        Params::SearchEmbedders(_) => hub.embedders(front).await.map(|e| json!(e)),
        Params::SearchEmbedRetry(_) => {
            hub.embed
                .retry
                .store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(json!(true))
        }
        Params::SearchModelDownload(d) => hub.model_download(front, d).await.map(|s| json!(s)),
        Params::SearchModelImport(i) => hub.model_import(front, i).await.map(|s| json!(s)),
        Params::SearchSymbolAt(a) => symbol_at(a).await.map(|s| json!(s)),
        Params::SearchSymbols(a) => hub.symbols(front, a).await.map(|s| json!(s)),
        Params::SearchOutline(a) => hub.outline(front, a).await.map(|o| json!(o)),
        Params::SearchWhy(a) => hub.why(front, a).await.map(|o| json!(o)),
        Params::SearchMap(a) => hub.map(front, a).await.map(|m| json!(m)),
        Params::SearchUsages(a) => hub.usages(front, a).await.map(|u| json!(u)),
        Params::SearchCommits(a) => hub.commits(front, a).await.map(|c| json!(c)),
        Params::SearchCommit(a) => hub.commit(front, a).await.map(|c| json!(c)),
        Params::SearchRecent(r) => hub.saved().map(|s| {
            json!(w::RecentAnswer {
                recent: s.recent(Path::new(r.root.as_str()), crate::clock::now()),
            })
        }),
        Params::SearchSavedList(r) => hub.saved().map(|s| {
            let (saved, problems) = s.list(Path::new(r.root.as_str()));
            json!(w::SavedList { saved, problems })
        }),
        Params::SearchSavedPut(p) => saved_name(&p.name).and_then(|()| {
            hub.saved()?
                .put(
                    Path::new(p.root.as_str()),
                    &p.name,
                    p.search,
                    p.pinned.unwrap_or(false),
                )
                .map(|()| json!(true))
                .map_err(internal)
        }),
        Params::SearchSavedDelete(p) => hub.saved().and_then(|s| {
            s.delete(Path::new(p.root.as_str()), &p.name)
                .map(|gone| json!(gone))
                .map_err(internal)
        }),
        Params::SearchSavedShare(p) => {
            let s = hub.saved();
            match s.map(|s| s.share(Path::new(p.root.as_str()), &p.name)) {
                Ok(Ok(path)) => runstav::types::AbsPath::new(path.to_string_lossy().into_owned())
                    .map(|path| json!(w::SavedShared { path }))
                    .map_err(internal),
                Ok(Err(e @ saved::ShareError::Io(_))) => Err(internal(e)),
                Ok(Err(e)) => Err(error(ErrorCode::InvalidParams, e.to_string(), Some("name"))),
                Err(e) => Err(e),
            }
        }
        Params::SearchScopeBases(r) => {
            let root = PathBuf::from(r.root.as_str());
            crate::clock::blocking(move || scope::bases(&root))
                .await
                .map_err(internal)
                .and_then(|b| {
                    b.map(|b| json!(b))
                        .map_err(|e| error(ErrorCode::InvalidParams, e.to_string(), Some("root")))
                })
        }
        Params::SearchExport(p) => hub.export(front, p).await.map(|a| json!(a)),
        Params::SearchImport(p) => hub.import(front, p).await.map(|a| json!(a)),
        Params::SearchTyping(_) => {
            hub.typing().await;
            Ok(json!({}))
        }
        Params::SearchList(_) => hub.list().await.map(|a| json!(a)),
        Params::SearchPause(p) => hub.manage(front, "pause", p).await.map(|a| json!(a)),
        Params::SearchExtraGpus(p) => hub.extra_gpus(front, p).await.map(|a| json!(a)),
        Params::SearchResume(p) => hub.manage(front, "resume", p).await.map(|a| json!(a)),
        Params::SearchStop(p) => hub.manage(front, "stop", p).await.map(|a| json!(a)),
        Params::SearchDelete(p) => hub.delete(front, p).await.map(|a| json!(a)),
        Params::SearchForgetPin(p) => hub.forget_pin(front, p).await.map(|a| json!(a)),
        Params::EmbedServeStart(p) => hub.serve_start(front, p).await.map(|a| json!(a)),
        Params::EmbedServeStop(_) => Ok(json!(hub.serve_stop().await)),
        Params::EmbedServeToken(_) => hub.serve_token().await.map(|a| json!(a)),
        other => return Err(Box::new(other)),
    })
}
