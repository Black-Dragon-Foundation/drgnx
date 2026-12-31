//! One project's index in the hub: its store, tier 1 (the file list and the rebuilt rows) and tier 2 (vectors, from
//! each embedder, between gates).
//!
//! - **Identity.** The store is `<state>/code/<id>.db`, `id` the first 16 hex characters of the sha256 of the main
//!   worktree's real path. A linked worktree maps to its main checkout (`git rev-parse --git-common-dir`), so worktree
//!   agents search main's store.
//! - **The deny-list.** A root `DenyList::check_root` refuses is refused before any file is listed; inside an allowed
//!   root, every file is checked again on its way into the list, against the hub's list as it is then. What the stores
//!   have of a file that the list names now goes at the open (`denied`), before anything answers.
//! - **Tier 1** is the store's (`hrafn::state`): a watcher's save marks its path dirty in the store at once, a git
//!   change or an overflow makes a pass over everything due, and [`Project::run_due`] runs the pass the store says is due
//!   (git after `index.lock` and 2 s of quiet, a save after [`SAVE_DEBOUNCE`], 100 ms, a pass a kill cut at once, a
//!   failed one at its retry). The project's driver ([`Project::start_driver`]) calls it when the watcher tells of
//!   something and when a time comes; tier 2 takes no events. An open lists nothing: it makes a pass over everything due,
//!   which finds what changed while the hub was down. Without watches, [`Project::fresh_for_query`] diffs the blobs at
//!   query time. [`Project::refresh_now`] runs a pass now.
//! - **Whether the rows are as new as the files** is the record's to say (`track`), for the main checkout and each
//!   worktree, and nobody else's: the watch, the events and the listings are its inputs, and a query asks it (`gate`).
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

mod denied;
mod events;
mod flight;
mod fresh;
mod gate;
mod history;
mod overlays;
mod pace;
mod pressure;
pub mod probes;
mod run;
mod standing;
mod tier1;
pub mod tier2;
mod track;
mod user;
mod watcher;

pub use fresh::{FreshEmbed, FreshWhy};
pub use pressure::{Slow, wire as store_pressure_wire};
pub use track::{Doubt, TreeState, UnwatchedWhy};

use super::caches::Caches;
use super::engine_pool::{EnginePool, PoolTokens};
use super::history::{Filter, History, HistoryStatus, SyncReport};
use super::manage::{META_STATE, PauseWhy, RootState, UserSet, UserState};
use super::send::Gate;
use super::sources::{
    ChainEntry, DocSource, FillOutcome, Item, Sends, Slot, Source, SourceChain, run_pass_with,
};
use super::{DocEmbedder, power};
use crate::clock;
use crate::host::{Unknown, WhichProject};
use hrafn::state::{Cause, Due, Pass, Settle};
use hrafn::{
    CodeStore, Config, Found, Git, GitCli, Lag, Refresh, StoreError, VectorCache, WatchEvent,
};
use hrafn_embed::fingerprint::Identity;
use norn::deny::{After, DenyList, RootVerdict, SharedDeny, Sieve, Verdict};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
#[cfg(feature = "test-hooks")]
use std::sync::mpsc::Sender;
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
/// No quiet period: what waits for a pass at all. The quiet period is for passes that nobody waits for, so a query's gate
/// applies none.
const NOW: Settle = Settle {
    save: Duration::ZERO,
    git: Duration::ZERO,
};
/// The most keys of the dirty set one fresh step reads.
pub const FRESH_KEYS: u32 = 256;
/// The most keys one query-time fresh step starts (`Project::embed_dirty`): a larger dirty set (a worktree that differs
/// from the base in thousands of files) is tier 2's, and the answer says what lags. It is a bound in keys, as
/// `search.fresh-ms` is one in time.
pub const FRESH_QUERY_KEYS: usize = 32;
/// `search.fresh-ms`'s default: how long a query may embed the dirty set (Task 33: one key is 22 ms on an RX 7900 XTX
/// and 58 ms on an RTX 2060, so a few keys fit).
pub const FRESH_MS: Duration = Duration::from_millis(150);
/// The most differences the query-time diff names before it refreshes everything.
pub const DIFF_LIMIT: usize = 2000;
/// Worktree overlays a project holds rows for (resident trees); the least recently used one goes first.
pub const RESIDENT_CAP: usize = 16;
/// How long one query waits in all for its rows to be brought up to the checkout (the watcher's proof, a small pass, a
/// worktree's check): each wait ends with its event, and past this time the answer is of the rows that there are and says
/// what lags. It is long enough for the row of a file that was saved now, and it is never spent on longer work: while a job
/// of tier 1 runs that is older than this, the query does not wait for tier 1 at all.
pub const GATE_WAIT: Duration = Duration::from_millis(150);
/// The same wait of a request that wants the pass itself and not a quick answer ([`Project::fresh_for_query`]: an import of
/// vectors, which needs the keys of the files as they are).
pub const PASS_WAIT: Duration = Duration::from_secs(2);
/// A tree unused this long loses its rows (it seeds again on its next use).
pub const TREE_IDLE: Duration = Duration::from_secs(14 * 24 * 3600);
/// How often removed and idle trees are swept.
pub const TREE_SWEEP: Duration = Duration::from_secs(3600);

/// Which view answers a query about a root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewOf {
    pub view: hrafn::View,
    /// The linked worktree's key (history's `WorktreeId`); none for the main checkout.
    pub worktree: Option<String>,
    /// Where the view's files are read (`now`): the tree's root, or the main checkout's.
    pub root: PathBuf,
    /// The checkout that is asked about. The texts that are not on disk are always its own: while its tree is `seeding`, the
    /// files of the answer are the main checkout's (`root`), and the unsaved text there is of another tree.
    pub checkout: PathBuf,
    /// The tree's state; none for the main checkout. While `seeding`, `view` is the base.
    pub state: Option<TreeState>,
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
    pub state: TreeState,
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
    door: &(impl WhichProject + ?Sized),
    root: &Path,
) -> Result<(PathBuf, String), Unknown> {
    let who = door.which_project(root).await?;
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

/// The main checkout as the watcher's tree: the checkout BASE, which can be a linked worktree of the project at MAIN.
fn main_spec(b: &saman::Blocking, base: &Path, main: &Path) -> hrafn::TreeSpec {
    match stofn::gitdirs::git_dirs(b, base) {
        Some((gitdir, _)) if base != main => hrafn::TreeSpec {
            key: hrafn::MAIN_TREE.into(),
            root: base.to_path_buf(),
            gitdir,
        },
        _ => hrafn::TreeSpec::main(main),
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
    let dir = if eitri::fs::is_dir(b, &dot) {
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
    eitri::fs::present(b, dir.join("index.lock"))
}

/// What a project is opened with.
pub struct ProjectSpec {
    /// Any checkout of the project: a linked worktree means its main checkout.
    pub root: PathBuf,
    /// The hub's state directory.
    pub state: PathBuf,
    /// The state's vector caches, shared by every project of it.
    pub caches: Arc<Caches>,
    /// The hub's deny-list: the one that is shared, never a copy of it.
    pub deny: SharedDeny,
    /// The hub's parser set holder: the store's passes chunk with the set in use at each pass.
    pub parsers: Arc<hrafn::chunk::Parsers>,
    /// Who knows which project the root is in, and so its store.
    pub door: Arc<dyn WhichProject>,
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
    /// The user's deny file has a problem, or this process has no list from its hub: no project opens until there is one.
    NoDenyList(norn::deny::NoList),
    Io(io::Error),
    Store(StoreError),
}

impl std::fmt::Display for ProjectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProjectError::Denied(why) => write!(f, "the project root is refused: {why}"),
            ProjectError::NoDenyList(why) => write!(f, "{why}"),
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
    /// A disk of the stores is slow (its pressure, [`urdr::disk`]): `elevated` holds tier 2, `saturated` holds it even for
    /// `index now`. It ends when the disk's reading moves, or when the reading is older than [`urdr::pressure::STALE`].
    StoreSlow(Slow),
    /// Nothing may be sent under the deny-list as it is: the user bypasses a problem of it
    /// ([`norn::deny::SharedDeny::bypass`]), another one is in force and the project has not followed it yet, or no look has an
    /// answer.
    DenyList,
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
    /// A vector cache has a writer already (another hub that is leaving, or this process's earlier project): the
    /// holder's release is the event that tries again ([`hrafn::VectorCache::writer_released`]), no clock.
    CacheHeld(String),
    /// Every source of a chain with work is down: the last one's reason.
    Down(String),
}

impl Fault {
    /// What the failure says, in words.
    pub fn detail(&self) -> &str {
        match self {
            Fault::Store(s) | Fault::Cache(s) | Fault::CacheHeld(s) | Fault::Down(s) => s,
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
    /// A re-diff: a git event, a lost event, new rules, or a query whose needs the rows do not have.
    Check,
    /// Re-check these paths: the hints that the step with this number took from the watcher.
    Recheck {
        paths: Vec<String>,
        step: u64,
    },
}

/// What tier 1 does in its turn.
enum Turn {
    /// A pass over the files listed in the turn, for this cause (none: the store and the commit say it).
    Pass(Option<Cause>),
    /// These files were listed before the turn: a pass when the rows differ from them or something waits for one.
    Diff(Seen),
}

/// The jobs of a tree in the hub. What is known of its watch and of the age of its rows is the record's ([`track`]).
#[derive(Default)]
struct Live {
    /// Jobs of the tree in flight (seed, check, re-checks): the gate waits for none.
    jobs: u32,
    /// A seed or check runs.
    busy: bool,
    /// A check was asked for while one ran: it runs again after.
    again: bool,
    checks: u64,
    last: Option<hrafn::overlay::Seed>,
}

#[derive(Default)]
struct Hold {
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
    /// The fingerprints (hex) whose cache was told the store's live key set, each with the store's version then
    /// (a write since, a worktree's rows too, makes it a miss and the set is told again).
    held: Mutex<HashMap<String, urdr::Version>>,
    /// The hub's deny-list since the look that let the project open, read at each check.
    deny: After,
    /// What may go to a source, and the list that the rows hold to: the one of the open, then each one that the hub let the
    /// project stay open under ([`Project::follow_list`]).
    sends: Arc<Sends>,
    config: Config,
    /// Tier 2's sources: the spec's embedders, and what [`Project::add_sources`] added.
    sources: Mutex<Vec<Arc<dyn Source>>>,
    /// `search.battery-engine`: the local sources run on battery.
    battery_engine: std::sync::atomic::AtomicBool,
    /// The engine owner's snapshots (none until [`Project::set_engine_view`]): when the `embed` chain names the engine and
    /// it is no source, tier 2's state reads why from here at each derivation, so nothing about the engine is copied.
    engine_view: Mutex<Option<super::engine_owner::EngineView>>,
    /// The `embed` chain names the local engine (written with the sources by [`Project::set_sources`]).
    names_engine: std::sync::atomic::AtomicBool,
    /// Open files, edited files (newest first) and the git recency of the paths, for the order of work (MP-14).
    open_paths: Mutex<Vec<String>>,
    recent_paths: Mutex<Vec<String>>,
    recency: Mutex<Option<Vec<String>>>,
    /// Each fingerprint's chain as the last pass left it, for `search/status`.
    chains: Mutex<Vec<(String, Vec<ChainEntry>)>>,
    power_root: PathBuf,
    /// The hub's state directory: the disk floor is its filesystem's.
    state_dir: PathBuf,
    gate: Mutex<Hold>,
    /// What is not a fact of tier 2's state: the failure count and the floor's backoff ([`tier2::Core`]).
    core: Mutex<tier2::Core>,
    /// The remote sources whose probe failed, each with its backoff.
    probes: Mutex<probes::Probes>,
    /// The host sends power events ([`Project::watch_host`]): a hold on the battery then waits for one, with no clock.
    host_watched: std::sync::atomic::AtomicBool,
    /// What the user set (`search/pause`, `resume`, `stop`, `index now`), as the store's `index_state` keeps it.
    user: Mutex<UserSet>,
    /// Runs the changes of [`Inner::user`] and of its row in the store, one at a time (`user.rs`, the one writer).
    user_turns: saman::ordered::Ordered,
    /// How many times `index now` was asked for since the project opened: a look that is older than the last ask does not
    /// end it. Counted in a turn of `user_turns`.
    now_asks: std::sync::atomic::AtomicU64,
    wake: Notify,
    /// A thread waits for a cache writer's release ([`Inner::watch_writer`]): one at a time.
    writer_watch: std::sync::atomic::AtomicBool,
    /// What tier 2's loop did last (its one writer): one input of [`Inner::tier2_state`].
    pass: Mutex<Tier2>,
    /// [`Inner::tier2_state`] as of its inputs' last change, sent to every reader.
    status: watch::Sender<Status>,
    /// The root state on the bus: its owner (a `Volatile`, since the state is the hub's memory plus the user's bit) and
    /// the state last published. Only [`Inner::announce`] writes the second, and it publishes under its lock.
    state_bus: std::sync::OnceLock<(straumr::Volatile, Mutex<Option<RootState>>)>,
    /// Runs tier 1's passes, a worktree's seed or check and the drop of a tree, one at a time.
    tier1: saman::ordered::Ordered,
    /// The project's own stop tree: tier 1's owner and the user state's start in it when the project opens,
    /// [`Project::close`] ends it.
    owners: saman::tree::Tree,
    /// Runs the step that takes the watcher's events and writes them to the store, one at a time and each to its end
    /// ([`Inner::take_events`]): no caller sees a store without events that another has taken.
    taking: saman::ordered::Ordered,
    /// The stop tree of [`Inner::taking`] alone: [`Project::close`] ends it before it collects the trees' jobs, because a
    /// step starts them.
    intake: saman::tree::Tree,
    /// What the last step took and could not write; the next step writes it first. Only a step writes it.
    untaken: Mutex<events::Taken>,
    /// The record of each tree, with the queue of the watcher's events not taken yet: the one owner of what is current. A
    /// thread owns the blocking read of the watcher's stream and pushes here (see [`Project::watch`]).
    tracks: track::Tracks,
    /// Counts the events pushed and the cookies that came back: each waiter holds a receiver.
    arrived: watch::Sender<u64>,
    /// When the driver may list again.
    pace: Mutex<pace::Pace>,
    /// The project's one watcher, which more trees (worktrees) join.
    watcher: Mutex<Option<Arc<hrafn::ProjectWatch>>>,
    /// Others reading the same events (the follower of the refs): each event is copied to them as a step takes it.
    taps: Mutex<Vec<std::sync::mpsc::Sender<WatchEvent>>>,
    /// The worktree overlays' state in the hub, by tree.
    trees: Mutex<HashMap<hrafn::TreeId, Live>>,
    /// The trees' running work (seeds, checks, re-checks, sweeps).
    jobs: Mutex<Vec<crate::clock::Spawned<()>>>,
    /// The tasks the project owns for its whole life (its driver, its anchor check, the typing hold's timer): ended by
    /// [`Project::close`], which waits for each.
    owned: Mutex<Vec<crate::clock::Spawned<()>>>,
    /// Asks the index's merger (a task of `owned`, started by the first ask) to look for merges: what a pass, a save or
    /// a tree's job wrote asks, and the pass never waits for the merges ([`Inner::merge_soon`]).
    merge_kick: Notify,
    /// How many asks were made, and (in `merge_done`) the count the merger had read when it began its last look: a look
    /// covers every commit before its count, so `merged` waits for `merge_done` to reach the asks made before it.
    merge_asked: std::sync::atomic::AtomicU64,
    merge_done: watch::Sender<u64>,
    /// How many times the merger gave the free pages back.
    #[cfg(feature = "test-hooks")]
    merge_trims: std::sync::atomic::AtomicU64,
    /// The merger task is started.
    merger_started: std::sync::atomic::AtomicBool,
    /// [`Project::close`] has begun: a thread that polls for it ends.
    ending: std::sync::atomic::AtomicBool,
    /// The sequence of the saves the main checkout's watcher gave (it only grows): a save's, and a pass's mark.
    save_seq: std::sync::atomic::AtomicU64,
    /// When the trees were last swept.
    swept: Mutex<Option<stund::Instant>>,
    /// Changes when a tree's job ends: the gate waits on it.
    idle: watch::Sender<u64>,
    /// The watcher's cookies that came back and no gate has taken yet: (tree key, id).
    cookies: Mutex<HashSet<(String, u64)>>,
    /// Worktree overlays held ([`RESIDENT_CAP`] unless [`Project::set_resident_cap`] moved it).
    resident_cap: std::sync::atomic::AtomicUsize,
    /// How long a query waits for the gate's checks ([`GATE_WAIT`] unless [`Project::set_gate_wait`] moved it).
    gate_wait: Mutex<Duration>,
    /// The base gate's listings: the asks of a burst share them (`flight.rs`).
    listings: flight::Flight,
    /// Directories Hrafn watches at most: half of `max_user_watches`.
    watch_budget: Mutex<Option<usize>>,
    /// What the base's last listing read: the next reads and hashes only the files whose status moved.
    listing: hrafn::files::Listing,
    /// The project's history index (§11B), opened on first use.
    history: tokio::sync::OnceCell<Arc<History>>,
    /// The fingerprints (hex) whose cache holds the history's keys as of its last read.
    history_held: Mutex<HashSet<String>>,
    /// A read of the history brought new commits: tier 2's next round starts its history cursors again.
    history_new: std::sync::atomic::AtomicBool,
    /// `search.history-vectors`: off, no commit message is sent. Its one writer is [`Project::set_history_vectors`].
    history_vectors: Arc<std::sync::atomic::AtomicBool>,
    /// The query-time fresh steps that run, by the cache's fingerprint (hex): each ends by sending true. A question
    /// that finds one waits for it within its limit and starts no second one over the same keys ([`Project::embed_dirty`]).
    fresh_flights: Mutex<HashMap<String, watch::Receiver<bool>>>,
    #[cfg(feature = "test-hooks")]
    permits: Option<Arc<tokio::sync::Semaphore>>,
    /// Test-hooks: the limits the stores judge their disk by ([`ProjectSpec::test_pressure`]).
    #[cfg(feature = "test-hooks")]
    test_pressure: Option<urdr::pressure::Limits>,
    /// Test-hooks: holds tier 2 between the state a round says and its wait ([`Project::hold_rounds`]).
    #[cfg(feature = "test-hooks")]
    round_hold: Mutex<Option<Arc<RoundHold>>>,
    /// Test-hooks: holds the next step that takes the watcher's events between the take and the write
    /// ([`Project::hold_events`]).
    #[cfg(feature = "test-hooks")]
    events_hold: Mutex<Option<Arc<RoundHold>>>,
    /// Test-hooks: the next step that takes the watcher's events ends with a store error after the take
    /// ([`Project::fail_events_once`]).
    #[cfg(feature = "test-hooks")]
    events_fail: std::sync::atomic::AtomicBool,
    /// Test-hooks: holds the watcher's reader between the next event it has and the wake for it ([`Project::hold_wake`]).
    #[cfg(feature = "test-hooks")]
    wake_hold: Mutex<Option<(Sender<()>, Receiver<()>)>>,
    /// Test-hooks: holds the next pass of tier 1 between its listing and the rest ([`Project::hold_pass`]).
    #[cfg(feature = "test-hooks")]
    pass_hold: Mutex<Option<Arc<RoundHold>>>,
    /// Test-hooks: holds the next listing of a query's gate before its turn of tier 1 ([`Project::hold_listing`]).
    #[cfg(feature = "test-hooks")]
    listing_hold: Mutex<Option<Arc<RoundHold>>>,
    /// Test-hooks: holds the next pass of tier 1 between its last batch and its end ([`Project::hold_pass_end`]).
    #[cfg(feature = "test-hooks")]
    pass_end_hold: Mutex<Option<Arc<RoundHold>>>,
    /// An answer named a lag of the pass, and no change of the store has told its end since ([`Inner::settle`]).
    lag_told: std::sync::atomic::AtomicBool,
    /// How often [`Inner::settle`] ran: an answer whose lag was read before the last one is told at once.
    settles: std::sync::atomic::AtomicU64,
    /// The last turn of tier 1 failed: a failure that repeats is told once.
    turn_failed: std::sync::atomic::AtomicBool,
    /// Test-hooks: holds the next drop of a worktree between its choice and its turn ([`Project::hold_drop`]).
    #[cfg(feature = "test-hooks")]
    drop_hold: Mutex<Option<Arc<RoundHold>>>,
    /// Test-hooks: holds the next opening of a worktree before it writes the tree's row ([`Project::hold_open`]).
    #[cfg(feature = "test-hooks")]
    open_hold: Mutex<Option<Arc<RoundHold>>>,
    /// Test-hooks: the next job of a worktree fails ([`Project::fail_tree_job_once`]).
    #[cfg(feature = "test-hooks")]
    tree_fail: std::sync::atomic::AtomicBool,
    /// Test-hooks: holds the next job of a worktree at its begin ([`Project::hold_tree_job`]).
    #[cfg(feature = "test-hooks")]
    tree_hold: Mutex<Option<Arc<RoundHold>>>,
    /// Test-hooks: the last thing that a stop or the close of the project had to wait for ([`Project::end_waits`]).
    #[cfg(feature = "test-hooks")]
    end_waits: watch::Sender<Option<EndWait>>,
    /// Tier 2's loop, when it runs.
    tier2_task: Mutex<Option<crate::clock::Spawned<()>>>,
    /// When the job began that has tier 1's turn now; none between two jobs. [`Inner::in_turn`] alone writes it.
    turn_began: Arc<Mutex<Option<stund::Instant>>>,
    /// The worktrees (by key) that are being opened: one opening for each ([`Inner::open_soon`]).
    opening: Mutex<HashSet<String>>,
}

/// What a stop or the close of a project waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndWait {
    /// The tasks that were asked to end: tier 2, the worktrees' jobs, the project's own tasks.
    Tasks,
    /// Tier 1's owner and the user state's, each with the job that runs.
    Owners,
}

/// Test-hooks: a hold at one place of the project's work: where a round of tier 2 has said its state and does not wait yet
/// ([`Project::hold_rounds`]), or where the watcher's events are taken and not written yet ([`Project::hold_events`]). A
/// test that acts there forces the order that a loaded machine gives by itself.
#[cfg(feature = "test-hooks")]
pub struct RoundHold {
    /// How many rounds came to the hold.
    reached: watch::Sender<usize>,
    go: tokio::sync::Semaphore,
}

#[cfg(feature = "test-hooks")]
impl RoundHold {
    /// Until the N-th round is at the hold (or was).
    pub async fn reached(&self, n: usize) {
        let mut rx = self.reached.subscribe();
        // the sender is this hold's own: it lives as long as the wait
        assert!(rx.wait_for(|r| *r >= n).await.is_ok(), "the hold is gone");
    }

    /// Lets one round go on.
    pub fn let_go(&self) {
        self.go.add_permits(1);
    }

    /// A round comes to the hold and waits for [`RoundHold::let_go`].
    async fn pass(&self) {
        self.reached.send_modify(|r| *r += 1);
        if let Ok(permit) = self.go.acquire().await {
            permit.forget();
        }
    }
}

impl Inner {
    /// TASKS asked to end, all of them first, then waited for together: when this returns, each future is dropped, and with
    /// it all it held of the project.
    ///
    /// The wait ends by itself: a task that was asked to end is dropped at its next await, and none of these tasks closes a
    /// project, so none waits for the caller.
    async fn end_tasks(&self, tasks: Vec<crate::clock::Spawned<()>>) {
        // the first poll of each `stop` asks its task to end
        let mut ends: Vec<_> = tasks.iter().map(|t| Box::pin(t.stop())).collect();
        let all = std::future::poll_fn(|cx| {
            ends.retain_mut(|end| match end.as_mut().poll(cx) {
                std::task::Poll::Pending => true,
                std::task::Poll::Ready(r) => {
                    // a cancelled task is the end asked for
                    if r.as_ref()
                        .is_err_and(|e| e.kind() != villa::Kind::Cancelled)
                    {
                        annall::done(r, "project");
                    }
                    false
                }
            });
            match ends.is_empty() {
                true => std::task::Poll::Ready(()),
                false => std::task::Poll::Pending,
            }
        });
        self.waited(EndWait::Tasks, all).await;
    }

    /// END, awaited by a stop or the close of the project. Test-hooks: WHAT is told when END is not over at the first look.
    async fn waited<F: Future>(&self, what: EndWait, end: F) -> F::Output {
        tracing::trace!("search: the end of {}: {what:?}", self.root.display());
        #[cfg(feature = "test-hooks")]
        let mut end = std::pin::pin!(end);
        #[cfg(feature = "test-hooks")]
        {
            let first = std::future::poll_fn(|cx| std::task::Poll::Ready(end.as_mut().poll(cx)));
            if let std::task::Poll::Ready(out) = first.await {
                return out;
            }
            self.end_waits.send_replace(Some(what));
        }
        end.await
    }
}

impl Drop for Inner {
    /// Only asks: the owners end by themselves, and nothing waits for them here ([`Project::close`] waits).
    fn drop(&mut self) {
        self.tier1.stop();
        self.user_turns.stop();
        self.taking.stop();
    }
}

/// One project's index. Dropping it stops tier 2; its workers exit when their stdin closes.
pub struct Project {
    inner: Arc<Inner>,
}

impl Drop for Project {
    fn drop(&mut self) {
        // every task of the project holds the project (`follow` waits on a view whose sender the project's own caches
        // keep): a task left running keeps the caches, and their writer locks, for good
        let held = saman::lock(&self.inner.tier2_task).take();
        let jobs: Vec<_> = std::mem::take(&mut *saman::lock(&self.inner.jobs));
        let owned: Vec<_> = std::mem::take(&mut *saman::lock(&self.inner.owned));
        for h in held.iter().chain(jobs.iter()).chain(owned.iter()) {
            h.abort();
        }
    }
}

impl Project {
    /// Opens (creating) the project's store; refuses a root the deny-list refuses, before anything is listed.
    pub async fn open(spec: ProjectSpec) -> Result<Project, ProjectError> {
        // one list for the whole open; the hub opens the project again when the list moves
        let looked = spec.deny.look().await;
        let list = looked.search().map_err(ProjectError::NoDenyList)?;
        let refused = async |root: PathBuf| {
            let list = list.clone();
            match saman::blocking::FS
                .run("muninn-deny-root", move |b| list.check_root(b, &root))
                .await?
            {
                RootVerdict::Denied { why } => Err(ProjectError::Denied(why)),
                RootVerdict::Allowed | RootVerdict::Contains { .. } => Ok(()),
            }
        };
        refused(spec.root.clone()).await?;
        let (root, id) = project_id(&*spec.door, &spec.root)
            .await
            .map_err(|e| io::Error::other(e.to_string()))?;
        refused(root.clone()).await?;
        // the base: another checkout of this project when the setting names one, else the main checkout
        let base = match spec.base {
            Some(b) => {
                let b2 = b.clone();
                let real = crate::clock::blocking(move |b| eitri::fs::canonicalize(b, &b2).ok())
                    .await
                    .ok()
                    .flatten();
                let same = match real {
                    Some(real) => {
                        // not known now: no open on another base, which would build the whole index again
                        let (of, _) = project_id(&*spec.door, &real).await.map_err(|e| {
                            let base = b.display();
                            io::Error::other(format!("the project of search.base {base}: {e}"))
                        })?;
                        (of == root).then_some(real)
                    }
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
        let user_turns = saman::ordered::Ordered::in_tree(&owners, "search-user");
        let intake = saman::tree::Tree::strict("search-intake", saman::tree::Mode::InOrder);
        let taking = saman::ordered::Ordered::in_tree(&intake, "search-events");
        let p = Project {
            inner: Arc::new(Inner {
                root,
                base,
                id,
                store,
                caches: spec.caches,
                held: Mutex::new(HashMap::new()),
                deny: looked.after(),
                sends: Arc::new(Sends::new(spec.deny, list.clone())),
                config: spec.config,
                sources: Mutex::new(
                    spec.embedders
                        .into_iter()
                        .map(|e| Arc::new(DocSource::new(e)) as Arc<dyn Source>)
                        .collect(),
                ),
                battery_engine: false.into(),
                engine_view: Mutex::new(None),
                names_engine: false.into(),
                open_paths: Mutex::new(Vec::new()),
                recent_paths: Mutex::new(Vec::new()),
                recency: Mutex::new(None),
                chains: Mutex::new(Vec::new()),
                power_root: spec.power_root,
                state_dir: spec.state.clone(),
                gate: Mutex::new(Hold::default()),
                core: Mutex::new(tier2::Core::new()),
                probes: Mutex::new(probes::Probes::new()),
                host_watched: false.into(),
                user: Mutex::new(user),
                user_turns,
                now_asks: 0.into(),
                wake: Notify::new(),
                writer_watch: false.into(),
                pass: Mutex::new(Tier2::Waiting(Wait::User)),
                status,
                state_bus: std::sync::OnceLock::new(),
                tier1,
                owners,
                taking,
                intake,
                untaken: Mutex::default(),
                tracks: track::Tracks::new(),
                arrived: watch::channel(0).0,
                pace: Mutex::default(),
                watcher: Mutex::new(None),
                taps: Mutex::new(Vec::new()),
                trees: Mutex::new(HashMap::new()),
                jobs: Mutex::new(Vec::new()),
                owned: Mutex::new(Vec::new()),
                merge_kick: Notify::new(),
                merge_asked: 0.into(),
                merge_done: watch::channel(0).0,
                #[cfg(feature = "test-hooks")]
                merge_trims: 0.into(),
                merger_started: false.into(),
                ending: false.into(),
                save_seq: last_save.into(),
                swept: Mutex::new(None),
                idle: watch::channel(0).0,
                cookies: Mutex::new(HashSet::new()),
                resident_cap: RESIDENT_CAP.into(),
                gate_wait: Mutex::new(GATE_WAIT),
                listings: flight::Flight::new(),
                watch_budget: Mutex::new(None),
                listing: Default::default(),
                history: tokio::sync::OnceCell::new(),
                history_held: Mutex::new(HashSet::new()),
                history_new: std::sync::atomic::AtomicBool::new(false),
                history_vectors: Arc::new(std::sync::atomic::AtomicBool::new(true)),
                fresh_flights: Mutex::new(HashMap::new()),
                #[cfg(feature = "test-hooks")]
                permits: spec.test_permits,
                #[cfg(feature = "test-hooks")]
                test_pressure: spec.test_pressure,
                #[cfg(feature = "test-hooks")]
                round_hold: Mutex::new(None),
                #[cfg(feature = "test-hooks")]
                events_hold: Mutex::new(None),
                #[cfg(feature = "test-hooks")]
                events_fail: false.into(),
                #[cfg(feature = "test-hooks")]
                wake_hold: Mutex::new(None),
                #[cfg(feature = "test-hooks")]
                pass_hold: Mutex::new(None),
                #[cfg(feature = "test-hooks")]
                listing_hold: Mutex::new(None),
                #[cfg(feature = "test-hooks")]
                pass_end_hold: Mutex::new(None),
                lag_told: false.into(),
                settles: 0.into(),
                turn_failed: false.into(),
                #[cfg(feature = "test-hooks")]
                drop_hold: Mutex::new(None),
                #[cfg(feature = "test-hooks")]
                open_hold: Mutex::new(None),
                #[cfg(feature = "test-hooks")]
                tree_fail: false.into(),
                #[cfg(feature = "test-hooks")]
                tree_hold: Mutex::new(None),
                #[cfg(feature = "test-hooks")]
                end_waits: watch::channel(None).0,
                tier2_task: Mutex::new(None),
                turn_began: Arc::default(),
                opening: Mutex::new(HashSet::new()),
            }),
        };
        p.inner.restate();
        // edits may have happened while the hub was down: no event tells of them, and the commit may not have moved. So a pass
        // over everything is due, and each tree's record begins with a doubt. Nothing is listed here: a listing is only good
        // for an answer when it begins after the watch does
        let ready: Result<(), ProjectError> = async {
            // first, so nothing that the list or the settings keep out is in an answer
            p.inner.drop_kept_out(&list).await?;
            hrafn::state::mark_due(&p.inner.store, Cause::Startup, now_ms()).await?;
            Ok(())
        }
        .await;
        if let Err(e) = ready {
            // the project is not returned: it ends here, its stores closed, so the next open finds the files free
            p.close().await;
            return Err(e);
        }
        // the state's freed space is an event of this project's disk floor
        p.watch_space(p.inner.caches.freed_view());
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

    /// The config the project was opened with: what each listing of its files reads.
    pub(crate) fn config(&self) -> &Config {
        &self.inner.config
    }

    pub fn store(&self) -> &CodeStore {
        &self.inner.store
    }

    /// Tier 1's last pass when it failed, and when it is tried again at the latest, for `search/status`.
    pub async fn failed_pass(
        &self,
    ) -> Result<Option<runstav::methods::search::FailedPass>, ProjectError> {
        self.inner.failed_pass().await
    }

    /// The pressure of this project's stores, each as its thread last said it: the code store and the vector caches
    /// opened ([`store_pressure_wire`]).
    pub async fn store_pressures(&self) -> Vec<runstav::methods::hub::StorePressure> {
        let stores = self.inner.stores().await;
        // one reading of the clock for every store's age
        let now = clock::now();
        stores
            .iter()
            .map(|s| store_pressure_wire(&s.name, &s.disk.reading, now))
            .collect()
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

    /// Tier 1 now: the file list, and the rows of the files whose blob changed. Its cause is the store's: a first build,
    /// a git change (the commit moved since the last pass), else an edit.
    pub async fn refresh_now(&self) -> Result<Refresh, ProjectError> {
        // this turn always makes a pass
        Ok(self.turn(Turn::Pass(None)).await?.unwrap_or_default())
    }

    /// TURN in tier 1's queue; none when it found nothing to write.
    async fn turn(&self, turn: Turn) -> Result<Option<Refresh>, ProjectError> {
        self.inner.turn(turn).await
    }

    /// Changes when the watcher told of something: tier 1's driver waits on it, then runs [`run_due`](Self::run_due).
    pub fn arrivals(&self) -> watch::Receiver<u64> {
        self.inner.arrived.subscribe()
    }

    /// How long until [`run_due`](Self::run_due) has something to do by time alone: the quiet period a save or a git change
    /// still has to run, the retry of a failed pass or of events that the store refused, or the worktree sweep. None when
    /// only an event or a query can start it.
    pub async fn tick_in(&self) -> Result<Option<Duration>, ProjectError> {
        self.inner.tick_in().await
    }

    /// Tier 1's driver, the project's own task: it takes what the file watch noted when the watcher says so (an event), and
    /// runs the pass that is due when its time comes (a deadline that each new event moves), never by looking again. Its
    /// close ends it.
    pub fn start_driver(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let mut arrivals = self.arrivals();
        self.own_task(clock::spawn("search:driver", async move {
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
                            // timer: deadline — the quiet period of a taken save or git change, or a retry; a new event
                            // moves it
                            Some(d) => clock::sleep(d).await,
                            None => std::future::pending().await,
                        }
                    } => {}
                }
            }
        }));
    }

    /// Tier 1 when the watcher's events are due (or the index was never built).
    pub async fn run_due(&self) -> Result<Option<Refresh>, ProjectError> {
        self.inner.take_events().await?;
        self.sweep_when_due();
        match self.inner.due_now().await? {
            Some(cause) => self.turn(Turn::Pass(Some(cause))).await,
            None => Ok(None),
        }
    }

    /// The worktrees and the state's caches are swept once per [`TREE_SWEEP`], in a task of their own.
    fn sweep_when_due(&self) {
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

    /// The host's power moved (the host watch's event, or a stand-in's): tier 2 reads the host's facts again.
    pub fn host_changed(&self) {
        self.inner.wake.notify_one();
    }

    /// The deny-list that the project's rows hold to.
    pub fn judged(&self) -> Arc<DenyList> {
        self.inner.sends.judged()
    }

    /// The project stays open under LIST, which touches no file of it. Tier 2 goes on when it waited for that.
    pub fn follow_list(&self, list: Arc<DenyList>) {
        if self.inner.sends.follow(list) {
            self.inner.wake.notify_one();
            // tier 1's too: a pass that this list's arrival held (`StoreError::Held`) runs now
            self.inner.arrived.send_modify(|n| *n += 1);
        }
    }

    /// A look at the user's files has an answer again, and no other list: both tiers go on when they waited for that.
    pub fn list_answers(&self) {
        self.inner.wake.notify_one();
        // tier 1's too: a pass that a slow look held (`StoreError::Held`) runs now
        self.inner.arrived.send_modify(|n| *n += 1);
    }

    /// The state's own deletions freed disk space (a cache swept, a tree dropped, an index deleted): tier 2 looks at the
    /// disk floor again.
    pub fn space_freed(&self) {
        self.inner.wake.notify_one();
    }

    /// Tier 2 follows the host's events from now on: each change of MOVED is one [`Project::host_changed`]. WATCHED says
    /// that the host sends power events; with none, a hold on the battery arms one clock ([`tier2::UNWATCHED_POWER`]).
    pub fn watch_host(&self, moved: watch::Receiver<u64>, watched: bool) {
        self.inner
            .host_watched
            .store(watched, std::sync::atomic::Ordering::Relaxed);
        self.follow("search:host", moved);
    }

    /// Tier 2 follows the state's freed space from now on: each change of FREED is one [`Project::space_freed`].
    pub fn watch_space(&self, freed: watch::Receiver<u64>) {
        self.follow("search:space", freed);
    }

    /// A task of the project: each change of EVENTS wakes tier 2, which reads the facts again.
    fn follow(&self, name: &'static str, mut events: watch::Receiver<u64>) {
        let inner = self.inner.clone();
        self.own_task(clock::spawn(name, async move {
            while events.changed().await.is_ok() {
                inner.wake.notify_one();
            }
        }));
    }

    /// `search/index` with `now`: tier 2 runs on battery and on a busy machine too (not below the disk floor), until
    /// a look finds the index complete: each source answered, tier 1 has no work, and nothing is missing. Kept in the store
    /// with the user's state: a restart, a stop or a resume keeps it.
    pub async fn index_now(&self) -> Result<(), ProjectError> {
        self.inner.ask_now().await?;
        self.inner.wake.notify_one();
        Ok(())
    }

    /// Whether an `index now` still runs.
    #[cfg(feature = "test-hooks")]
    pub fn index_now_runs(&self) -> bool {
        self.inner.user_set().now
    }

    /// More sources for tier 2 (a lookup source, an engine): before [`start_tier2`](Self::start_tier2).
    pub fn add_sources(&self, more: Vec<Arc<dyn Source>>) {
        {
            let mut s = saman::lock(&self.inner.sources);
            s.extend(more);
        }
        saman::lock(&self.inner.probes).clear();
        self.inner.restate();
    }

    /// Tier 2's sources are SOURCES from now on, and WAIT why the engine is not among them (none: it is, or the chain
    /// names none): one transition, the project and tier 2 kept (a change of embedders or of the engine reopened the
    /// project and cut tier 2 off mid-batch).
    /// NAMES_ENGINE says the `embed` chain names the local engine: when it is no source, `state` says why (from the
    /// engine's view, [`Project::set_engine_view`]) if no other source can fill vectors. The next pass builds its chains
    /// from SOURCES (a fingerprint's chain keeps its backoff); a pass in flight finishes with the sources it took.
    pub fn set_sources(&self, sources: Vec<Arc<dyn Source>>, names_engine: bool) {
        {
            // the one writer of both, under the sources' lock: a reader never sees the one without the other
            let mut s = saman::lock(&self.inner.sources);
            *s = sources;
            self.inner
                .names_engine
                .store(names_engine, std::sync::atomic::Ordering::SeqCst);
        }
        // a new set of sources is asked at once, whatever backoff the old ones had
        saman::lock(&self.inner.probes).clear();
        self.inner.restate();
        self.inner.wake.notify_one();
    }

    /// The engine's owner's snapshots: tier 2's state follows them (the engine's reason is read from the view when the
    /// state is derived, never stored here).
    pub fn set_engine_view(&self, view: super::engine_owner::EngineView) {
        let mut changes = view.clone();
        *saman::lock(&self.inner.engine_view) = Some(view);
        self.inner.restate();
        let inner = self.inner.clone();
        // each snapshot of the owner is an event of this project's state: no timer, no poll
        self.own_task(clock::spawn("search:engine-view", async move {
            while changes.changed().await.is_ok() {
                inner.restate();
                inner.wake.notify_one();
            }
        }));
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
    pub fn set_token_count(&self, engine: Option<Arc<EnginePool>>) {
        let tokens = engine.map(|pool| {
            let gate = self.gate();
            Arc::new(PoolTokens { pool, gate }) as Arc<dyn hrafn::TokenCount>
        });
        self.inner.store.set_token_count(tokens);
    }

    /// The gate of this project's files' texts: what each send of one asks ([`super::send`]).
    pub fn gate(&self) -> Gate {
        Gate::of_project(self.inner.sends.clone())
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
    /// follow by git recency. A change that the watcher tells of a file also makes it a recently edited one.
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

    /// `search/index` goes on from a stop. A pause holds until [`resume`](Self::resume), also one that comes while this
    /// call is on its way: the look and the change are one step.
    pub async fn go_on(&self) -> Result<(), ProjectError> {
        if self.inner.lift_stop().await? {
            self.start_tier2();
            self.inner.wake.notify_one();
        }
        Ok(())
    }

    /// `search/stop`: the running build is cancelled now; what it finished stays. The watcher stays on: the next change
    /// or `search/index` goes on from there. Tier 2 has ended when this returns: it finishes the step it is in, and asks
    /// nothing of a source after that.
    pub async fn stop(&self) -> Result<(), ProjectError> {
        self.inner.set_user(UserState::Stopped).await?;
        let running = saman::lock(&self.inner.tier2_task).take();
        self.inner.end_tasks(running.into_iter().collect()).await;
        Ok(())
    }

    /// Every task of the project, taken from its owner: tier 2, the worktrees' jobs, and the project's own tasks.
    fn take_tasks(&self) -> Vec<crate::clock::Spawned<()>> {
        let mut tasks: Vec<_> = saman::lock(&self.inner.tier2_task)
            .take()
            .into_iter()
            .collect();
        tasks.append(&mut saman::lock(&self.inner.jobs));
        tasks.append(&mut saman::lock(&self.inner.owned));
        tasks
    }

    /// Whether [`Project::close`] was called.
    pub(super) fn is_ending(&self) -> bool {
        self.inner.ending.load(std::sync::atomic::Ordering::Acquire)
    }

    /// The project ends, and it is the one place that ends it: tier 2, the trees' running work and the project's own tasks
    /// end and are waited for, and the store's thread ends and is joined (on the blocking pool, never on a worker), whoever
    /// still holds a clone of this project or of its store. When this returns no task and no job of the project is left (a
    /// caller's own question may still read files, and finds the store closed), and the file is free: a project opened on it
    /// next has the only connection. A second call finds nothing to do.
    pub async fn close(&self) {
        self.inner
            .ending
            .store(true, std::sync::atomic::Ordering::Release);
        // the taps end with their channels
        saman::lock(&self.inner.taps).clear();
        // the step that runs ends first (what it writes needs the store, and it may start a tree's job, collected below);
        // events that come after it are found by the next open's first pass
        let ends = self.inner.intake.stop(&saman::Cancel::new()).await;
        if let Some((name, end)) = ends.iter().find(|(_, e)| !e.is_clean()) {
            tracing::warn!("search: {name} did not end cleanly: {end}");
        }
        self.inner.end_tasks(self.take_tasks()).await;
        // the watcher: its end can block, so on the blocking pool
        let watcher = saman::lock(&self.inner.watcher).take();
        annall::done(
            crate::clock::blocking(move |_b| {
                if let Some(w) = &watcher {
                    hrafn::Watch::end(&**w);
                }
            })
            .await,
            "project",
        );
        // tier 1's owner and the user state's: the job each runs finishes (it needs the store, still open), the ones queued
        // end. A worktree's job is one of tier 1's, so the blocking thread it runs on, which no abort ends, is waited for
        // here. The wait ends with that one job: a pass or a check of a tree, which needs the store and git, never this close
        let cancel = saman::Cancel::new();
        let owners = self.inner.owners.stop(&cancel);
        let ends = self.inner.waited(EndWait::Owners, owners).await;
        if let Some((name, end)) = ends.iter().find(|(_, e)| !e.is_clean()) {
            tracing::warn!("search: {name} did not end cleanly: {end}");
        }
        // the pass that ended there may have started the index's merger, after the first look at the tasks
        self.inner.end_tasks(self.take_tasks()).await;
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
        // what the project held is freed now: it goes back to the system
        tier1::give_back_free_pages().await;
    }

    /// The root's state as the user sees it: the user's pause or stop first, then what tier 2's one state says.
    pub fn state(&self) -> RootState {
        self.inner.root_state()
    }

    /// Test-hooks: from now on each round of tier 2 that has nothing to send stops after it said its state and before it
    /// waits, until the test lets it go ([`RoundHold`]).
    #[cfg(feature = "test-hooks")]
    pub fn hold_rounds(&self) -> Arc<RoundHold> {
        let hold = Arc::new(RoundHold {
            reached: watch::channel(0).0,
            go: tokio::sync::Semaphore::new(0),
        });
        *saman::lock(&self.inner.round_hold) = Some(hold.clone());
        hold
    }

    /// Test-hooks: the next step that takes the watcher's events, and no later one, stops after the take and before the
    /// write until the test lets it go ([`RoundHold`]).
    #[cfg(feature = "test-hooks")]
    pub fn hold_events(&self) -> Arc<RoundHold> {
        let hold = Arc::new(RoundHold {
            reached: watch::channel(0).0,
            go: tokio::sync::Semaphore::new(0),
        });
        *saman::lock(&self.inner.events_hold) = Some(hold.clone());
        hold
    }

    /// Test-hooks: the next step that takes the watcher's events ends with a store error after the take.
    #[cfg(feature = "test-hooks")]
    pub fn fail_events_once(&self) {
        self.inner
            .events_fail
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test-hooks: the watcher's reader stops at its next event, and at no later one, after the event is in the project's
    /// queue and before it wakes anybody. The first channel says that it is there; a message on the second, or its end,
    /// lets it go. Channels, not a [`RoundHold`]: the reader is a thread.
    #[cfg(feature = "test-hooks")]
    pub fn hold_wake(&self) -> (Receiver<()>, Sender<()>) {
        let (at, reached) = std::sync::mpsc::channel();
        let (go, wait) = std::sync::mpsc::channel();
        *saman::lock(&self.inner.wake_hold) = Some((at, wait));
        (reached, go)
    }

    /// Test-hooks: the next pass of tier 1, and no later one, stops after its listing until the test lets it go
    /// ([`RoundHold`]).
    #[cfg(feature = "test-hooks")]
    pub fn hold_pass(&self) -> Arc<RoundHold> {
        let hold = Arc::new(RoundHold {
            reached: watch::channel(0).0,
            go: tokio::sync::Semaphore::new(0),
        });
        *saman::lock(&self.inner.pass_hold) = Some(hold.clone());
        hold
    }

    /// Test-hooks: the next pass of tier 1, and no later one, stops after its last batch and before its end is in the
    /// records, until the test lets it go ([`RoundHold`]).
    #[cfg(feature = "test-hooks")]
    pub fn hold_pass_end(&self) -> Arc<RoundHold> {
        let hold = Arc::new(RoundHold {
            reached: watch::channel(0).0,
            go: tokio::sync::Semaphore::new(0),
        });
        *saman::lock(&self.inner.pass_end_hold) = Some(hold.clone());
        hold
    }

    /// Test-hooks: the next listing of a query's gate, and no later one, stops before its turn of tier 1 until the test lets
    /// it go ([`RoundHold`]).
    #[cfg(feature = "test-hooks")]
    pub fn hold_listing(&self) -> Arc<RoundHold> {
        let hold = Arc::new(RoundHold {
            reached: watch::channel(0).0,
            go: tokio::sync::Semaphore::new(0),
        });
        *saman::lock(&self.inner.listing_hold) = Some(hold.clone());
        hold
    }

    /// Test-hooks: the next drop of a worktree (the sweep's, or the cap's), and no later one, stops after the worktree was
    /// chosen until the test lets it go ([`RoundHold`]).
    #[cfg(feature = "test-hooks")]
    pub fn hold_drop(&self) -> Arc<RoundHold> {
        let hold = Arc::new(RoundHold {
            reached: watch::channel(0).0,
            go: tokio::sync::Semaphore::new(0),
        });
        *saman::lock(&self.inner.drop_hold) = Some(hold.clone());
        hold
    }

    /// Test-hooks: the next opening of a worktree, and no later one, stops before it writes the tree's row until the
    /// test lets it go ([`RoundHold`]).
    #[cfg(feature = "test-hooks")]
    pub fn hold_open(&self) -> Arc<RoundHold> {
        let hold = Arc::new(RoundHold {
            reached: watch::channel(0).0,
            go: tokio::sync::Semaphore::new(0),
        });
        *saman::lock(&self.inner.open_hold) = Some(hold.clone());
        hold
    }

    /// Test-hooks: the next job of a worktree (seed, check or re-check) ends with an error before it reads anything.
    #[cfg(feature = "test-hooks")]
    pub fn fail_tree_job_once(&self) {
        self.inner
            .tree_fail
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test-hooks: the next job of a worktree (seed, check or re-check), and no later one, stops on its blocking thread
    /// before it reads anything until the test lets it go ([`RoundHold`]).
    #[cfg(feature = "test-hooks")]
    pub fn hold_tree_job(&self) -> Arc<RoundHold> {
        let hold = Arc::new(RoundHold {
            reached: watch::channel(0).0,
            go: tokio::sync::Semaphore::new(0),
        });
        *saman::lock(&self.inner.tree_hold) = Some(hold.clone());
        hold
    }

    /// Test-hooks: what a [`Project::stop`] or a [`Project::close`] had to wait for, told when the wait begins: a test lets
    /// the work it holds go on then, with no clock.
    #[cfg(feature = "test-hooks")]
    pub fn end_waits(&self) -> watch::Receiver<Option<EndWait>> {
        self.inner.end_waits.subscribe()
    }

    /// Test-hooks: how many cookies came back that no gate has taken yet.
    #[cfg(feature = "test-hooks")]
    pub fn proofs_untaken(&self) -> usize {
        saman::lock(&self.inner.cookies).len()
    }

    /// Test-hooks: how many hold what the project is made of: this handle, and each task or job that has not ended.
    #[cfg(feature = "test-hooks")]
    pub fn holders(&self) -> usize {
        Arc::strong_count(&self.inner)
    }

    /// Starts tier 2 (once; again when it ended), unless the user stopped it.
    pub fn start_tier2(&self) {
        self.inner.start_tier2();
    }

    /// The lag of the base against MODEL's vectors (none: no model, nothing behind on vectors).
    pub async fn lag(&self, model: Option<&Identity>) -> Result<Lag, ProjectError> {
        let cache = match model {
            Some(id) => Some(self.cache(id).await?),
            None => None,
        };
        Ok(hrafn::lag(&self.inner.store, cache.as_deref(), hrafn::View::Base).await?)
    }

    /// The lag of VIEW's rows, for an answer that asked for no vectors.
    pub async fn rows_lag(&self, view: hrafn::View) -> Result<Lag, ProjectError> {
        Ok(hrafn::rows_lag(&self.inner.store, view).await?)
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

    /// What is wrong with the index's coverage of the listed files (storage design §12A.3 item 9), one line each. Files that
    /// cannot be listed are one such line: the status that asks this must still say why the passes fail.
    pub async fn coverage_errors(&self) -> Result<Vec<String>, ProjectError> {
        let inner = self.inner.clone();
        let listed = match crate::clock::blocking(move |b| inner.list(b))
            .await
            .map_err(io::Error::other)?
        {
            Ok(found) => found.files,
            Err(e) => {
                // the log only: git's text can name a file outside the checkout or one that the user keeps out
                tracing::warn!(
                    "search: the coverage of {} is not known: {e}",
                    self.inner.root.display()
                );
                return Ok(vec![
                    "it is not known, because the files cannot be listed (the hub's log has the error)"
                        .to_owned(),
                ]);
            }
        };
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
        // first: the files that their grammar could not cut, each with why
        let refused = self
            .inner
            .store
            .handle()
            .read(hrafn::refused)
            .await
            .map_err(StoreError::from)?;
        let refused = refused
            .into_iter()
            .map(|(p, why)| format!("{p} reads as text: {why}"));
        Ok(refused
            .chain(
                hrafn::coverage(&listed, &per_file)
                    .into_iter()
                    .map(|e| match e {
                        hrafn::CoverageError::ClassWithNoChunks(c) => {
                            format!(
                                "files of class {} are listed and none has a chunk",
                                c.as_str()
                            )
                        }
                        hrafn::CoverageError::FileWithoutChunks(p) => format!("{p} has no chunk"),
                    }),
            )
            .collect())
    }

    /// Drops the index's rows (the vectors stay) and builds them again.
    pub async fn rebuild(&self) -> Result<Refresh, ProjectError> {
        hrafn::reset(&self.inner.store).await?;
        self.refresh_now().await
    }
}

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

/// A listing of the main checkout ([`Inner::listed_now`]): the files (or why they could not be listed) and the HEAD commit,
/// with the ticket that was taken before it began. The two stay together until the rows are written.
struct Seen {
    ticket: track::Ticket,
    head: Option<String>,
    files: io::Result<Found>,
}

impl Inner {
    fn allowed(&self, b: &saman::Blocking, rel: &str, sieve: &Sieve) -> bool {
        self.allowed_at(b, &self.base, rel, sieve)
    }

    /// Whether the deny-list in force lets REL under ROOT in. A pass that still runs when the user's file gets a problem, or
    /// when the link to the hub ends, holds to the last list that had none, until the project ends: with no list it would
    /// take every row out of the index.
    fn allowed_at(&self, b: &saman::Blocking, root: &Path, rel: &str, sieve: &Sieve) -> bool {
        let (list, at) = (self.deny.last_whole(), root.join(rel));
        sieve.clears(b, &list, &at) || sieve.check(b, &list, &at) == Verdict::Allowed
    }

    /// Whether the user bypasses a problem of the deny-list. Nothing gets a vector then: a text that the right list denies
    /// would have been given to an engine, and that cannot be taken back.
    fn deny_bypassed(&self) -> bool {
        self.deny.last_whole().bypassed().is_some()
    }

    /// The file list (blocking: git and a read of every file).
    fn list(&self, b: &saman::Blocking) -> io::Result<Found> {
        let set = self.store.parsers().current();
        let sieve = Sieve::default();
        self.listing.list(
            b,
            &self.base,
            &GitCli,
            &self.config,
            &|b: &saman::Blocking, p: &str| self.allowed(b, p, &sieve),
            set.kinds(),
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

    /// The store's live key set reported to CACHE, recorded at the store's version read before it (a write while it runs is
    /// told at the next look).
    async fn hold(&self, cache: &VectorCache) -> Result<(), ProjectError> {
        let at = self.store.version();
        let now_ms = (clock::wall_secs() * 1000.0) as i64;
        hrafn::hold(&self.store, cache, &self.base, now_ms).await?;
        {
            let mut h = saman::lock(&self.held);
            h.insert(cache.fp_hex().to_string(), at);
        }
        Ok(())
    }

    /// The stores tier 2 writes to: this project's code store, the vector caches opened and the history. Several can be on
    /// one disk ([`pressure::by_disk`]).
    async fn stores(&self) -> Vec<pressure::StoreAt> {
        let mut out = vec![pressure::StoreAt::new(
            format!("code/{}.db", self.id),
            self.store.pressure_watch(),
            self.store.disk_view(),
        )];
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
            out.push(pressure::StoreAt::new(
                format!("vectors/{file}"),
                c.pressure_watch(),
                c.disk_view(),
            ));
        }
        // the history's own store (`history/<id>.db`) is one tier 2 writes to, once opened
        if let Some(h) = self.history_opened() {
            out.push(pressure::StoreAt::new(
                format!("history/{}.db", self.id),
                h.pressure_watch(),
                h.disk_view(),
            ));
        }
        out
    }

    /// ID's cache, holding the store's live key set (told again when the store was written since it was last told).
    async fn cache_held(&self, id: &Identity) -> Result<Arc<VectorCache>, ProjectError> {
        let cache = self.caches.get(id).await?;
        let now = self.store.version();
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
                let disks = self.caches.disks().clone();
                let h =
                    clock::blocking(move |b| History::open_in(b, &path, &root, parsers, &disks))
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

    fn history_vectors(&self) -> bool {
        self.history_vectors
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The history, when it has been opened (a project nobody asked about history of has none to fill).
    fn history_opened(&self) -> Option<Arc<History>> {
        self.history.get().cloned()
    }
}
