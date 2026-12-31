//! The hub's search methods and the projects they hold (`search/*`; docs/develop/runtime.md, "Hrafn").
//!
//! - **Projects.** [`Hub`] opens a project (its store, tier 1, tier 2) the first time a method names its root, keeps it
//!   until the hub stops, and runs its driver, which works when an event comes. The hub is told of each open and close
//!   (`methods/opens.rs`). The watcher is the host's (`notify`); without one a query diffs the blobs.
//! - **Rules.** What is indexed follows three layers (`hrafn::rules`): the built-in defaults, the repo's
//!   `.drgnx/search.toml` (read as data by tier 1 at every listing, not here; one that does not read is an error the
//!   listing reports, never the defaults) and `search.rules` in effect for the project (read at every question,
//!   `methods/of_project.rs`: another value opens the project again). `search/why` says which layer decided a file.
//! - **A query** refreshes tier 1 when the files changed, picks the model (`search::prefer`: a server that answers and
//!   covers 95 % of the chunks, else the built-in model), embeds the question with it and asks `hrafn::search`. With no
//!   model the answer is keyword, symbol and path results at once, and says why.
//! - **The embedders** of a project are the local engine (when the `embed` role names it and its download was
//!   consented and its install row says installed), the servers the gateway has, and the built-in model's worker (when
//!   `search.builtin` is on and its install row says installed). A change in that set opens the project again.
//! - **Installs** go through the one owner ([`super::install::Installs`]): a download and an import of a model each begin
//!   with its `Start` and end with `Done` or `Fail`; a second one while one runs joins it (`started: false`) or, for an
//!   import, is refused.

mod anchors;
mod can_answer;
mod commits;
mod denied;
mod embedder;
mod engine;
#[cfg(test)]
pub(crate) mod kit_tests;
mod left_out;
mod models;
mod of_project;
mod opens;
mod overlay;
#[cfg(test)]
mod port_tests;
#[cfg(test)]
mod reads_tests;
mod serve;
#[cfg(test)]
mod settings_tests;
mod slots;
#[cfg(test)]
mod slow_tests;
#[cfg(test)]
mod stop_tests;
mod transfer;
mod user;

use super::engine_owner::{Purpose, Reason};
use super::engine_pool::EnginePool;
use super::install::{Event, Refused};
use super::manage::{PauseWhy, RootState};
use super::meaning::{MEMORY_LIMIT, Meaning};
use super::project::{Project, ProjectError, ProjectSpec, Tier2, ViewOf, Wait, project_id};
use super::saved::Saved;
use super::worker::WorkerEmbedder;
use super::{DocEmbedder, Search, download, parts, power, prefer, reads, saved, scope};
use crate::clock;
use crate::embed::ProviderEmbedder;
use crate::host::{Host, ProjectMove, Reopen};
pub use denied::{agent_refusals, bypass_deny, deny_status, refusals, refuse_private};
use embedder::{device_of, text_of};
pub use embedder::{embedder_of, embedder_of_plan};
use hrafn::{Lag, Query, Scope};
use hrafn_embed::default_model;
use hrafn_embed::fingerprint::{Fingerprint, Identity};
use of_project::{NamesOut, OfProject};
use opens::reopen;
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
    /// `search.db`: the user's consents, the install rows and the server pins (`crate::search::kept`).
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
    /// Its opening in the hub's list of open projects ([`opens`]).
    epoch: u64,
    /// The settings that it was opened with: other ones open it again, so no answer is of rows that they keep out.
    said: OfProject,
    /// What its sources are (the models' fingerprints and the engine's wait): another set is a transition of the same
    /// project ([`Project::set_sources`]), never a reopen.
    sources: String,
    _watch: Arc<hrafn::ProjectWatch>,
    /// Keeps the entry of `Hub::watches` alive as long as the project is open.
    _watch_state: Arc<Mutex<hrafn::WatchState>>,
    /// The texts that are kept for its questions go with it.
    _texts: super::held::TextsOf,
}

/// `max_user_watches`: the user's inotify budget.
const MAX_USER_WATCHES: &str = "/proc/sys/fs/inotify/max_user_watches";

/// The open projects, one slot each: a project's open, close or delete holds its own slot, never the others'.
type Projects = Arc<slots::Slots<Open>>;

/// Hrafn's state in the hub: the built-in model's worker, the open projects, the model download.
pub struct Hub {
    host: OnceLock<Weak<dyn Host>>,
    /// This hub, for the tasks that outlive the call that started them.
    this: Weak<Hub>,
    dirs: OnceLock<Dirs>,
    search: OnceLock<Arc<Search>>,
    /// The Search view's recent and saved searches (`search/recent`, `search/saved/*`).
    saved: OnceLock<Arc<Saved>>,
    projects: Projects,
    /// Each open project's watch state, for `status.watch` (a closed project's entry dies with its watcher).
    watches: Mutex<Vec<(PathBuf, Weak<Mutex<hrafn::WatchState>>)>>,
    download: Downloads,
    /// Sent after each change of a download of the text model: `search/text-model` waits on it.
    moved: Arc<tokio::sync::watch::Sender<()>>,
    /// What ends the running download of a model, by model; only the model of the AI text can be stopped.
    stops: Mutex<HashMap<String, tokio::sync::oneshot::Sender<()>>>,
    /// A test's small model in the place of the model of the AI text.
    #[cfg(test)]
    stand: OnceLock<hrafn_embed::Pin>,
    /// Each server's probe in flight ([`Hub::probed`]): its answer when it comes (`Err` inside: why it did not answer).
    probes: Probes,
    /// The vector server (`embed/serve-start`), while it runs.
    serve: Mutex<Option<crate::embed_serve::Running>>,
    /// The owner of the one-shot tasks of search in the hub's stop tree (a recent search's file, the install rows): given
    /// at construction, so a search without a tree cannot be built.
    shots: clock::Shots,
    /// The task that follows the engine owner's snapshots was started ([`Hub::follow_engine`]).
    following: OnceLock<()>,
    /// The generation of the deny-list that the open projects follow, told by the one task that makes them follow it
    /// ([`Hub::follow_deny`]); none before that task started.
    following_deny: OnceLock<tokio::sync::watch::Receiver<u64>>,
    /// The vectors of the agents' overlay texts ([`super::meaning`]).
    meaning: Arc<Meaning>,
    /// The texts of the last answers that are not on disk ([`super::held`]).
    held: Arc<super::held::HeldTexts>,
    /// The task that drops the vectors of an overlay that ended was started ([`Hub::follow_overlays`]).
    following_overlays: OnceLock<()>,
    /// The hub's stop tree: the search's owners of turns start in it ([`Hub::configure`]).
    owners: saman::tree::Tree,
    /// How long a query of each project that opens waits for its checks ([`Project::set_gate_wait`]), when a test says it.
    #[cfg(test)]
    gate_wait: OnceLock<std::time::Duration>,
}

/// What [`Hub::project`] worked out before the project's turn, which its open needs.
struct OpenWith {
    id: String,
    real: PathBuf,
    /// The names that its settings are under ([`Host::settings_of`]).
    names: Vec<String>,
    sources_sig: String,
    tokens: Option<Arc<EnginePool>>,
    embedders: Vec<Arc<dyn DocEmbedder>>,
    remotes: Vec<crate::host::VectorsProvider>,
    /// The `embed` chain names the local engine.
    names_engine: bool,
    /// The user asks for the project's index ([`ProjectMove::Opens`](crate::host::ProjectMove::Opens)).
    by_name: bool,
    /// The user's deny-list since the look of who asks for the project.
    deny: norn::deny::After,
}

/// The servers of the gateway that can embed, in its order, or why it cannot say them.
type Servers = Result<Vec<Arc<ProviderEmbedder>>, Error>;

/// What the hub said of a question's root while its project was asked for, for the rest of the question.
struct Asked {
    servers: Servers,
    /// A sandboxed job wrote in the root ([`Host::is_touched`]).
    touched: bool,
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

/// How long a question waits for its project to open. An open has no bound (after an update the file of the index is brought
/// to the new form and checked whole, which reads all of it), and no event can end the wait of a caller that needs an answer.
/// Usual openings took 40 to 340 ms, the slowest on a loaded disk: with less than that, a question would be asked twice.
const OPEN_WAIT: Duration = Duration::from_secs(1);

/// The answer to a question about ROOT whose project did not open within [`OPEN_WAIT`]; WORK is what its turn does.
fn still_opens(root: &Path, work: &str) -> Error {
    internal(format!(
        "search: the index of {} is not ready: {work}. After an update the index is changed to the new form and checked, \
         which takes longer for a large project. It goes on in the background: ask again, and read the files meanwhile",
        root.display(),
    ))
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
        ProjectError::NoDenyList(why) => denied::no_list(&why),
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
            .map_or("base", crate::search::project::TreeState::as_str)
            .to_string(),
        at: of.fresh.at.clone(),
        base: of.fresh.base.clone(),
        lags: wire_lags(&of.fresh),
        unplaced: of.fresh.unplaced,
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
                docs: h.docs,
                source: None,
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
        left_out: Vec::new(),
        unmatched: Vec::new(),
    }
}

/// EX, the exact group, put into OUT: its hits, its epoch, and whether it is complete (never while OF's view lags: a
/// seeding worktree's base answered, a check that did not end, a pass that waits).
fn put_exact(
    out: &mut w::QueryAnswer,
    ex: hrafn::exact::ExactAnswer,
    of: &ViewOf,
    asides: &hrafn::aside::Asides,
) {
    out.epoch = ex.epoch;
    out.complete = ex.complete && of.fresh.exact();
    out.exact = ex
        .hits
        .into_iter()
        .map(|h| w::ExactHit {
            source: asides.get(&h.path).map(|a| overlay::wire_source(a.source)),
            path: h.path,
            line: h.line,
            start: h.range.start as u64,
            end: h.range.end as u64,
            text: h.text,
            col: h.col,
            cut: h.cut,
        })
        .collect();
    out.moved = ex.moved;
    out.lag_line.push_str(&slow_line(&ex.skipped));
}

/// The line of an answer that names the files whose structural search ran past one file's time: empty with none.
fn slow_line(skipped: &[(String, hrafn::exact::Skip)]) -> String {
    let mut slow = skipped
        .iter()
        .filter(|(_, why)| *why == hrafn::exact::Skip::Slow);
    let Some((first, _)) = slow.next() else {
        return String::new();
    };
    let more = match slow.count() {
        0 => String::new(),
        n => format!(" (+{n} more)"),
    };
    format!("not searched to the end, over one file's time: {first}{more}\n")
}

/// The answer of `search/why` with `held`: no rule was read, so it names the built-in default.
fn held_answer(held: Option<bool>) -> w::WhyAnswer {
    use w::{WhyLayer, WhyList, WhyVerdict};
    w::WhyAnswer {
        verdict: match held {
            Some(true) => WhyVerdict::Index,
            Some(false) => WhyVerdict::Ignored,
            None => WhyVerdict::Unknown,
        },
        layer: WhyLayer::Builtin,
        list: WhyList::Default,
        rule: (held == Some(false)).then(|| "the open index does not hold it".to_owned()),
        notice: None,
    }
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
        source: None,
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
        Some(w::Scope::Auto) => Scope::Auto,
        Some(w::Scope::Code) | None => Scope::Code,
    }
}

impl Hub {
    /// Hrafn's state in the hub whose one-shot tasks are owned by TREE (the hub's stop tree).
    pub fn new(tree: &saman::tree::Tree) -> Arc<Hub> {
        Arc::new_cyclic(|this| Hub {
            host: OnceLock::new(),
            this: this.clone(),
            dirs: OnceLock::new(),
            search: OnceLock::new(),
            saved: OnceLock::new(),
            projects: Arc::new(slots::Slots::new(tree)),
            watches: Mutex::default(),
            download: Downloads::default(),
            moved: Arc::default(),
            stops: Mutex::default(),
            #[cfg(test)]
            stand: OnceLock::new(),
            probes: Probes::default(),
            serve: Mutex::new(None),
            shots: clock::Shots::new(tree, "search:shots"),
            following: OnceLock::new(),
            following_deny: OnceLock::new(),
            meaning: Arc::new(Meaning::new(MEMORY_LIMIT)),
            held: Arc::new(super::held::HeldTexts::new(super::held::KEPT_LIMIT)),
            following_overlays: OnceLock::new(),
            owners: tree.clone(),
            #[cfg(test)]
            gate_wait: OnceLock::new(),
        })
    }

    /// The hub's side of the service, once it is in its `Arc`.
    pub fn bind(&self, host: Weak<dyn Host>) {
        annall::done(self.host.set(host), "methods");
        self.follow_engine();
        self.follow_deny();
    }

    /// The hub is stopping: every open project ends and its store is closed and awaited, so no code store's write is
    /// dropped at the exit.
    pub async fn close_projects(&self) {
        let caches = self.dirs.get().map(|d| &*d.caches);
        opens::end_search(&self.projects, self.host(), caches).await;
        self.projects.end();
        // the steps were the projects' tasks: what they made goes now
        self.meaning.retain(|_, _| false);
        // the projects were the engines' users: now the engine's processes, the reranker and the embed worker end
        if let Some(search) = self.search.get() {
            search.stop().await;
        }
    }

    /// The host the hub was bound to, while it lives.
    pub fn host(&self) -> Option<Arc<dyn Host>> {
        self.host.get()?.upgrade()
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
            let (mut rows, me) = (installs.changes(), self.this.clone());
            self.shots.spawn("search:installs-follow", async move {
                while rows.changed().await.is_ok() {
                    // with no host yet there is no entity embedder either: it reads its first chain when it starts
                    if let Some(host) = me.upgrade().and_then(|hub| hub.host()) {
                        host.chain_moved(false).await;
                    }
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
    pub fn kept(&self) -> Option<urdr::Handle> {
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
        if let Some(host) = self.host() {
            let on_battery = crate::search::engine_setup::builtin_gpu_on_battery(&*host.reads());
            worker.set_gpu_on_battery(reads::logged(on_battery)?);
        }
        Some(worker)
    }

    /// `search/extra-gpus`: the answer to that notice. It is stored in the settings (the global overrides, as the editor's
    /// own sets are), and the notice is taken away.
    async fn extra_gpus(
        &self,
        host: &dyn Host,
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
        let rows = answer_overrides(Vec::new(), answer, &gpu_set_key(&extra));
        host.put_settings(rows).await?;
        host.broadcast("notice", clear_notice());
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

    /// `search/symbol-at`. The name of a definition is text of its file, so a private file is refused.
    async fn symbol_at(&self, a: w::SymbolAtParams) -> Result<w::SymbolAt, Error> {
        let at = Path::new(a.root.as_str()).join(&a.file);
        refuse_private(&self.dirs()?.deny, at, "file").await?;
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

    /// The hub's deny-list as this process has it; none before the hub is set up.
    pub(crate) fn shared_deny(&self) -> Option<norn::deny::SharedDeny> {
        self.dirs.get().map(|d| d.deny.clone())
    }

    fn dirs(&self) -> Result<&Dirs, Error> {
        self.dirs
            .get()
            .ok_or_else(|| internal("search is not set up in this hub (no folders yet)"))
    }

    /// The servers that can embed, in the gateway's order, with the model each embeds with; none when the gateway cannot say.
    async fn servers(&self, host: &dyn Host) -> Vec<ProviderEmbedder> {
        Self::providers(host).await.embedders.unwrap_or_default()
    }

    /// What the gateway has now for the embed role and for the vectors.
    async fn providers(host: &dyn Host) -> crate::host::Providers {
        let roles = match reads::ROLES.get(&*host.reads()) {
            Ok(roles) => roles,
            Err(e) => {
                return crate::host::Providers {
                    embedders: Err(internal(e)),
                    vectors: Vec::new(),
                    vectors_stamp: Vec::new(),
                };
            }
        };
        let chain = hattr::providers::role_chain(&roles, &hattr::defaults().roles, "embed");
        host.providers(chain).await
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

    fn builtin_on(host: &dyn Host) -> Result<bool, Error> {
        reads::BUILTIN.get(&*host.reads()).map_err(internal)
    }

    /// The hub's spend store (none: this search is bound to no hub).
    fn spend(&self) -> Option<Arc<dyn bifrost::engine::Ledger>> {
        let host = self.host.get()?.clone();
        Some(Arc::new(crate::host::Spend(host)))
    }

    /// Tier 2's sources: the EMBEDDERS, then the `vectors` providers REMOTES (another machine's `embed serve`).
    fn sources_of(
        &self,
        embedders: Vec<Arc<dyn DocEmbedder>>,
        remotes: Vec<crate::host::VectorsProvider>,
    ) -> Vec<Arc<dyn super::sources::Source>> {
        let db = self.dirs().ok().map(|d| d.kept.clone());
        let docs = embedders.into_iter().map(|e| {
            Arc::new(super::sources::DocSource::new(e)) as Arc<dyn super::sources::Source>
        });
        let remote = remotes.into_iter().map(|v| {
            let crate::host::VectorsProvider {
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
                    ledger: self.spend(),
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

    /// The project of ROOT, opened if it is not (and opened again when its settings say something else).
    pub async fn project(&self, host: &dyn Host, root: &Path) -> Result<Arc<Project>, Error> {
        Ok(self.project_asked(host, root, false, None).await?.0)
    }

    /// [`Hub::project`], with what the hub said on the way that a question goes on with. All that needs only ROOT is asked at
    /// the same time: over a link that is one way there and back. BY_NAME: the user asks for the project's index, which also
    /// opens a project that ended the search. WAIT is how long the caller waits for the project's turn (none: to its end).
    async fn project_asked(
        &self,
        host: &dyn Host,
        root: &Path,
        by_name: bool,
        wait: Option<Duration>,
    ) -> Result<(Arc<Project>, Asked), denied::NotOpen> {
        let dirs = self.dirs()?;
        // `search.cache-cap` as it is now, for the caches' next sweep (a change applies at once); held to the end,
        // so a project opened below shares these caches
        let caches = dirs.caches.clone();
        caches.set_cap(reads::CACHE_CAP.get(&*host.reads()).map_err(internal)?);
        // the gateway has one question for all of it: its servers, and its `vectors` providers with their stamp
        let (looked, found, names, had, touched) = tokio::join!(
            parts::part("deny-list", self.looked()),
            parts::part("folder", project_id(host, root)),
            parts::part("settings", host.settings_of(root)),
            parts::part("providers", Self::providers(host)),
            parts::part("sandbox-record", host.is_touched(root)),
        );
        let deny = looked?.after();
        let (real, id) = found.map_err(|e| {
            error(
                ErrorCode::InvalidParams,
                format!("{}: {e}", root.display()),
                Some("root"),
            )
        })?;
        // a project whose settings cannot be read is an error the user sees (the Search view's state line), never a search
        // with the global ones; nothing is opened, the next call asks again
        let names = names.map_err(|e| internal(format!("search: {e}")))?;
        let mut embedders: Vec<Arc<dyn DocEmbedder>> = Vec::new();
        // what each embedder proves now: the project is another one when a fingerprint changes (a server swapped for
        // another model), and a server that does not answer has none
        let mut fingerprints: Vec<String> = Vec::new();
        // the local engine first, when the role names it and it may run (it knows its fingerprint without a start)
        // and its tokenizer, which Hrafn fits the chunks to (none without the engine)
        let mut tokens: Option<Arc<EnginePool>> = None;
        // the chain names the engine, and the access it has now (its kind and cause, typed, are part of the sources'
        // sig); why it is no source is read by the project from the owner's view, never kept here
        let mut names_engine = false;
        let mut engine_sig = String::new();
        if let Some((_, access)) = self.engine_access(host, Purpose::Bulk).await {
            names_engine = true;
            engine_sig = access.sig();
            if let Some(e) = access.pool() {
                fingerprints.push(e.identity().fp.hex());
                tokens = Some(e.clone());
                embedders.push(e.clone());
            }
        }
        let servers: Servers = had
            .embedders
            .map(|servers| servers.into_iter().map(Arc::new).collect());
        for (i, s) in servers.iter().flatten().enumerate() {
            fingerprints.push(
                self.probed(s)
                    .await
                    .map_or_else(|| format!("down:{i}"), |id| id.fp.hex()),
            );
            embedders.push(s.clone());
        }
        if Self::builtin_on(host)?
            && let Some(b) = self.builtin().await
        {
            fingerprints
                .push(DocEmbedder::identity(b.as_ref()).map_or_else(String::new, |id| id.fp.hex()));
            embedders.push(b);
        }
        // the `vectors` providers (another machine's `embed serve`): lookup sources, embedders when trusted (MP-18)
        fingerprints.extend(had.vectors_stamp);
        let remotes = had.vectors;
        // other sources are the same project's: one transition, tier 2 kept
        let sources_sig = format!("{}|{engine_sig}", fingerprints.join(","));
        // this project's own turn, for its whole open: no other project waits for it
        let slot = self.projects.slot(&id);
        let Some(bound) = self.host() else {
            return Err(internal("search: the hub is not bound to its host").into());
        };
        // the job owns its hub
        let Some(me) = self.this.upgrade() else {
            return Err(internal("search: the hub has ended").into());
        };
        let (me, given) = (
            me,
            OpenWith {
                id,
                real,
                names,
                sources_sig,
                tokens,
                embedders,
                remotes,
                names_engine,
                by_name,
                deny,
            },
        );
        let held = slot.clone();
        let before = slot.peek(|o| o.epoch);
        let turn = slot.turn(move |mut open| async move {
            let opened = me.open_project(&bound, given, &held, &mut open).await;
            (open, opened)
        });
        let project = match wait {
            // the turn goes on without its caller
            Some(wait) => clock::timeout(wait, turn)
                .await
                .map_err(|_| still_opens(root, &slot.work()))?,
            None => turn.await,
        }
        .map_err(|e| internal(format!("search: the project's turn: {e}")))??;
        // an opening takes long enough for a sandboxed job to begin its work in ROOT meanwhile
        let waited = before.is_none() || before != slot.peek(|o| o.epoch);
        let touched = if waited {
            host.is_touched(root).await
        } else {
            touched
        };
        Ok((project, Asked { servers, touched }))
    }

    /// The part of [`Hub::project`] that is one turn of the project's SLOT: OPEN is the state the slot kept (none: not
    /// open), and what it holds after is what the slot keeps.
    async fn open_project(
        &self,
        bound: &Arc<dyn Host>,
        given: OpenWith,
        slot: &slots::Slot<Open>,
        open: &mut Option<Open>,
    ) -> Result<Arc<Project>, denied::NotOpen> {
        let host = &**bound;
        let OpenWith {
            id,
            real,
            names,
            sources_sig,
            tokens,
            embedders,
            remotes,
            names_engine,
            by_name,
            deny,
        } = given;
        let dirs = self.dirs()?;
        // read in the turn, so a question that waited for its turn never opens the project under older settings again
        let said = OfProject::read(&*host.reads(), &names, &real).await?;
        // `search.battery-engine` as it is now: a change counts from the next pass of tier 2
        let battery_engine = reads::BATTERY_ENGINE
            .get(&*host.reads())
            .map_err(internal)?;
        // `search.history-vectors` of the project as it is now: a change counts with no reopen
        let history_vectors = reads::HISTORY_VECTORS
            .strict_for(&*host.reads(), &names)
            .map_err(internal)?;
        let deny = deny.search()?;
        let stays = match open.as_ref() {
            Some(o) => o.said == said && !denied::touched(o, &deny).await,
            None => false,
        };
        if let Some(o) = open.as_mut()
            && stays
        {
            o.project.follow_list(deny);
            o.project.set_battery_engine(battery_engine);
            o.project.set_history_vectors(history_vectors);
            o.project.set_token_count(tokens);
            if o.sources != sources_sig {
                o.project
                    .set_sources(self.sources_of(embedders, remotes), names_engine);
                o.sources = sources_sig;
            }
            return Ok(o.project.clone());
        }
        slot.doing("the project opens");
        let begun = clock::now();
        // another base, other rules, or a list that names other files of it: the old project ends (its work joined, its store
        // closed and awaited) before the new one opens the file and takes out what is kept out now
        if let Some(old) = open.take() {
            let why = if old.said.base != said.base {
                Reopen::BaseMoved
            } else if old.said.config != said.config {
                Reopen::SettingsMoved
            } else {
                Reopen::DenyListMoved
            };
            opens::end(Some(host), old, Some(why)).await;
        }
        let opening = opens::Opening::of(bound.clone(), &id, &real, by_name).await?;
        let opened = Project::open(ProjectSpec {
            root: real.clone(),
            state: paths::state_dir(&dirs.env),
            caches: dirs.caches.clone(),
            deny: dirs.deny.clone(),
            parsers: dirs.parsers.clone(),
            door: bound.clone(),
            config: said.config.clone(),
            // its sources come with the transition below, as every change of them does
            embedders: Vec::new(),
            power_root: power::root(),
            base: said.base.clone(),
            #[cfg(feature = "test-hooks")]
            test_permits: None,
            #[cfg(feature = "test-hooks")]
            test_pressure: None,
        })
        .await;
        let project = match opened {
            Ok(project) => Arc::new(project),
            Err(e) => {
                opening.failed(&e);
                return Err(match e {
                    ProjectError::NoDenyList(why) => why.into(),
                    other => project_error(other).into(),
                });
            }
        };
        #[cfg(test)]
        if let Some(wait) = self.gate_wait.get() {
            project.set_gate_wait(*wait);
        }
        // the index's snapshots are changes on the hub's bus from now on
        if let Err(e) = project.publish_to(host.bus().clone()).await {
            tracing::warn!(
                "search: {} is not published on the bus: {e}",
                real.display()
            );
        }
        project.set_token_count(tokens);
        project.set_history_vectors(history_vectors);
        // tier 2's state follows the engine owner's snapshots from now on
        if let Some(search) = self.search.get() {
            project.set_engine_view(search.engine_owner().view());
            let (moved, watched) = search.host_view();
            project.watch_host(moved, watched);
        }
        project.set_sources(self.sources_of(embedders, remotes), names_engine);
        let common = real.join(".git");
        let watch = Arc::new(hrafn::ProjectWatch::new(move || {
            hrafn::HostWatch::new(&common).map(|w| Arc::new(w) as Arc<dyn hrafn::Watch>)
        }));
        // the base checkout's events arm tier 1: it is the watcher's main tree
        let state = hrafn::Watch::shared_state(&*watch);
        let (w2, p2, s2) = (watch.clone(), project.clone(), state.clone());
        // reads the git files: on the blocking pool, not on a runtime worker
        crate::clock::blocking(move |b| {
            if let Err(e) = w2.add_tree(b, p2.main_tree(b)) {
                let mut s = saman::lock(&s2);
                if s.error.is_none() {
                    tracing::warn!("search: no file watch for {}: {e}", p2.root().display());
                    s.error = Some(e.to_string());
                }
            }
            // after the error is written: the project reads from it whether its main checkout is watched
            if w2.is_up() {
                p2.watch(b, w2.clone());
            }
        })
        .await
        .map_err(internal)?;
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
        project.start_driver();
        // after `publish_to`: the check wakes on the index's snapshots
        if let Some(bound) = self.host.get() {
            project.own_task(crate::clock::spawn(
                "search:anchors",
                anchors::follow(bound.clone(), host.bus().clone(), Arc::downgrade(&project)),
            ));
        }
        *open = Some(Open {
            project: project.clone(),
            // told in the turn: who follows the list and asks for this opening gets it after the turn
            epoch: opening.opened().await,
            said,
            sources: sources_sig,
            _watch: watch,
            _watch_state: state,
            _texts: self.held.texts_of(project.id()),
        });
        // the longest turn of the slot: every other call on this project waited for it
        tracing::info!(
            "search: {} opened in {} ms",
            project.root().display(),
            clock::now().saturating_duration_since(begun).as_millis()
        );
        Ok(project)
    }

    async fn builtin_reason(&self, host: &dyn Host) -> String {
        match Self::builtin_on(host) {
            Ok(true) => {}
            Ok(false) => return "the built-in model is off (search.builtin)".into(),
            Err(e) => return e.message,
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
    pub async fn query(
        &self,
        host: &dyn Host,
        q: &w::QueryParams,
    ) -> Result<w::QueryAnswer, Error> {
        let kind = format!("query {:?}", q.mode.unwrap_or_default());
        let asked = self.told(|| self.query_once(host, q));
        parts::question(&kind, asked).await
    }

    async fn query_once(
        &self,
        host: &dyn Host,
        q: &w::QueryParams,
    ) -> Result<w::QueryAnswer, Error> {
        let mode = q.mode.unwrap_or_default();
        let narrow = Arc::new(narrow_of(q).await?);
        let (p, mut of, asked) = self
            .view_asked(host, Path::new(q.root.as_str()), q.base == Some(true))
            .await?;
        let Asked { servers, touched } = asked;
        let ignored = q.include_ignored == Some(true);
        let asides = self
            .asides_for(host, &p, &mut of, q.session.as_deref(), ignored)
            .await?;
        if matches!(
            mode,
            w::QueryMode::Text | w::QueryMode::Regex | w::QueryMode::Pattern
        ) {
            let exact = self.exact_group(touched, &p, &of, q, mode, &narrow);
            let mut ex = parts::part("exact", exact).await?;
            self.overlay_exact(&asides, q, mode, &narrow, &mut ex)
                .await?;
            let lag = parts::part("lag", p.rows_lag(of.view))
                .await
                .map_err(project_error)?;
            let a = hrafn::Answer {
                hits: Vec::new(),
                lag,
                model: None,
                // a text, regex or pattern question never asks for vectors: nothing is missing, and no vectors line
                notices: vec![hrafn::VectorsWhy::NotAsked],
            };
            let mut out = wire_answer(&a, wire_view(&of, &a));
            put_exact(&mut out, ex, &of, &asides);
            self.say_left_out((&p, &of, touched), q, (&asides, &narrow), &mut out)
                .await;
            return Ok(out);
        }
        let (mut out, unranked) = self
            .ranked(host, servers, q, &p, &of, (&asides, &narrow))
            .await?;
        // the two groups of `auto` are not yet cut together
        let shown = q.k.unwrap_or(10).clamp(1, 100) as usize;
        out.hits = hrafn::query::mix(out.hits, shown, |h| h.docs);
        // the stored chunks of an aside's path are in no list: a hit of one is of its overlay text
        for h in &mut out.hits {
            h.source = asides.get(&h.path).map(|a| overlay::wire_source(a.source));
        }
        if mode == w::QueryMode::Meaning {
            out.epoch = p.store().epoch().await.map_err(internal)?;
        } else {
            let exact = self.exact_group(touched, &p, &of, q, mode, &narrow);
            let mut ex = parts::part("exact", exact).await?;
            self.overlay_exact(&asides, q, mode, &narrow, &mut ex)
                .await?;
            put_exact(&mut out, ex, &of, &asides);
        }
        self.say_left_out((&p, &of, touched), q, (&asides, &narrow), &mut out)
            .await;
        out.lag_line.push_str(&overlay::lag_line(&unranked));
        Ok(out)
    }

    /// Q's exact group in MODE over the snapshot of OF's view, read under OF's root: the text as it is (`auto`,
    /// `text`), as a whole word (`name`), a regular expression (`regex`, across lines when it has a `\n`) or a
    /// structural pattern in `lang` (`pattern`). The wire's caller is an agent's admission: a secret-looking name is
    /// never answered, `include_ignored` or not (`hrafn::files::visible_name`). TOUCHED: a sandboxed job wrote in Q's root.
    async fn exact_group(
        &self,
        touched: bool,
        p: &Arc<Project>,
        of: &ViewOf,
        q: &w::QueryParams,
        mode: w::QueryMode,
        cut: &Arc<hrafn::files::PathGlobs>,
    ) -> Result<hrafn::exact::ExactAnswer, Error> {
        use hrafn::exact::ExactError;
        let text = q.text.as_str().to_string();
        let eq = overlay::exact_query(q, mode, cut);
        let pattern = if mode == w::QueryMode::Pattern {
            let name = q.lang.as_deref().unwrap_or("");
            let set = self.parsers().current();
            let lang = set.kinds().lang(name);
            if lang == hrafn::Lang::TEXT {
                return Err(error(
                    ErrorCode::InvalidParams,
                    format!("a pattern names its language (rust, python, …); not {name:?}"),
                    Some("lang"),
                ));
            }
            Some(
                crate::clock::blocking(move |b| {
                    hrafn::structural::Pattern::new_isolated(b, &set, lang, &text, None)
                })
                .await
                .map_err(internal)?
                .map_err(|e| error(ErrorCode::InvalidParams, e, Some("text")))?,
            )
        } else {
            None
        };
        // plain git never runs where a sandboxed agent worked: such a tree gets the gix door
        let touched = touched && of.worktree.is_some();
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
            let allow = &*project.allow_under(&root);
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

    /// The ranked hits of Q over OF's view of P (names, keywords, paths and vectors fused), with ASIDES (the texts of
    /// SESSION that are not on disk) in place of the stored chunks of their paths, and the paths of those that no vector
    /// ranked. Only the files that NARROW keeps are ranked.
    async fn ranked(
        &self,
        host: &dyn Host,
        servers: Servers,
        q: &w::QueryParams,
        p: &Arc<Project>,
        of: &ViewOf,
        (asides, narrow): (&hrafn::aside::Asides, &Arc<hrafn::files::PathGlobs>),
    ) -> Result<(w::QueryAnswer, Vec<String>), Error> {
        let session = q.session.as_deref();
        let (text, scope, k) = (q.text.as_str(), scope_of(q.scope), q.k.unwrap_or(10));
        let builtin = if Self::builtin_on(host)? {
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
        let engine_access = self.engine_access(host, Purpose::Question).await;
        let engine_why: Option<Reason> = engine_access.as_ref().and_then(|(_, a)| a.reason());
        let engine_pool: Option<Arc<EnginePool>> =
            engine_access.as_ref().and_then(|(_, a)| a.pool().cloned());
        if let Some(e) = engine_pool.clone() {
            let id = e.identity();
            let lag = parts::part("lag", p.lag(Some(&id)))
                .await
                .map_err(project_error)?;
            ids.insert(id.fp, id.clone());
            let up = if covers(&lag) || builtin_id.is_none() {
                let asked = e.embed_query(text, Some(scope.instruction()));
                match parts::part("engine", asked).await {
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
        // a gateway that cannot say its servers (it is not listening) is in the answer, never read as "no server is set up"
        let servers = servers.unwrap_or_else(|e| {
            notices.push(hrafn::VectorsWhy::EmbedDown {
                part: hrafn::Part::Gateway,
                error: e.message,
            });
            Vec::new()
        });
        for s in servers {
            // a server states its model now (a probe of the last few seconds counts): another model under the same
            // URL is another fingerprint, with its own vectors
            let id = match parts::part("server-model", self.probed_why(&s)).await {
                Ok(id) => id,
                Err(why) => {
                    notices.push(hrafn::VectorsWhy::EmbedDown {
                        part: hrafn::Part::Named(s.provider().to_string()),
                        error: why.to_string(),
                    });
                    continue;
                }
            };
            let lag = parts::part("lag", p.lag(Some(&id)))
                .await
                .map_err(project_error)?;
            ids.insert(id.fp, id.clone());
            // only a server that could win is asked: one that covers enough, or the only way to vectors
            let up = if covers(&lag) || builtin_id.is_none() {
                let asked = s.embed_query(text, Some(scope.instruction()));
                match parts::part("server", asked).await {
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
                let builtin_why = self.builtin_reason(host).await;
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
            let within = reads::FRESH_MS
                .get(&*host.reads())
                .map_err(internal)?
                .map_or(super::project::FRESH_MS, Duration::from_millis);
            if !within.is_zero() {
                let fresh = parts::part("newer-vectors", p.embed_dirty(cache, within))
                    .await
                    .map_err(project_error)?;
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
        let reranker = if reads::RERANK.get(&*host.reads()).map_err(internal)? {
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
        let mut plan = self
            .overlay_ranking(
                host,
                p,
                of,
                (asides, session),
                engine_pool.as_ref(),
                qvec.as_ref().map(|(c, _)| c.as_ref()),
            )
            .await?;
        plan.extra.paths = (!narrow.is_empty()).then(|| Arc::clone(narrow));
        let (pr, at) = (p.clone(), of.root.clone());
        let now = hrafn::now_with(move |b, rel| pr.read_now_in(b, &at, rel));
        // the candidates it ranks are this project's text
        let reranker = reranker.as_deref().map(|r| r.gated(p.gate()));
        let lists = hrafn::rerank::search_reranked_with(
            p.store(),
            &q,
            of.view,
            qvec.as_ref().map(|(c, v)| (c.as_ref(), v.as_slice())),
            &now,
            Arc::new(plan.extra),
            reranker.as_ref().map(|r| r as &dyn hrafn::rerank::Reranker),
        );
        let mut a = parts::part("lists", lists).await.map_err(internal)?;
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
                    Some(hrafn::NoModelWhy::Builtin(self.builtin_reason(host).await))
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
        Ok((out, plan.unranked))
    }

    /// ROOT's project, with tier 1 current, and the view its questions answer from: the base when BASE, else the
    /// worktree's own (H16).
    async fn view_of(
        &self,
        host: &dyn Host,
        root: &Path,
        base: bool,
    ) -> Result<(Arc<Project>, ViewOf), Error> {
        let (p, of, _) = self.view_asked(host, root, base).await?;
        Ok((p, of))
    }

    /// [`Hub::view_of`], with what the hub said on the way ([`Hub::project_asked`]).
    async fn view_asked(
        &self,
        host: &dyn Host,
        root: &Path,
        base: bool,
    ) -> Result<(Arc<Project>, ViewOf, Asked), Error> {
        let asked = self.project_asked(host, root, false, Some(OPEN_WAIT));
        let (p, asked) = parts::part("project", asked).await?;
        // the gate of the base and of the tree runs inside: the view is exact, or says what lags
        let of = if base {
            parts::part("view", p.base_view())
                .await
                .map_err(project_error)?
        } else {
            // plain git never runs where a sandboxed agent worked: such a tree gets the gix door
            parts::part("view", p.view_for(root, asked.touched))
                .await
                .map_err(project_error)?
        };
        Ok((p, of, asked))
    }

    /// How current a structural answer from OF is, once LIVE closed what it could: the owed files LIVE read are no lag
    /// (their answer is of their bytes now); the ones it did not read are the `owed` lag (their rows are out of the answer).
    /// LANG is the language of an answer about one file: no other language's grammar is its lag.
    async fn fresh(
        &self,
        p: &Project,
        of: &ViewOf,
        live: &hrafn::live::Live,
        lang: Option<&str>,
    ) -> Result<w::Fresh, Error> {
        let lag = p.rows_lag(of.view).await.map_err(project_error)?;
        let mut view_fresh = of.fresh.clone();
        view_fresh.lags.retain(|l| l.why != hrafn::LagWhy::Owed);
        // a hub whose grammars are not built has no definitions from those languages: the answer says so, never `exact`
        let set = self.parsers().current();
        if hrafn::Lagging::no_grammar(&set).is_some() {
            let langs = match lang {
                Some(lang) => [lang.to_owned()].into(),
                // only the languages that the view has files of: a grammar that no file needs is no lag
                None => {
                    hrafn::held::held(p.store(), of.view, Vec::new())
                        .await
                        .map_err(internal)?
                        .langs
                }
            };
            view_fresh
                .lags
                .extend(hrafn::Lagging::no_grammar_for(&set, &langs));
        }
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
                    .map_or("base", crate::search::project::TreeState::as_str)
                    .to_string(),
                at: of.fresh.at.clone(),
                base: of.fresh.base.clone(),
                lags: wire_lags(&view_fresh),
                unplaced: of.fresh.unplaced,
            },
            overlay_files: u32::try_from(
                live.files
                    .iter()
                    .filter(|f| f.source == Some(hrafn::aside::Source::Overlay))
                    .count()
                    + live.removed.len(),
            )
            .unwrap_or(u32::MAX),
        })
    }

    /// The definitions that A asks for, for a caller in the hub that goes on with them (`search/read` of a symbol).
    pub(crate) async fn definitions(
        &self,
        host: &dyn Host,
        a: w::SymbolsParams,
    ) -> Result<w::SymbolsAnswer, Error> {
        self.steady(|| self.symbols(host, a.clone())).await
    }

    /// `search/symbols`: NAME, or each of NAMES on its own (Task 29: one call for several names, `exact` by default).
    async fn symbols(
        &self,
        host: &dyn Host,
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
        let (p, mut of) = self
            .view_of(host, Path::new(a.root.as_str()), a.base == Some(true))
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
            glob: a.path.clone(),
            scope: a.scope.map_or(Scope::All, |s| scope_of(Some(s))),
            k: a.k.unwrap_or(20) as usize,
        };
        let live = self
            .live_for(host, &p, &mut of, a.session.as_deref())
            .await?;
        let mut groups = Vec::new();
        for name in asked {
            f.name = name.clone();
            let found = hrafn::symbols::find_in(p.store(), of.view, &f, &live)
                .await
                .map_err(symbols_error)?;
            groups.push(w::SymbolsOfName {
                name,
                matched: matched(found.matched),
                symbols: found
                    .hits
                    .into_iter()
                    .map(|h| overlay::sourced(wire_hit(h), &live))
                    .collect(),
            });
        }
        let fresh = self.fresh(&p, &of, &live, None).await?;
        let (asked_path, found) = (
            a.path.as_slice(),
            groups.iter().any(|g| !g.symbols.is_empty()),
        );
        let unmatched = left_out::of_names(&p, &of, (asked_path, "path"), &live, found).await?;
        if one {
            let g = groups.pop().expect("one name");
            return Ok(w::SymbolsAnswer {
                matched: g.matched,
                symbols: g.symbols,
                by_name: None,
                fresh,
                notice: None,
                unmatched,
            });
        }
        Ok(w::SymbolsAnswer {
            matched: matched(mode),
            symbols: groups.iter().flat_map(|g| g.symbols.clone()).collect(),
            by_name: Some(groups),
            fresh,
            notice: None,
            unmatched,
        })
    }

    /// `search/outline`.
    async fn outline(
        &self,
        host: &dyn Host,
        a: w::OutlineParams,
    ) -> Result<w::OutlineAnswer, Error> {
        check_rel(&a.path, "path")?;
        let (p, mut of) = self
            .view_of(host, Path::new(a.root.as_str()), a.base == Some(true))
            .await?;
        let live = self
            .live_for(host, &p, &mut of, a.session.as_deref())
            .await?;
        let o = hrafn::symbols::outline_in(p.store(), of.view, &a.path, &live)
            .await
            .map_err(symbols_error)?;
        let fresh = self.fresh(&p, &of, &live, Some(&o.lang)).await?;
        let docs = a.docs != Some(false);
        Ok(w::OutlineAnswer {
            source: overlay::source_of(&live, &o.path),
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
            fresh,
            notice: None,
        })
    }

    /// `search/why`: the layer and rule that decide whether PATH is indexed, from the project's base checkout, its
    /// `.drgnx/search.toml` as it is now and the project's user layer. Asks nothing of the index.
    async fn why(&self, host: &dyn Host, a: w::WhyParams) -> Result<w::WhyAnswer, Error> {
        check_rel(&a.path, "path")?;
        if a.held == Some(true) {
            let held = self
                .holds(host, Path::new(a.root.as_str()), &a.path)
                .await?;
            return Ok(held_answer(held));
        }
        let (main, said) = OfProject::at(host, Path::new(a.root.as_str())).await?;
        let (base, config) = (said.base.unwrap_or(main), said.config);
        let (root, path, deny) = (base.clone(), a.path.clone(), self.deny().await?);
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
    async fn map(&self, host: &dyn Host, a: w::MapParams) -> Result<w::MapAnswer, Error> {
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
            .view_of(host, Path::new(a.root.as_str()), a.base == Some(true))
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
            fresh: self
                .fresh(&p, &of, &hrafn::live::Live::default(), None)
                .await?,
            notice: None,
        })
    }

    /// `search/usages`.
    async fn usages(&self, host: &dyn Host, a: w::UsagesParams) -> Result<w::UsagesAnswer, Error> {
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
        let (p, mut of) = self
            .view_of(host, Path::new(a.root.as_str()), a.base == Some(true))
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
        let globs = left_out::path_globs(a.include.as_deref(), a.exclude.as_deref())?;
        // a glob cuts the list after it is read: the places are read in full (the most the index answers), then paged
        let read = if globs.is_empty() {
            from + page + 1
        } else {
            USAGES_READ_ALL
        };
        let asides = self
            .asides_for(host, &p, &mut of, a.session.as_deref(), false)
            .await?;
        let live = p
            .live_of_asides(&of, Some(&asides))
            .await
            .map_err(project_error)?;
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
                defined: u
                    .defined
                    .into_iter()
                    .map(|h| overlay::sourced(wire_hit(h), &live))
                    .collect(),
                usages: u
                    .usages
                    .into_iter()
                    .map(|x| w::Usage {
                        source: overlay::source_of(&live, &x.path),
                        path: x.path,
                        line: x.line,
                        lines: x.lines,
                        text: Vec::new(),
                        n: x.n,
                        enclosing: x.enclosing,
                        rank: x.rank,
                    })
                    .collect(),
            });
        }
        let mut all: Vec<(&str, &mut w::Usage)> = groups
            .iter_mut()
            .flat_map(|g| {
                let w::UsagesOfName { name, usages, .. } = g;
                usages.iter_mut().map(|u| (name.as_str(), u))
            })
            .collect();
        overlay::line_texts(&p, &of, asides, &mut all).await?;
        let fresh = self.fresh(&p, &of, &live, None).await?;
        let include = a.include.as_deref().unwrap_or_default();
        // `include` keeps usages, not definitions: a definition elsewhere says nothing of the files that it names, and
        // "no usages" of a path with no file would read as a proof
        let found = groups.iter().any(|g| !g.usages.is_empty());
        let unmatched = left_out::of_names(&p, &of, (include, "include"), &live, found).await?;
        if one {
            let g = groups.pop().expect("one name");
            return Ok(w::UsagesAnswer {
                defined: g.defined,
                usages: g.usages,
                by_name: None,
                fresh,
                next,
                notice: None,
                unmatched,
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
            unmatched,
        })
    }

    pub(crate) async fn status(
        &self,
        host: &dyn Host,
        root: &Path,
    ) -> Result<w::StatusAnswer, Error> {
        let p = self.project(host, root).await?;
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
        for s in self.servers(host).await {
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
        // a history that cannot be read is said in its own part: the rest of the status does not depend on it
        let history = match p.history_status_if_any().await {
            Ok(found) => found.map(|h| w::HistoryVectors {
                on: h.on,
                done: h.needed.saturating_sub(h.missing + h.refused),
                needed: h.needed,
                refused: h.refused,
                error: None,
            }),
            Err(e) => Some(w::HistoryVectors {
                on: p.history_vectors(),
                done: 0,
                needed: 0,
                refused: 0,
                error: Some(e.to_string()),
            }),
        };
        Ok(w::StatusAnswer {
            history,
            id: p.id().to_owned(),
            files: per_class.iter().map(|c| c.files).sum(),
            chunks: per_class.iter().map(|c| c.chunks).sum(),
            per_class,
            coverage_errors,
            lag: wire_lag(&lag),
            failed_pass: p.failed_pass().await.map_err(project_error)?,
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

    async fn index(&self, host: &dyn Host, i: w::IndexParams) -> Result<w::Started, Error> {
        let root = Path::new(i.root.as_str());
        let (p, _) = self.project_asked(host, root, true, None).await?;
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
    pub(crate) async fn list(&self, counts: bool) -> Result<w::ListAnswer, Error> {
        let dirs = self.dirs()?;
        let state = paths::state_dir(&dirs.env);
        let ids = dirs.caches.stores_async().await.map_err(internal)?;
        let mut roots = Vec::new();
        for id in ids {
            if let Some(r) = self.root_info(&state, &id, self.opened(&id), counts).await {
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
        counts: bool,
    ) -> Option<w::RootInfo> {
        let path = hrafn::CodeStore::path_of(state, id);
        let mut bytes = 0u64;
        for f in super::manage::store_files(state, id)
            .into_iter()
            .filter(|_| counts)
        {
            bytes += eitri::fs::metadata_async(f).await.map_or(0, |m| m.len());
        }
        let p2 = path.clone();
        let (root, user, files, chunks) = crate::clock::blocking(move |_b| {
            let c = urdr::open_probe(&p2).ok()?;
            let root = urdr::meta(&c, super::project::META_BASE_ROOT).ok()??;
            let user = urdr::meta(&c, super::manage::META_STATE).ok().flatten();
            let counts = match counts {
                true => hrafn::class_counts(&c).unwrap_or_default(),
                false => Vec::new(),
            };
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

    /// `search/delete`: the root's project closed, then its store, packs and unshared vectors removed.
    async fn delete(&self, host: &dyn Host, p: w::DeleteParams) -> Result<w::DeleteAnswer, Error> {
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
        let (real, id) = project_id(host, &given).await.map_err(|e| {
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
            .delete_index(&id, &real, true, "the user's search/delete")
            .await?;
        Ok(w::DeleteAnswer {
            root: real.to_string_lossy().into_owned(),
            bytes: gone.bytes,
            vectors: gone.vectors,
            packs: gone.packs,
        })
    }

    /// The index ID of the project REAL deleted, with its PACKS or without them; the log says it with REASON.
    async fn delete_index(
        &self,
        id: &str,
        real: &Path,
        packs: bool,
        reason: &str,
    ) -> Result<super::manage::Deleted, Error> {
        // closed first: its tier 2 ends with it
        let slot = self.projects.slot(id);
        let caches = self.dirs()?.caches.clone();
        let (at, named) = (real.to_path_buf(), id.to_owned());
        let Some(bound) = self.host() else {
            return Err(internal("search: the hub is not bound to its host"));
        };
        // the project's own turn: its close, its files' removal and nothing else of it run between
        let held = slot.clone();
        let gone = slot
            .turn(move |open| async move {
                held.doing("the index is deleted");
                // the user asked for it; for a list that refuses the root of a closed project the hub's own reason stays
                let waits = if open.is_some() || packs {
                    opens::say(&*bound, &named, ProjectMove::Deletes).await
                } else {
                    None
                };
                let base = match open {
                    Some(o) => {
                        let base = o.project.base_root().to_path_buf();
                        let stopped = o.project.stop().await;
                        // its store closed and awaited before the files go
                        opens::end(Some(&*bound), o, None).await;
                        if let Err(e) = stopped {
                            return (None, Err(project_error(e)));
                        }
                        base
                    }
                    None => {
                        // it waited to be opened again (the deny-list has a problem): there is nothing to close
                        if let Some(epoch) = waits {
                            opens::say(&*bound, &named, ProjectMove::Closed { epoch }).await;
                        }
                        at
                    }
                };
                let base = packs.then_some(base.as_path());
                let gone = super::manage::delete_root(&caches, &named, base)
                    .await
                    .map_err(internal);
                (None, gone)
            })
            .await
            .map_err(|e| internal(format!("search: the project's turn: {e}")))??;
        tracing::info!(root = %real.display(), reason, bytes = gone.bytes, vectors = gone.vectors, "search: an index deleted");
        Ok(gone)
    }

    /// `search/packs-reload`: the lock, the installed packs and the grammar libraries read again, and the hub's parser set
    /// replaced by what they name now (the only way a running hub takes new packs: nothing watches them). Whether the
    /// set parses differently: each store's language stamp then differs, so its next pass parses its files again. The hub's
    /// own parsers are loaded again before the answer too.
    async fn packs_reload(&self, host: &dyn Host) -> Result<bool, Error> {
        let dirs = self.dirs()?;
        let env = dirs.env.clone();
        let reads = host.reads();
        let next = crate::clock::blocking(move |b| crate::parse_worker::load(b, &env, Some(reads)))
            .await
            .map_err(internal)?;
        let replaced = dirs.parsers.replace(next);
        tracing::info!(
            before = %replaced.before,
            after = %replaced.after,
            "search: the parser set was reloaded"
        );
        host.packs_loaded().await?;
        Ok(replaced.moved())
    }

    /// `search/forget-pin`: the provider's pinned certificate forgotten (the next answer pins anew).
    async fn forget_pin(&self, _front: &dyn Host, p: w::ForgetPinParams) -> Result<bool, Error> {
        let db = self.dirs()?.kept.clone();
        Ok(super::kept::del_pin(&db, &p.provider).await)
    }
}

/// The notice of an answer the built-in worker's vectors took part in, when that worker lost its GPU and runs on the CPU
/// path ([`WorkerFacts::fallback`]): none while it runs on the device it chose.
pub fn cpu_fallback_notice(
    facts: &crate::search::worker::WorkerFacts,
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
const FILES_MAX: u32 = 1000;

/// The rules that a search by file name takes for the project that ROOT is in: its main checkout, its settings, and the
/// `.drgnx/search.toml` of its base checkout. A file of them that does not read is an error, as for each other question of
/// the search: never a list of names that the rules should have cut. This is the one place that decides it.
async fn rules_of_names(
    host: &dyn Host,
    root: &Path,
) -> Result<(PathBuf, OfProject, hrafn::rules::RuleSet), Error> {
    let (main, said) = OfProject::at(host, root).await?;
    let base = said.base.clone().unwrap_or_else(|| main.clone());
    let read = crate::clock::blocking(move |b| {
        hrafn::files::read_repo(b, &base).map_err(|e| format!("search: {}: {e}", base.display()))
    });
    let of_repository = read.await.map_err(internal)?.map_err(internal)?;
    Ok((main, said, of_repository))
}

/// `search/files` (MCP tiers design §5): ROOT's names ranked for QUERY off the runtime's threads, as an agent sees them
/// (no dot path, no secret-looking name), less what the rules of its project keep out of the search ([`NamesOut`]) and the
/// files on the deny-list. A project whose search is off still has its names: they come from the disk, not from the index.
/// The view path's fields (`view`, `exclude`, `ignore`) are refused: no compiled view takes rows.
async fn files(hub: &Hub, host: &dyn Host, p: w::FilesParams) -> Result<w::FilesAnswer, Error> {
    let deny = hub.deny().await?;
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
        return Err(error(ErrorCode::InvalidParams, "1 to 1000", Some("n")));
    }
    let root = PathBuf::from(p.root.as_str());
    if !eitri::fs::is_dir_async(&root).await {
        return Err(error(
            ErrorCode::InvalidParams,
            "an existing folder",
            Some("root"),
        ));
    }
    let (main, said, of_repository) = rules_of_names(host, &root).await?;
    let (query, by_name) = (p.query, p.name.unwrap_or(false));
    crate::clock::blocking(move |b| {
        let real = eitri::fs::canonicalize(b, &root).map_err(internal)?;
        // the rules name a path from the root of its checkout
        let top = real
            .ancestors()
            .find(|d| eitri::fs::present(b, d.join(".git")))
            .unwrap_or(&main);
        let out = NamesOut::new(
            &of_repository,
            &said.config.user,
            real.strip_prefix(top).unwrap_or(Path::new("")),
        );
        // a worktree of a repository that is listed whole, below a folder that is no repository: no name in it says so
        let folders = deny
            .user_entries()
            .iter()
            .any(|e| e.kind == norn::deny::EntryKind::Folder);
        let mut enter = |at: &Path| !folders || deny.check(b, at) == norn::deny::Verdict::Allowed;
        let caller = hrafn::files::Caller::Agent;
        let mut list = hrafn::rank::names_entering(b, &root, false, caller, &[], &mut enter)
            .map_err(internal)?;
        // out before the ranking, so a name that is kept out takes no place of another one
        let (crosses, sieve) = (deny.crosses(b, &real), norn::deny::Sieve::names_only());
        list.retain(|name| {
            !out.has(b, name) && denied::may_name(&deny, &sieve, b, &real, name, crosses)
        });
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
                .filter(|name| denied::may_give(&deny, &sieve, b, &real.join(name)))
                .collect(),
            notice: None,
        })
    })
    .await
    .map_err(internal)?
}

/// How many places `search/usages` reads of a name when a glob cuts the list.
const USAGES_READ_ALL: usize = 5_000;

/// What narrows a query's files: its globs, and the files of its git scope (relative to the root). The exact group
/// reads only the files that stay (`ExactQuery::paths`), and the ranked hits are cut to them.
async fn narrow_of(q: &w::QueryParams) -> Result<hrafn::files::PathGlobs, Error> {
    let globs = left_out::path_globs(q.include.as_deref(), q.exclude.as_deref())?;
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
///
/// The one place for the wire and for the MCP tools of the hub ([`crate::index::Index::ask`]), so each question that shows a
/// file goes through the door of the deny-list ([`Hub::steady`]) whoever asks it.
pub(crate) async fn answer(
    hub: &Arc<Hub>,
    host: &dyn Host,
    p: Params,
) -> Result<Result<Value, Error>, Box<Params>> {
    use stofn::arm;
    let kind = p.variant();
    /// A question: its answer is of one deny-list, and an answer that shows files (`ask!`) says when the user bypasses a
    /// problem of the list.
    macro_rules! ask {
        ($a:ident => $ask:expr) => {
            ask!(told, $a => $ask)
        };
        ($door:ident, $a:ident => $ask:expr) => {
            arm!({
                let asked = hub.$door(|| {
                    let $a = $a.clone();
                    $ask
                });
                parts::question(kind, asked).await.map(|x| json!(x))
            })
        };
    }
    Ok(match p {
        Params::SearchQuery(q) => arm!(hub.query(host, &q).await.map(|a| json!(a))),
        // its lag names files; its state says the bypass
        Params::SearchStatus(r) => ask!(steady, r => async move {
            hub.status(host, Path::new(r.root.as_str())).await
        }),
        Params::SearchIndex(i) => arm!(hub.index(host, i).await.map(|s| json!(s))),
        Params::SearchEmbedders(_) => arm!(hub.embedders(host).await.map(|e| json!(e))),
        Params::SearchEmbedRetry(_) => {
            host.chain_moved(true).await;
            Ok(json!(true))
        }
        Params::SearchModelDownload(d) => {
            arm!(hub.model_download(host, d).await.map(|s| json!(s)))
        }
        Params::SearchModelDownloadStop(p) => Ok(json!(hub.model_download_stop(&p))),
        Params::SearchModelImport(i) => arm!(hub.model_import(host, i).await.map(|s| json!(s))),
        Params::SearchTextModel(p) => arm!(hub.text_model(host, p).await.map(|s| json!(s))),
        Params::SearchTextEngine(t) => {
            arm!(hub.text_engine_port(host, t).await.map(|s| json!(s)))
        }
        Params::SearchSymbolAt(a) => ask!(a => hub.symbol_at(a)),
        Params::SearchSymbols(a) => ask!(a => hub.symbols(host, a)),
        Params::SearchOutline(a) => ask!(a => hub.outline(host, a)),
        Params::SearchWhy(a) => ask!(a => hub.why(host, a)),
        Params::SearchMap(a) => ask!(a => hub.map(host, a)),
        Params::SearchUsages(a) => ask!(a => hub.usages(host, a)),
        Params::SearchCommits(a) => ask!(a => hub.commits(host, a)),
        Params::SearchCommit(a) => ask!(a => hub.commit(host, a)),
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
        Params::SearchFiles(p) => ask!(p => files(hub, host, p)),
        // it asks the list itself: its pack must go when the list moved
        Params::SearchExport(p) => arm!(
            parts::question(kind, hub.export(host, &p))
                .await
                .map(|a| json!(a))
        ),
        Params::SearchImport(p) => arm!(hub.import(host, p).await.map(|a| json!(a))),
        Params::SearchTyping(_) => arm!({
            hub.typing().await;
            Ok(json!({}))
        }),
        Params::SearchList(p) => arm!(hub.list(p.counts != Some(false)).await.map(|a| json!(a))),
        Params::SearchPause(p) => arm!(hub.manage(host, "pause", p).await.map(|a| json!(a))),
        Params::SearchExtraGpus(p) => arm!(hub.extra_gpus(host, p).await.map(|a| json!(a))),
        Params::SearchResume(p) => arm!(hub.manage(host, "resume", p).await.map(|a| json!(a))),
        Params::SearchStop(p) => arm!(hub.manage(host, "stop", p).await.map(|a| json!(a))),
        Params::SearchDelete(p) => arm!(hub.delete(host, p).await.map(|a| json!(a))),
        Params::SearchForgetPin(p) => arm!(hub.forget_pin(host, p).await.map(|a| json!(a))),
        Params::SearchPacksReload(_) => arm!(hub.packs_reload(host).await.map(|a| json!(a))),
        Params::EmbedServeStart(p) => arm!(hub.serve_start(host, p).await.map(|a| json!(a))),
        Params::EmbedServeStop(_) => arm!(hub.serve_stop().await.map(|a| json!(a))),
        Params::EmbedServeToken(_) => arm!(hub.serve_token().await.map(|a| json!(a))),
        other => return Err(Box::new(other)),
    })
}

#[cfg(all(test, feature = "test-hooks"))]
mod end_tests {
    use super::{Projects, opens::end_search};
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
            end_search(&projects, None, Some(&caches)).await;
            assert!(c.is_closed(), "the stop ended the cache");
        })
    }
}
