//! One project's index in the hub: its store, tier 1 (the file list and the rebuilt rows) and tier 2 (vectors, from
//! each embedder, between gates).
//!
//! - **Identity.** The store is `<state>/code/<id>.db`, `id` the first 16 hex characters of the sha256 of the main
//!   worktree's real path. A linked worktree maps to its main checkout (`git rev-parse --git-common-dir`), so worktree
//!   agents search main's store.
//! - **The deny-list.** A root `DenyList::check_root` refuses is refused before any file is listed; inside an allowed
//!   root, every file is checked again on its way into the list.
//! - **Tier 1** is the store's (`hrafn::state`): a watcher's save marks its path dirty in the store at once, a git
//!   change or an overflow makes a pass over everything due, and [`Project::tick`] runs the pass the store says is due
//!   (git after `index.lock` and 2 s of quiet, a save after [`SAVE_DEBOUNCE`], 100 ms, a pass a kill cut at once, a
//!   failed one at its retry); idle tier 2 takes a watched project's events itself, so a save is refreshed without a
//!   tick from outside. At open, the catch-up marks what changed while the hub was down. Without watches,
//!   [`Project::fresh_for_query`] diffs the blobs at query time. [`Project::refresh_now`] runs a pass now.
//! - **Fresh** (Hrafn H3, batch 5): the files an edit's pass wrote within `hrafn::state::FRESH_WINDOW` whose keys a
//!   cache lacks, a query of the store per cache (`hrafn::state::fresh_of`); the cause decides, never a count (a first
//!   build or a branch switch is the backlog's). A query embeds their missing keys within `search.fresh-ms`
//!   ([`Project::embed_dirty`]) and names what did not fit; tier 2 embeds them before the backlog, on battery and while
//!   typing too.
//! - **The vectors** are in the state's machine-wide caches ([`Caches`], one file per fingerprint): the store holds
//!   keys only, and every refresh reports its live key set to the cache of each fingerprint the embedders proved.
//! - **Tier 2** is a chain of sources per fingerprint ([`super::sources`]): requests of at most a source's `max_batch`
//!   missing keys ([`REQUEST_KEYS`] for the built-in model and servers), open and recently edited files first, then by
//!   git recency. Each embedder states its model by a probe (a server that is not running is no failure: it is
//!   asked again at the next change); the ones that state the same fingerprint are one chain, with a backoff per
//!   source. The built-in model's chain runs only while the main chains have nothing to fill. Between requests the
//!   backlog waits while typing holds ([`TYPING_HOLD`] from the last [`Project::note_typing`]); on battery its local
//!   sources (the built-in model, the engine) wait until AC, [`Project::index_now`] or `search.battery-engine`, and
//!   remote ones go on. The dirty set waits for neither.
//!   Idle, it stays idle until a wake finds a key missing or a down source is due. What it does is published as a
//!   [`Status`].

mod events;
mod flight;
mod gate;
mod pressure;

pub use pressure::wire as store_pressure_wire;

use super::caches::Caches;
use super::history::{Filter, History, HistoryStatus, SyncReport};
use super::manage::{META_STATE, PauseWhy, RootState, UserSet, UserState};
use super::sources::{
    ChainEntry, DocSource, FillOutcome, Item, Slot, Source, SourceChain, run_pass_with,
};
use super::{DocEmbedder, power};
use crate::clock;
use hrafn::state::{Cause, Due, Pass, Settle};
use hrafn::{
    CodeStore, Config, Git, GitCli, Lag, Listed, Refresh, StoreError, VectorCache, WatchEvent,
};
use hrafn_embed::fingerprint::Identity;
use norn::deny::{DenyList, RootVerdict, Verdict};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Notify, watch};

/// Keys in one tier-2 request: about 0.25 s on the Radeon, 7 s on the CPU path.
pub const REQUEST_KEYS: u32 = 8;
/// Paths of the order of work (open and edited files, then git recency) a batch looks through.
pub const ORDER_PATHS: usize = 500;
/// Recently edited files remembered for the order of work.
pub const RECENT_PATHS: usize = 64;
/// How long tier 2 holds after the last keystroke.
pub const TYPING_HOLD: Duration = Duration::from_secs(3);
/// How often tier 2 looks at the power supply again while it waits on battery.
pub const POWER_POLL: Duration = Duration::from_secs(10);
/// How often tier 2 asks again while no source answers its probe (an engine or a model whose install has just
/// finished, a server that came back): nothing else wakes it.
pub const PROBE_POLL: Duration = Duration::from_secs(30);
/// The gitdir's quiet period before a git change is refreshed.
pub const GIT_QUIET: Duration = Duration::from_secs(2);
/// A saved file is refreshed once it has been quiet this long (Hrafn Task 35: was 30 s; a burst of saves is still one
/// refresh, of the last text).
pub const SAVE_DEBOUNCE: Duration = Duration::from_millis(100);
/// The settle periods the due query applies.
const SETTLE: Settle = Settle {
    save: SAVE_DEBOUNCE,
    git: GIT_QUIET,
};
/// The most keys of the dirty set one fresh step reads.
pub const FRESH_KEYS: u32 = 256;
/// `search.fresh-ms`'s default: how long a query may embed the dirty set (Task 33: one key is 22 ms on an RX 7900 XTX
/// and 58 ms on an RTX 2060, so a few keys fit).
pub const FRESH_MS: Duration = Duration::from_millis(150);
/// The most differences the query-time diff names before it refreshes everything.
pub const DIFF_LIMIT: usize = 2000;
/// Worktree overlays a project holds rows for (resident trees); the least recently used one goes first.
pub const RESIDENT_CAP: usize = 16;
/// How long a query waits for the checks its gate started (a seed, a re-diff, the watcher's proof): past it the answer
/// says what lags. A check is bounded by what changed, so this ends a hung one, never a long one.
pub const GATE_WAIT: Duration = Duration::from_secs(2);
/// How long the gate waits for a watcher's cookie to come back before it checks the tree itself.
pub const COOKIE_WAIT: Duration = Duration::from_millis(500);
/// A tree unused this long loses its rows (it seeds again on its next use).
pub const TREE_IDLE: Duration = Duration::from_secs(14 * 24 * 3600);
/// How often removed and idle trees are swept.
pub const TREE_SWEEP: Duration = Duration::from_secs(3600);

/// What a query's fresh step did ([`Project::embed_dirty`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FreshEmbed {
    /// Keys of the dirty set embedded and written to the cache.
    pub embedded: usize,
    /// Keys of the dirty set still without a vector (tier 2 fills them).
    pub left: usize,
    /// Why some are left: none when none are.
    pub why: Option<FreshWhy>,
}

/// Why a query's fresh step left keys without a vector.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FreshWhy {
    /// No source of the cache's model answered: the last reason (a probe's error, or that none answered in time).
    SourceDown(String),
    /// The time limit ran out first.
    Timeout,
}

/// Which view answers a query about a root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewOf {
    pub view: hrafn::View,
    /// The linked worktree's key (history's `WorktreeId`); none for the main checkout.
    pub worktree: Option<String>,
    /// Where the view's files are read (`now`): the tree's root, or the main checkout's.
    pub root: PathBuf,
    /// The tree's state; none for the main checkout. While `seeding`, `view` is the base.
    pub state: Option<hrafn::TreeState>,
    /// What the answer says about itself: the commits its rows were made at, and what the gate could not bring up to
    /// the checkout (empty: exact).
    pub fresh: hrafn::Freshness,
}

/// One worktree overlay, for the status and the tests.
#[derive(Clone, Debug)]
pub struct TreeLive {
    pub id: hrafn::TreeId,
    pub key: String,
    pub root: String,
    pub door: hrafn::DoorKind,
    pub state: hrafn::TreeState,
    pub watched: bool,
    /// Its `file` rows: the paths where it differs from the base.
    pub rows: u32,
    /// Checks (re-diffs) run since the project opened.
    pub checks: u64,
    /// What its last seed, check or re-check did.
    pub last: Option<hrafn::overlay::Seed>,
}

/// The project of ROOT: its main checkout's real path and its id. Norn's door owns the definition (a minted id, kept
/// across a move, shared by clones and worktrees); this keeps none.
pub async fn project_id(
    door: &norn::project::Door,
    root: &Path,
) -> villa::Result<(PathBuf, String)> {
    let who = door.identify(root).await?;
    Ok((who.root, who.id))
}

/// The files of ROOT by git recency: those changed by the newest commits first, each once (blocking: runs git).
fn git_recency(b: &saman::Blocking, root: &Path) -> io::Result<Vec<String>> {
    let out = crate::proc::Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "-c",
            "core.quotepath=off",
            "log",
            "--name-only",
            "--no-renames",
            "--format=",
            "-n",
            "300",
        ])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output(b)?;
    if !out.status.success() {
        return Ok(Vec::new());
    }
    let mut seen = HashSet::new();
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.is_empty())
        .filter(|l| seen.insert(l.to_string()))
        .take(ORDER_PATHS)
        .map(str::to_owned)
        .collect())
}

/// The cause of the pass DUE calls for: its own for a pass over everything; an edit's for settled saves (each dirty
/// row says its own cause in the pass).
fn due_cause(due: &Due) -> Cause {
    match due {
        Due::All(c) => *c,
        Due::Files(_) => Cause::Edit,
    }
}

/// The hub's wall clock in milliseconds: the times of the store's tier-1 state.
fn now_ms() -> i64 {
    (clock::wall_secs() * 1000.0) as i64
}

/// Whether the checkout at ROOT has `index.lock` now (git is writing its index), read at need: its `.git` folder, or
/// the gitdir a linked worktree's `.git` file names.
fn index_locked(b: &saman::Blocking, root: &Path) -> bool {
    let dot = root.join(".git");
    let dir = if dot.is_dir() {
        dot
    } else {
        eitri::fs::read_to_string(b, &dot)
            .ok()
            .and_then(|t| {
                t.trim()
                    .strip_prefix("gitdir:")
                    .map(|d| root.join(d.trim()))
            })
            .unwrap_or(dot)
    };
    dir.join("index.lock").exists()
}

/// What a project is opened with.
pub struct ProjectSpec {
    /// Any checkout of the project: a linked worktree means its main checkout.
    pub root: PathBuf,
    /// The hub's state directory.
    pub state: PathBuf,
    /// The state's vector caches, shared by every project of it.
    pub caches: Arc<Caches>,
    /// HOME and the config directory, for the deny-list.
    pub home: PathBuf,
    pub config_dir: PathBuf,
    /// The hub's parser set holder: the store's passes chunk with the set in use at each pass.
    pub parsers: Arc<hrafn::chunk::Parsers>,
    /// Norn's door to the project table: which project the root is in, and so its store.
    pub door: norn::project::Door,
    /// The project's user layer (`search.rules`) and `search.off`, as the hub resolved them. The repo's
    /// layer (`.drgnx/search.toml`) is read at every listing, not here.
    pub config: Config,
    /// Tier 2's embedders (the built-in model's worker, and the servers that answer): each fills its own model's
    /// vectors.
    pub embedders: Vec<Arc<dyn DocEmbedder>>,
    /// The sysfs root for the battery gate (`/sys`).
    pub power_root: PathBuf,
    /// The checkout the base is built from (`search.base`); none: the main checkout.
    pub base: Option<PathBuf>,
    /// Test-hooks: tier 2 takes one permit before each request.
    #[cfg(feature = "test-hooks")]
    pub test_permits: Option<Arc<tokio::sync::Semaphore>>,
    /// Test-hooks: the code store's thread judges its disk by these limits from the open on (a test that waits for tier 2's
    /// work takes the machine's disk speed out of it: `urdr::pressure::Limits::never_moved()`); none: the store's own.
    #[cfg(feature = "test-hooks")]
    pub test_pressure: Option<urdr::pressure::Limits>,
}

#[derive(Debug)]
pub enum ProjectError {
    /// The deny-list refuses the root.
    Denied(String),
    Io(io::Error),
    Store(StoreError),
}

impl std::fmt::Display for ProjectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProjectError::Denied(why) => write!(f, "the project root is refused: {why}"),
            ProjectError::Io(e) => write!(f, "{e}"),
            ProjectError::Store(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ProjectError {}

impl From<StoreError> for ProjectError {
    fn from(e: StoreError) -> Self {
        ProjectError::Store(e)
    }
}

impl From<io::Error> for ProjectError {
    fn from(e: io::Error) -> Self {
        ProjectError::Io(e)
    }
}

impl From<villa::Error> for ProjectError {
    fn from(e: villa::Error) -> Self {
        ProjectError::Io(io::Error::other(e.to_string()))
    }
}

/// What tier 2 is doing: one value derived from the user's state, the gates, the engine and the sources
/// ([`Inner::tier2_state`]). Every wait names what it waits for, and a failure its typed reason and when it is tried
/// again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tier2 {
    /// Nothing missing.
    Idle,
    /// Sending requests.
    Running,
    /// Waiting, and for what.
    Waiting(Wait),
    /// The last pass failed; tried again at RETRY_AT (the hub's clock), or at the next change.
    Failed {
        reason: Fault,
        retry_at: Option<stund::Instant>,
    },
}

/// What tier 2 waits for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wait {
    /// The user paused or stopped it (`search/pause`, `search/stop`) until `search/resume`.
    User,
    /// Typing holds the backlog ([`TYPING_HOLD`]).
    Typing,
    /// On battery, with only local sources to fill.
    Battery,
    /// The machine is busy ([`super::host::busy`]).
    Load,
    /// The state directory's disk is near its floor ([`super::host::below_floor`]).
    DiskFloor,
    /// A store thread says its disk is slow (its pressure, [`urdr::pressure`]): `elevated` holds tier 2, `saturated`
    /// holds it even for `index now`. It ends when the thread's reading moves, or when the reading is older than
    /// [`urdr::pressure::STALE`].
    StoreSlow(urdr::pressure::PressureWhy),
    /// No source answers its probe (none set up, or none that answers now); the engine's reason when it has one.
    NoSource(Option<String>),
}

/// Why tier 2's pass failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fault {
    /// The code store failed.
    Store(String),
    /// A vector cache failed.
    Cache(String),
    /// Every source of a chain with work is down: the last one's reason.
    Down(String),
}

impl Fault {
    /// What the failure says, in words.
    pub fn detail(&self) -> &str {
        match self {
            Fault::Store(s) | Fault::Cache(s) | Fault::Down(s) => s,
        }
    }
}

impl Tier2 {
    /// A failure for REASON, tried again when it is due.
    pub fn failed(reason: Fault) -> Tier2 {
        Tier2::Failed {
            reason,
            retry_at: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub tier2: Tier2,
    /// Chunk vectors tier 2 has written since the project opened (the path vectors that go with them not counted).
    pub embedded: u64,
}

/// A tree's work in the hub.
#[derive(Clone)]
enum Job {
    Seed,
    /// A re-diff: a git event, a lost event, a restart, or a query in a stale or unwatched tree.
    Check,
    /// Re-check these paths (watcher and feed hints).
    Recheck(Vec<String>),
}

/// What the hub knows of a tree beyond its registry row.
#[derive(Default)]
struct Live {
    /// The project's watcher serves it.
    watched: bool,
    /// Its watch was asked for since it was opened or lost: asked again after a loss, at the tree's next use.
    tried: bool,
    /// The watcher said it lost the tree (`Lost`): when it runs unwatched, that is the reason.
    lost: bool,
    /// Jobs of the tree in flight (seed, check, re-checks): the gate waits for none.
    jobs: u32,
    /// A seed or check runs.
    busy: bool,
    /// A check was asked for while one ran: it runs again after.
    again: bool,
    checked: Option<stund::Pace>,
    checks: u64,
    last: Option<hrafn::overlay::Seed>,
}

#[derive(Default)]
struct Gate {
    hold_until: Option<stund::Instant>,
    /// A task waits for the hold to end.
    timer: bool,
}

struct Inner {
    root: PathBuf,
    /// The checkout tier 1 builds the base from: the main checkout, or the one `search.base` names.
    base: PathBuf,
    id: String,
    /// The project's store, the process's one handle on its file ([`CodeStore::open_project_shared`]).
    store: Arc<CodeStore>,
    /// The state's vector caches, shared with every project of the state.
    caches: Arc<Caches>,
    /// The fingerprints (hex) whose cache was told the store's live key set, each with the store's generation then
    /// (keyed by version: a write since, a worktree's rows too, makes it a miss and the set is told again).
    held: Mutex<HashMap<String, (u64, i64)>>,
    deny: DenyList,
    config: Config,
    /// Tier 2's sources: the spec's embedders, and what [`Project::add_sources`] added.
    sources: Mutex<Vec<Arc<dyn Source>>>,
    /// `search.battery-engine`: the local sources run on battery.
    battery_engine: std::sync::atomic::AtomicBool,
    /// Why the local engine waits, when the `embed` chain names it and it is not a source now.
    engine_wait: Mutex<Option<String>>,
    /// Open files, edited files (newest first) and the git recency of the paths, for the order of work (MP-14).
    open_paths: Mutex<Vec<String>>,
    recent_paths: Mutex<Vec<String>>,
    recency: Mutex<Option<Vec<String>>>,
    /// Each fingerprint's chain as the last pass left it, for `search/status`.
    chains: Mutex<Vec<(String, Vec<ChainEntry>)>>,
    power_root: PathBuf,
    /// The hub's state directory: the disk floor is its filesystem's.
    state_dir: PathBuf,
    gate: Mutex<Gate>,
    /// What the user set (`search/pause`, `resume`, `stop`, `index now`), as the store's `index_state` keeps it.
    user: Mutex<UserSet>,
    wake: Notify,
    /// What tier 2's loop did last (its one writer): one input of [`Inner::tier2_state`].
    pass: Mutex<Tier2>,
    /// [`Inner::tier2_state`] as of its inputs' last change, sent to every reader.
    status: watch::Sender<Status>,
    /// The root state on the bus: its owner (a `Volatile`, since the state is the hub's memory plus the user's bit) and
    /// the state last published. Only [`Inner::announce`] writes the second, and it publishes under its lock.
    state_bus: std::sync::OnceLock<(straumr::Volatile, Mutex<Option<RootState>>)>,
    /// Runs tier 1's passes, a worktree's seed or check and the drop of a tree, one at a time.
    tier1: saman::ordered::Ordered,
    /// The project's own stop tree: tier 1's owner starts in it when the project opens, [`Project::close`] ends it.
    owners: saman::tree::Tree,
    /// The watcher's events not taken yet; none while the project has no watcher. A thread owns the blocking read of
    /// the watcher's stream and pushes here (see [`Project::watch`]), so no one looks at a timer for them.
    events: Mutex<Option<Vec<WatchEvent>>>,
    /// Counts the events pushed: each waiter holds a receiver, and one that sees it change takes [`Inner::events`].
    arrived: watch::Sender<u64>,
    /// The project's one watcher, which more trees (worktrees) join.
    watcher: Mutex<Option<Arc<hrafn::ProjectWatch>>>,
    /// Others reading the same events (the edit history): each event is copied to them as `tick` takes it.
    taps: Mutex<Vec<std::sync::mpsc::Sender<WatchEvent>>>,
    /// The worktree overlays' state in the hub, by tree.
    trees: Mutex<HashMap<hrafn::TreeId, Live>>,
    /// The trees' running work (seeds, checks, re-checks, sweeps).
    jobs: Mutex<Vec<crate::clock::Spawned<()>>>,
    /// The tasks the project owns for its whole life (its driver, its history feed, the typing hold's timer): ended by
    /// [`Project::close`], which waits for each.
    owned: Mutex<Vec<crate::clock::Spawned<()>>>,
    /// The threads the project owns (the watcher's reader, the edit history's tap): joined by [`Project::close`].
    threads: Mutex<Vec<std::thread::JoinHandle<()>>>,
    /// [`Project::close`] has begun: a thread that polls for it ends.
    ending: std::sync::atomic::AtomicBool,
    /// The history feed is attached.
    fed: std::sync::atomic::AtomicBool,
    /// The sequence of the saves the main checkout's watcher gave (it only grows): a save's, and a pass's mark.
    save_seq: std::sync::atomic::AtomicU64,
    /// When the trees were last swept.
    swept: Mutex<Option<stund::Instant>>,
    /// Changes when a tree's job ends: the gate waits on it.
    idle: watch::Sender<u64>,
    /// The watcher's cookies that came back and no gate has taken yet: (tree key, id).
    cookies: Mutex<HashSet<(String, u64)>>,
    /// The keys of the trees the watcher lost and the project has not marked yet.
    lost: Mutex<HashSet<String>>,
    /// Worktree overlays held ([`RESIDENT_CAP`] unless [`Project::set_resident_cap`] moved it).
    resident_cap: std::sync::atomic::AtomicUsize,
    /// How long a query waits for the gate's checks ([`GATE_WAIT`] unless [`Project::set_gate_wait`] moved it).
    gate_wait: Mutex<Duration>,
    /// The base gate's listings: the asks of a burst share them (`flight.rs`).
    listings: flight::Flight,
    /// Directories Hrafn watches at most: half of `max_user_watches`.
    watch_budget: Mutex<Option<usize>>,
    /// What the base's last listing read: the next reads and hashes only the files whose status moved.
    listing: Mutex<hrafn::files::Snapshot>,
    /// The project's history index (§11B), opened on first use.
    history: tokio::sync::OnceCell<Arc<History>>,
    /// The fingerprints (hex) whose cache holds the history's keys as of its last read.
    history_held: Mutex<HashSet<String>>,
    #[cfg(feature = "test-hooks")]
    permits: Option<Arc<tokio::sync::Semaphore>>,
    /// Test-hooks: the limits the stores judge their disk by ([`ProjectSpec::test_pressure`]).
    #[cfg(feature = "test-hooks")]
    test_pressure: Option<urdr::pressure::Limits>,
}

impl Drop for Inner {
    /// Only asks: tier 1's owner ends by itself, and nothing waits for it here ([`Project::close`] waits).
    fn drop(&mut self) {
        self.tier1.stop();
    }
}

/// What [`Project::feed`] reads of the edit history's `file-version` event (`ratatoskr::history::FileVersion`, which
/// implements it): the worktree and the path a version was made of. The port keeps the history above this crate.
pub trait FileVersion: Clone + Send + 'static {
    fn worktree_path(self) -> (String, String);
}

/// One project's index. Dropping it stops tier 2; its workers exit when their stdin closes.
pub struct Project {
    inner: Arc<Inner>,
    tier2: Mutex<Option<crate::clock::Spawned<()>>>,
}

impl Drop for Project {
    fn drop(&mut self) {
        let held = saman::lock(&self.tier2).take();
        if let Some(h) = held {
            h.abort();
        }
    }
}

impl Project {
    /// Opens (creating) the project's store; refuses a root the deny-list refuses, before anything is listed.
    pub async fn open(spec: ProjectSpec) -> Result<Project, ProjectError> {
        let (home, config_dir, first) = (
            spec.home.clone(),
            spec.config_dir.clone(),
            spec.root.clone(),
        );
        let (deny, verdict) = saman::blocking::FS
            .run("muninn-deny-load", move |b| {
                let deny = DenyList::load(b, &home, &config_dir);
                let verdict = deny.check_root(b, &first);
                (deny, verdict)
            })
            .await?;
        if let RootVerdict::Denied { why } = verdict {
            return Err(ProjectError::Denied(why));
        }
        let (root, id) = project_id(&spec.door, &spec.root)
            .await
            .map_err(|e| io::Error::other(e.to_string()))?;
        let named = root.clone();
        let (deny, verdict) = saman::blocking::FS
            .run("muninn-deny-root", move |b| {
                let verdict = deny.check_root(b, &named);
                (deny, verdict)
            })
            .await?;
        if let RootVerdict::Denied { why } = verdict {
            return Err(ProjectError::Denied(why));
        }
        // the base: another checkout of this project when the setting names one, else the main checkout
        let base = match spec.base {
            Some(b) => {
                let b2 = b.clone();
                let real = crate::clock::blocking(move |b| eitri::fs::canonicalize(b, &b2).ok())
                    .await
                    .ok()
                    .flatten();
                let same = match real {
                    Some(real) => project_id(&spec.door, &real)
                        .await
                        .ok()
                        .filter(|(r, _)| *r == root)
                        .map(|_| real),
                    None => None,
                };
                if same.is_none() {
                    tracing::warn!(
                        "search: search.base {} is not a checkout of {}: the main checkout is the base",
                        b.display(),
                        root.display()
                    );
                }
                same.unwrap_or_else(|| root.clone())
            }
            None => root.clone(),
        };
        let (caches, sid, parsers) = (spec.caches.clone(), id.clone(), spec.parsers.clone());
        let store = saman::blocking::SQLITE
            .run("open_store", move |b| caches.open_store(b, &sid, parsers))
            .await??;
        #[cfg(feature = "test-hooks")]
        if let Some(limits) = spec.test_pressure {
            store
                .observe_pressure(urdr::pressure::Event::JudgeBy(limits))
                .await?;
        }
        // another base: the base is built again from it, and every tree re-seeds against it
        let named = base.to_string_lossy().into_owned();
        if store.meta_get(META_BASE_ROOT).await?.as_deref() != Some(named.as_str()) {
            if store.meta_get(META_BASE_ROOT).await?.is_some() {
                hrafn::reset(&store).await?;
            }
            store.meta_set(META_BASE_ROOT, &named).await?;
        }
        // edits may have happened while the hub was down: every tree is checked on its next use
        store.trees_reopened().await?;
        let user = UserSet::parse(store.meta_get(META_STATE).await?.as_deref());
        let last_save = hrafn::save::last_seq(&store).await?;
        let (status, _) = watch::channel(Status {
            tier2: Tier2::Waiting(Wait::User),
            embedded: 0,
        });
        // tier 1's owner starts with the project, in the project's own strict stop tree, which its close ends; a drop
        // before the close only asks the owner to end
        let owners = saman::tree::Tree::strict("search-project", saman::tree::Mode::InOrder);
        let tier1 = saman::ordered::Ordered::new("search-tier1");
        tier1.start(&owners);
        let p = Project {
            inner: Arc::new(Inner {
                root,
                base,
                id,
                store,
                caches: spec.caches,
                held: Mutex::new(HashMap::new()),
                deny,
                config: spec.config,
                sources: Mutex::new(
                    spec.embedders
                        .into_iter()
                        .map(|e| Arc::new(DocSource::new(e)) as Arc<dyn Source>)
                        .collect(),
                ),
                battery_engine: false.into(),
                engine_wait: Mutex::new(None),
                open_paths: Mutex::new(Vec::new()),
                recent_paths: Mutex::new(Vec::new()),
                recency: Mutex::new(None),
                chains: Mutex::new(Vec::new()),
                power_root: spec.power_root,
                state_dir: spec.state.clone(),
                gate: Mutex::new(Gate::default()),
                user: Mutex::new(user),
                wake: Notify::new(),
                pass: Mutex::new(Tier2::Waiting(Wait::User)),
                status,
                state_bus: std::sync::OnceLock::new(),
                tier1,
                owners,
                events: Mutex::new(None),
                arrived: watch::channel(0).0,
                watcher: Mutex::new(None),
                taps: Mutex::new(Vec::new()),
                trees: Mutex::new(HashMap::new()),
                jobs: Mutex::new(Vec::new()),
                owned: Mutex::new(Vec::new()),
                threads: Mutex::new(Vec::new()),
                ending: false.into(),
                fed: false.into(),
                save_seq: last_save.into(),
                swept: Mutex::new(None),
                idle: watch::channel(0).0,
                cookies: Mutex::new(HashSet::new()),
                lost: Mutex::new(HashSet::new()),
                resident_cap: RESIDENT_CAP.into(),
                gate_wait: Mutex::new(GATE_WAIT),
                listings: flight::Flight::new(),
                watch_budget: Mutex::new(None),
                listing: Mutex::new(Default::default()),
                history: tokio::sync::OnceCell::new(),
                history_held: Mutex::new(HashSet::new()),
                #[cfg(feature = "test-hooks")]
                permits: spec.test_permits,
                #[cfg(feature = "test-hooks")]
                test_pressure: spec.test_pressure,
            }),
            tier2: Mutex::new(None),
        };
        p.inner.restate();
        // what changed while the hub was down is dirty now; a listing that fails leaves it to the first pass, which
        // says why
        let inner = p.inner.clone();
        let caught_up: Result<(), ProjectError> = async {
            match clock::blocking(move |b| inner.list(b))
                .await
                .map_err(io::Error::other)?
            {
                Ok(listed) => {
                    hrafn::state::catch_up(&p.inner.store, &listed, now_ms()).await?;
                }
                Err(e) => tracing::warn!(
                    "search: the catch-up of {} could not list the files: {e}",
                    p.inner.root.display()
                ),
            }
            Ok(())
        }
        .await;
        if let Err(e) = caught_up {
            // the project is not returned: its owner ends here, and the store is closed by the caller's drop
            p.inner.owners.stop(&saman::Cancel::new()).await;
            return Err(e);
        }
        Ok(p)
    }

    /// The main checkout's real path.
    pub fn root(&self) -> &Path {
        &self.inner.root
    }

    /// The checkout the base is built from (the main checkout unless `search.base` names another).
    pub fn base_root(&self) -> &Path {
        &self.inner.base
    }

    pub fn id(&self) -> &str {
        &self.inner.id
    }

    pub fn store(&self) -> &CodeStore {
        &self.inner.store
    }

    /// The pressure of this project's stores, each as its thread last said it: the code store and the vector caches
    /// opened ([`store_pressure_wire`]).
    pub async fn store_pressures(&self) -> Vec<runstav::methods::hub::StorePressure> {
        self.inner
            .stores()
            .await
            .iter()
            .map(|(name, r, _)| store_pressure_wire(name, r))
            .collect()
    }

    /// Whether the deny-list lets REL under ROOT (the base or one of its worktrees) in: the `allow` every listing and
    /// exact scan of this project takes.
    pub fn allowed_under(&self, b: &saman::Blocking, root: &Path, rel: &str) -> bool {
        self.inner.deny.check(b, &root.join(rel)) == Verdict::Allowed
    }

    pub fn status(&self) -> watch::Receiver<Status> {
        self.inner.status.subscribe()
    }

    /// Test-hooks: the next listing of the base's gate waits until N asks have come to the gate, so a burst is one
    /// listing for all of them (the order is forced by the count, not by time).
    #[cfg(feature = "test-hooks")]
    pub fn hold_base_listing(&self, asks: u64) {
        self.inner.listings.hold_until(asks);
    }

    /// Test-hooks: how many listings the base's gate ran for its asks.
    #[cfg(feature = "test-hooks")]
    pub fn base_listings(&self) -> u64 {
        self.inner.listings.runs()
    }

    /// Test-hooks: what tier 2's loop itself last did. The status says a user's pause at once; the loop says it only
    /// when it reaches its gates, after the batch in flight is written.
    #[cfg(feature = "test-hooks")]
    pub fn tier2_loop(&self) -> Tier2 {
        saman::lock(&self.inner.pass).clone()
    }

    /// The watcher's events from now on; `tick` feeds them to the settle core, and tier 2 takes them while it waits. A
    /// tier 2 already waiting with no watcher waits for a wake alone (no timer), so the watcher wakes it: it looks
    /// again and settles the saves from now on.
    pub fn watch(&self, b2: &saman::Blocking, w: Arc<hrafn::ProjectWatch>) {
        let rx = hrafn::Watch::events(&*w);
        {
            let mut e = saman::lock(&self.inner.events);
            *e = Some(Vec::new());
        }
        // the watcher's stream is read by one thread that owns the blocking read; each event is pushed to the project
        // and wakes whoever waits on [`Inner::arrived`]. It ends with the stream (the watcher dropped) or the project:
        // it looks at the project's end every 100 ms (as the watcher's own thread does), and [`Project::close`] joins it.
        let weak = Arc::downgrade(&self.inner);
        match saman::spawn_thread("search:watch", move |b| {
            loop {
                let Some(inner) = weak.upgrade() else { return };
                if inner.ending.load(std::sync::atomic::Ordering::Acquire) {
                    return;
                }
                let ev = match saman::recv_timeout(b, &rx, Duration::from_millis(100)) {
                    Ok(ev) => ev,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
                };
                match ev {
                    // a cookie is a proof for the gate that asked: kept apart, so that no pass that takes the events
                    // meanwhile can lose it
                    WatchEvent::Cookie { tree, id } => {
                        saman::lock(&inner.cookies).insert((tree, id));
                    }
                    // a loss is never dropped with a full queue: the tree's flag depends on it
                    WatchEvent::Lost { tree, why } => {
                        tracing::warn!("search: the watcher lost worktree {tree}: {why}");
                        saman::lock(&inner.lost).insert(tree);
                    }
                    ev => {
                        let mut held = saman::lock(&inner.events);
                        events::push_event(held.get_or_insert_with(Vec::new), ev);
                    }
                }
                inner.arrived.send_modify(|n| *n += 1);
            }
        }) {
            Ok(t) => self.own_thread(t),
            Err(e) => tracing::warn!(
                "search: the watcher of {} is not read: {e}",
                self.inner.root.display()
            ),
        }
        self.inner.wake.notify_one();
        {
            let mut h = saman::lock(&self.inner.watcher);
            *h = Some(w);
        }
        {
            let mut b = saman::lock(&self.inner.watch_budget);
            *b = eitri::fs::read_to_string(b2, MAX_USER_WATCHES)
                .ok()
                .and_then(|t| t.trim().parse::<usize>().ok())
                .map(|n| n / 2);
        }
    }

    /// TASK is the project's own for its whole life: [`Project::close`] ends it and waits for it.
    pub fn own_task(&self, task: crate::clock::Spawned<()>) {
        let mut o = saman::lock(&self.inner.owned);
        o.retain(|t| !t.is_finished());
        o.push(task);
    }

    /// THREAD is the project's own: [`Project::close`] joins it, so it must end when the project closes (a channel it
    /// reads closes then, or it looks at the project's end).
    pub fn own_thread(&self, thread: std::thread::JoinHandle<()>) {
        saman::lock(&self.inner.threads).push(thread);
    }

    /// Another tree of this project (a worktree) joins the project's one watcher; its events are tagged with
    /// its key. Blocking: it walks the tree and runs git.
    pub fn add_tree(
        &self,
        b: &saman::Blocking,
        spec: hrafn::TreeSpec,
    ) -> Result<(), hrafn::AddError> {
        let w = {
            let h = saman::lock(&self.inner.watcher);
            h.clone()
        };
        match w {
            Some(w) => w.add_tree(b, spec),
            None => Err(hrafn::AddError::Other("the project has no watcher".into())),
        }
    }

    /// The project's watcher watches the branch BRANCH by its ref (`WatchEvent::Ref` on each move, whatever tree is on
    /// it).  Nothing without a watcher.
    pub fn watch_ref(&self, b: &saman::Blocking, branch: &str) {
        let w = {
            let h = saman::lock(&self.inner.watcher);
            h.clone()
        };
        if let Some(w) = w {
            w.watch_ref(b, branch);
        }
    }

    /// A second reader of the watcher's events from now on (one watcher per project): every event `tick` takes is
    /// copied to it.  Dropping the receiver ends the tap.
    pub fn tap(&self) -> Receiver<WatchEvent> {
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let mut t = saman::lock(&self.inner.taps);
            t.push(tx);
        }
        rx
    }

    /// Tier 1 now: the file list, and the rows of the files whose blob changed. Its cause is the store's: a first build,
    /// a git change (the commit moved since the last pass), else an edit.
    pub async fn refresh_now(&self) -> Result<Refresh, ProjectError> {
        self.refresh_as(None, None).await
    }

    /// A pass for CAUSE (none: [`refresh_now`](Self::refresh_now)'s), over LISTED when the caller listed already.
    async fn refresh_as(
        &self,
        cause: Option<Cause>,
        listed: Option<Vec<Listed>>,
    ) -> Result<Refresh, ProjectError> {
        let r = self.inner.refresh_locked(cause, listed).await?;
        // a stop holds until the next change
        if r.files_changed > 0 && self.inner.user() == UserState::Stopped {
            self.resume().await?;
        }
        Ok(r)
    }

    /// Changes when the watcher pushed an event: tier 1's driver waits on it, then [`tick`](Self::tick)s.
    pub fn arrivals(&self) -> watch::Receiver<u64> {
        self.inner.arrived.subscribe()
    }

    /// How long until [`tick`](Self::tick) has something to do by time alone: the quiet period a save or a git change
    /// still has to run, a failed pass's retry, or the worktree sweep. None when only an event or a query can start it.
    pub async fn tick_in(&self) -> Result<Option<Duration>, ProjectError> {
        self.inner.tick_in().await
    }

    /// Tier 1 when the watcher's events are due (or the index was never built).
    pub async fn tick(&self) -> Result<Option<Refresh>, ProjectError> {
        self.tick_with(&SETTLE).await
    }

    /// [`tick`](Self::tick) with the settle periods SETTLE: a query's gate applies none.
    async fn tick_with(&self, settle: &Settle) -> Result<Option<Refresh>, ProjectError> {
        let due = self.inner.take_events(settle).await?;
        let sweep = {
            let mut s = saman::lock(&self.inner.swept);
            let now = clock::now();
            let due = s.is_none_or(|t| now - t >= TREE_SWEEP);
            if due {
                *s = Some(now);
            }
            due
        };
        if sweep {
            let inner = self.inner.clone();
            let h = clock::spawn("search:tree-sweep", async move {
                if let Err(e) = inner.sweep().await {
                    tracing::warn!(
                        "search: the worktree sweep of {}: {e}",
                        inner.root.display()
                    );
                }
                // the state's caches, beside it (once per CACHE_SWEEP, whichever project comes first)
                let now_ms = (clock::wall_secs() * 1000.0) as i64;
                if let Err(e) = inner.caches.sweep_if_due(clock::now(), now_ms).await {
                    tracing::warn!("search: the vector cache sweep: {e}");
                }
            });
            {
                let mut j = saman::lock(&self.inner.jobs);
                j.push(h);
            }
        }
        let built = self
            .inner
            .store
            .meta_get(hrafn::index::META_BUILT_FROM)
            .await?
            .is_some();
        // a grammar built (or a pack changed) since the last pass: the files parse again, though none changed
        let stale = due.is_none() && built && hrafn::index::langs_stale(&self.inner.store).await?;
        match due {
            Some(d) => Ok(Some(self.refresh_as(Some(due_cause(&d)), None).await?)),
            None if !built => Ok(Some(self.refresh_as(Some(Cause::Startup), None).await?)),
            None if stale => Ok(Some(self.refresh_as(Some(Cause::Parse), None).await?)),
            None => Ok(None),
        }
    }

    /// Before a query's vector list (Hrafn Task 34): the keys CACHE lacks of the files edited since their last index
    /// (the dirty set), embedded by CACHE's chain within WITHIN; what does not fit is left to tier 2 and counted.
    ///
    /// The chain is one of its own over the sources that state CACHE's fingerprint, past the battery rule (a fresh
    /// edit's few keys go on battery too); a request still in flight at the limit is dropped, and its keys counted left.
    pub async fn embed_dirty(
        &self,
        cache: &VectorCache,
        within: Duration,
    ) -> Result<FreshEmbed, ProjectError> {
        let paths = self.inner.fresh_paths(cache).await?;
        if paths.is_empty() {
            return Ok(FreshEmbed::default());
        }
        let deadline = clock::now() + within;
        let items = self.inner.fresh_items(cache, &paths).await?;
        let chunks = |items: &[Item]| {
            items
                .iter()
                .filter(|(k, _, _)| *k == hrafn::KeyKind::Chunk)
                .count()
        };
        let mut out = FreshEmbed {
            embedded: 0,
            left: chunks(&items),
            why: None,
        };
        if items.is_empty() {
            return Ok(out);
        }
        let mut sources = Vec::new();
        let mut fp = None;
        // the last probe that failed: a source that is down is a reason, never just skipped
        let mut down: Option<String> = None;
        for s in self.inner.sources() {
            // a probe is within the limit too: a server that does not answer never holds the query
            let rest = deadline.saturating_duration_since(clock::now());
            let id = match s.identity() {
                Some(id) => id,
                None => match clock::timeout(rest, s.probe()).await {
                    Ok(Ok(id)) => id,
                    Ok(Err(e)) => {
                        down = Some(format!("{}: {}", s.id(), e.0));
                        continue;
                    }
                    Err(_) => {
                        down = Some(format!("{}: no answer within the limit", s.id()));
                        continue;
                    }
                },
            };
            if id.fp.hex() == cache.fp_hex() {
                fp = Some(id.fp);
                sources.push(s);
            }
        }
        let Some(fp) = fp else {
            out.why =
                Some(FreshWhy::SourceDown(down.unwrap_or_else(|| {
                    "no source states this model now".to_string()
                })));
            return Ok(out);
        };
        let mut chain = SourceChain::new(fp, sources);
        chain.set_gates(false, true);
        let batch = chain.batch();
        for part in items.chunks(batch) {
            let rest = deadline.saturating_duration_since(clock::now());
            if rest.is_zero() {
                out.why = Some(FreshWhy::Timeout);
                break;
            }
            let filled = clock::timeout(rest, chain.fill(cache, part, clock::now())).await;
            chain.record_skipped(&self.inner.store, cache).await?;
            match filled {
                Ok(FillOutcome::Filled { n, .. }) => {
                    // the counts are of chunks: a part's path keys are not
                    let n = n.min(chunks(part));
                    out.embedded += n;
                    out.left = out.left.saturating_sub(n);
                }
                Ok(FillOutcome::AllDown) => {
                    out.why = Some(FreshWhy::SourceDown(down.unwrap_or_else(|| {
                        "every source is down, held or not due".to_string()
                    })));
                    break;
                }
                Ok(FillOutcome::Nothing) => break,
                Err(_) => {
                    out.why = Some(FreshWhy::Timeout);
                    break;
                }
            }
        }
        // nothing is left (only path keys were dirty): no reason is owed
        if out.left == 0 {
            out.why = None;
        }
        // fresh is per cache: what this one now has is no longer fresh for it, and still is for the others
        Ok(out)
    }

    /// Holds tier 2 for [`TYPING_HOLD`] from now (between requests, never inside one).
    pub fn note_typing(&self) {
        let until = clock::now() + TYPING_HOLD;
        let start_timer = {
            let mut g = saman::lock(&self.inner.gate);
            g.hold_until = Some(until);
            !std::mem::replace(&mut g.timer, true)
        };
        if start_timer {
            let inner = self.inner.clone();
            self.own_task(clock::spawn("search:typing", async move {
                loop {
                    let wait = {
                        let mut g = saman::lock(&inner.gate);
                        match g.hold_until {
                            Some(t) if t > clock::now() => Some(t - clock::now()),
                            _ => {
                                g.timer = false;
                                None
                            }
                        }
                    };
                    match wait {
                        // the hold is a deadline that typing moves: waited out, then looked at again
                        Some(d) => {
                            stund::Schedule::every("the typing hold's end", d)
                                .next()
                                .await
                        }
                        None => break,
                    }
                }
                inner.wake.notify_one();
            }));
        }
    }

    /// `search/index` with `now`: tier 2 runs on battery and on a busy machine too (not below the disk floor), until
    /// nothing is missing. Kept in the store with the user's state: a restart, a stop or a resume keeps it.
    pub async fn index_now(&self) -> Result<(), ProjectError> {
        self.inner.set_now(true).await?;
        self.inner.wake.notify_one();
        Ok(())
    }

    /// More sources for tier 2 (a lookup source, an engine): before [`start_tier2`](Self::start_tier2).
    pub fn add_sources(&self, more: Vec<Arc<dyn Source>>) {
        {
            let mut s = saman::lock(&self.inner.sources);
            s.extend(more);
        }
        self.inner.restate();
    }

    /// Tier 2's sources are SOURCES from now on, and WAIT why the engine is not among them (none: it is, or the chain
    /// names none): one transition, the project and tier 2 kept (a change of embedders or of the engine reopened the
    /// project and cut tier 2 off mid-batch).
    /// WAIT is why the local engine waits (the `embed` chain names it and it is no source now); `state` says it when no
    /// other source can fill vectors. The next pass builds its chains from SOURCES (a fingerprint's chain keeps its
    /// backoff); a pass in flight finishes with the sources it took.
    pub fn set_sources(&self, sources: Vec<Arc<dyn Source>>, wait: Option<String>) {
        {
            // the one writer of both, under the sources' lock: a reader never sees the one without the other
            let mut s = saman::lock(&self.inner.sources);
            *s = sources;
            *saman::lock(&self.inner.engine_wait) = wait;
        }
        self.inner.restate();
        self.inner.wake.notify_one();
    }

    /// The project's index is the owner of `hrafn/<project id>` on BUS: each snapshot it publishes from now on is one
    /// change there (data-flow design §3).
    ///
    /// The root's state (idle, running, paused, stopped) is the owner of `hrafn-state/<project id>` there: its truth is
    /// the hub's memory and the user's bit, not the store's file, so it is a `Volatile` (an instance made for this run
    /// of the hub; a subscriber of an earlier hub resyncs once). A pause, a resume, a stop and every change of the
    /// reason is one change there, from [`Inner::announce`], the one place that publishes it.
    pub async fn publish_to(&self, bus: straumr::Bus) -> Result<(), ProjectError> {
        let name = format!("hrafn/{}", self.inner.id);
        self.inner.store.publish_to(bus.clone(), &name).await?;
        // the vector caches' pressure is a fact on the bus too (the state's, shared by every project)
        self.inner.caches.publish_pressure_to(&bus);
        let state_name = format!("hrafn-state/{}", self.inner.id);
        let owner = straumr::Volatile::new(&bus, &state_name, urdr::new_instance());
        if self
            .inner
            .state_bus
            .set((owner, Mutex::new(Some(self.inner.root_state()))))
            .is_err()
        {
            tracing::warn!("{state_name}: the root state publishes on a bus already");
        }
        Ok(())
    }

    /// The tokenizer the chunks are fitted to (the local engine's, when it is this project's source; none: the byte
    /// bound alone). Applies to the files chunked from now on.
    pub fn set_token_count(&self, tokens: Option<Arc<dyn hrafn::TokenCount>>) {
        self.inner.store.set_token_count(tokens);
    }

    /// `search.battery-engine` as it is now: the local sources run on battery. Applies at the next pass.
    pub fn set_battery_engine(&self, on: bool) {
        let was = self
            .inner
            .battery_engine
            .swap(on, std::sync::atomic::Ordering::Relaxed);
        if was != on {
            self.inner.wake.notify_one();
        }
    }

    /// The files open in the editor and the ones edited lately: tier 2 embeds their chunks first (MP-14); the rest
    /// follow by git recency. A history version of a file also makes it a recently edited one.
    pub fn order_hint(&self, open: &[String], recent: &[String]) {
        {
            let mut o = saman::lock(&self.inner.open_paths);
            *o = open.to_vec();
        }
        self.inner.note_recent(recent.iter().rev());
    }

    /// Each fingerprint's (hex) chain of sources as the last pass left it.
    pub fn chains(&self) -> Vec<(String, Vec<ChainEntry>)> {
        saman::lock(&self.inner.chains).clone()
    }

    /// `search/pause`: the batch in flight finishes, then tier 2 holds until [`resume`](Self::resume); kept in the
    /// store, so a restart or a file change does not undo it.
    pub async fn pause(&self) -> Result<(), ProjectError> {
        self.inner.set_user(UserState::Paused).await?;
        self.inner.wake.notify_one();
        Ok(())
    }

    /// `search/resume`: tier 2 goes on with the keys still missing (a pause or a stop lifted).
    pub async fn resume(&self) -> Result<(), ProjectError> {
        self.inner.set_user(UserState::On).await?;
        self.start_tier2();
        self.inner.wake.notify_one();
        Ok(())
    }

    /// `search/stop`: the running build is cancelled now; what it finished stays. The watcher stays on: the next change
    /// or `search/index` goes on from there.
    pub async fn stop(&self) -> Result<(), ProjectError> {
        self.inner.set_user(UserState::Stopped).await?;
        let running = {
            let mut t = saman::lock(&self.tier2);
            t.take()
        };
        if let Some(h) = running {
            h.abort();
            annall::done(h.await, "project");
        }
        Ok(())
    }

    /// The project ends, and it is the one place that ends it: tier 2 and the trees' running work stop, and the store's
    /// thread ends and is joined (on the blocking pool, never on a worker), whoever still holds a clone of this project
    /// or of its store. When this returns the file is free: a project opened on it next has the only connection. A
    /// second call finds nothing to do.
    pub async fn close(&self) {
        self.inner
            .ending
            .store(true, std::sync::atomic::Ordering::Release);
        // the edit history's taps end with their channels
        saman::lock(&self.inner.taps).clear();
        let running = saman::lock(&self.tier2).take();
        let jobs: Vec<_> = std::mem::take(&mut *saman::lock(&self.inner.jobs));
        let owned: Vec<_> = std::mem::take(&mut *saman::lock(&self.inner.owned));
        for h in jobs.iter().chain(running.iter()).chain(owned.iter()) {
            h.abort();
        }
        if let Some(h) = running {
            annall::done(h.await, "project");
        }
        for h in jobs.into_iter().chain(owned) {
            // a task ended by its abort is the end asked for
            let r = h.await;
            if r.as_ref()
                .is_err_and(|e| e.kind() != villa::Kind::Cancelled)
            {
                annall::done(r, "project");
            }
        }
        // the watcher and the threads that read it: joined on the blocking pool
        let watcher = saman::lock(&self.inner.watcher).take();
        let threads: Vec<_> = std::mem::take(&mut *saman::lock(&self.inner.threads));
        annall::done(
            crate::clock::blocking(move |b| {
                if let Some(w) = &watcher {
                    hrafn::Watch::end(&**w);
                }
                for t in threads {
                    annall::done(saman::join(b, t), "project");
                }
            })
            .await,
            "project",
        );
        // tier 1's owner: the job it runs finishes (it needs the store, still open), the ones queued end
        let ends = self.inner.owners.stop(&saman::Cancel::new()).await;
        if let Some((name, end)) = ends.iter().find(|(_, e)| !e.is_clean()) {
            tracing::warn!("search: {name} did not end cleanly: {end}");
        }
        if !self.inner.store.is_closed() {
            self.inner.caches.note_ended();
        }
        if let Some(h) = self.inner.history_opened() {
            h.close().await;
        }
        let closer = self.inner.store.closer();
        annall::done(
            crate::clock::blocking(move |_b| closer.close()).await,
            "project",
        );
    }

    /// The root's state as the user sees it: the user's pause or stop first, then what tier 2's one state says.
    pub fn state(&self) -> RootState {
        self.inner.root_state()
    }

    /// Starts tier 2 (once; again when it ended), unless the user stopped it.
    pub fn start_tier2(&self) {
        if self.inner.user() == UserState::Stopped {
            return;
        }
        let mut t = saman::lock(&self.tier2);
        if t.as_ref().is_some_and(|h| !h.is_finished()) {
            return;
        }
        let inner = self.inner.clone();
        *t = Some(clock::spawn(
            "search:tier2",
            async move { inner.tier2().await },
        ));
    }

    /// The lag of the base against MODEL's vectors (none: no model, nothing behind on vectors).
    pub async fn lag(&self, model: Option<&Identity>) -> Result<Lag, ProjectError> {
        self.lag_in(model, hrafn::View::Base).await
    }

    /// The lag of VIEW.
    pub async fn lag_in(
        &self,
        model: Option<&Identity>,
        view: hrafn::View,
    ) -> Result<Lag, ProjectError> {
        let cache = match model {
            Some(id) => Some(self.cache(id).await?),
            None => None,
        };
        Ok(hrafn::lag(&self.inner.store, cache.as_deref(), view).await?)
    }

    /// ID's vector cache (the state's, shared by every project).
    pub async fn cache(&self, id: &Identity) -> Result<Arc<VectorCache>, ProjectError> {
        Ok(self.inner.caches.get(id).await?)
    }

    /// The state's vector caches.
    pub fn caches(&self) -> &Arc<Caches> {
        &self.inner.caches
    }

    /// How many worktree overlays the project holds rows for ([`RESIDENT_CAP`] by default); the least recently used
    /// one goes first. A test makes it small to evict a tree.
    pub fn set_resident_cap(&self, n: usize) {
        self.inner
            .resident_cap
            .store(n.max(1), std::sync::atomic::Ordering::SeqCst);
    }

    /// How long a query waits for the checks its gate started ([`GATE_WAIT`] by default); with none, an answer that needs
    /// a check says that it lags. A test makes it zero to see the lag without a hung check.
    pub fn set_gate_wait(&self, wait: Duration) {
        *saman::lock(&self.inner.gate_wait) = wait;
    }

    /// The view a query about ROOT answers from: the base for the main checkout (or a folder in it); for a linked
    /// worktree its overlay, registered, watched and seeded on first use (H16 overlay design §6). The answer is exact or
    /// says what lags (`ViewOf::fresh`): the gate ([`gate`]) reads the stamp of the base and of the tree now, brings the
    /// rows up to it and waits for that within [`GATE_WAIT`]; a tree whose seed or check has not ended in that time answers
    /// from the base or its stored rows, with the lag named. TOUCHED: an agent's sandbox worked in the tree, so its git
    /// door is gix, never the CLI.
    pub async fn view_for(&self, root: &Path, touched: bool) -> Result<ViewOf, ProjectError> {
        let (given, main) = (root.to_path_buf(), self.inner.base.clone());
        let found = clock::blocking(move |b| tree_of(b, &given, &main))
            .await
            .map_err(io::Error::other)??;
        // the base is brought up to the checkout first: a tree's rows are a diff against it
        let (_, base_fresh) = self.base_gate().await?;
        let Some((given_root, given_git)) = found else {
            return Ok(ViewOf {
                view: hrafn::View::Base,
                worktree: None,
                root: self.inner.base.clone(),
                state: None,
                fresh: base_fresh,
            });
        };
        // the key is of the paths as given: the watcher tags the tree's events with it, and the feed names it. The
        // overlay reads and watches the true names: `eitri` refuses a link in a path, and a watcher reports true names
        // (macOS's temporary folders are under /var, a link to /private/var)
        let key = super::key::worktree_key(&given_root, &given_git);
        let (troot, git_dir) = clock::blocking(move |b| {
            Ok::<_, io::Error>((
                eitri::fs::canonicalize(b, &given_root)?,
                eitri::fs::canonicalize(b, &given_git)?,
            ))
        })
        .await
        .map_err(io::Error::other)??;
        let inner = &self.inner;
        let t = inner
            .open_tree(&key, &troot, &git_dir, hrafn::DoorKind::for_tree(touched))
            .await?;
        let (state, fresh) = inner.tree_gate(t, &key, &troot, base_fresh).await?;
        let seeding = state.seeding();
        Ok(ViewOf {
            view: if seeding {
                hrafn::View::Base
            } else {
                hrafn::View::Tree(t)
            },
            worktree: Some(key),
            root: if seeding {
                self.inner.base.clone()
            } else {
                troot
            },
            state: Some(state),
            fresh,
        })
    }

    /// What the view OF owes, read now: the owed files of the view (a save wrote their rows, their symbols and references
    /// come with the next pass), parsed from their bytes under the view's root, within the budget of
    /// [`hrafn::live`]. The hub's deny-list decides which paths are read at all. The structural answers (`outline`,
    /// `symbols`, `find_usages`) close their gap with it.
    pub async fn live_of(&self, of: &ViewOf) -> Result<hrafn::live::Live, ProjectError> {
        let (me, under) = (self.inner.clone(), of.root.clone());
        let allow = Arc::new(move |b: &saman::Blocking, p: &str| {
            me.deny.check(b, &under.join(p)) == Verdict::Allowed
        });
        Ok(hrafn::live::read(&self.inner.store, of.view, &of.root, allow).await?)
    }

    /// Every worktree overlay of the project.
    pub async fn tree_status(&self) -> Result<Vec<TreeLive>, ProjectError> {
        let rows = self.inner.store.trees().await?;
        let counts: HashMap<i64, u32> = self
            .inner
            .store
            .handle()
            .read(|c| {
                let mut st =
                    c.prepare("select tree, count(*) from file where tree > 0 group by tree")?;
                let rows = st
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<_, _>>()?;
                Ok(rows)
            })
            .await
            .map_err(StoreError::from)?;
        Ok(rows
            .into_iter()
            .map(|r| {
                let (watched, checks, last) =
                    self.inner.live(r.id, |l| (l.watched, l.checks, l.last));
                TreeLive {
                    rows: counts.get(&r.id.0).copied().unwrap_or(0),
                    id: r.id,
                    key: r.key,
                    root: r.root,
                    door: r.door,
                    state: r.state,
                    watched,
                    checks,
                    last,
                }
            })
            .collect())
    }

    /// Waits until no seed, check, re-check or sweep of the trees runs.
    pub async fn settle_trees(&self) {
        loop {
            let jobs: Vec<crate::clock::Spawned<()>> =
                saman::lock(&self.inner.jobs).drain(..).collect();
            if jobs.is_empty() {
                return;
            }
            for j in jobs {
                annall::done(j.await, "project");
            }
        }
    }

    /// The history's `file-version` feed reaches the overlays (once per project): the versions waiting are taken
    /// together, and each tree re-checks its paths; a lag (the channel dropped versions) marks every tree stale and
    /// re-diffs it. The task ends when the feed closes. None: the project has its feed already.
    pub fn feed<V: FileVersion>(
        &self,
        mut rx: tokio::sync::broadcast::Receiver<V>,
    ) -> Option<crate::clock::Spawned<()>> {
        use tokio::sync::broadcast::error::{RecvError, TryRecvError};
        if self
            .inner
            .fed
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            return None;
        }
        // the project is not kept open by its feed: a closed project's feed ends at its next version
        let weak = Arc::downgrade(&self.inner);
        Some(clock::spawn("search:feed", async move {
            loop {
                let mut hints: HashMap<String, BTreeSet<String>> = HashMap::new();
                let (mut lagged, mut closed) = (false, false);
                match rx.recv().await {
                    Ok(v) => {
                        let (worktree, path) = v.worktree_path();
                        hints.entry(worktree).or_default().insert(path);
                    }
                    Err(RecvError::Lagged(_)) => lagged = true,
                    Err(RecvError::Closed) => closed = true,
                }
                while !closed {
                    match rx.try_recv() {
                        Ok(v) => {
                            let (worktree, path) = v.worktree_path();
                            hints.entry(worktree).or_default().insert(path);
                        }
                        Err(TryRecvError::Lagged(_)) => lagged = true,
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Closed) => closed = true,
                    }
                }
                let Some(inner) = weak.upgrade() else { return };
                // an edited file is embedded before the rest (MP-14)
                inner.note_recent(hints.values().flatten());
                if let Err(e) = inner.hints(hints, HashSet::new(), lagged).await {
                    tracing::warn!("search: the history feed of {}: {e}", inner.root.display());
                }
                if closed {
                    return;
                }
            }
        }))
    }

    /// Drops the overlays of removed worktrees (not those `git worktree list` shows `locked`) and of trees unused
    /// for [`TREE_IDLE`]. How many.
    pub async fn sweep_trees(&self) -> Result<u32, ProjectError> {
        self.inner.sweep().await
    }

    /// The file REL of the checkout at ROOT as it is now (as [`Project::read_now`]).
    pub fn read_now_in(&self, b: &saman::Blocking, root: &Path, rel: &str) -> Option<String> {
        let root = eitri::open_path(b, root, eitri::Kind::Dir).ok()?;
        let bytes = eitri::read_regular(
            b,
            root.fd.as_fd(),
            Path::new(rel),
            hrafn::files::MAX_FILE_BYTES,
        )
        .ok()?;
        String::from_utf8(bytes).ok()
    }

    /// The file REL as it is now (read through the root's descriptor, at most [`hrafn::files::MAX_FILE_BYTES`]); none
    /// when it cannot be read or is not text.
    pub fn read_now(&self, b: &saman::Blocking, rel: &str) -> Option<String> {
        self.read_now_in(b, &self.inner.base, rel)
    }

    /// What is wrong with the index's coverage of the listed files (storage design §12A.3 item 9), one line each.
    pub async fn coverage_errors(&self) -> Result<Vec<String>, ProjectError> {
        let inner = self.inner.clone();
        let listed = crate::clock::blocking(move |b| inner.list(b))
            .await
            .map_err(io::Error::other)??;
        let per_file: std::collections::HashMap<String, u32> = self
            .inner
            .store
            .handle()
            .read(|c| {
                // the base's chunks: the store holds worktrees' content too
                let mut st = c.prepare(
                    "select f.path, count(*) from file f
                     join chunk c on c.parse = f.parse where f.tree = 0 group by f.path",
                )?;
                let rows = st
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<_, _>>()?;
                Ok(rows)
            })
            .await
            .map_err(StoreError::from)?;
        Ok(hrafn::coverage(&listed, &per_file)
            .into_iter()
            .map(|e| match e {
                hrafn::CoverageError::ClassWithNoChunks(c) => {
                    format!(
                        "files of class {} are listed and none has a chunk",
                        c.as_str()
                    )
                }
                hrafn::CoverageError::FileWithoutChunks(p) => format!("{p} has no chunk"),
            })
            .collect())
    }

    /// Drops the index's rows (the vectors stay) and builds them again.
    pub async fn rebuild(&self) -> Result<Refresh, ProjectError> {
        hrafn::reset(&self.inner.store).await?;
        self.refresh_now().await
    }

    /// The project's history index (`<state>/history/<id>.db`), opened on first use.
    pub async fn history(&self) -> Result<Arc<History>, ProjectError> {
        self.inner.history().await
    }

    /// Reads the commits the refs gained since the last read (history, Hrafn redesign §11B) under §11's rules as the
    /// checkout has them now, drops the commits gone longer than the grace, and holds the history's keys in each
    /// proved model's cache; tier 2 then embeds what is missing.
    pub async fn history_sync(&self) -> Result<SyncReport, ProjectError> {
        let h = self.inner.history().await?;
        let inner = self.inner.clone();
        let allow: Arc<hrafn::rules::Allow<'static>> =
            Arc::new(move |b: &saman::Blocking, p: &str| inner.allowed(b, p));
        let (base, user) = (self.inner.base.clone(), self.inner.config.user.clone());
        let filter = clock::blocking(move |b| Filter::read(b, &base, &user, allow))
            .await
            .map_err(io::Error::other)??;
        let report = h.sync(&filter, clock::wall_secs() as i64, None).await?;
        {
            let mut held = saman::lock(&self.inner.history_held);
            held.clear();
        }
        for c in self.inner.models().await? {
            self.inner.history_hold(&h, &c).await?;
        }
        self.inner.wake.notify_one();
        Ok(report)
    }

    /// The history index's state: its commits, the vectors it still lacks in the proved models' caches (all its keys
    /// when no model is proved), and why they wait, in the file index's words.
    pub async fn history_status(&self) -> Result<HistoryStatus, ProjectError> {
        let h = self.inner.history().await?;
        let commits = h.counts().await?.commits;
        let models = self.inner.models().await?;
        let missing = if models.is_empty() {
            h.missing_count(None, HISTORY_COUNT_CAP).await?
        } else {
            let mut n = 0;
            for c in &models {
                n += h.missing_count(Some(c), HISTORY_COUNT_CAP).await?;
            }
            n
        };
        let waiting = (missing > 0)
            .then(|| self.state().why().map(|w| w.text()))
            .flatten();
        Ok(HistoryStatus {
            commits,
            missing,
            waiting,
        })
    }
}

/// Keys of the history one tier-2 round asks a slot for.
const HISTORY_BATCH: usize = 64;
/// The most missing history keys [`Project::history_status`] counts.
const HISTORY_COUNT_CAP: usize = 100_000;

/// The store's meta key naming the checkout its base was built from.
pub const META_BASE_ROOT: &str = "base_root";

/// `max_user_watches`: the user's inotify budget.
const MAX_USER_WATCHES: &str = "/proc/sys/fs/inotify/max_user_watches";

/// The checkout GIVEN is in, when it is a linked worktree of the project whose main checkout is MAIN: its root and
/// its own git directory (read with no link followed, and no git run in it). None: the main checkout, or no checkout.
fn tree_of(
    b: &saman::Blocking,
    given: &Path,
    main: &Path,
) -> io::Result<Option<(PathBuf, PathBuf)>> {
    let mut at = Some(given);
    while let Some(d) = at {
        if eitri::fs::symlink_metadata(b, d.join(".git")).is_ok() {
            if eitri::fs::canonicalize(b, d)? == main {
                return Ok(None);
            }
            return Ok(stofn::gitdirs::git_dirs(b, d).map(|(g, _)| (d.to_path_buf(), g)));
        }
        at = d.parent();
    }
    Ok(None)
}

/// The worktrees `git worktree list --porcelain` names in the project at MAIN, and whether each is `locked`.
fn worktree_list(b: &saman::Blocking, main: &Path) -> io::Result<Vec<(PathBuf, bool)>> {
    let out = crate::proc::Command::new("git")
        .arg("-C")
        .arg(main)
        .args(["worktree", "list", "--porcelain"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output(b)?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "git worktree list: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let mut trees: Vec<(PathBuf, bool)> = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            trees.push((PathBuf::from(p), false));
        } else if (line == "locked" || line.starts_with("locked "))
            && let Some(last) = trees.last_mut()
        {
            last.1 = true;
        }
    }
    Ok(trees)
}

/// A and B name one folder.
async fn same_path(a: &Path, b: &Path) -> bool {
    a == b
        || matches!(
            (
                eitri::fs::canonicalize_async(a).await,
                eitri::fs::canonicalize_async(b).await
            ),
            (Ok(x), Ok(y)) if x == y
        )
}

/// What tier 1's pass saw before it runs ([`Inner::refresh_locked`]'s token steps): the save MARK, the HEAD commit and
/// the file list, LISTED.
struct Seen {
    mark: u64,
    head: Option<String>,
    listed: io::Result<Vec<Listed>>,
}

impl Inner {
    fn live<R>(&self, t: hrafn::TreeId, f: impl FnOnce(&mut Live) -> R) -> R {
        let mut g = saman::lock(&self.trees);
        f(g.entry(t).or_default())
    }

    fn watcher(&self) -> Option<Arc<hrafn::ProjectWatch>> {
        {
            let h = saman::lock(&self.watcher);
            h.clone()
        }
    }

    /// The tree KEY registered (evicting the least recently used tree past the resident cap), its use noted, and its
    /// watch asked for once (again after a loss).
    async fn open_tree(
        self: &Arc<Self>,
        key: &str,
        root: &Path,
        git_dir: &Path,
        door: hrafn::DoorKind,
    ) -> Result<hrafn::TreeId, ProjectError> {
        let rows = self.store.trees().await?;
        if !rows.iter().any(|r| r.key == key)
            && rows.len() >= self.resident_cap.load(std::sync::atomic::Ordering::SeqCst)
            && let Some(lru) = rows.iter().min_by_key(|r| (r.last_used, r.id))
        {
            self.drop_tree(lru).await?;
        }
        let t = self
            .store
            .tree_open(
                key,
                &root.to_string_lossy(),
                &git_dir.to_string_lossy(),
                door,
            )
            .await?;
        self.store
            .tree_touch(t, (clock::wall_secs() * 1000.0) as i64)
            .await?;
        if !self.live(t, |l| std::mem::replace(&mut l.tried, true)) {
            self.watch_tree(t, key, root, git_dir).await;
        }
        Ok(t)
    }

    /// The tree joins the project's watcher. Past the budget (or on `ENOSPC`) the least recently used other tree
    /// gives its watch up and is checked at query time instead; a tree that still finds no room runs unwatched.
    async fn watch_tree(
        self: &Arc<Self>,
        t: hrafn::TreeId,
        key: &str,
        root: &Path,
        git_dir: &Path,
    ) {
        let Some(w) = self.watcher() else { return };
        let spec = hrafn::TreeSpec {
            key: key.to_string(),
            root: root.to_path_buf(),
            gitdir: git_dir.to_path_buf(),
        };
        let add = |w: Arc<hrafn::ProjectWatch>, spec: hrafn::TreeSpec| async move {
            clock::blocking(move |b| w.add_tree(b, spec))
                .await
                .unwrap_or_else(|e| Err(hrafn::AddError::Other(e.to_string())))
        };
        let mut added = add(w.clone(), spec.clone()).await;
        if matches!(added, Err(hrafn::AddError::NoSpace(_))) && self.unwatch_lru(t).await {
            added = add(w.clone(), spec).await;
        }
        match added {
            Ok(()) => {
                self.live(t, |l| {
                    l.watched = true;
                    l.lost = false;
                });
                let state = hrafn::Watch::shared_state(&*w);
                let over = || {
                    let budget = {
                        let b = saman::lock(&self.watch_budget);
                        *b
                    };
                    let used = {
                        let s = saman::lock(&state);
                        s.watched
                    };
                    budget.is_some_and(|b| used > b)
                };
                while over() && self.unwatch_lru(t).await {}
            }
            Err(e) => {
                tracing::warn!("search: worktree {} runs unwatched: {e}", root.display());
            }
        }
    }

    /// The least recently used watched tree other than KEEP gives its watch up. Whether there was one.
    async fn unwatch_lru(&self, keep: hrafn::TreeId) -> bool {
        let Ok(rows) = self.store.trees().await else {
            return false;
        };
        let Some(lru) = rows
            .iter()
            .filter(|r| r.id != keep && self.live(r.id, |l| l.watched))
            .min_by_key(|r| (r.last_used, r.id))
        else {
            return false;
        };
        if let Some(w) = self.watcher() {
            let (w2, k) = (w.clone(), lru.key.clone());
            annall::done(
                clock::blocking(move |_b| w2.remove_tree(&k)).await,
                "clock::blocking",
            );
            {
                let state = hrafn::Watch::shared_state(&*w);
                let mut s = saman::lock(&state);
                s.unwatched.retain(|(k, _)| *k != lru.key);
                s.unwatched.push((
                    lru.key.clone(),
                    "the watch budget is spent: the least recently used worktree is checked at query time".into(),
                ));
            }
        }
        self.live(lru.id, |l| l.watched = false);
        if !lru.state.seeding() {
            annall::done(
                self.store
                    .tree_mark(
                        lru.id,
                        hrafn::TreeState::Unwatched(hrafn::UnwatchedWhy::Evicted),
                    )
                    .await,
                "project",
            );
        }
        true
    }

    /// The tree's rows and registry row go, and its watch.
    async fn drop_tree(self: &Arc<Self>, r: &hrafn::TreeRow) -> Result<(), ProjectError> {
        // not under a seed or check of it, nor under a base batch
        let (me, r) = (self.clone(), r.clone());
        self.tier1
            .run(async move { me.dropped_tree(&r).await })
            .await
            .map_err(io::Error::other)?
    }

    async fn dropped_tree(&self, r: &hrafn::TreeRow) -> Result<(), ProjectError> {
        if let Some(w) = self.watcher() {
            let (w2, k) = (w.clone(), r.key.clone());
            annall::done(
                clock::blocking(move |_b| w2.remove_tree(&k)).await,
                "clock::blocking",
            );
            {
                let state = hrafn::Watch::shared_state(&*w);
                let mut s = saman::lock(&state);
                s.unwatched.retain(|(k, _)| *k != r.key);
            }
        }
        self.store.tree_drop(r.id).await?;
        {
            let mut t = saman::lock(&self.trees);
            t.remove(&r.id);
        }
        Ok(())
    }

    /// Starts JOB on tree T. A seed or check does not start while one runs (a check asked for meanwhile runs after
    /// it); re-checks queue. Whether it started.
    fn start(self: &Arc<Self>, t: hrafn::TreeId, job: Job) -> bool {
        if !matches!(job, Job::Recheck(_)) {
            let go = self.live(t, |l| {
                if l.busy {
                    l.again |= matches!(job, Job::Check);
                    return false;
                }
                l.busy = true;
                true
            });
            if !go {
                return false;
            }
        }
        self.live(t, |l| l.jobs += 1);
        let inner = self.clone();
        let h = clock::spawn("search:tree", async move {
            let (i2, j2) = (inner.clone(), job.clone());
            let rt = tokio::runtime::Handle::current();
            // after any base batch: a base change moves the trees in its own transaction
            let r = inner
                .tier1
                .run(async move { clock::blocking(move |_b| rt.block_on(i2.run(t, &j2))).await })
                .await;
            match r {
                Ok(Ok(Ok(()))) => {}
                Ok(Ok(Err(e))) => tracing::warn!("search: worktree overlay {}: {e}", t.0),
                Ok(Err(e)) => tracing::warn!("search: worktree overlay {}: {e}", t.0),
                Err(e) => tracing::warn!("search: worktree overlay {}: {e}", t.0),
            }
            if !matches!(job, Job::Recheck(_)) {
                let again = inner.live(t, |l| {
                    l.busy = false;
                    std::mem::take(&mut l.again)
                });
                if again {
                    inner.start(t, Job::Check);
                }
            }
            // after the follow-up is counted: the tree is idle only when nothing is left
            inner.live(t, |l| l.jobs = l.jobs.saturating_sub(1));
            inner.idle.send_modify(|n| *n += 1);
        });
        {
            let mut j = saman::lock(&self.jobs);
            j.retain(|h| !h.is_finished());
            j.push(h);
        }
        true
    }

    /// JOB on tree T, on the blocking pool: the tree's git door, its root, the base's rules.
    async fn run(self: &Arc<Self>, t: hrafn::TreeId, job: &Job) -> Result<(), ProjectError> {
        let Some(row) = self.store.trees().await?.into_iter().find(|r| r.id == t) else {
            return Ok(());
        };
        let root = PathBuf::from(&row.root);
        // owned: the overlay's git work runs on a blocking class
        let door: Arc<dyn hrafn::TreeGit + Send + Sync> = Arc::from(hrafn::door(row.door));
        let (me, under) = (self.clone(), root.clone());
        let allow = Arc::new(move |b: &saman::Blocking, p: &str| {
            me.deny.check(b, &under.join(p)) == Verdict::Allowed
        });
        // the repo's rules are read for every run, so an edit of `.drgnx/search.toml` takes effect at once
        let base = self.base.clone();
        let repo = crate::clock::blocking(move |b| hrafn::files::read_repo(b, &base))
            .await
            .map_err(|e| std::io::Error::other(e.to_string()))??;
        let cx = hrafn::overlay::Cx {
            store: &self.store,
            tree: t,
            root: &root,
            door,
            config: &self.config,
            repo: &repo,
            allow,
        };
        let s = match job {
            Job::Seed => hrafn::overlay::seed(&cx).await?,
            Job::Check => hrafn::overlay::rediff(&cx).await?,
            Job::Recheck(paths) => {
                let s = hrafn::overlay::recheck(&cx, paths).await?;
                // a worktree's saves are an edit too: fresh in the agent's worktree view (Task 34)
                hrafn::state::stamp_edits(&self.store, t, paths, now_ms()).await?;
                s
            }
        };
        let (watched, lost) = self.live(t, |l| {
            l.last = Some(s);
            if matches!(job, Job::Check) {
                l.checks += 1;
            }
            (l.watched, l.lost)
        });
        // a seed or re-diff leaves the tree live: one the watcher does not serve is checked at query time
        if !watched && !matches!(job, Job::Recheck(_)) {
            let why = if lost {
                hrafn::UnwatchedWhy::Lost
            } else {
                hrafn::UnwatchedWhy::NotWatched
            };
            self.store
                .tree_mark(t, hrafn::TreeState::Unwatched(why))
                .await?;
        }
        Ok(())
    }

    /// Watcher and feed hints, by tree key: PATHS re-checked, GITS re-diffed; with STALE every tree is marked stale
    /// and re-diffed (events were lost). Keys of trees not registered are not this project's overlays (yet).
    async fn hints(
        self: &Arc<Self>,
        paths: HashMap<String, BTreeSet<String>>,
        gits: HashSet<String>,
        stale: bool,
    ) -> Result<(), ProjectError> {
        if paths.is_empty() && gits.is_empty() && !stale {
            return Ok(());
        }
        for r in self.store.trees().await? {
            if stale && !r.state.seeding() {
                self.store
                    .tree_mark(r.id, hrafn::TreeState::Stale(hrafn::StaleWhy::LostEvents))
                    .await?;
            }
            if stale || gits.contains(&r.key) {
                self.start(r.id, Job::Check);
            } else if let Some(p) = paths.get(&r.key) {
                self.start(r.id, Job::Recheck(p.iter().cloned().collect()));
            }
        }
        Ok(())
    }

    async fn sweep(self: &Arc<Self>) -> Result<u32, ProjectError> {
        let main = self.root.clone();
        let listed = clock::blocking(move |b| worktree_list(b, &main))
            .await
            .map_err(io::Error::other)??;
        let now = (clock::wall_secs() * 1000.0) as i64;
        let idle = TREE_IDLE.as_millis() as i64;
        let mut dropped = 0;
        for r in self.store.trees().await? {
            let root = Path::new(&r.root);
            let mut found = None;
            for (p, locked) in &listed {
                if same_path(p, root).await {
                    found = Some(*locked);
                    break;
                }
            }
            let keep = match found {
                None => false,
                // a locked worktree is never dropped, even with its folder gone (a removable disk)
                Some(true) => true,
                Some(false) => root.is_dir() && now - r.last_used < idle,
            };
            if !keep {
                self.drop_tree(&r).await?;
                dropped += 1;
            }
        }
        Ok(dropped)
    }

    fn allowed(&self, b: &saman::Blocking, rel: &str) -> bool {
        self.deny.check(b, &self.base.join(rel)) == Verdict::Allowed
    }

    /// The file list (blocking: git and a read of every file).
    fn list(&self, b: &saman::Blocking) -> io::Result<Vec<Listed>> {
        let mut snap = saman::lock(&self.listing);
        hrafn::files::list_with(
            b,
            &self.base,
            &GitCli,
            &self.config,
            &|b: &saman::Blocking, p: &str| self.allowed(b, p),
            &mut snap,
        )
    }

    /// Tier 2's sources now.
    fn sources(&self) -> Vec<Arc<dyn Source>> {
        {
            let s = saman::lock(&self.sources);
            s.clone()
        }
    }

    /// The caches of the fingerprints the sources have proved so far (a source not probed yet has none).
    async fn models(&self) -> Result<Vec<Arc<VectorCache>>, ProjectError> {
        let mut out: Vec<Arc<VectorCache>> = Vec::new();
        for id in self.sources().iter().filter_map(|e| e.identity()) {
            let c = self.caches.get(&id).await?;
            if !out.iter().any(|o| o.fp_hex() == c.fp_hex()) {
                out.push(c);
            }
        }
        Ok(out)
    }

    /// How long until a save or a git change taken has settled, or a failed pass retries (what the store says is due
    /// by time alone).
    async fn quiet_in(&self) -> Result<Option<Duration>, ProjectError> {
        let base = self.base.clone();
        let locked = clock::blocking(move |b| index_locked(b, &base))
            .await
            .map_err(io::Error::other)?;
        // never sooner than one quiet period: a pass that failed to clear what is due is not tried again at once
        Ok(hrafn::state::due_in(&self.store, now_ms(), &SETTLE, locked)
            .await?
            .map(|ms| Duration::from_millis(u64::try_from(ms).unwrap_or(0)).max(SAVE_DEBOUNCE)))
    }

    /// How long until the events taken have something due by time alone ([`Project::tick_in`]).
    async fn tick_in(&self) -> Result<Option<Duration>, ProjectError> {
        let quiet = self.quiet_in().await?;
        let sweep = (*saman::lock(&self.swept))
            .map(|t| TREE_SWEEP.saturating_sub(clock::now().saturating_duration_since(t)));
        Ok([quiet, sweep].into_iter().flatten().min())
    }

    /// The watcher's events that came (copied to the taps): the worktrees' go to their overlays (an overflow lost events
    /// of every tree), the main checkout's into the store (a save's path dirty, a git change or an overflow a pass over
    /// everything due). The pass the store says is due now, if any.
    async fn take_events(self: &Arc<Self>, settle: &Settle) -> Result<Option<Due>, ProjectError> {
        let mut hints: HashMap<String, BTreeSet<String>> = HashMap::new();
        let (mut gits, mut overflow) = (HashSet::new(), false);
        let (mut saves, mut git) = (BTreeSet::new(), false);
        let lost: Vec<String> = saman::lock(&self.lost).drain().collect();
        overflow |= lost.iter().any(|k| k == hrafn::MAIN_TREE);
        {
            let events: Vec<WatchEvent> = saman::lock(&self.events)
                .as_mut()
                .map_or_else(Vec::new, std::mem::take);
            {
                let mut taps = saman::lock(&self.taps);
                taps.retain(|t| events.iter().all(|e| t.send(e.clone()).is_ok()));
            }
            for e in events {
                // a save in a worktree wakes nothing here: it is its overlay's
                match e {
                    WatchEvent::File { tree, rel } if tree == hrafn::MAIN_TREE => {
                        saves.insert(rel);
                    }
                    WatchEvent::File { tree, rel } => {
                        hints.entry(tree).or_default().insert(rel);
                    }
                    WatchEvent::Git { tree } if tree == hrafn::MAIN_TREE => git = true,
                    WatchEvent::Git { tree } => {
                        gits.insert(tree);
                    }
                    WatchEvent::Overflow => overflow = true,
                    // the lock is read at need, by the due query's caller
                    WatchEvent::Lock { .. }
                    | WatchEvent::Ref { .. }
                    | WatchEvent::Lost { .. }
                    | WatchEvent::Cookie { .. } => {}
                }
            }
        }
        let now = now_ms();
        if !saves.is_empty() {
            // each save is one small commit with its row, grams and snapshot; what the fast path cannot vouch for is
            // dirty for the pass, and a change of the rules' or git's own files makes every path's answers due again
            let saves: Vec<hrafn::save::Save> = saves
                .into_iter()
                .map(|path| hrafn::save::Save {
                    path,
                    seq: self
                        .save_seq
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                        + 1,
                })
                .collect();
            let me = self.clone();
            let ctx = hrafn::save::SaveCtx {
                root: &self.base,
                git: Arc::new(GitCli),
                door: Arc::new(GitCli),
                config: &self.config,
                allow: Arc::new(move |b: &saman::Blocking, p: &str| me.allowed(b, p)),
                now_ms: now,
            };
            let out = hrafn::save::saved(&self.store, &ctx, &saves).await?;
            if !out.to_pass.is_empty() {
                hrafn::state::mark_dirty(&self.store, &out.to_pass, Cause::Edit, now).await?;
            }
            if out.full_pass {
                hrafn::state::mark_due(&self.store, Cause::Git, now).await?;
            }
            hrafn::maintain(&self.store).await?;
        }
        if overflow {
            hrafn::state::mark_due(&self.store, Cause::Overflow, now).await?;
        } else if git {
            hrafn::state::mark_due(&self.store, Cause::Git, now).await?;
        }
        // trees the watcher lost: unwatched for a typed reason in the same step, checked now, and their watch asked for
        // again at their next use. The main checkout's loss is a loss of events: every tree is stale and a pass is due
        for key in lost {
            if key == hrafn::MAIN_TREE {
                continue;
            }
            if let Some(r) = self.store.trees().await?.into_iter().find(|r| r.key == key) {
                self.live(r.id, |l| {
                    l.watched = false;
                    l.tried = false;
                    l.lost = true;
                });
                if !r.state.seeding() {
                    self.store
                        .tree_mark(r.id, hrafn::TreeState::Unwatched(hrafn::UnwatchedWhy::Lost))
                        .await?;
                }
                gits.insert(key);
            }
        }
        self.hints(hints, gits, overflow).await?;
        let base = self.base.clone();
        let locked = clock::blocking(move |b| index_locked(b, &base))
            .await
            .map_err(io::Error::other)?;
        Ok(hrafn::state::due(&self.store, now, settle, locked).await?)
    }

    /// Tier 1 now, one pass at a time: the listing (git and a read of every file) and the chunking (CPU work) run on
    /// the blocking pool, not on a runtime worker. A pass that changed files or left keys missing wakes tier 2.
    async fn refresh_locked(
        self: &Arc<Self>,
        cause: Option<Cause>,
        listed: Option<Vec<Listed>>,
    ) -> Result<Refresh, ProjectError> {
        let me = self.clone();
        self.tier1
            .run(async move { me.refreshed_once(cause, listed).await })
            .await
            .map_err(io::Error::other)?
    }

    async fn refreshed_once(
        self: &Arc<Self>,
        cause: Option<Cause>,
        listed: Option<Vec<Listed>>,
    ) -> Result<Refresh, ProjectError> {
        // a row a save wrote after this point is the save's: the pass lists the tree after it
        let mark = self.save_seq.load(std::sync::atomic::Ordering::SeqCst);
        // the token steps (git and the listing) on a blocking thread of their own: they may start a runtime of their
        // own, which they cannot inside the `block_on` that drives the pass below
        let lister = self.clone();
        let (head, listed) = crate::clock::blocking(move |b| {
            let head = GitCli.head(b, &lister.base).ok();
            let listed = match listed {
                Some(l) => Ok(l),
                None => lister.list(b),
            };
            (head, listed)
        })
        .await
        .map_err(io::Error::other)?;
        let job = self.clone();
        let rt = tokio::runtime::Handle::current();
        let seen = Seen { mark, head, listed };
        let r = crate::clock::blocking(move |_b| rt.block_on(job.refresh(cause, seen)))
            .await
            .map_err(io::Error::other)??;
        if r.keys_missing > 0 || r.files_changed > 0 {
            self.wake.notify_one();
        }
        Ok(r)
    }

    /// The caches fresh edits are embedded into first: those of the main chains' fingerprints (the built-in model's
    /// fills only while they idle).
    async fn fresh_caches(&self) -> Result<Vec<Arc<VectorCache>>, ProjectError> {
        let mut out: Vec<Arc<VectorCache>> = Vec::new();
        for id in self
            .sources()
            .iter()
            .filter(|s| s.kind() != super::sources::SourceKind::Builtin)
            .filter_map(|s| s.identity())
        {
            let c = self.caches.get(&id).await?;
            if !out.iter().any(|o| o.fp_hex() == c.fp_hex()) {
                out.push(c);
            }
        }
        Ok(out)
    }

    /// Some main cache has fresh edits to embed: tier 2 embeds them before the backlog, past the battery and typing
    /// holds.
    async fn has_fresh(&self) -> bool {
        let Ok(caches) = self.fresh_caches().await else {
            return false;
        };
        for c in &caches {
            if self.fresh_paths(c).await.is_ok_and(|p| !p.is_empty()) {
                return true;
            }
        }
        false
    }

    /// The files fresh for CACHE now: an edit's pass wrote them within the window and CACHE lacks their keys.
    async fn fresh_paths(&self, cache: &VectorCache) -> Result<Vec<String>, ProjectError> {
        let since = now_ms() - hrafn::state::FRESH_WINDOW.as_millis() as i64;
        Ok(hrafn::state::fresh_of(&self.store, cache, since).await?)
    }

    /// The keys CACHE lacks of PATHS' files (at most [`FRESH_KEYS`]).
    async fn fresh_items(
        &self,
        cache: &VectorCache,
        paths: &[String],
    ) -> Result<Vec<Item>, ProjectError> {
        Ok(hrafn::missing_of(
            &self.store,
            cache,
            FRESH_KEYS,
            hrafn::query::DIR_WEIGHT > 0.0,
            paths,
        )
        .await?)
    }

    /// Tier 2's fresh step (Hrafn Task 36): each main chain fills its cache's keys of its fresh files past the battery
    /// rule (the user's pause and the disk floor still hold, in [`Inner::gates`]). A file is fresh for a cache until
    /// that cache has its keys; nothing is taken out here, and a step that fills nothing leaves them fresh. The chunk
    /// vectors written.
    async fn fresh_pass(&self, slots: &mut [Slot]) -> Result<usize, ProjectError> {
        let mut chunks = 0;
        for slot in slots.iter_mut().filter(|s| !s.chain.is_builtin()) {
            let read = self.fresh_paths(&slot.cache).await?;
            if read.is_empty() {
                continue;
            }
            let items = self.fresh_items(&slot.cache, &read).await?;
            let batch = slot.chain.batch();
            for part in items.chunks(batch) {
                let out = slot.chain.fill_fresh(&slot.cache, part, clock::now()).await;
                slot.chain.record_skipped(&self.store, &slot.cache).await?;
                match out {
                    FillOutcome::Filled { n, .. } => chunks += n,
                    FillOutcome::AllDown | FillOutcome::Nothing => break,
                }
            }
        }
        Ok(chunks)
    }

    /// Tier 1's pass for CAUSE (none: a first build, a git change when the commit moved since the last pass, else an
    /// edit), over what [`Inner::refresh_locked`] SEEN before it. A listing that failed is the pass's failure, kept in
    /// the store. It runs on a blocking thread, under the `block_on` [`Inner::refresh_locked`] drives it with: it takes
    /// no token step of its own.
    async fn refresh(&self, cause: Option<Cause>, seen: Seen) -> Result<Refresh, ProjectError> {
        let Seen { mark, head, listed } = seen;
        let built = self.store.meta_get(hrafn::index::META_BUILT_FROM).await?;
        let cause = cause.unwrap_or(match &built {
            None => Cause::Startup,
            Some(b) if head.as_ref() != Some(b) => Cause::Git,
            Some(_) => Cause::Edit,
        });
        // the files' git recency is read again for the next batch
        {
            let mut r = saman::lock(&self.recency);
            *r = None;
        }
        // the pass reads each batch on saman's `FS` class, which gives this reader its token; eitri's read follows no
        // link in any component of the path
        let base = self.base.clone();
        let read = hrafn::read_with(move |b, p| {
            eitri::fs::read_capped(b, base.join(p), hrafn::files::MAX_FILE_BYTES)
        });
        let caches = self.models().await?;
        let refs: Vec<&VectorCache> = caches.iter().map(|c| c.as_ref()).collect();
        // the saves this pass serves head tier 2's order
        let saved: Vec<String> = hrafn::state::dirty(&self.store)
            .await?
            .into_iter()
            .filter(|r| r.cause == Cause::Edit)
            .map(|r| r.path)
            .collect();
        let pass = Pass {
            cause,
            head,
            at: now_ms(),
            mark,
        };
        let r = hrafn::state::apply(&self.store, listed, &read, &refs, &pass).await?;
        hrafn::maintain(&self.store).await?;
        // the rows the pass wrote are stamped with their files' status once the racy window has passed (git's racy-clean
        // rule), so a scan trusts their bytes without a hash
        let now_ns = (clock::wall_secs() * 1e9) as i128;
        hrafn::save::restamp(&self.store, &self.base, now_ns).await?;
        self.note_recent(saved.iter());
        // the store's live key set, to each cache (MP-21); a fingerprint first proved later is held by tier 2
        for c in &caches {
            self.hold(c).await?;
        }
        Ok(r)
    }

    /// The store's live key set reported to CACHE, recorded at the store's generation read before it (a write while it
    /// runs is told at the next look).
    async fn hold(&self, cache: &VectorCache) -> Result<(), ProjectError> {
        let at = self.store.generation().await?;
        let now_ms = (clock::wall_secs() * 1000.0) as i64;
        hrafn::hold(&self.store, cache, &self.base, now_ms).await?;
        {
            let mut h = saman::lock(&self.held);
            h.insert(cache.fp_hex().to_string(), at);
        }
        Ok(())
    }

    /// The stores tier 2 writes to: this project's code store and the vector caches opened. Each with its name, the
    /// thread's reading and its watch; the reading is taken from the watch (`borrow_and_update`), so the watch tells only
    /// what moves after it.
    async fn stores(&self) -> Vec<(String, urdr::pressure::Reading, urdr::pressure::Watch)> {
        let mut out = Vec::new();
        let mut take = |name: String, mut w: urdr::pressure::Watch| {
            let r = *w.borrow_and_update();
            out.push((name, r, w));
        };
        take(format!("code/{}.db", self.id), self.store.pressure_watch());
        for c in self.caches.opened().await {
            // a test that took the disk's speed out of the code store's judgement takes it out of the vectors' too
            #[cfg(feature = "test-hooks")]
            if let Some(limits) = self.test_pressure
                && let Err(e) = c
                    .observe_pressure(urdr::pressure::Event::JudgeBy(limits))
                    .await
            {
                tracing::warn!("search: a vector cache would not judge by the test's limits: {e}");
            }
            let file = c
                .path()
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            take(format!("vectors/{file}"), c.pressure_watch());
        }
        out
    }

    /// ID's cache, holding the store's live key set (told again when the store was written since it was last told).
    async fn cache_held(&self, id: &Identity) -> Result<Arc<VectorCache>, ProjectError> {
        let cache = self.caches.get(id).await?;
        let now = self.store.generation().await?;
        let held = {
            let h = saman::lock(&self.held);
            h.get(cache.fp_hex()) == Some(&now)
        };
        if !held {
            self.hold(&cache).await?;
        }
        Ok(cache)
    }

    async fn history(&self) -> Result<Arc<History>, ProjectError> {
        let h = self
            .history
            .get_or_try_init(|| async {
                let path = super::history::history_path(&self.state_dir, &self.id);
                let root = self.root.clone();
                let parsers = self.store.parsers().clone();
                let h = clock::blocking(move |b| History::open(b, &path, &root, parsers))
                    .await
                    .map_err(io::Error::other)??;
                Ok::<_, ProjectError>(Arc::new(h))
            })
            .await?;
        Ok(h.clone())
    }

    /// The history's keys held in CACHE (once per history read and fingerprint).
    async fn history_hold(&self, h: &History, cache: &VectorCache) -> Result<(), ProjectError> {
        let done = {
            let held = saman::lock(&self.history_held);
            held.contains(cache.fp_hex())
        };
        if !done {
            h.hold(cache, (clock::wall_secs() * 1000.0) as i64).await?;
            let mut held = saman::lock(&self.history_held);
            held.insert(cache.fp_hex().to_string());
        }
        Ok(())
    }

    /// The history, when it has been opened (a project nobody asked about history of has none to fill).
    fn history_opened(&self) -> Option<Arc<History>> {
        self.history.get().cloned()
    }

    fn user(&self) -> UserState {
        self.user_set().state
    }

    /// `index now` holds.
    fn now(&self) -> bool {
        self.user_set().now
    }

    fn user_set(&self) -> UserSet {
        {
            let u = saman::lock(&self.user);
            *u
        }
    }

    /// The user's state (`index now` kept), in the store first.
    async fn set_user(&self, state: UserState) -> Result<(), ProjectError> {
        let set = UserSet {
            state,
            now: self.now(),
        };
        self.write_user(set).await
    }

    /// `index now` on or off (the user's state kept), in the store first; nothing written when it is so already.
    async fn set_now(&self, now: bool) -> Result<(), ProjectError> {
        let set = UserSet {
            state: self.user(),
            now,
        };
        if set == self.user_set() {
            return Ok(());
        }
        self.write_user(set).await
    }

    /// The one writer of what the user set: the store first, then the value, then tier 2's state.
    async fn write_user(&self, set: UserSet) -> Result<(), ProjectError> {
        self.store.meta_set(META_STATE, &set.as_string()).await?;
        {
            let mut u = saman::lock(&self.user);
            *u = set;
        }
        self.restate();
        Ok(())
    }

    /// What tier 2's loop did: its pass, from which [`tier2_state`](Self::tier2_state) derives the state.
    fn publish(&self, pass: Tier2) {
        {
            let mut p = saman::lock(&self.pass);
            *p = pass;
        }
        self.restate();
    }

    /// Tier 2's one state, from the user's state, the sources (and the engine's wait) and the loop's pass: the user's
    /// pause or stop first, then no source, then what the pass did (a pass with no chain says no source, and gets the
    /// engine's reason here).
    fn tier2_state(&self) -> Tier2 {
        if self.user() != UserState::On {
            return Tier2::Waiting(Wait::User);
        }
        let pass = saman::lock(&self.pass).clone();
        let engine = || saman::lock(&self.engine_wait).clone();
        match pass {
            _ if self.sources().is_empty() => Tier2::Waiting(Wait::NoSource(engine())),
            Tier2::Waiting(Wait::NoSource(_)) => Tier2::Waiting(Wait::NoSource(engine())),
            other => other,
        }
    }

    /// Sends [`tier2_state`](Self::tier2_state) when it changed: called after each of its inputs is written (and with
    /// none of their locks held). It is read under the watch's lock, so two of them never send in the wrong order.
    fn restate(&self) {
        self.status.send_if_modified(|s| {
            let tier2 = self.tier2_state();
            let changed = s.tier2 != tier2;
            s.tier2 = tier2;
            changed
        });
        self.announce();
    }

    /// The root's state as the user sees it: the user's pause or stop first, then what tier 2's one state says.
    fn root_state(&self) -> RootState {
        match self.user() {
            UserState::Stopped => return RootState::Stopped,
            UserState::Paused => return RootState::Paused(PauseWhy::User),
            UserState::On => {}
        }
        let tier2 = self.status.borrow().tier2.clone();
        match tier2 {
            Tier2::Waiting(Wait::Battery) => RootState::Paused(PauseWhy::Battery),
            Tier2::Waiting(Wait::Load) => RootState::Paused(PauseWhy::Load),
            Tier2::Waiting(Wait::DiskFloor) => RootState::Paused(PauseWhy::DiskFloor),
            Tier2::Waiting(Wait::StoreSlow(why)) => RootState::Paused(PauseWhy::StoreSlow(why)),
            // no source at all, or none answered its probe (a built-in model not downloaded, a server not there)
            Tier2::Waiting(Wait::NoSource(Some(why))) => RootState::Paused(PauseWhy::Engine(why)),
            Tier2::Waiting(Wait::NoSource(None)) => RootState::Paused(PauseWhy::NoEmbedder),
            Tier2::Failed { reason, .. } => {
                RootState::Paused(PauseWhy::Failed(reason.detail().to_owned()))
            }
            Tier2::Running | Tier2::Waiting(Wait::Typing) => RootState::Running,
            // the user's wait while the user's state is on: tier 2 has not looked yet
            Tier2::Idle | Tier2::Waiting(Wait::User) => RootState::Idle,
        }
    }

    /// The root state on the bus: one change when [`Inner::root_state`] is not the one last published (the transition's
    /// one publish point: `restate` calls it after each input of the state is written). It publishes under the lock
    /// that holds the last state, so two callers never publish out of order, and it never waits for a subscriber.
    fn announce(&self) {
        let Some((owner, last)) = self.state_bus.get() else {
            return;
        };
        let mut last = saman::lock(last);
        let now = self.root_state();
        if last.as_ref() == Some(&now) {
            return;
        }
        *last = Some(now);
        owner.transition(straumr::Delta::State {
            roots: std::iter::once(self.id.clone()).collect(),
        });
    }

    /// Waits until the user's pause, typing and the disk floor let a request go; whether it goes as `index now`, and
    /// what holds the local sources: the battery (unless `index now` or `search.battery-engine`), else a busy
    /// machine (unless `index now`). Remote sources are held by neither.
    async fn gates(&self) -> (bool, Option<Tier2>) {
        loop {
            // the user's pause first: no automatic reason lifts it, only `resume`
            if self.user() != UserState::On {
                self.publish(Tier2::Waiting(Wait::User));
                self.wake.notified().await;
                continue;
            }
            let typing = {
                let g = saman::lock(&self.gate);
                g.hold_until.is_some_and(|t| t > clock::now())
            };
            let overriding = self.now();
            // typing holds the backlog only: an edit's dirty set goes on (Hrafn Task 36)
            if typing && !self.has_fresh().await {
                self.publish(Tier2::Waiting(Wait::Typing));
                self.wake.notified().await;
                continue;
            }
            // the disk floor holds every source, even for `index now`: tier 2 writes vectors
            let (root, state) = (self.power_root.clone(), self.state_dir.clone());
            let below = clock::blocking(move |b| super::host::below_floor(b, &root, &state))
                .await
                .unwrap_or(false);
            if below {
                self.publish(Tier2::Waiting(Wait::DiskFloor));
                tokio::select! {
                    () = self.wake.notified() => {}
                    () = clock::sleep(POWER_POLL) => {}
                }
                continue;
            }
            // a store whose disk is slow holds every source: tier 2 writes vectors and its key sets. The state is the store
            // threads' own reading (never a copy here); the wait ends when a reading moves, when a hub wake comes, or when
            // the reading that holds goes stale
            let stores = self.stores().await;
            let readings: Vec<_> = stores.iter().map(|s| s.1).collect();
            if let Some(why) = pressure::holds(&readings, overriding) {
                self.publish(Tier2::Waiting(Wait::StoreSlow(why)));
                let bound = pressure::recheck_in(&readings, overriding);
                let mut watches: Vec<_> = stores.into_iter().map(|s| s.2).collect();
                tokio::select! {
                    () = self.wake.notified() => {}
                    () = urdr::pressure::changed_any(&mut watches) => {}
                    () = async {
                        match bound {
                            Some(d) => clock::sleep(d).await,
                            None => std::future::pending().await,
                        }
                    } => {}
                }
                continue;
            }
            // the battery, then the load: they hold the local sources only, and not for `index now`
            let hold = if overriding {
                None
            } else {
                // the power and the load, read on a blocking thread (a read that did not finish holds nothing)
                let engine_on_battery = self
                    .battery_engine
                    .load(std::sync::atomic::Ordering::Relaxed);
                let root = self.power_root.clone();
                clock::blocking(move |b| {
                    if !engine_on_battery && power::on_battery(b, &root) {
                        Some(Tier2::Waiting(Wait::Battery))
                    } else if super::host::busy(b, &root) {
                        Some(Tier2::Waiting(Wait::Load))
                    } else {
                        None
                    }
                })
                .await
                .unwrap_or(None)
            };
            return (overriding, hold);
        }
    }

    /// The paths to embed first: open files, then recently edited ones, then the rest by git recency (MP-14).
    async fn order(&self) -> Vec<String> {
        let cached = {
            let r = saman::lock(&self.recency);
            r.clone()
        };
        let recency = match cached {
            Some(r) => r,
            None => {
                let base = self.base.clone();
                let r = clock::blocking(move |b| git_recency(b, &base))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or_default();
                {
                    let mut c = saman::lock(&self.recency);
                    *c = Some(r.clone());
                }
                r
            }
        };
        let mut seen = HashSet::new();
        let take = |v: &Mutex<Vec<String>>| {
            let v = saman::lock(v);
            v.clone()
        };
        take(&self.open_paths)
            .into_iter()
            .chain(take(&self.recent_paths))
            .chain(recency)
            .filter(|p| seen.insert(p.clone()))
            .take(ORDER_PATHS)
            .collect()
    }

    /// Remembers the paths a history version names as the most recently edited.
    fn note_recent<'a>(&self, paths: impl Iterator<Item = &'a String>) {
        {
            let mut r = saman::lock(&self.recent_paths);
            for p in paths {
                r.retain(|o| o != p);
                r.insert(0, p.clone());
            }
            r.truncate(RECENT_PATHS);
        }
    }

    /// One chain per fingerprint the sources state now (a source that does not answer its probe is no failure: it is
    /// asked again at the next change). A swapped server states another fingerprint and gets another chain; the rows
    /// under the old one stay. A fingerprint's chain keeps its backoff from pass to pass.
    async fn slots(&self, old: Vec<Slot>, battery: bool, overriding: bool) -> Vec<Slot> {
        let mut groups: Vec<(Identity, Vec<Arc<dyn Source>>)> = Vec::new();
        for s in self.sources() {
            let Ok(id) = s.probe().await else {
                continue;
            };
            match groups.iter_mut().find(|(g, _)| g.fp == id.fp) {
                Some((_, v)) => v.push(s),
                None => groups.push((id, vec![s])),
            }
        }
        let mut old = old;
        let mut slots = Vec::new();
        for (id, sources) in groups {
            let cache = match self.cache_held(&id).await {
                Ok(c) => c,
                Err(err) => {
                    self.publish(Tier2::failed(Fault::Cache(err.to_string())));
                    continue;
                }
            };
            let mut slot = match old.iter().position(|s| s.chain.fingerprint() == id.fp) {
                Some(i) => {
                    let mut s = old.swap_remove(i);
                    s.chain.sync(sources);
                    s.cache = cache;
                    s
                }
                None => Slot::new(SourceChain::new(id.fp, sources), cache),
            };
            slot.chain.set_gates(battery, overriding);
            slots.push(slot);
        }
        slots
    }

    async fn tier2(self: Arc<Self>) {
        // no source yet: tier 2 waits for one ([`Project::set_sources`] wakes it)
        while self.sources().is_empty() {
            self.publish(Tier2::Waiting(Wait::NoSource(None)));
            self.wake.notified().await;
        }
        let mut slots: Vec<Slot> = Vec::new();
        loop {
            #[cfg(feature = "test-hooks")]
            if let Some(p) = &self.permits {
                match p.acquire().await {
                    Ok(permit) => permit.forget(),
                    Err(_) => return,
                }
            }
            let mut sent = false;
            loop {
                let (overriding, hold) = self.gates().await;
                slots = self.slots(slots, hold.is_some(), overriding).await;
                // fresh edits first, past the battery and typing holds; then back to the gates. A step that filled
                // nothing (no source took the keys) goes on to the backlog's path, which waits for the sources, and
                // the edits stay fresh
                if self.has_fresh().await {
                    match self.fresh_pass(&mut slots).await {
                        Ok(n) if n > 0 => {
                            self.publish(Tier2::Running);
                            self.status.send_modify(|s| s.embedded += n as u64);
                            continue;
                        }
                        Ok(_) => {}
                        Err(err) => self.publish(Tier2::failed(Fault::Store(err.to_string()))),
                    }
                }
                {
                    let mut v = saman::lock(&self.chains);
                    *v = slots
                        .iter()
                        .map(|s| (s.chain.fingerprint().hex(), s.chain.status()))
                        .collect();
                }
                let order = self.order().await;
                let mut reads = 0;
                let running = || self.publish(Tier2::Running);
                match run_pass_with(
                    &mut slots,
                    &self.store,
                    &order,
                    clock::now(),
                    &mut reads,
                    &running,
                )
                .await
                {
                    Ok(out) if out.filled => {
                        self.publish(Tier2::Running);
                        // the chunks filled (what `keys_missing` and the lag count); a path's vector rides along
                        self.status.send_modify(|s| s.embedded += out.chunks as u64);
                        sent = true;
                    }
                    Ok(out) if out.held => {
                        // only the battery or the load keeps a local source from the work: wait for it to clear,
                        // `index now` or a change
                        self.publish(hold.unwrap_or(Tier2::Waiting(Wait::Battery)));
                        tokio::select! {
                            () = self.wake.notified() => {}
                            () = clock::sleep(POWER_POLL) => {}
                        }
                        continue;
                    }
                    Ok(out) => {
                        // the files have nothing left this pass: the history's commits, through the same chains and
                        // gates (§11B)
                        match self.history_pass(&mut slots).await {
                            Ok(b) if b.embedded > 0 => {
                                self.publish(Tier2::Running);
                                // the commits' vectors are vectors written too
                                self.status.send_modify(|s| s.embedded += b.embedded as u64);
                                sent = true;
                            }
                            Ok(b) if b.held => {
                                self.publish(hold.unwrap_or(Tier2::Waiting(Wait::Battery)));
                                tokio::select! {
                                    () = self.wake.notified() => {}
                                    () = clock::sleep(POWER_POLL) => {}
                                }
                                continue;
                            }
                            Ok(b) => {
                                if let Some(why) = out.down.or(b.waiting) {
                                    self.publish(Tier2::failed(Fault::Down(why)));
                                }
                            }
                            Err(err) => self.publish(Tier2::failed(Fault::Store(err.to_string()))),
                        }
                    }
                    Err(err) => self.publish(Tier2::failed(Fault::Store(err.to_string()))),
                }
                break;
            }
            if !sent {
                self.end_now().await;
                // (unreferenced vectors are the caches' to collect: their hourly sweep)
                let now = clock::now();
                let mut due = slots.iter().filter_map(|s| s.chain.next_due(now)).min();
                if slots.is_empty() {
                    // no chain formed: no backoff to wait out, so ask the sources again after a while
                    due = Some(PROBE_POLL);
                }
                let pass = saman::lock(&self.pass).clone();
                match pass {
                    // a failure says when it is tried again: when a down source is due, else after RETRY
                    Tier2::Failed { reason, .. } => {
                        let wait = due.unwrap_or(hrafn::state::RETRY);
                        due = Some(wait);
                        self.publish(Tier2::Failed {
                            reason,
                            retry_at: Some(now + wait),
                        });
                    }
                    _ if slots.is_empty() => self.publish(Tier2::Waiting(Wait::NoSource(None))),
                    _ => self.publish(Tier2::Idle),
                }
                self.until_missing(due).await;
                // the retry: running again until the pass says otherwise
                if matches!(*saman::lock(&self.pass), Tier2::Failed { .. }) {
                    self.publish(Tier2::Running);
                }
            }
        }
    }

    /// One round of the history's backfill over SLOTS (nothing when the history was never opened).
    async fn history_pass(
        &self,
        slots: &mut [Slot],
    ) -> Result<super::history::Backfill, ProjectError> {
        let Some(h) = self.history_opened() else {
            return Ok(Default::default());
        };
        for s in slots.iter() {
            self.history_hold(&h, &s.cache).await?;
        }
        Ok(h.backfill(slots, clock::now(), HISTORY_BATCH).await?)
    }

    /// Waits until a wake finds a key missing for a source that answers, or until DUE (a source that is down is
    /// asked again when its backoff is over). A wake is only a hint: `Notify` keeps one sent while tier 2 was not
    /// waiting (a refresh, `index now` read before its wake), so one that finds nothing to do leaves tier 2 where it
    /// is, idle, and ends an `index now`, rather than taking it back to its gates.
    ///
    /// A watched project's saves are its own to settle here (Hrafn Task 35): the watcher's events are taken as they
    /// arrive, and a save that has settled (its quiet period run, [`Inner::quiet_in`]) is refreshed at once (its keys
    /// are the dirty set), with no tick from outside.
    async fn until_missing(self: &Arc<Self>, due: Option<Duration>) {
        let end = due.map(|d| clock::now() + d);
        let mut arrivals = self.arrived.subscribe();
        loop {
            // read twice: here only to choose how long to wait, after the wait for whether to take events (a watcher
            // set while this waited has events a wake's round must take)
            let watching = saman::lock(&self.events).is_some();
            let left = end.map(|e| e.saturating_duration_since(clock::now()));
            if left.is_some_and(|l| l.is_zero()) {
                return;
            }
            // the watcher's event wakes it; by time alone only the quiet period a taken event still has to run, and DUE
            let quiet = if watching {
                self.quiet_in().await.ok().flatten()
            } else {
                None
            };
            let timer = [left, quiet].into_iter().flatten().min();
            let woken = tokio::select! {
                () = self.wake.notified() => true,
                () = async {
                    match timer {
                        Some(d) => clock::sleep(d).await,
                        None => std::future::pending().await,
                    }
                } => false,
                () = async {
                    if !watching || arrivals.changed().await.is_err() {
                        std::future::pending::<()>().await;
                    }
                } => false,
            };
            let watched = saman::lock(&self.events).is_some();
            if watched {
                match self.take_events(&SETTLE).await {
                    Ok(Some(due)) => match self.refresh_locked(Some(due_cause(&due)), None).await {
                        Ok(_) if self.has_fresh().await => return,
                        Ok(_) => {}
                        Err(e) => tracing::warn!(
                            "search: tier 1 after a save in {}: {e}",
                            self.root.display()
                        ),
                    },
                    Ok(None) => {}
                    Err(e) => tracing::warn!(
                        "search: the watcher's events of {}: {e}",
                        self.root.display()
                    ),
                }
            }
            if !woken {
                continue;
            }
            for e in self.sources() {
                // a store error is the pass's to report
                if let Ok(id) = e.probe().await
                    && let Ok(cache) = self.cache_held(&id).await
                    && !matches!(hrafn::missing(&self.store, &cache, 1).await, Ok(k) if k.is_empty())
                {
                    return;
                }
                // the history's keys wake it too
                if let (Ok(id), Some(h)) = (e.probe().await, self.history_opened())
                    && let Ok(cache) = self.cache_held(&id).await
                    && !matches!(h.missing(&cache, 1).await, Ok(k) if k.is_empty())
                {
                    return;
                }
            }
            self.end_now().await;
        }
    }

    /// `index now` ends: nothing is missing.
    async fn end_now(&self) {
        if let Err(e) = self.set_now(false).await {
            tracing::warn!(
                "search: the end of `index now` in {} is not kept: {e}",
                self.root.display()
            );
        }
    }
}
