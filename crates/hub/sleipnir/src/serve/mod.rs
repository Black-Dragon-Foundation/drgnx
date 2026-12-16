//! `sleipnir serve`: the runner's end of the hub's control channel (`docs/develop/sleipnir.md`, "serve").
//!
//! ```text
//! sleipnir serve --root DIR --prefix P --hub-id H --profile dedicated|workstation
//! ```
//!
//! It lives on stdin and stdout and exits at their end (or at `bye`, or when no frame came for 45 s): nothing is
//! installed or enabled, and between connections the runner has only its folder and, with linger, the attempts still
//! running in their own units. At every `hello` it re-probes linger and the runner contract and lists its attempts
//! from `<root>/jobs/`. It sends `ready` every 2 s and at every job end. An `offer` is admitted by `forseti` under the
//! machine's admission lock ([`admit`]); an admitted attempt's inputs come by `sync-have`, answered with what the
//! runner lacks (`sync-need`: the overlay's blobs, the commit), which comes as blobs, an origin fetch (in a thread of
//! its own, so pings go on) or a bundle; a `start` checks the attempt's slot out (`crate::sync::slot`) and runs it as a
//! transient unit running `sleipnir job-exec`;
//! logs are read from the attempt's log file by offset, never from a pipe; `finished` carries `result.json`. The
//! cleanup ([`cleanup`]) runs at start, at the hello and at every attempt's end, and touches only this hub's prefixed and labelled items.
//!
//! One owner, no waits on the machine: one thread reads frames, the loop handles them, the events of `serve`'s own
//! threads and ticks, and every call that may block runs on a blocking class and comes back as an event ([`calls`]).

mod admission;
pub mod admit;
#[cfg(test)]
mod admitted_tests;
pub mod attempts;
mod calls;
pub mod cleanup;
pub mod cleanup_host;
mod config_args;
#[cfg(test)]
mod config_tests;
mod copies;
pub mod disk;
mod frame_loop;
mod ladder_link;
mod launch;
#[cfg(test)]
mod loop_tests;
mod net_link;
pub mod outbox;
mod parallel;
pub mod platform;
#[cfg(test)]
mod platform_tests;
mod pump;
mod room;
mod sync_in;
pub mod telemetry;
mod telemetry_link;
// not on musl: the static runner bundle cannot `dlopen` NVIDIA's glibc library (docs/develop/sleipnir.md, "Resource telemetry")
#[cfg(not(target_env = "musl"))]
pub mod telemetry_nvml;
pub mod telemetry_store;
mod testfeed;
mod wait;
#[cfg_attr(not(target_os = "linux"), path = "watch_none.rs")]
mod watch;
mod work;

use crate::linux::jobexec;
use crate::linux::resize;
use crate::proto::{
    AttemptState, Frame, FrameWriter, JobRef, Key, ManifestEntry, Missing, PROTO_VERSION, Sha256,
};
use crate::sync::bundle::Receiver;
use crate::sync::capture::Entry;
use crate::sync::outputs;
use crate::sync::slot;
use attempts::Meta;
use forseti::{JobId, Limits, Profile, RunningJob, Verdict};
use platform::Platform;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, UNIX_EPOCH};
use stund::Instant;
use work::{Hello, Sample};

/// `ready` this often.
pub const READY_EVERY: Duration = Duration::from_secs(2);
/// `ping` this often.
pub const PING_EVERY: Duration = Duration::from_secs(10);
/// The link is lost after this long without a frame.
pub const LINK_LOST_AFTER: Duration = Duration::from_secs(45);
/// How often the loop looks at its attempts' logs and results between frames.
const TICK: Duration = Duration::from_millis(100);
/// The pump passes each test's `serve` started, by its runner folder: what a test of the loop counts (a pass that
/// nothing asked for is a wake that no event paid for).
#[cfg(test)]
static PUMP_PASSES: std::sync::Mutex<BTreeMap<PathBuf, u64>> =
    std::sync::Mutex::new(BTreeMap::new());

/// One pump pass started for the `serve` of runner folder ROOT.
#[cfg(test)]
fn count_pass(root: &Path) {
    *saman::lock(&PUMP_PASSES)
        .entry(root.to_path_buf())
        .or_default() += 1;
}

/// The pump passes of the `serve` of runner folder ROOT so far.
#[cfg(test)]
fn passes_of(root: &Path) -> u64 {
    saman::lock(&PUMP_PASSES).get(root).copied().unwrap_or(0)
}

/// The slice root of every runner's jobs: `drgnx-runner.slice`, `drgnx-runner-work-<id>.slice`.
pub const SLICE_ROOT: &str = "drgnx-runner";
/// A unit's `RuntimeMaxSec` past the job's timeout: job-exec's own timeout writes the verdict first.
pub const UNIT_SLACK_S: u64 = 60;
/// The most log chunks one attempt sends per tick, so one busy log never starves the others.
const CHUNKS_PER_TICK: usize = 8;

/// How `serve` was started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub root: PathBuf,
    pub prefix: String,
    pub hub_id: String,
    pub profile: Profile,
    /// The machine's name in results (its host name).
    pub name: String,
    /// A cloud machine's watchdog folder (`--watchdog DIR`): `serve` writes the hub's heartbeat for it and sends what
    /// it notices (`preempting`, `idle`).
    pub watchdog: Option<PathBuf>,
    /// What `runner add` allowed beyond a Mac's dedicated standard account (`--allow-own-account`, `--allow-admin`);
    /// Linux takes an administrator's account without it, and neither ever takes root.
    pub allow: crate::darwin::probe::Allow,
    /// The reserve for the user, MiB (`--reserve-mib`, the machine's `jobs.sizing` key `reserve-mib`); none: the profile's.
    pub reserve_mib: Option<u64>,
    /// The reserve for the user, threads (`--reserve-threads`, the key `reserve-threads`); none: the profile's.
    pub reserve_threads: Option<u32>,
    /// The IO gate's limit, percent (`--io-pct`, 1 to 100); none: the profile's.
    pub io_pct: Option<u64>,
    /// The timing island (`--island`, a CPU list of whole L3 groups): timing jobs run on it, work on the rest while one
    /// runs (design §5.6). None: no timing lane here.
    pub island: Option<String>,
    /// The opt-in container features the user allowed here, as `PROJECT:FEATURE` (`--feature`, repeatable): a job of
    /// PROJECT gets the feature only if it is listed (D2).
    pub features: Vec<String>,
    /// The installed `sleipnir` this `serve` runs from, when it is not the process's own binary (the hub's in-process
    /// runner: its bundle is installed under the root, and the hub is the binary that runs). None: this process's.
    pub exe: Option<PathBuf>,
    /// The scheduler name of its reservations, when not `drgnx-<hub_id>` (the hub's own machine keeps two schedulers,
    /// the in-place jobs' and this one's, so their reservation files never collide). None: the default.
    pub scheduler: Option<String>,
    /// A light runner (the laptop, §4.8): light jobs only and the user's reserve ([`forseti::Limits::light_runner`]), and
    /// the hub's live switches ([`Frame::Rules`]) change its admission.
    pub light: bool,
}

/// Letters, digits and `-`, not at either end: a prefix and a hub id are parts of unit, slice, container and file
/// names.
fn plain(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

impl Config {
    /// `--root DIR --prefix P --hub-id H --profile dedicated|workstation [--watchdog DIR] [--allow-own-account]
    /// [--allow-admin] [--reserve-mib N] [--reserve-threads N] [--io-pct N] [--island CPUS] [--feature PROJECT:FEATURE]… [--name N]
    /// [--scheduler S] [--light]` (a workstation's, at least [`forseti::MIN_RESERVE_MIB`]). The last three make the
    /// hub's own runner a process: its name, its scheduler and the light profile (the hub starts it, see [`Config::to_args`]).
    pub fn parse(b: &saman::Blocking, args: &[&str]) -> villa::Result<Config> {
        let (mut root, mut prefix, mut hub_id, mut profile) = (None, None, None, None);
        let (mut watchdog, mut reserve_mib, mut island) = (None, None, None);
        let mut reserve_threads: Option<u32> = None;
        let mut io_pct: Option<u64> = None;
        let (mut name, mut scheduler, mut light) = (None, None, false);
        let mut features: Vec<String> = vec![];
        let mut allow = crate::darwin::probe::Allow::default();
        let mut it = args.iter();
        while let Some(a) = it.next() {
            let mut val = || {
                it.next()
                    .map(|v| v.to_string())
                    .ok_or_else(|| villa::Error::invalid(format!("{a} needs a value")))
            };
            match *a {
                "--root" => root = Some(PathBuf::from(val()?)),
                "--prefix" => prefix = Some(val()?),
                "--hub-id" => hub_id = Some(val()?),
                "--profile" => {
                    profile = Some(match val()?.as_str() {
                        "dedicated" => Profile::Dedicated,
                        "workstation" => Profile::Workstation,
                        p => {
                            return Err(villa::Error::invalid(format!(
                                "--profile is dedicated or workstation, not {p}"
                            )));
                        }
                    })
                }
                "--watchdog" => {
                    let d = PathBuf::from(val()?);
                    if !d.is_absolute() {
                        return Err(villa::Error::invalid(format!(
                            "--watchdog must be absolute: {}",
                            d.display()
                        )));
                    }
                    watchdog = Some(d);
                }
                "--allow-own-account" => allow.own_account = true,
                "--allow-admin" => allow.admin = true,
                "--island" => island = Some(val()?),
                "--name" => name = Some(val()?),
                "--scheduler" => scheduler = Some(val()?),
                "--light" => light = true,
                "--io-pct" => {
                    let v = val()?;
                    io_pct = Some(
                        v.parse::<u64>()
                            .ok()
                            .filter(|n| (1..=100).contains(n))
                            .ok_or_else(|| {
                                villa::Error::invalid(format!(
                                    "--io-pct is a percent, 1 to 100, not {v}"
                                ))
                            })?,
                    );
                }
                "--feature" => {
                    let v = val()?;
                    match v.split_once(':') {
                        Some((p, f)) if !p.is_empty() && !f.is_empty() => features.push(v),
                        _ => {
                            return Err(villa::Error::invalid(format!(
                                "--feature is PROJECT:FEATURE, not {v}"
                            )));
                        }
                    }
                }
                "--reserve-mib" => {
                    let v = val()?;
                    reserve_mib = Some(v.parse::<u64>().map_err(|_| {
                        villa::Error::invalid(format!("--reserve-mib is a number of MiB, not {v}"))
                    })?);
                }
                "--reserve-threads" => {
                    let v = val()?;
                    reserve_threads = Some(v.parse::<u32>().map_err(|_| {
                        villa::Error::invalid(format!(
                            "--reserve-threads is a number of threads, not {v}"
                        ))
                    })?);
                }
                other => return Err(villa::Error::invalid(format!("unknown option {other}"))),
            }
        }
        let root = root.ok_or_else(|| villa::Error::invalid("--root is needed"))?;
        if !root.is_absolute() {
            return Err(villa::Error::invalid(format!(
                "--root must be absolute: {}",
                root.display()
            )));
        }
        let prefix = prefix.ok_or_else(|| villa::Error::invalid("--prefix is needed"))?;
        let hub_id = hub_id.ok_or_else(|| villa::Error::invalid("--hub-id is needed"))?;
        if !plain(&prefix) || !plain(&hub_id) {
            return Err(villa::Error::invalid(
                "--prefix and --hub-id are letters, digits and inner dashes",
            ));
        }
        let name = name.unwrap_or_else(|| {
            eitri::read_string(
                b,
                std::path::Path::new("/proc/sys/kernel/hostname"),
                eitri::SMALL_FILE,
            )
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| "runner".into())
        });
        let profile = profile.ok_or_else(|| villa::Error::invalid("--profile is needed"))?;
        Limits::for_profile(profile, 0, 1)
            .with_reserve(reserve_mib, reserve_threads)
            .map_err(|e| villa::Error::invalid(e.to_string()))?;
        Ok(Config {
            root,
            prefix,
            hub_id,
            profile,
            name,
            watchdog,
            allow,
            reserve_mib,
            reserve_threads,
            io_pct,
            island,
            features,
            exe: None,
            scheduler,
            light,
        })
    }

    /// The binary this `serve` runs from: [`Config::exe`], else this process's own.
    pub fn exe_path(&self) -> villa::Result<PathBuf> {
        match &self.exe {
            Some(e) => Ok(e.clone()),
            None => std::env::current_exe()
                .map_err(|e| villa::Error::io(format!("this binary's path: {e}")).with_source(e)),
        }
    }

    /// BASE (the platform's limits for the profile) with what the hub passed: the reserve for the user and the IO
    /// limit.
    pub fn limits(&self, base: Limits) -> villa::Result<Limits> {
        base.with_reserve(self.reserve_mib, self.reserve_threads)
            .and_then(|l| l.with_io_pct(self.io_pct.map(|n| n as f64)))
            .map_err(|e| villa::Error::invalid(e.to_string()))
    }

    /// This hub's scheduler name in the reservation files.
    pub fn scheduler(&self) -> String {
        self.scheduler
            .clone()
            .unwrap_or_else(|| format!("drgnx-{}", self.hub_id))
    }
}

/// A write or removal of a mark that failed: said, never fatal to the attempt it belongs to.
fn note<T, E: std::fmt::Display>(what: &str, done: Result<T, E>) {
    if let Err(e) = done {
        annall::eline!("sleipnir serve: {what}: {e}");
    }
}

fn now_s() -> u64 {
    stund::wall()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn now_ms() -> u64 {
    stund::wall()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// An attempt this `serve` knows: admitted here, or found running in the folder.
struct Live {
    dir: PathBuf,
    meta: Meta,
    /// The log offset sent up to; none until the hub attaches (a new attempt attaches at 0).
    pump: Option<u64>,
    /// The log offset the hub's copy holds (its `logged` frame, or the offset it attached at): the log is sent only while
    /// what was sent past it is under the credit window ([`outbox::room`]).
    acked: u64,
    /// When the unacknowledged parts of its log were first read: a log sent again keeps its first `at_ms`
    /// ([`outbox::Stamps`]); taken out while a pump reads its log, in memory only.
    stamps: outbox::Stamps,
    /// Keys the hub sent that the job's helper hasn't taken yet (it is still coming up); in memory only.
    keys: Vec<Key>,
    /// What the hub's `sync-have` said the attempt's inputs are; none: it syncs nothing (an empty source).
    sync: Option<SyncIn>,
    /// The bundle being received for it, by its hash.
    bundle: Option<(Sha256, Receiver)>,
    /// Its origin fetch runs.
    fetching: bool,
    /// The deploy key or token the hub sent before `start` for its origin fetch; in memory only, gone once the fetch
    /// took it.
    origin_cred: Option<Key>,
    /// The read lock on the slot its running job reads, from the checkout until the attempt goes from here (its
    /// job-exec holds its own for the job's life).
    slot_held: Option<slot::Held>,
    /// The output folders the pool lent it, from the start until its result; in memory only (a `serve` that restarts
    /// loses them: the folders' manifests stay unknown and the next borrow touches them whole).
    pool: Option<PoolLent>,
    /// What the hub is told of its tests and its CPU life (taken out while a pump reads its log).
    tests: testfeed::Attempt,
    /// What the pump reads of this attempt's memory when the folder says nothing: the offset sent, the offset the hub
    /// holds, whether it started and how many keys wait ([`Serve::watch_sync`]). A change is a pass.
    seen: (Option<u64>, u64, bool, usize),
    /// A look at its unit failed and its log said so: said once, kept here, never as a file in its watched folder (a
    /// write there is a change that asks for one more pass); in memory only.
    look_failed: bool,
    /// What it had of parallelism while it ran, for its result (a job in the jobserver); in memory only.
    parallel: parallel::Parallel,
}

/// Says `Cleaned` to the loop when a cleanup thread ends, by return or by unwind (the audit, C20).
struct CleanEnd(mpsc::Sender<Event>);

impl Drop for CleanEnd {
    fn drop(&mut self) {
        saman::delivered(self.0.send(Event::Cleaned), "cleanup end");
    }
}

/// The output-pool folders an attempt holds, and what they are released with.
struct PoolLent {
    leases: Vec<outputs::Lease>,
    /// The attempt's worktree and the files it read (path, blob id).
    worktree: String,
    tree: Vec<(String, String)>,
}

/// How long an attempt whose units were listed waits for the hub's plan before it runs as it is, seconds.
const UNITS_WAIT_S: u64 = 60;

/// An attempt ready to launch: everything `start` made of it. One that keeps pass records per unit waits parked with
/// this until the hub's plan.
struct Prepared {
    dir: PathBuf,
    meta: Meta,
    src: villa::Result<PathBuf>,
    image: Option<String>,
    env: Vec<(String, String)>,
    net_hosts: Vec<String>,
    /// The `start` frame's project `net` entries: what [`crate::net::check_launch_hosts`] checks `net_hosts` against.
    net: Vec<String>,
    pins: Pins,
    parser: String,
    git_ro: Option<slot::GitRo>,
    jobserver: Option<PathBuf>,
    pooled: Vec<(String, PathBuf)>,
    lent: Option<PoolLent>,
    slot_held: Option<slot::Held>,
}

/// What a checkout leaves an attempt: the source it runs on, its slot instance's id, the read lock that keeps the
/// instance at its inputs (none for a job that reads a private copy), the read-only git dir of a `git = "ro"` job and,
/// for a job with pooled outputs, the files it reads with their blob ids.
struct CheckedOut {
    src: PathBuf,
    slot: String,
    held: Option<slot::Held>,
    git_ro: Option<slot::GitRo>,
    tree: Vec<(String, String)>,
}

impl Live {
    /// Whether the attempt has its result (the record says: a pump saw it, or `serve` wrote it); the owner reads this,
    /// never the folder.
    fn ended(&self) -> bool {
        self.meta.record.ended()
    }

    fn new(dir: PathBuf, meta: Meta) -> Live {
        Live {
            dir,
            meta,
            pump: None,
            acked: 0,
            stamps: Default::default(),
            keys: vec![],
            sync: None,
            bundle: None,
            fetching: false,
            origin_cred: None,
            slot_held: None,
            pool: None,
            tests: Default::default(),
            seen: (None, 0, false, 0),
            look_failed: false,
            parallel: Default::default(),
        }
    }
}

/// The origin credential of KEY for URL: a token over HTTPS (git's credential helper asks `serve` for it), else a
/// deploy key for an SSH origin.
fn origin_cred(url: &str, key: Key) -> crate::sync::cred::OriginCred {
    let value = secrecy::SecretString::from(key.value.expose().to_string());
    if url.starts_with("https://") || url.starts_with("http://") {
        crate::sync::cred::OriginCred::Https(value)
    } else {
        crate::sync::cred::OriginCred::SshKey(value)
    }
}

/// An attempt's inputs as the hub's `sync-have` names them: the commit of the repository whose mirror is REPO, and
/// the overlay.
#[derive(Clone)]
struct SyncIn {
    repo: String,
    commit: String,
    manifest: Vec<Entry>,
}

/// A manifest entry as the slot takes it.
fn entry(e: ManifestEntry) -> Entry {
    match e {
        ManifestEntry::File {
            path,
            mode,
            sha256,
            size,
        } => Entry::File {
            path,
            mode,
            sha256: sha256.0,
            size,
        },
        ManifestEntry::Deleted { path } => Entry::Deleted { path },
    }
}

/// How many of the attempt's `key-use` lines went up as `key-use` frames (kept beside them, so a reconnect sends
/// each read once).
const KEY_USE_SENT: &str = "key-use.sent";
/// The hub's allow-list for the attempt's proxy (Linux: a Mac job has no network yet).
#[cfg(target_os = "linux")]
const NET_ALLOW: &str = "net-allow";

/// The machine's jobserver pool ([`crate::linux::jobserver::Pool`]): made with the first job that takes part, then sized
/// on every `ready`; both on the control class (its fifo and its count file are written there).
enum JobPool {
    /// None made yet.
    Closed,
    /// Being made; the starts that wait for its fifo, in order.
    Opening(Vec<(JobRef, launch::StartAsk)>),
    /// Made: its fifo, the pool, and the pool's turn. Each size takes the turn, takes the pool out of its lock, sizes
    /// it with no lock held and puts it back ([`crate::linux::jobserver::Pool::set_target_shared`]).
    Open(
        PathBuf,
        std::sync::Arc<std::sync::Mutex<Option<crate::linux::jobserver::Pool>>>,
        std::sync::Arc<saman::Serial>,
    ),
}

enum Event {
    Frame(Frame),
    End,
    Broken(String),
    /// A call on a blocking class ended ([`calls`]): its number and its result (or why it never ran).
    Done(u64, villa::Result<Box<dyn std::any::Any + Send>>),
    /// A thread (the telemetry sampler, a disk guard pass's `evicting`) made a frame for the hub.
    Telemetry(Frame),
    /// A cleanup pass on its thread ended.
    Cleaned,
    /// A disk guard pass made its plan: the step of its first removal and the bytes it frees.
    Freeing {
        step: u8,
        bytes: u64,
    },
    /// The OS says these attempts' folders changed ([`watch`]): the pump reads exactly them.
    Changed(Vec<calls::AttemptKey>),
    /// The OS says these attempts' units' `cgroup.events` changed: the pump reads them and asks whether the unit is up.
    UnitChanged(Vec<calls::AttemptKey>),
    /// The link's writer took the queue back down to its mark ([`outbox::Backlog`]): the pump may make frames again.
    Drained,
    /// The platform's memory-pressure trigger fired: `ready` is read ([`Serve::pressure_event`]).
    Pressure,
}

/// What the loop does after a frame.
#[derive(PartialEq, Eq)]
enum Next {
    Go,
    Stop,
}

/// One `serve` process.
pub struct Serve<W: Write + 'static> {
    cfg: std::sync::Arc<Config>,
    w: FrameWriter<W>,
    /// The calls in flight on the blocking classes, and the frames that wait for their attempt ([`calls`]).
    calls: calls::Calls<W>,
    /// The machine: everything `serve` asks of it goes through here. Shared, so a call can run on a worker thread.
    platform: std::sync::Arc<dyn Platform>,
    limits: Limits,
    scheduler: String,
    /// The `bin/<name>` folder this one runs from (empty outside a bundle).
    bundle: String,
    live: BTreeMap<(String, u32), Live>,
    /// The units commands the hub sent (`units-ask`) for attempts that have not started, by attempt.
    units_ask: BTreeMap<(String, u32), Vec<String>>,
    /// Attempts whose units were listed and that wait for the hub's plan, with when they began waiting.
    parked: BTreeMap<(String, u32), (Prepared, u64)>,
    /// The hub's attaches that got no answer (a blocking class was full, or the read failed), by attempt: asked again at
    /// each tick until one is answered. Never kept past this `serve`: the hub attaches again at its next hello.
    owed_attach: BTreeMap<(String, u32), (JobRef, u64)>,
    hello: bool,
    last_start: forseti::LastStart,
    stop_admitting: bool,
    /// The ladder's state: what it did last and for how long it waits, and how long each signal has held its bar.
    ladder_state: forseti::Ladder,
    /// The machine's job-sizing settings (the ladder's triggers and settle times among them).
    sizing: forseti::SizingSettings,
    /// The last `MemAvailable` read and when: the fall of memory is read from two reads.
    last_avail: Option<(Instant, u64)>,
    /// The measured unit peaks each jobserver job was admitted with, MiB, by job (the pool's tokens follow the biggest).
    pool_units: BTreeMap<String, Vec<u64>>,
    /// The offers that wait for the one being admitted, oldest first: each is weighed against what runs here when its turn
    /// comes ([`Serve::offers_go`]), so a burst never counts one old copy of the running jobs.
    offers_wait: std::collections::VecDeque<admission::OfferAsk>,
    /// The jobs the ladder paused, the oldest first, until the pressure is gone.
    paused: Vec<String>,
    /// The ones of `paused` frozen for other programs' load: only the hub's `thaw` lets such a job go (the job store is the
    /// one writer of that state), never the calm ticks below.
    load_frozen: Vec<String>,
    /// The calm ticks counted toward the next resume.
    resume: forseti::Resume,
    /// The hub's head reserved here (its last `head` frame), which a grow leaves its room.
    head: Option<admit::HeadHere>,
    /// The CPU weights set on job slices (the others are at systemd's default).
    weights: BTreeMap<String, u32>,
    /// The `IOWeight` set on each unit (set once per change).
    io_weights: BTreeMap<String, u32>,
    /// A P1–P2 offer was refused for CPU since the last `ready`.
    p12_waiting: bool,
    /// The most cores such a refused offer needs (the jobserver leaves them tokens first).
    p12_cores: u32,
    /// The machine's jobserver, made when the first job that takes part starts ([`launch`]).
    jobserver: JobPool,
    /// The jobs whose IO the runner capped under pressure, and the cap's device (`io.max`).
    io_capped: Vec<JobId>,
    /// The last failure of a cap, as said: the same one is not said again until a cap succeeds.
    io_cap_said: Option<String>,
    last_ready: Instant,
    /// The log said that `ready` runs on a timer (no pressure trigger): once per runner ([`Serve::ready_wake`]).
    fallback_said: bool,
    /// How many times each attempt's end failed ([`pump`]'s `end_failed`): the bound of its retry.
    end_tries: BTreeMap<calls::AttemptKey, u32>,
    last_ping: Instant,
    last_frame: Instant,
    last_units: Instant,
    /// When the last pump pass started: where the OS reports no changes, a pass starts once a `TICK` at most ([`pump`]).
    last_pump: Option<Instant>,
    /// The watches of the live attempts' folders ([`watch`]); none until the loop has events, and none where the OS has
    /// no file watch (`watch_off`).
    watch: Option<watch::Watch>,
    /// Why the OS gave no watch (the pump then looks every `TICK`): told to the hub in each `pong`, so a runner in this
    /// state is shown, never silent. None: the watches work.
    watch_off: Option<String>,
    /// What the refused offers wait for ([`room`]), and the headroom (MiB) of the last machine read.
    /// What the runner last said of its room ([`room`]), and whether a `ready` read is due now (an admission or a refusal
    /// for room asks for it: the read finds the change and the `room` frame goes).
    room: room::Out,
    ready_due: bool,
    /// The attempts the next pump pass takes: their folder changed ([`Event::Changed`]), or something the pass reads
    /// changed, or the last pass left more to read.
    dirty: BTreeSet<calls::AttemptKey>,
    /// Of those, the attempts whose unit may have ended: the pass asks the platform whether it is up, and an attempt whose
    /// unit is gone with no result gets one (`infra: killed`).
    unit_dirty: BTreeSet<calls::AttemptKey>,
    /// The ends whose rows wait for the link's writer ([`pump`]): each goes on when the queue is under its mark, and the
    /// writer's [`Event::Drained`] is the word (the tick that follows it runs [`Serve::ending_step`]).
    ending: BTreeMap<calls::AttemptKey, pump::Ending>,
    /// An attempt whose last pass left a test frame waiting for its one-a-second spacing, and when that pass ended: it is
    /// taken again then (no event can say that a second has passed).
    retest: BTreeMap<calls::AttemptKey, stund::Deadline>,
    /// A cleanup pass runs on its thread now; and another was asked for meanwhile (it runs when this one ends).
    cleaning: bool,
    clean_again: bool,
    /// Where a call or a thread of this `serve` tells the loop it ended; none (a `serve` driven by hand): such work runs
    /// where it is asked for.
    events: Option<mpsc::Sender<Event>>,
    /// The link's queue ([`outbox::Backlog`]): a pump pass makes frames only while it is under its mark, and takes the
    /// attempts it left in `dirty` when the writer tells the loop ([`Event::Drained`]) that it fell back. None (a `serve`
    /// driven by hand, or over a writer that is no outbox): no wait.
    backlog: Option<std::sync::Arc<outbox::Backlog>>,
    /// The images the attempts it started ran in (so present here), for `ready`.
    images: BTreeSet<String>,
    /// With `--watchdog`: the heartbeat as last written, and when.
    heartbeat: crate::watchdog::Heartbeat,
    heartbeat_written: Option<Instant>,
    /// With `--watchdog`: the notice and the idle time already sent up.
    sent_preempting: bool,
    sent_idle: Option<u64>,
    /// Whether the island was last set on or off (none: not since this `serve` started; its start sets it).
    island_held: Option<bool>,
    /// The disk guard's state: the hub's last pins, the last pass and report ([`disk`]).
    disk: disk::DiskState,
    /// The resource sampler's thread, started at the first hello ([`telemetry_link`]); none where there are no files
    /// to read.
    telemetry: Option<mpsc::Sender<telemetry::Cmd>>,
    telemetry_pushed: Option<Instant>,
    /// The watch of the host's network, started at the first hello ([`net_link`]).
    net_watch: net_link::NetHandle,
    /// The rates last given to the sampler (`runner.conf` `[telemetry]`).
    telemetry_rates: telemetry::Rates,
    /// The jobs a `waited` marker was left for since they were last admitted.
    waited: BTreeSet<String>,
    /// The pressures (each figure with its limit) that offers were refused for, each until a read finds that figure under
    /// its limit: while any is set, `ready` is read on the beat, because no event says that a pressure fell.
    pressure_over: wait::PressureHolds,
    /// The items a copy was told busy on and whose one waiter thread has not sent `item-free` yet ([`copies`]).
    item_waits: BTreeSet<String>,
    /// The lock of the runner folder for this hub, held for this `serve`'s life ([`take_root`]).
    _root_lock: std::fs::File,
}

pub use frame_loop::{run, run_on, start_log};

/// The exclusive lock of the runner folder ROOT for hub HUB: `<root>/serve-<hub>.lock`. Another serve of the same hub that
/// holds it is refused (`unavailable`, so a supervisor starts again when the first has gone).
fn take_root(b: &saman::Blocking, root: &Path, hub: &str) -> villa::Result<std::fs::File> {
    let path = root.join(format!("serve-{}.lock", crate::sync::cache::component(hub)));
    let f = eitri::open_lock(b, &path, 0o600)
        .map_err(|e| villa::Error::io(format!("{}: {e}", path.display())))?;
    match rustix::fs::flock(&f, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(f),
        Err(rustix::io::Errno::WOULDBLOCK) => Err(villa::Error::unavailable(format!(
            "another serve of hub {hub} holds the runner folder {}",
            root.display()
        ))),
        Err(e) => Err(villa::Error::io(format!("{}: {e}", path.display()))),
    }
}

/// A `serve` that ends lets the jobs it paused go on (here, in order: the loop is gone), and leaves a call that hangs
/// on its thread.
impl<W: Write + 'static> Drop for Serve<W> {
    /// A drop makes no token: the jobs paused go on at [`Serve::end`], and here only when the thread unwinds from a
    /// panic.
    fn drop(&mut self) {
        self.events = None;
        saman::unwinding(|b| self.resume_all(b, false));
        self.calls.shut();
    }
}

impl<W: Write + 'static> Serve<W> {
    /// The end of the serve: the jobs it paused go on (a call that hangs stays on its thread).
    pub fn end(mut self, b: &saman::Blocking) {
        self.resume_all(b, false);
        self.net_stop(b);
    }

    /// `serve` on this machine's platform.
    pub fn new(b: &saman::Blocking, cfg: Config, output: W) -> villa::Result<Serve<W>> {
        let platform = platform::native(b, &cfg)?;
        Serve::with_platform(b, cfg, output, platform)
    }

    /// `serve` on PLATFORM.
    pub fn with_platform(
        b: &saman::Blocking,
        cfg: Config,
        output: W,
        platform: Box<dyn Platform>,
    ) -> villa::Result<Serve<W>> {
        // git run in a cache or job folder climbs to a repository above the runner folder (the 2026-11-12 reset of the
        // org folder): the folder is in no git work tree
        if let Some(tree) = crate::sync::git::git_above(b, &cfg.root) {
            return Err(villa::Error::refused(format!(
                "the runner folder {} is inside the git work tree {}: a git run in a cache would climb into it; choose a folder outside every repository",
                cfg.root.display(),
                tree.display()
            )));
        }
        eitri::fs::create_dir_all(b, attempts::jobs(&cfg.root))
            .map_err(|e| villa::Error::io(format!("{}: {e}", cfg.root.display())).with_source(e))?;
        // one serve per hub and runner folder (design decision 5): a second serve of this hub would take the first's
        // live work for dead work. The kernel ends the lock with the process, so a crash never leaves it held.
        let root_lock = take_root(b, &cfg.root, &cfg.hub_id)?;
        let scheduler = cfg.scheduler();
        // the light rules first: the reserve the hub passed is set on top of them, never under
        let mut base = platform.limits(b, cfg.profile);
        if cfg.light {
            base = base.light_runner();
        }
        let mut limits = cfg.limits(base)?;
        limits.io_device_mbps = platform.io_device_mbps();
        let exe = cfg.exe_path()?;
        let bin = cfg.root.join("bin");
        let bundle = exe
            .parent()
            .filter(|p| p.parent() == Some(bin.as_path()))
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let now = Instant::now();
        let root = cfg.root.clone();
        let mut s = Serve {
            _root_lock: root_lock,
            cfg: cfg.into(),
            w: FrameWriter::new(output),
            calls: Default::default(),
            platform: platform.into(),
            limits,
            scheduler,
            bundle,
            live: BTreeMap::new(),
            units_ask: BTreeMap::new(),
            parked: BTreeMap::new(),
            owed_attach: BTreeMap::new(),
            hello: false,
            last_start: forseti::LastStart::default(),
            stop_admitting: false,
            // a new `serve` waits one settle before its first step: it has not yet seen what the last one did
            ladder_state: forseti::Ladder::restart(
                now_s(),
                forseti::SizingSettings::default().settle_s,
            ),
            sizing: forseti::SizingSettings::default(),
            last_avail: None,
            pool_units: BTreeMap::new(),
            offers_wait: std::collections::VecDeque::new(),
            paused: Vec::new(),
            load_frozen: Vec::new(),
            resume: forseti::Resume::default(),
            head: None,
            weights: BTreeMap::new(),
            io_weights: BTreeMap::new(),
            p12_waiting: false,
            p12_cores: 0,
            jobserver: JobPool::Closed,
            io_capped: Vec::new(),
            io_cap_said: None,
            last_ready: now,
            fallback_said: false,
            end_tries: BTreeMap::new(),
            last_ping: now,
            last_frame: now,
            last_units: now,
            last_pump: None,
            watch: None,
            watch_off: None,
            room: room::Out::start(b, &root, now_s().saturating_mul(1000)),
            ready_due: false,
            dirty: BTreeSet::new(),
            unit_dirty: BTreeSet::new(),
            ending: BTreeMap::new(),
            retest: BTreeMap::new(),
            cleaning: false,
            clean_again: false,
            events: None,
            backlog: None,
            images: BTreeSet::new(),
            heartbeat: Default::default(),
            heartbeat_written: None,
            sent_preempting: false,
            sent_idle: None,
            island_held: None,
            disk: disk::DiskState::load(b, &root, now),
            telemetry: None,
            telemetry_pushed: None,
            net_watch: None,
            telemetry_rates: telemetry::Rates::default(),
            waited: BTreeSet::new(),
            pressure_over: Default::default(),
            item_waits: BTreeSet::new(),
        };
        if let Some(i) = &s.cfg.island {
            s.platform.island_check(b, i)?;
        }
        s.load_running(b);
        // a ladder that is gone pauses nothing more: what an earlier `serve` left paused goes on
        s.resume_all(b, true);
        // a timing job that ended while no `serve` ran (killed, a restart) gave nothing back: the work slice's CPUs
        // come back here, before anything else starts
        s.island_sync();
        Ok(s)
    }

    /// What a call reads of this `serve` ([`work::Ctx`]): its config, the machine, its limits now, its scheduler and
    /// bundle.
    fn ctx(&self) -> work::Ctx {
        work::Ctx {
            cfg: self.cfg.clone(),
            platform: self.platform.clone(),
            limits: self.limits,
            scheduler: self.scheduler.clone(),
            bundle: self.bundle.clone(),
        }
    }

    /// The attempts this `serve` holds.
    fn held(&self) -> BTreeSet<calls::AttemptKey> {
        self.live.keys().cloned().collect()
    }

    /// Takes on this hub's running attempts (another `serve` started them), so admission counts them.
    /// Its last start too: the gap between starts holds across `serve` processes.
    fn load_running(&mut self, b: &saman::Blocking) {
        let found = self.ctx().ours(b, &self.held());
        self.take_running(found);
    }

    /// The reservation files of other schedulers' view ([`crate::linux::reserve`]) are a projection of the attempts' records:
    /// at each hello every file of ours that no attempt holding memory names and whose process is gone goes (a crash
    /// between the record and the file, a refused start, a lost link left them), so the projection is the record set and
    /// nothing else. A file of a live process is never touched: it may be an admission that is under way.
    fn sweep_projection(&mut self) {
        let named: BTreeSet<String> = self
            .live
            .values()
            .filter(|l| l.meta.record.counts())
            .map(|l| admit::reservation_job(&l.meta.r.job, l.meta.r.attempt))
            .collect();
        let ctx = self.ctx();
        self.control("reservation sweep", move |b| {
            ctx.sweep_projection(b, &named);
        });
    }

    /// [`Serve::load_running`] of FOUND, this hub's attempts in the folder as a scan found them.
    fn take_running(&mut self, found: Vec<attempts::Found>) {
        for f in found {
            if f.meta.started() > self.last_start.at {
                self.last_start = forseti::LastStart {
                    at: f.meta.started(),
                    small: f.meta.expected.as_ref().is_some_and(forseti::admit::small),
                };
            }
            // a build that ended while no `serve` ran is taken up too: its end (the artifact's commit) is still owed
            let owes_commit = f.state == AttemptState::Finished
                && !f.meta.record.ended()
                && f.meta.spec.derived.build.is_some();
            if f.state == AttemptState::Running || owes_commit {
                let key = (f.meta.r.job.clone(), f.meta.r.attempt);
                // a hold stands across this restart with its deadline: it is in the record the scan settled
                self.live.entry(key).or_insert(Live::new(f.dir, f.meta));
            }
        }
    }

    /// The timing job holding the island: a live attempt in the timing lane that has not ended.
    fn island_holder(&self) -> Option<forseti::JobId> {
        self.live
            .values()
            .find(|l| {
                matches!(l.meta.spec.lane, forseti::Lane::Timing { pinned: Some(_) }) && !l.ended()
            })
            .map(|l| forseti::JobId(l.meta.r.job.clone()))
    }

    /// The machine's island as admission reads it: its CPUs and the timing job on it; none without `--island`.
    fn island_state(&self) -> Option<forseti::Island> {
        let island = self.cfg.island.as_deref()?;
        let cpus = crate::linux::probe::parse_cpu_list(island).map_or(0, |c| c.len());
        Some(forseti::Island {
            cpus: u32::try_from(cpus).unwrap_or(u32::MAX),
            busy: self.island_holder(),
        })
    }

    /// The island on while a timing job holds it, off otherwise (design §5.6), set only when that changes; at start it
    /// is always set, so a restart restores the work slice's CPUs.
    fn island_sync(&mut self) {
        let Some(on) = self.island_change() else {
            return;
        };
        let platform = self.platform.clone();
        self.call(
            &calls::CONTROL,
            "island",
            None,
            move |b| platform.island(b, on.as_deref()),
            |s, _b, done| {
                if let Err(e) = done.and_then(|set| set) {
                    annall::eline!("sleipnir serve: the timing island: {e}");
                    // not set: the next tick tries again
                    s.island_held = None;
                }
                Next::Go
            },
        );
    }

    /// The island to set now (on: its CPUs; off: none), when what holds it changed since it was last set; taken as set.
    fn island_change(&mut self) -> Option<Option<String>> {
        let island = self.cfg.island.clone()?;
        let want = self.island_holder().is_some();
        if self.island_held == Some(want) {
            return None;
        }
        self.island_held = Some(want);
        Some(want.then_some(island))
    }

    fn send(&mut self, f: &Frame) -> Next {
        match self.w.write(f) {
            Ok(()) => Next::Go,
            Err(e) => {
                annall::eline!("sleipnir serve: the channel: {e}");
                Next::Stop
            }
        }
    }

    /// A frame from the hub: one for an attempt a call holds waits its turn ([`Serve::waits`]); the rest are handled now.
    fn handle(&mut self, b: &saman::Blocking, f: Frame) -> Next {
        match self.waits(f) {
            Some(f) => self.dispatch(b, f),
            None => Next::Go,
        }
    }

    fn dispatch(&mut self, b2: &saman::Blocking, f: Frame) -> Next {
        match f {
            Frame::Hello { version, hub_id } => self.hello(b2, version, &hub_id),
            Frame::Named { attempts } => self.named(attempts),
            Frame::Logged { r, upto } => {
                if let Some(l) = self.live.get_mut(&(r.job.clone(), r.attempt))
                    && l.meta.r == r
                {
                    l.acked = l.acked.max(upto);
                }
                Next::Go
            }
            // the hub reads this runner's clock from the answer: NOW_MS as it is sent, and the oldest call in flight
            Frame::Ping { at, ms } => {
                let slow = self.slow();
                self.send(&Frame::Pong {
                    at,
                    ms,
                    now_ms: now_ms(),
                    slow,
                    watch: self.watch_off.clone(),
                })
            }
            Frame::Bye { .. } => {
                self.send(&Frame::Bye {
                    why: "the hub said bye".into(),
                });
                Next::Stop
            }
            Frame::Pong { .. } | Frame::Unknown => Next::Go,
            _ if !self.hello => {
                self.send(&Frame::Bye {
                    why: "hello first".into(),
                });
                Next::Stop
            }
            Frame::Probe => self.probe_result(),
            f @ (Frame::TelemetryWatch { .. }
            | Frame::TelemetryUnwatch { .. }
            | Frame::TelemetryRange { .. }) => self.telemetry_frame(f),
            Frame::Offer {
                r,
                spec,
                priority,
                expected,
                input_key,
                sizing,
                ..
            } => self.offer(r, *spec, priority, expected, input_key, sizing.map(|b| *b)),
            Frame::SyncHave {
                r,
                repo,
                commit,
                manifest,
                ..
            } => self.sync_have(r, repo, commit, manifest),
            Frame::Blob {
                r,
                sha256,
                offset,
                total,
                bytes,
            } => self.blob(&r, sha256, offset, total, bytes),
            Frame::Bundle {
                r,
                offset,
                total,
                sha256,
                bytes,
                ..
            } => self.bundle(&r, offset, total, sha256, bytes),
            Frame::OriginFetch {
                r, repo, url, cred, ..
            } => self.origin_fetch(r, repo, url, cred),
            Frame::Start {
                r,
                image,
                env,
                net_hosts,
                net,
                pins,
                parser,
            } => self.start(
                b2,
                &r,
                launch::StartAsk {
                    image,
                    env,
                    net_hosts,
                    net,
                    pins,
                    parser,
                },
            ),
            Frame::UnitsAsk { r, argv } => {
                self.units_ask.insert((r.job, r.attempt), argv);
                Next::Go
            }
            Frame::UnitsPlan { r, argv, skip } => self.units_plan(&r, argv, skip),
            Frame::Attach { r, log_offset } => self.attach(&r, log_offset),
            Frame::Cancel { r } => self.cancel(&r),
            // the job store's decision that a job this runner froze for other programs' load goes on (a thaw for an attempt
            // that is not the live one, or not frozen, changes nothing)
            Frame::Thaw { r } => {
                if self.live.values().any(|l| l.meta.r == r) && self.load_frozen.contains(&r.job) {
                    self.load_frozen.retain(|j| *j != r.job);
                    self.paused.retain(|j| *j != r.job);
                    self.unpause(b2, &r.job);
                }
                Next::Go
            }
            Frame::Head { at, mem_mib, cpu } => {
                self.head = (at > 0).then_some(admit::HeadHere {
                    need: forseti::Need { mem_mib, cpu },
                    at,
                });
                Next::Go
            }
            Frame::Rules {
                battery_ok,
                heavy_until,
                max_job_mib,
            } => self.rules(battery_ok, heavy_until, max_job_mib),
            Frame::Done { r } => self.done(&r),
            Frame::Key(k) => self.key(k),
            Frame::Pins { pins } => self.pins(pins),
            Frame::Evict { order, ids, why } => self.evict(order, ids, why),
            Frame::DiskPolicy { hash, policy } => self.disk_policy_frame(&hash, &policy),
            Frame::Reclaim { order, dry_run } => self.reclaim(order, dry_run),
            // a copy's frames ([`copies`]), else a frame this end does not take
            other => self.copy_frame(other),
        }
    }

    fn hello(&mut self, b: &saman::Blocking, version: u32, hub_id: &str) -> Next {
        if hub_id != self.cfg.hub_id {
            self.send(&Frame::Bye {
                why: format!("this serve is hub {}'s, not {hub_id}'s", self.cfg.hub_id),
            });
            return Next::Stop;
        }
        if version != PROTO_VERSION {
            annall::eline!(
                "sleipnir serve: the hub speaks version {version}, this runner {PROTO_VERSION}"
            );
        }
        self.hello = true;
        self.telemetry_start(b);
        self.net_start();
        let (ctx, held) = (self.ctx(), self.held());
        self.call(
            &calls::PROBE,
            "hello",
            None,
            move |b| Hello {
                missing: ctx.platform.contract(b).err().unwrap_or_default(),
                found: ctx.ours(b, &held),
                boot_id: ctx.platform.boot_id(b),
                linger: ctx.platform.survives_link(b),
            },
            |s, b, done| match done {
                Ok(h) => s.helloed(b, h),
                Err(e) => {
                    s.send(&Frame::Bye {
                        why: format!("the hello: {e}"),
                    });
                    Next::Stop
                }
            },
        )
    }

    /// The hello's probe H: the running attempts taken on, then `hello-ok`, `ready`, the inventory and the whole disk.
    fn helloed(&mut self, b: &saman::Blocking, h: Hello) -> Next {
        // a record closed with the hub (it took the result, or no hub wants it) is the runner's own to clean: the hub forgot
        // the job and has nothing to say of it (proof run ipf7: 25 old folders listed, each logged and ignored)
        let attempts = h
            .found
            .iter()
            .filter(|f| !f.settled_with_hub())
            .map(attempts::Found::info)
            .collect();
        self.take_running(h.found);
        let ok = Frame::HelloOk {
            version: PROTO_VERSION,
            bundle: self.bundle.clone(),
            hub_id: self.cfg.hub_id.clone(),
            runner_id: self.cfg.name.clone(),
            boot_id: h.boot_id,
            linger: h.linger,
            attempts,
            missing: h.missing,
        };
        if self.send(&ok) == Next::Stop || self.ready(b) == Next::Stop {
            return Next::Stop;
        }
        if self.inventory() == Next::Stop {
            return Next::Stop;
        }
        // the pool its running jobs hold tokens of is this `serve`'s again
        if self.jobserver_adopt() == Next::Stop {
            return Next::Stop;
        }
        self.sweep_projection();
        // what a crashed runner or a lost hub left (units, scopes, cgroups): the running attempts are taken on, so none is
        // taken for a leak; the hello is the event, no timer
        self.cleanup(b);
        // a new link hears the whole disk
        self.disk_report()
    }

    fn probe_result(&mut self) -> Next {
        let ctx = self.ctx();
        self.call(
            &calls::PROBE,
            "probe",
            None,
            move |b| {
                let (facts, mut missing) = match ctx.platform.contract(b) {
                    Ok(f) => (Some(f), vec![]),
                    Err(m) => (None, m),
                };
                let (limits, late, features) = ctx.platform.job_runner(b);
                // the caps check that did not answer in time is a late item, never a refusal
                if let Some(why) = late {
                    missing.push(Missing {
                        what: format!("the caps check ({why})"),
                        fix: "none: the next check asks again".into(),
                        late: true,
                    });
                }
                let mem_available_mib = ctx
                    .platform
                    .machine(b, now_s(), &ctx.limits)
                    .map_or(0, |m| m.mem_available_mib);
                Frame::ProbeResult {
                    facts,
                    missing,
                    limits,
                    features,
                    mem_available_mib,
                }
            },
            |s, _b, done| match done {
                Ok(f) => s.send(&f),
                Err(e) => {
                    annall::eline!("sleipnir serve: the probe: {e}");
                    Next::Go
                }
            },
        )
    }

    /// The records of our started attempts, as a call counts them ([`work::running_of`]).
    fn started(&self) -> Vec<Meta> {
        self.live
            .values()
            .filter(|l| l.meta.started().is_some())
            .map(|l| l.meta.clone())
            .collect()
    }

    /// `ready`: the machine read on its class ([`work::Ctx::sample`]), then the ladder, the grows, the jobserver, the
    /// weights and the IO steps of that read, and the frame. One read at a time.
    fn ready(&mut self, _b: &saman::Blocking) -> Next {
        if self.running("ready") {
            // the read in flight took its lists before the event that asks this one (a job's end), so it can not say what
            // that event changed: the next read is owed, and the end of the one in flight starts it (an event, no timer)
            self.ready_due = true;
            return Next::Go;
        }
        self.last_ready = Instant::now();
        self.ready_due = false;
        let ctx = self.ctx();
        let started = self.started();
        let near: Vec<(calls::AttemptKey, String, u64, u64)> = self
            .live
            .iter()
            .filter(|(_, l)| {
                l.meta.started().is_some() && !l.ended() && !self.paused.contains(&l.meta.r.job)
            })
            .map(|(k, l)| {
                let m = &l.meta;
                (
                    k.clone(),
                    m.r.job.clone(),
                    m.grant.mem_cap_mib,
                    forseti::ceiling::hard(m.spec.mem_mib.max, None),
                )
            })
            .collect();
        self.call(
            &calls::SAMPLE,
            "ready",
            None,
            move |b| ctx.sample(b, &started, near),
            |s, b, done| match done {
                Ok(sample) => s.readied(b, sample),
                Err(e) => {
                    annall::eline!("sleipnir serve: the machine read: {e}");
                    Next::Go
                }
            },
        )
    }

    /// The machine read S: what it sets off here, and `ready`.
    fn readied(&mut self, b2: &saman::Blocking, s: Sample) -> Next {
        let sampled_ms = s.sampled_ms;
        let mut m = match s.m {
            Ok(m) => m,
            Err(e) => {
                annall::eline!("sleipnir serve: the machine can't be read: {e}");
                // a machine not read admits nothing: the hub hears it in the room, never a stale free memory
                let gone = self.room.changed(0, true, vec![], None);
                if let Some(r) = gone
                    && self.send_room(r) == Next::Stop
                {
                    return Next::Stop;
                }
                return self.send(&Frame::Ready {
                    mem_available_mib: 0,
                    free_cpu: 0.0,
                    psi: Default::default(),
                    running: vec![],
                    slots: vec![],
                    images: vec![],
                    on_battery: false,
                    sampled_ms,
                    ours_mib: 0,
                    others_mib: 0,
                });
            }
        };
        m.running = s.running;
        // the pressure an offer was refused for is under its limit now (or no longer read): the read that says so is the
        // last one owed, and the hub offers the job again on this `ready`
        self.pressure_over.read(&m.psi);
        // an admitted attempt that has not launched holds its reserve from its admission: the budget the hub hears
        // counts it, but the ladder and the grows (they work on `m`) never see it, so none is paused or evicted before
        // it starts
        let waiting: Vec<Meta> = self
            .live
            .values()
            .filter(|l| l.meta.started().is_none() && !l.ended())
            .map(|l| l.meta.clone())
            .collect();
        let mut held = m.clone();
        held.running
            .extend(work::running_of(&waiting, |_| None, |_| None));
        let b = forseti::budget(&held, &self.limits);
        let running = self
            .live
            .values()
            .filter(|l| l.meta.started().is_some())
            .map(|l| l.meta.r.clone())
            .collect();
        self.ladder(b2, &m, s.pressure);
        let (ours_mib, others_mib) = forseti::ladder::split_load(&m);
        self.grow(s.candidates, &m.running);
        self.jobserver_tick(&m, &b);
        self.weigh(&m.running, &s.units);
        self.io_tick(b2, &m, &s.units);
        // what a job may take here and what we hold: told when it changed, by the read that carries the same facts, and
        // before the `ready` of that read (the hub weighs what a `ready` says by the room it has)
        let held_rows = held
            .running
            .iter()
            .map(|r| forseti::attempt::HeldRow {
                job: r.id.0.clone(),
                reserve_mib: r.reserve_mib,
            })
            .collect();
        if let Some(r) = self
            .room
            .changed(b.mem_mib, self.stop_admitting, held_rows, s.disk)
            && self.send_room(r) == Next::Stop
        {
            return Next::Stop;
        }
        // what makes a start warm here: the job's slot, and its image
        let images = self.images.iter().cloned().collect();
        self.send(&Frame::Ready {
            mem_available_mib: m.mem_available_mib,
            free_cpu: b.cpu,
            psi: m.psi,
            running,
            slots: s.slots,
            images,
            on_battery: !m.on_ac,
            sampled_ms,
            ours_mib,
            others_mib,
        })
    }

    /// The `room` frame of ROOM.
    fn send_room(&mut self, room: forseti::attempt::RoomView) -> Next {
        self.send(&Frame::Room {
            version: room.version,
            free_mib: room.free_mib,
            stopped: room.stopped,
            held: room.held,
            waits: room.waits,
            disk: room.disk,
            disk_waits: room.disk_waits,
        })
    }

    /// Lets job ID go on after a pause.
    fn unpause(&mut self, b: &saman::Blocking, id: &str) {
        match self.platform.unpause(b, id) {
            Ok(()) => {
                self.unfreeze_mark(b, id);
                self.mark(id, "resumed", "")
            }
            Err(e) => annall::eline!("sleipnir serve: {e}"),
        }
    }

    /// Lets every job go on that is paused: what this `serve` paused, and (at its start) what an earlier one left
    /// paused, which its attempt's `disturbed` mark says.
    fn resume_all(&mut self, b: &saman::Blocking, left: bool) {
        self.load_frozen.clear();
        for id in std::mem::take(&mut self.paused) {
            self.unpause(b, &id);
        }
        if left {
            let ids: Vec<String> = self
                .live
                .values()
                .filter(|l| {
                    eitri::read_string(
                        b,
                        std::path::Path::new(&l.dir.join(jobexec::DISTURBED)),
                        eitri::SMALL_FILE,
                    )
                    .is_ok_and(|s| s.trim() == "paused")
                })
                .map(|l| l.meta.r.job.clone())
                .collect();
            for id in ids {
                self.unpause(b, &id);
            }
        }
    }

    /// A job let go on is no longer frozen for another program's load: its mark ([`jobexec::FROZEN_FOR_LOAD`]) goes, so a
    /// later end of its time box is a `timeout` again.
    fn unfreeze_mark(&self, b: &saman::Blocking, id: &str) {
        if let Some(l) = self.live.values().find(|l| l.meta.r.job == id) {
            let mark = l.dir.join(jobexec::FROZEN_FOR_LOAD);
            if eitri::fs::present(b, &mark) {
                note("frozen mark", eitri::fs::remove_file(b, &mark));
            }
        }
    }

    /// Lets job ID go on after a pause, on the control class (the ladder's resume).
    fn unpause_call(&mut self, id: &str) {
        let (platform, job) = (self.platform.clone(), id.to_string());
        self.call(
            &calls::CONTROL,
            "unpause",
            None,
            move |b| platform.unpause(b, &job),
            {
                let id = id.to_string();
                move |s, b, done| {
                    match done.and_then(|u| u) {
                        Ok(()) => {
                            s.unfreeze_mark(b, &id);
                            s.mark(&id, "resumed", "")
                        }
                        Err(e) => annall::eline!("sleipnir serve: {e}"),
                    }
                    Next::Go
                }
            },
        );
    }

    /// Pauses job ID once, marking its attempt disturbed first (on the control class; it counts as paused from now,
    /// and not when the pause fails).
    ///
    /// LOAD: the numbers of a freeze for other programs' load (available memory, the floor, ours, the others'). Such a job
    /// is told to the hub as a fact (`froze`, with what is left of its time box) once the freeze took, and is let go only
    /// by the hub's `thaw`.
    fn pause(&mut self, id: &str, load: Option<(u64, u64, u64, u64)>) {
        let Some(l) = self.live.values().find(|l| l.meta.r.job == id) else {
            return;
        };
        if self.paused.iter().any(|p| p == id) {
            return;
        }
        let (dir, platform, job) = (l.dir.clone(), self.platform.clone(), id.to_string());
        let (r, box_left_s) = (
            l.meta.r.clone(),
            l.meta
                .spec
                .timeout_s
                .saturating_sub(now_s().saturating_sub(l.meta.started().unwrap_or_else(now_s)))
                .max(1),
        );
        self.paused.push(id.to_string());
        if load.is_some() {
            self.load_frozen.push(id.to_string());
        }
        let id = id.to_string();
        self.call(
            &calls::CONTROL,
            "pause",
            None,
            move |b| {
                note("paused mark", jobexec::disturbed(b, &dir, "paused"));
                platform.pause(b, &job)
            },
            move |s, _b, done| {
                match done.and_then(|p| p) {
                    Ok(()) => {
                        annall::eline!("sleipnir serve: the ladder pauses {id}");
                        s.mark(&id, "paused", "memory pressure");
                        if let Some((available_mib, floor_mib, ours_mib, others_mib)) = load {
                            return s.send(&Frame::Froze {
                                r,
                                available_mib,
                                floor_mib,
                                ours_mib,
                                others_mib,
                                box_left_s,
                            });
                        }
                    }
                    Err(e) => {
                        annall::eline!("sleipnir serve: {e}");
                        s.paused.retain(|p| *p != id);
                        s.load_frozen.retain(|p| *p != id);
                    }
                }
                Next::Go
            },
        );
    }

    /// Running P4–P5 jobs yield CPU while a P1–P2 offer was refused for CPU since the last `ready`
    /// ([`resize::weights`]); a weight is set only when it changes (on the control class; UNITS: what each job's
    /// weights are set on).
    fn weigh(&mut self, ours: &[RunningJob], units: &BTreeMap<String, String>) {
        let running: Vec<(String, forseti::Priority)> = ours
            .iter()
            .filter_map(|r| Some((units.get(&r.id.0)?.clone(), r.priority)))
            .collect();
        let want = resize::weights(&running, std::mem::take(&mut self.p12_waiting));
        self.weights.retain(|u, _| want.iter().any(|(w, _)| w == u));
        for (unit, w) in want {
            if self
                .weights
                .get(&unit)
                .copied()
                .unwrap_or(resize::WEIGHT_NORMAL)
                == w
            {
                continue;
            }
            // set from now; a weight that could not be set is tried again at the next `ready`
            self.weights.insert(unit.clone(), w);
            let platform = self.platform.clone();
            let u = unit.clone();
            self.call(
                &calls::CONTROL,
                "weight",
                None,
                move |b| platform.set_weight(b, &u, w),
                move |s, _b, done| {
                    if let Err(e) = done.and_then(|d| d) {
                        annall::eline!("sleipnir serve: {e}");
                        s.weights.remove(&unit);
                    }
                    Next::Go
                },
            );
        }
    }

    /// Writes REASON in DIR, then kills job ID's command (on the control class, holding attempt KEY when one is
    /// named; FIRST, when one is named, marks DIR before): job-exec sees it end and writes the verdict the reason
    /// names.
    fn kill(
        &mut self,
        key: Option<calls::AttemptKey>,
        first: Option<fn(&saman::Blocking, &Path)>,
        dir: &Path,
        id: &str,
        reason: &str,
    ) {
        let ctx = self.ctx();
        let (dir, job, why) = (dir.to_path_buf(), id.to_string(), reason.to_string());
        let (id, reason) = (id.to_string(), reason.to_string());
        self.call(
            &calls::CONTROL,
            "kill",
            key,
            move |b| {
                if let Some(mark) = first {
                    mark(b, &dir);
                }
                ctx.kill(b, &dir, &job, &why)
            },
            move |s, _b, done| {
                match done {
                    Ok(()) => s.mark(&id, "killed", &reason),
                    Err(e) => annall::eline!("sleipnir serve: the kill of {id}: {e}"),
                }
                Next::Go
            },
        );
    }

    /// The machine's jobserver pool made on the control class for the start of R (ASK), the first job that takes part
    /// in it (its pack says `jobserver`); the starts that come meanwhile wait for it too. Then sized by a `ready` read at
    /// once, then on every `ready` ([`Serve::jobserver_tick`]). A pool that can't be made is said, and its starts go
    /// without it.
    fn jobserver_open(&mut self, _b: &saman::Blocking, r: JobRef, ask: launch::StartAsk) -> Next {
        if let JobPool::Opening(waiting) = &mut self.jobserver {
            waiting.push((r, ask));
            return Next::Go;
        }
        self.jobserver_make(vec![(r, ask)])
    }

    /// A `serve` started again beside running jobs that take part in the jobserver takes the pool over at its hello (the
    /// event), not when a new such job starts: the jobs hold tokens of the pool a `serve` before made, and until this
    /// `serve` owns the pool again nothing sizes it by the budget or counts what those jobs return. Nothing waits for it
    /// (no start is pending), so the pool is made, sized by a `ready`, and left open.
    fn jobserver_adopt(&mut self) -> Next {
        let takes_part = self
            .live
            .values()
            .any(|l| l.meta.started().is_some() && l.meta.spec.derived.jobserver);
        if !takes_part || !matches!(self.jobserver, JobPool::Closed) {
            return Next::Go;
        }
        self.jobserver_make(vec![])
    }

    /// The pool made on the control class, the starts WAITING for it (none when it is taken over) started when it is
    /// made. The one place that opens the pool: a first job that takes part, or the hello of a restarted `serve`.
    fn jobserver_make(&mut self, waiting: Vec<(JobRef, launch::StartAsk)>) -> Next {
        let dir = self.cfg.root.join("jobserver");
        self.jobserver = JobPool::Opening(waiting);
        self.call(
            &calls::CONTROL,
            "jobserver-open",
            None,
            move |b| crate::linux::jobserver::Pool::open(b, &dir),
            |s, b, done| {
                let waiting = match std::mem::replace(&mut s.jobserver, JobPool::Closed) {
                    JobPool::Opening(w) => w,
                    _ => vec![],
                };
                let fifo = match done.and_then(|made| made) {
                    Ok(pool) => {
                        let fifo = pool.path().to_path_buf();
                        s.jobserver = JobPool::Open(
                            fifo.clone(),
                            std::sync::Arc::new(std::sync::Mutex::new(Some(pool))),
                            std::sync::Arc::new(saman::Serial::new()),
                        );
                        // sized by the machine as read now (a `ready`), never by a read on the loop
                        s.last_ready = Instant::now();
                        if s.ready(b) == Next::Stop {
                            return Next::Stop;
                        }
                        Some(fifo)
                    }
                    Err(e) => {
                        annall::eline!("sleipnir serve: {e}");
                        None
                    }
                };
                for (r, ask) in waiting {
                    if s.start_with(&r, ask, fifo.clone()) == Next::Stop {
                        return Next::Stop;
                    }
                }
                Next::Go
            },
        )
    }

    /// Sizes the jobserver's pool to the budget now ([`forseti::jobserver::tokens`]): the CPU and memory the machine can
    /// still give it plus what its own jobs hold, less the cores a refused P1–P2 offer needs. A rise is tokens at once;
    /// a fall takes tokens back only as the jobs return them. The fifo's tokens and the count file are written on the
    /// control class, one size at a time (the next `ready` sizes it again).
    fn jobserver_tick(&mut self, m: &forseti::MachineState, b: &forseti::Budget) {
        let JobPool::Open(_, pool, turn) = &self.jobserver else {
            return;
        };
        let (pool, turn) = (pool.clone(), turn.clone());
        if self.running("jobserver") {
            return;
        }
        // the cores a refused P1-P2 offer needs are kept for the sizing that uses them: a read that finds no pool, or a
        // sizing under way, leaves them for the next one (the concurrency audit, C13 b)
        let cores = std::mem::take(&mut self.p12_cores);
        // a job that takes part may hold tokens until it has ended: when none is alive, the tokens that are not in the
        // fifo are lost with the jobs that were killed, and the pool counts them again (the concurrency audit, C2)
        let jobs_hold = self
            .live
            .values()
            .any(|l| l.meta.spec.derived.jobserver && !l.ended());
        let mine: BTreeSet<String> = self
            .live
            .values()
            .filter(|l| l.meta.started().is_some() && l.meta.spec.derived.jobserver)
            .map(|l| l.meta.r.job.clone())
            .collect();
        let unit_mib = self
            .live
            .values()
            .filter(|l| l.meta.spec.derived.jobserver)
            .filter_map(|l| l.meta.spec.derived.unit_mib)
            .min()
            .unwrap_or(self.sizing.unit_mib);
        // the measured peaks of the pool's units, biggest first, from the estimates its jobs were admitted with: kept from
        // the admission until the job's end, also while it waits for its inputs and its start (C13 a)
        let alive: BTreeSet<&str> = self
            .live
            .values()
            .filter(|l| l.meta.spec.derived.jobserver && !l.ended())
            .map(|l| l.meta.r.job.as_str())
            .collect();
        self.pool_units.retain(|id, _| alive.contains(id.as_str()));
        let mut units: Vec<u64> = self.pool_units.values().flatten().copied().collect();
        units.sort_unstable_by(|a, b| b.cmp(a));
        units.truncate(256);
        let (mut pool_cpu, mut pool_mib) = (0.0, 0);
        for r in m.running.iter().filter(|r| mine.contains(&r.id.0)) {
            pool_cpu += if r.expected.known() {
                r.expected.cpu
            } else {
                f64::from(r.cores)
            };
            pool_mib += r.reserve_mib.saturating_sub(r.current_mib);
        }
        let n = forseti::jobserver::tokens(&forseti::jobserver::PoolInput {
            units,
            budget: *b,
            pool_cpu,
            pool_mib,
            unit_mib,
            waiting_p12_cores: cores,
        });
        // the same look counts each job's compilers: the parallelism its result records (`parallel`)
        let platform = self.platform.clone();
        let ids: Vec<String> = mine.into_iter().collect();
        self.call(
            &calls::CONTROL,
            "jobserver",
            None,
            move |b| {
                let total =
                    crate::linux::jobserver::Pool::set_target_shared(b, &turn, &pool, n, jobs_hold);
                let rustc: Vec<(String, u32)> = ids
                    .into_iter()
                    .map(|id| {
                        let n = platform.job_procs(b, &id, "rustc");
                        (id, n)
                    })
                    .collect();
                (total, rustc)
            },
            |s, _b, done| {
                match done {
                    Ok((total, rustc)) => {
                        let total = total
                            .inspect_err(|e| annall::eline!("sleipnir serve: {e}"))
                            .ok();
                        if let Some(total) = total {
                            let at = now_s();
                            for (id, n) in rustc {
                                for (_, l) in s.live.iter_mut().filter(|(k, _)| k.0 == id) {
                                    l.parallel.look(at, total, n);
                                }
                            }
                        }
                    }
                    Err(e) => annall::eline!("sleipnir serve: {e}"),
                }
                Next::Go
            },
        );
    }

    /// IO as a budget: every running job's `IOWeight` follows its priority, and under IO pressure the lowest-priority
    /// `io_heavy` job is capped (`io.max`) until the pressure falls ([`forseti::io::steps`]). A weight or cap the
    /// platform can't set is said once, never silently dropped. The weights and caps are set on the control class
    /// (UNITS: what each job's weights are set on).
    fn io_tick(
        &mut self,
        _b: &saman::Blocking,
        m: &forseti::MachineState,
        units: &BTreeMap<String, String>,
    ) {
        let running: Vec<(String, forseti::Priority)> = m
            .running
            .iter()
            .filter_map(|r| Some((units.get(&r.id.0)?.clone(), r.priority)))
            .collect();
        self.io_weights
            .retain(|u, _| running.iter().any(|(w, _)| w == u));
        for (unit, p) in running {
            let w = forseti::io::weight_of(p);
            if self.io_weights.get(&unit) == Some(&w) {
                continue;
            }
            // tried: a platform without weights is said once, not at every `ready`
            self.io_weights.insert(unit.clone(), w);
            let platform = self.platform.clone();
            self.control("io-weight", move |b| {
                if let Err(e) = platform.set_io_weight(b, &unit, w) {
                    annall::eline!("sleipnir serve: {e}");
                }
            });
        }
        let jobs: Vec<forseti::io::IoJob> = m
            .running
            .iter()
            .map(|r| forseti::io::IoJob {
                id: r.id.clone(),
                priority: r.priority,
                io_heavy: self
                    .live
                    .values()
                    .any(|l| l.meta.r.job == r.id.0 && l.meta.spec.derived.io_heavy),
                expected_mbps: r.expected.io_p95_mbps,
            })
            .collect();
        self.io_capped.retain(|j| jobs.iter().any(|x| x.id == *j));
        let steps = forseti::io::steps(
            m.psi.io_full10,
            self.limits.psi.io_full10,
            &self.io_capped,
            &jobs,
        );
        for step in steps {
            let platform = self.platform.clone();
            match step {
                // capped from now; a cap that could not be set is lifted from the list, and tried again
                forseti::io::IoStep::Cap { job, mbps } => {
                    self.io_capped.push(job.clone());
                    self.call(
                        &calls::CONTROL,
                        "io-cap",
                        None,
                        {
                            let id = job.0.clone();
                            move |b: &saman::Blocking| platform.io_cap(b, &id, Some(mbps))
                        },
                        move |s, _b, done| {
                            match done.and_then(|c| c) {
                                Ok(()) => {
                                    s.io_cap_said = None;
                                    annall::eline!(
                                        "sleipnir serve: IO pressure caps {job} at {mbps:.0} MiB/s"
                                    );
                                }
                                Err(e) => {
                                    // a failure that stands is said once, not at every sample
                                    let text = e.to_string();
                                    if s.io_cap_said.as_deref() != Some(text.as_str()) {
                                        annall::eline!("sleipnir serve: {text}");
                                        s.io_cap_said = Some(text);
                                    }
                                    s.io_capped.retain(|j| *j != job);
                                }
                            }
                            Next::Go
                        },
                    );
                }
                forseti::io::IoStep::Lift(job) => {
                    self.io_capped.retain(|j| *j != job);
                    self.control("io-lift", move |b| {
                        if let Err(e) = platform.io_cap(b, &job.0, None) {
                            annall::eline!("sleipnir serve: {e}");
                        }
                    });
                }
            }
        }
    }

    /// WORK on the control class as the call LABEL, holding no attempt: a change whose end only says what failed.
    fn control(
        &mut self,
        label: &'static str,
        work: impl FnOnce(&saman::Blocking) + Send + 'static,
    ) {
        self.call(&calls::CONTROL, label, None, work, move |_, _b, done| {
            if let Err(e) = done {
                annall::eline!("sleipnir serve: `{label}`: {e}");
            }
            Next::Go
        });
    }

    fn refuse(&mut self, r: JobRef, why: impl Into<String>) -> Next {
        self.send(&Frame::Refuse {
            r,
            why: why.into(),
            reason: None,
        })
    }

    /// The live attempt R names, nonce and hub included.
    fn find(&self, r: &JobRef) -> Option<&Live> {
        self.live
            .get(&(r.job.clone(), r.attempt))
            .filter(|l| l.meta.r == *r)
    }

    /// The hub attaches to attempt R at OFFSET: its log is sent from there. A finished attempt of ours from an earlier
    /// `serve` is read back from its folder first (on the control class).
    fn attach(&mut self, r: &JobRef, offset: u64) -> Next {
        let key = (r.job.clone(), r.attempt);
        if self.live.contains_key(&key) {
            return self.attached(r, offset);
        }
        let dir = attempts::dir(&self.cfg.root, &r.job, r.attempt);
        let hub_id = self.cfg.hub_id.clone();
        let r = r.clone();
        self.call(
            &calls::CONTROL,
            "attach",
            Some(key.clone()),
            {
                let r = r.clone();
                move |b: &saman::Blocking| {
                    attempts::read_meta(b, &dir)
                        .ok()
                        .filter(|m| m.hub_id == hub_id && m.r == r)
                        .map(|m| (dir, m))
                }
            },
            move |s, _b, done| match done {
                Ok(Some((dir, meta))) => {
                    s.live.entry(key).or_insert(Live::new(dir, meta));
                    s.attached(&r, offset)
                }
                Ok(None) => {
                    annall::eline!(
                        "sleipnir serve: attach for an attempt this runner doesn't hold: {r:?}"
                    );
                    Next::Go
                }
                // a refused read (its class is full) is owed, never dropped: the hub shows the attempt running until the
                // runner answers, so the attach is asked again at the next tick
                Err(e) => {
                    annall::eline!("sleipnir serve: attach for {r:?}: {e}: asked again");
                    let key = (r.job.clone(), r.attempt);
                    s.owed_attach.insert(key, (r, offset));
                    Next::Go
                }
            },
        )
    }

    /// The one writer of an attempt's record ([`forseti::attempt::Attempt::step`]): EVENT moves attempt KEY's phase, and
    /// when the phase changed the record is written to the attempt's folder on the control class, holding the attempt
    /// (so the next frame for it waits for the write). A step the phase does not take is said and changes nothing; an
    /// attempt this `serve` does not hold is not here (the hub's `done` of a kept one is [`Serve::done`]).
    fn attempt_step(&mut self, key: &calls::AttemptKey, event: forseti::attempt::Event) -> Next {
        let Some(l) = self.live.get_mut(key) else {
            return Next::Go;
        };
        let before = l.meta.record.phase;
        if let Err(bad) = l.meta.record.step(event) {
            annall::eline!("sleipnir serve: {}.{}: {bad}", key.0, key.1);
            return Next::Go;
        }
        if l.meta.record.phase == before {
            return Next::Go;
        }
        let (dir, record) = (l.dir.clone(), l.meta.record.clone());
        let what = format!("{}.{}'s record", key.0, key.1);
        self.call(
            &calls::CONTROL,
            "attempt record",
            Some(key.clone()),
            move |b| attempts::write_record(b, &dir, &record),
            move |_, _b, done| {
                match done {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => annall::eline!("sleipnir serve: {what}: {e}"),
                    Err(e) => annall::eline!("sleipnir serve: {what}: {e}"),
                }
                Next::Go
            },
        )
    }

    /// The hub's list of the attempts it holds here ([`Frame::Named`]) is the truth: a launched attempt of ours it does
    /// not name is held for its grace (its time box) and then reaped; one it names is taken back from a hold. The grace of
    /// an attempt already held does not grow at the next list. The hold and its deadline are in the attempt's record, so a
    /// restart of this `serve` keeps them.
    fn named(&mut self, named: Vec<JobRef>) -> Next {
        let now = now_s();
        let lists: Vec<_> = self
            .live
            .iter()
            .map(|(k, l)| {
                (
                    k.clone(),
                    attempts::is_named(&named, &l.meta.r),
                    l.meta.spec.timeout_s.max(60),
                )
            })
            .collect();
        for (key, named, grace_s) in lists {
            let event = forseti::attempt::Event::Named {
                named,
                now,
                grace_s,
            };
            if self.attempt_step(&key, event) == Next::Stop {
                return Next::Stop;
            }
        }
        Next::Go
    }

    /// The held attempts whose grace has ended: the clock cancels them as reaped and their unit is stopped as a cancel
    /// stops it; once it is down their end is read like any end, and their record closes (the hub does not want them).
    fn reap_held(&mut self) -> Next {
        use forseti::attempt::{Event, Phase};
        let now = now_s();
        let due: Vec<_> = self
            .live
            .iter()
            .filter(
                |(_, l)| matches!(l.meta.record.phase, Phase::Held { until, .. } if now >= until),
            )
            .map(|(k, l)| (k.clone(), l.meta.r.clone()))
            .collect();
        for (key, r) in due {
            if self.busy(&key) {
                continue;
            }
            annall::eline!("sleipnir serve: {r:?} was named by no hub in its grace: ended");
            if self.attempt_step(&key, Event::Tick { now }) == Next::Stop {
                return Next::Stop;
            }
            self.stop_unit(&key);
        }
        Next::Go
    }

    /// Stops the unit of attempt KEY as a cancel does: its end says `cancelled`.
    fn stop_unit(&mut self, key: &calls::AttemptKey) {
        let Some(l) = self.live.get(key) else {
            return;
        };
        let (dir, job) = (l.dir.clone(), l.meta.r.job.clone());
        self.kill(Some(key.clone()), None, &dir, &job, "cancelled");
    }

    /// The attaches that got no answer, asked again now (one tick's try each; a refusal puts it back).
    fn retry_attaches(&mut self) -> Next {
        for (_, (r, offset)) in std::mem::take(&mut self.owed_attach) {
            if self.attach(&r, offset) == Next::Stop {
                return Next::Stop;
            }
        }
        Next::Go
    }

    fn attached(&mut self, r: &JobRef, offset: u64) -> Next {
        match self.live.get_mut(&(r.job.clone(), r.attempt)) {
            Some(l) if l.meta.r == *r => {
                // the hub's copy ends at OFFSET: what it holds, and where the credit window starts
                l.pump = Some(offset);
                l.acked = offset;
            }
            _ => annall::eline!("sleipnir serve: attach with another nonce: {r:?}"),
        }
        Next::Go
    }

    /// The hub's cancel of attempt R: its record says so, then a started one is killed (its end says `cancelled`), one
    /// not started ended `cancelled` here; on the control class, holding the attempt. An attempt that ended has nothing
    /// to cancel.
    fn cancel(&mut self, r: &JobRef) -> Next {
        // an offer that still waits for its turn is withdrawn: the hub is not waiting for an answer
        self.offers_wait.retain(|o| !o.is(r));
        let Some(l) = self.find(r) else {
            // no attempt here: the hub withdraws a job this runner refused (it was stopped, ended or placed elsewhere), so
            // its wait row goes with the hub's word, and the room that says so is read at once; the wait's timer ends
            if self.room.admitted(&r.job) {
                self.ready_due = true;
            }
            return Next::Go;
        };
        if l.ended() {
            return Next::Go;
        }
        let key = (r.job.clone(), r.attempt);
        let (dir, meta) = (l.dir.clone(), l.meta.clone());
        self.units_ask.remove(&key);
        self.parked.remove(&key);
        let started = meta.started().is_some();
        let cancel = forseti::attempt::Event::Cancel { at: now_s() };
        if self.attempt_step(&key, cancel) == Next::Stop {
            return Next::Stop;
        }
        if started {
            self.stop_unit(&key);
            return Next::Go;
        }
        let ctx = self.ctx();
        let k = key.clone();
        self.call(
            &calls::CONTROL,
            "cancel",
            Some(key),
            move |b| {
                // (the reservation file goes with the cleanup that the attempt's end runs: `Attempt::owed`)
                ctx.write_result(b, &dir, &meta, Verdict::Cancelled);
            },
            move |s, _b, done| {
                if let Err(e) = done {
                    annall::eline!("sleipnir serve: {}'s cancel: {e}", k.0);
                }
                if let Some(l) = s.live.get_mut(&k) {
                    l.pump = Some(0);
                }
                Next::Go
            },
        )
    }

    /// The hub collected attempt R: its record is closed in its folder (on the control class, the same
    /// [`forseti::attempt::Attempt::step`] as [`Serve::attempt_step`]: a kept attempt is no longer live), then it goes
    /// from here and the cleanup runs. A record that is closed already (a reaped attempt) takes no second close.
    fn done(&mut self, r: &JobRef) -> Next {
        use forseti::attempt::Event;
        let dir = attempts::dir(&self.cfg.root, &r.job, r.attempt);
        let hub_id = self.cfg.hub_id.clone();
        let r = r.clone();
        let key = (r.job.clone(), r.attempt);
        self.call(
            &calls::CONTROL,
            "done",
            Some(key.clone()),
            {
                let r = r.clone();
                move |b: &saman::Blocking| match attempts::read_meta(b, &dir) {
                    Ok(mut meta) if meta.hub_id == hub_id && meta.r == r => {
                        if meta.record.over() {
                            return Some(Ok(()));
                        }
                        let closed = meta.record.step(Event::Collect).map_err(|e| e.to_string());
                        let written = closed.and_then(|()| {
                            attempts::write_record(b, &dir, &meta.record).map_err(|e| e.to_string())
                        });
                        Some(written)
                    }
                    _ => None,
                }
            },
            move |s, b, done| match done {
                Ok(Some(Ok(()))) => {
                    s.live.remove(&key);
                    s.cleanup(b);
                    Next::Go
                }
                Ok(Some(Err(why))) => {
                    annall::eline!("sleipnir serve: done for {r:?}: {why}");
                    Next::Go
                }
                Ok(None) => {
                    annall::eline!(
                        "sleipnir serve: done for an attempt this runner doesn't hold: {r:?}"
                    );
                    Next::Go
                }
                Err(e) => {
                    annall::eline!("sleipnir serve: done for {r:?}: {e}");
                    Next::Go
                }
            },
        )
    }

    /// A key for a started attempt of ours goes to its job helper, now or once the helper listens; it is never
    /// written, logged or kept past the attempt. Only its name is ever said.
    fn key(&mut self, k: Key) -> Next {
        let key = (k.r.job.clone(), k.r.attempt);
        match self.live.get_mut(&key) {
            Some(l) if l.meta.r == k.r && l.meta.started().is_some() => {
                l.keys.push(k);
                self.hand_keys(&key);
            }
            // before `start`: the deploy key of the origin fetch that follows, never the job's
            Some(l) if l.meta.r == k.r && l.sync.is_some() && !l.fetching => {
                l.origin_cred = Some(k);
            }
            _ => annall::eline!(
                "sleipnir serve: key {} for {:?}: not a started attempt of this hub's",
                k.name,
                k.r
            ),
        }
        Next::Go
    }

    /// Hands the attempt's waiting keys to its helper; a key stays while the helper isn't listening yet, and goes
    /// once the helper took or refused it.
    fn hand_keys(&mut self, key: &calls::AttemptKey) {
        if self.busy(key) {
            return;
        }
        let Some(l) = self.live.get_mut(key) else {
            return;
        };
        // the keys go with the call (the attempt's next frame waits for it); those the helper did not take come back
        let keys = std::mem::take(&mut l.keys);
        let (platform, dir, k) = (self.platform.clone(), l.dir.clone(), key.clone());
        self.call(
            &calls::CONTROL,
            "keys",
            Some(key.clone()),
            move |b| {
                keys.into_iter()
                    .filter(|k| {
                        match platform.hand_key(b, &dir, &k.name, k.value.expose().as_bytes()) {
                            Ok(()) => false,
                            Err(e)
                                if matches!(
                                    e.kind(),
                                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                                ) =>
                            {
                                true
                            }
                            Err(e) => {
                                annall::eline!(
                                    "sleipnir serve: key {} for {}: {e}",
                                    k.name,
                                    k.r.job
                                );
                                false
                            }
                        }
                    })
                    .collect::<Vec<Key>>()
            },
            move |s, _b, done| {
                match done {
                    Ok(left) => {
                        if let Some(l) = s.live.get_mut(&k) {
                            let newer = std::mem::replace(&mut l.keys, left);
                            l.keys.extend(newer);
                        }
                    }
                    Err(e) => annall::eline!("sleipnir serve: the keys of {}: {e}", k.0),
                }
                Next::Go
            },
        );
    }

    /// A cleanup pass ([`Platform::cleanup_pass`]), on a thread of its own when the loop has its events: one at a time,
    /// and one asked for while a pass runs runs when that one ends ([`Event::Cleaned`]).
    fn cleanup(&mut self, b: &saman::Blocking) {
        if self.cleaning {
            self.clean_again = true;
            return;
        }
        let owner = cleanup::Owner {
            hub_id: &self.cfg.hub_id,
            prefix: &self.cfg.prefix,
        };
        let pass = self.platform.cleanup_pass(b, &self.cfg.root, &owner);
        match self.events.clone() {
            Some(tx) => {
                let started = saman::spawn_thread("serve-cleanup", move |b| {
                    // the end is said when the thread ends however it ends: a pass that panics still frees the flag
                    let _ended = CleanEnd(tx);
                    pass(b);
                });
                match started {
                    Ok(_) => self.cleaning = true,
                    Err(e) => annall::eline!("sleipnir serve: serve-cleanup: {e}"),
                }
            }
            None => pass(b),
        }
    }

    /// A cleanup pass ended: the one asked for meanwhile starts.
    fn cleaned(&mut self, b: &saman::Blocking) {
        self.cleaning = false;
        if std::mem::take(&mut self.clean_again) {
            self.cleanup(b);
        }
    }

    /// A frame from the hub: with `--watchdog`, the heartbeat the watchdog reads (`contact` at every frame, `offer` at
    /// every offer), written at most every 5 s unless an offer came.
    fn heard(&mut self, f: &Frame) {
        if self.cfg.watchdog.is_none() {
            return;
        }
        let now = now_s();
        self.heartbeat.contact = now;
        let offer = matches!(f, Frame::Offer { .. });
        if offer {
            self.heartbeat.offer = now;
        }
        let due = self
            .heartbeat_written
            .is_none_or(|t| t.elapsed() >= crate::watchdog::POLL);
        if !offer && !due {
            return;
        }
        let path = self.cfg.root.join(crate::watchdog::HEARTBEAT);
        let body = serde_json::to_vec(&self.heartbeat).unwrap_or_default();
        // written from now on its class; one that fails is said, and the next frame writes it again
        self.heartbeat_written = Some(Instant::now());
        self.call(
            &calls::CONTROL,
            "heartbeat",
            None,
            move |b| {
                eitri::replace_file(b, std::path::Path::new(&path), AsRef::<[u8]>::as_ref(&body))
                    .map_err(|e| format!("{}: {e}", path.display()))
            },
            |s, _b, done| {
                if let Err(e) = done.map_err(|e| e.to_string()).and_then(|w| w) {
                    annall::eline!("sleipnir serve: the heartbeat {e}");
                    s.heartbeat_written = None;
                }
                Next::Go
            },
        );
    }

    /// With `--watchdog`: what it noticed (read on the sample class), sent up once each: the provider's notice as
    /// `preempting {at}`, the idle time as `idle {since}` (GCP, where the hub ends the machine).
    fn watchdog_news(&mut self) -> Next {
        let Some(dir) = self.cfg.watchdog.clone() else {
            return Next::Go;
        };
        if self.running("watchdog") {
            return Next::Go;
        }
        self.call(
            &calls::SAMPLE,
            "watchdog",
            None,
            move |b| {
                let read = |name: &str| -> Option<u64> {
                    crate::watchdog::read_small(b, &dir.join(name))?
                        .trim()
                        .parse()
                        .ok()
                };
                (
                    read(crate::watchdog::PREEMPTING),
                    read(crate::watchdog::IDLE),
                )
            },
            |s, _b, done| match done {
                Ok((preempting, idle)) => s.watchdog_said(preempting, idle),
                Err(e) => {
                    annall::eline!("sleipnir serve: the watchdog's files: {e}");
                    Next::Go
                }
            },
        )
    }

    /// The watchdog's files said PREEMPTING and IDLE: each sent up once.
    fn watchdog_said(&mut self, preempting: Option<u64>, idle: Option<u64>) -> Next {
        if !self.sent_preempting
            && let Some(at) = preempting
        {
            self.sent_preempting = true;
            if self.send(&Frame::Preempting { at }) == Next::Stop {
                return Next::Stop;
            }
        }
        if idle != self.sent_idle {
            self.sent_idle = idle;
            if let Some(since) = idle {
                return self.send(&Frame::Idle { since });
            }
        }
        Next::Go
    }

    fn tick(&mut self, b: &saman::Blocking) -> Next {
        if self.last_frame.elapsed() >= LINK_LOST_AFTER {
            annall::eline!(
                "sleipnir serve: no frame for {} s: the link is lost",
                LINK_LOST_AFTER.as_secs()
            );
            return Next::Stop;
        }
        // the hub hears nothing before its `hello-ok`
        if !self.hello || self.running("hello") {
            return Next::Go;
        }
        self.island_sync();
        self.telemetry_push();
        if self.retry_attaches() == Next::Stop || self.reap_held() == Next::Stop {
            return Next::Stop;
        }
        // an attempt whose units plan never came runs as it is
        if self.units_unparked() == Next::Stop {
            return Next::Stop;
        }
        if self.last_ping.elapsed() >= PING_EVERY {
            self.last_ping = Instant::now();
            if self.send(&Frame::Ping {
                at: now_s(),
                ms: now_ms(),
            }) == Next::Stop
            {
                return Next::Stop;
            }
        }
        // the exports' next chunks; the disk's free-space check, at the interval its fill rate sets
        if self.copies_tick() == Next::Stop
            || (self.disk_check_due() && self.guard_timer() == Next::Stop)
        {
            return Next::Stop;
        }
        let check_units = self.last_units.elapsed() >= READY_EVERY;
        if check_units {
            self.last_units = Instant::now();
            if self.watchdog_news() == Next::Stop {
                return Next::Stop;
            }
        }
        self.watch_sync();
        if self.ending_step(b) == Next::Stop {
            return Next::Stop;
        }
        // the logs and ends ([`pump`]): an end sets off a cleanup, a disk event and a `ready`. CHECK_UNITS (the 2 s look)
        // counts only where no watch can say a unit ended: a watched unit's `cgroup.events` is that word.
        if self.pump(b, check_units) == Next::Stop {
            return Next::Stop;
        }
        // timer: no kernel event says that the measured use of a started attempt changed (`memory.current` does not
        // notify); an admission or a refusal for room asks for the read at once (`ready_due`), a PSI trigger replaces the
        // interval in batch 8
        // (and a job refused for room: memory freed outside drgnx says nothing, see `next_wait`)
        let timer_due = (self.room.room_waiting()
            || self.pressure_over.any()
            || (self.ready_wake() != wait::ReadyWake::Event && !self.started().is_empty()))
            && self.last_ready.elapsed() >= READY_EVERY;
        if self.ready_due || timer_due {
            return self.ready(b);
        }
        Next::Go
    }
}

/// The pristine copy of the slot a job that writes the tree is compared with at its end, in the attempt's folder.
const BASE: &str = "base";
/// A returned patch larger than this stays on the runner, for a `fetch` (the hub's limit too).
pub const PATCH_MAX: u64 = 16 << 20;
/// Returned outputs larger than this stay on the runner, for a `fetch`.
pub const OUTPUTS_MAX: u64 = 256 << 20;

/// One read into BUF, retried on an interrupt.
fn read_some(f: &mut fs::File, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        match f.read(buf) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            other => return other,
        }
    }
}

/// The grant a test fixture uses.
/// Names a job's proxy resolves to a fixed address (`Frame::Start`'s `pins`).
pub type Pins = Vec<(String, std::net::IpAddr)>;

#[cfg(test)]
pub(crate) fn tests_spec() -> forseti::JobSpec {
    use forseti::{Expect, JobTrust, Kind, Lane, Range, Weight};
    forseti::JobSpec {
        os: Default::default(),
        name: "t".into(),
        kind: Kind::Test,
        weight: Weight::Light,
        suite: None,
        tree: PathBuf::from("/src/p"),
        cwd: PathBuf::from("."),
        command: vec!["true".into()],
        select: None,
        needs: vec![],
        inputs_extra: vec![],
        inputs_outside: vec![],
        features: vec![],
        cores: Range { min: 1, max: 1 },
        mem_mib: Range { min: 128, max: 256 },
        disk_gib: 0,
        timeout_s: 60,
        restartable: true,
        writes_tree: false,
        priority: None,
        for_user: None,
        gate: None,
        expect: Expect::default(),
        outputs: vec![],
        state: vec![],
        on: None,
        lane: Lane::Work,
        fresh: false,
        stop_on_red: false,
        project: "p".into(),
        role: Default::default(),
        trust: JobTrust::Private,
        keys: vec![],
        local_only: false,
        writes: vec![],
        derived: Default::default(),
        artifacts: vec![],
    }
}

#[cfg(all(test, target_os = "linux"))]
mod caps_tests {
    use super::platform::job_caps;
    use super::*;
    use crate::proto::Nonce;

    /// Pattern D.  The pins the hub sends with a start reach the job's caps, which its proxy pins by; a start from an
    /// older hub, which has no `pins`, still reads, with none.
    #[test]
    fn a_starts_pins_reach_the_jobs_caps() {
        let pins: Pins = vec![("registry.corp".into(), "10.0.0.5".parse().unwrap())];
        let grant = forseti::Grant {
            cores: 1,
            mem_cap_mib: 256,
            reserve_mib: 128,
        };
        assert_eq!(job_caps(&grant, "img".into(), pins.clone()).pins, pins);
        let start = Frame::Start {
            r: JobRef {
                job: "a3f".into(),
                attempt: 1,
                nonce: Nonce([1; 16]),
            },
            image: None,
            env: vec![],
            net_hosts: vec![],
            net: vec![],
            pins,
            parser: String::new(),
        };
        let mut v = serde_json::to_value(&start).unwrap();
        v.as_object_mut().unwrap().remove("pins");
        let old: Frame = serde_json::from_value(v).unwrap();
        assert!(matches!(old, Frame::Start { pins, .. } if pins.is_empty()));
    }
}

#[cfg(all(test, target_os = "linux"))]
mod net_tests {
    use super::platform::net_helper;
    use crate::linux::jobexec::HelperSpec;
    use crate::linux::podman::RunnerArgs;

    /// [D] Under Q8 a networked job's `job.json` names its relay: the sidecar `<prefix>-px-<id>` labelled with the hub
    /// and the job, and the `podman run` that starts it from the relay image, for the helper; it reads back whole.
    #[test]
    fn job_json_names_the_sidecar() {
        let ra = RunnerArgs::runner("run", "hub1", "drgnx-runner-work-x1a.slice");
        let (net, argv) = net_helper(&ra, "x1a", "localhost/drgnx-px:0011aabb", false).unwrap();
        assert_eq!(net.sidecar, "run-px-x1a");
        assert!(!argv.iter().any(|a| a == "--keys"), "{argv:?}");
        // a keyed job's sidecar listens for its keys too
        let (_, keyed) = net_helper(&ra, "x1a", "localhost/drgnx-px:0011aabb", true).unwrap();
        assert_eq!(keyed[keyed.len() - 2..], ["--keys", "drgnx-key"]);
        assert_eq!(&argv[..2], ["run", "-i"]);
        assert!(
            argv.contains(&"run-px-x1a".to_string())
                || argv.iter().any(|a| a == "--name=run-px-x1a"),
            "{argv:?}"
        );
        assert!(
            argv.iter().any(|a| a.contains("drgnx.runner=hub1")),
            "{argv:?}"
        );
        assert!(argv.iter().any(|a| a.contains("drgnx.job=x1a")), "{argv:?}");
        assert!(
            argv.contains(&"localhost/drgnx-px:0011aabb".to_string()),
            "{argv:?}"
        );
        let h = HelperSpec {
            hub_allow: Some("/r/jobs/x1a/net-allow".into()),
            net: Some(net.clone()),
            sidecar_argv: argv.clone(),
            ..HelperSpec::default()
        };
        let back: HelperSpec = serde_json::from_str(&serde_json::to_string(&h).unwrap()).unwrap();
        assert_eq!(back, h);
        // a helper spec from before the relay still reads, with none
        let old: HelperSpec = serde_json::from_str(r#"{"root":"/r","keys":[]}"#).unwrap();
        assert_eq!((old.net, old.sidecar_argv.len()), (None, 0));
    }
}
