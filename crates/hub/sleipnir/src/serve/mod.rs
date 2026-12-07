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
//! cleanup ([`cleanup`]) runs at start and at every job end, and touches only this hub's prefixed and labelled items.
//!
//! Blocking and threaded, no async runtime: one thread reads frames, the main loop handles them and ticks.

pub mod admit;
pub mod attempts;
pub mod cleanup;
mod config_args;
#[cfg(test)]
mod config_tests;
pub mod disk;
mod ladder_link;
pub mod platform;
#[cfg(test)]
mod platform_tests;
pub mod telemetry;
mod telemetry_link;
pub mod telemetry_nvml;
pub mod telemetry_store;
mod testfeed;

use crate::linux::jobexec::{self, KEY_USE};
use crate::linux::reserve::Reservation;
use crate::linux::resize;
use crate::linux::result::{RESULT, ResultJson};
use crate::proto::{
    AttemptState, Frame, FrameReader, FrameWriter, JobRef, Key, MAX_CHUNK, ManifestEntry,
    PROTO_VERSION, Sha256,
};
use crate::sync::blobs::Store;
use crate::sync::bundle::{BundleRef, Receiver};
use crate::sync::capture::Entry;
use crate::sync::mirror::{self, Mirror};
use crate::sync::outputs;
use crate::sync::slot::{self, Overlay, SlotFamily};
use attempts::{CANCELLED, COLLECTED, LOG, Meta};
use forseti::classify::infra;
use forseti::{JobId, Kind, Limits, Profile, RunningJob, Verdict};
use platform::{LaunchReq, Platform};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, UNIX_EPOCH};
use stund::Instant;

/// `ready` this often.
pub const READY_EVERY: Duration = Duration::from_secs(2);
/// The cleanup runs at least this often (orphan containers, design §5.7).
pub const CLEANUP_EVERY: Duration = Duration::from_secs(600);
/// `ping` this often.
pub const PING_EVERY: Duration = Duration::from_secs(10);
/// The link is lost after this long without a frame.
pub const LINK_LOST_AFTER: Duration = Duration::from_secs(45);
/// How often the loop looks at its attempts' logs and results between frames.
const TICK: Duration = Duration::from_millis(100);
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
    /// A workstation's reserve for its user, MiB (`--reserve-mib`); none: the profile's.
    pub reserve_mib: Option<u64>,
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
    /// [--allow-admin] [--reserve-mib N] [--io-pct N] [--island CPUS] [--feature PROJECT:FEATURE]… [--name N]
    /// [--scheduler S] [--light]` (a workstation's, at least [`forseti::MIN_RESERVE_MIB`]). The last three make the
    /// hub's own runner a process: its name, its scheduler and the light profile (the hub starts it, see [`Config::to_args`]).
    pub fn parse(args: &[&str]) -> villa::Result<Config> {
        let (mut root, mut prefix, mut hub_id, mut profile) = (None, None, None, None);
        let (mut watchdog, mut reserve_mib, mut island) = (None, None, None);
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
                std::path::Path::new("/proc/sys/kernel/hostname"),
                eitri::SMALL_FILE,
            )
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| "runner".into())
        });
        let profile = profile.ok_or_else(|| villa::Error::invalid("--profile is needed"))?;
        Limits::for_profile(profile, 0, 1)
            .with_reserve(profile, reserve_mib)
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

    /// BASE (the platform's limits for the profile) with what `runner add` set: the workstation's reserve and the IO
    /// limit.
    pub fn limits(&self, base: Limits) -> villa::Result<Limits> {
        base.with_reserve(self.profile, self.reserve_mib)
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
    /// What the hub is told of its tests and its CPU life.
    tests: testfeed::Attempt,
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
    git_ro: Option<PathBuf>,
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
    git_ro: Option<PathBuf>,
    tree: Vec<(String, String)>,
}

impl Live {
    fn new(dir: PathBuf, meta: Meta) -> Live {
        Live {
            dir,
            meta,
            pump: None,
            keys: vec![],
            sync: None,
            bundle: None,
            fetching: false,
            origin_cred: None,
            slot_held: None,
            pool: None,
            tests: Default::default(),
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

enum Event {
    Frame(Frame),
    End,
    Broken(String),
    /// An attempt's origin fetch ended: done, or why not.
    Fetched(JobRef, Result<(), String>),
    /// A disk guard pass ended (for the hub's order, when one asked): what went and what stayed.
    Guarded(Option<u64>, Vec<forseti::disk::Evicted>),
    /// The telemetry thread made a frame for the hub.
    Telemetry(Frame),
    /// A cleanup pass on its thread ended.
    Cleaned,
}

/// What the loop does after a frame.
#[derive(PartialEq, Eq)]
enum Next {
    Go,
    Stop,
}

/// One `serve` process.
pub struct Serve<W: Write> {
    cfg: Config,
    w: FrameWriter<W>,
    /// The machine: everything `serve` asks of it goes through here.
    platform: Box<dyn Platform>,
    limits: Limits,
    scheduler: String,
    /// The `bin/<name>` folder this one runs from (empty outside a bundle).
    bundle: String,
    live: BTreeMap<(String, u32), Live>,
    /// The units commands the hub sent (`units-ask`) for attempts that have not started, by attempt.
    units_ask: BTreeMap<(String, u32), Vec<String>>,
    /// Attempts whose units were listed and that wait for the hub's plan, with when they began waiting.
    parked: BTreeMap<(String, u32), (Prepared, u64)>,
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
    /// The jobs the ladder paused, the oldest first, until the pressure is gone.
    paused: Vec<String>,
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
    /// The machine's jobserver, made when the first job that takes part starts ([`Serve::jobserver_for`]).
    jobserver: Option<crate::linux::jobserver::Pool>,
    /// The jobs whose IO the runner capped under pressure, and the cap's device (`io.max`).
    io_capped: Vec<JobId>,
    last_ready: Instant,
    last_ping: Instant,
    last_frame: Instant,
    last_units: Instant,
    /// The last cleanup (at start, at a job's end, or by the timer: [`CLEANUP_EVERY`]).
    last_cleanup: Instant,
    /// A cleanup pass runs on its thread now; and another was asked for meanwhile (it runs when this one ends).
    cleaning: bool,
    clean_again: bool,
    /// Where a thread of this `serve` (an origin fetch) tells the loop it ended; none: such work runs in the loop.
    events: Option<mpsc::Sender<Event>>,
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
    /// The rates last given to the sampler (`runner.conf` `[telemetry]`).
    telemetry_rates: telemetry::Rates,
    /// The jobs a `waited` marker was left for since they were last admitted.
    waited: BTreeSet<String>,
}

/// Runs `serve` with CFG on INPUT and OUTPUT until the link ends; the exit status.
pub fn run<R: Read + Send + 'static, W: Write>(cfg: Config, input: R, output: W) -> i32 {
    run_on(cfg, input, output, platform::native)
}

/// [`run`] on the platform MAKE builds for the config (the machine's own: [`platform::native`]).  MAKE runs on the
/// calling thread, which is the one `serve` runs on: a platform need not be `Send`.
pub fn run_on<R: Read + Send + 'static, W: Write>(
    cfg: Config,
    input: R,
    output: W,
    make: impl FnOnce(&Config) -> villa::Result<Box<dyn Platform>>,
) -> i32 {
    let (tx, rx) = mpsc::channel();
    let ended = tx.clone();
    let reading = saman::spawn_thread("serve-link", move || {
        let mut r = FrameReader::new(BufReader::new(input));
        loop {
            let ev = match r.read() {
                Ok(Some(f)) => Event::Frame(f),
                Ok(None) => Event::End,
                Err(e) => Event::Broken(e.to_string()),
            };
            let last = !matches!(ev, Event::Frame(_));
            if tx.send(ev).is_err() || last {
                break;
            }
        }
    });
    if let Err(e) = reading {
        annall::eline!("sleipnir serve: {e}");
        return 2;
    }
    let mut s = match make(&cfg).and_then(|p| Serve::with_platform(cfg, output, p)) {
        Ok(s) => s,
        Err(e) => {
            annall::eline!("sleipnir serve: {e}");
            return 2;
        }
    };
    s.events = Some(ended);
    s.cleanup();
    loop {
        match rx.recv_timeout(TICK) {
            Ok(Event::Frame(f)) => {
                s.last_frame = Instant::now();
                s.heard(&f);
                if s.handle(f) == Next::Stop {
                    return 0;
                }
            }
            Ok(Event::Fetched(r, result)) => {
                if s.fetched(&r, result) == Next::Stop {
                    return 0;
                }
            }
            Ok(Event::Guarded(order, done)) => {
                if s.guarded(order, done) == Next::Stop {
                    return 0;
                }
            }
            Ok(Event::Telemetry(f)) => {
                if s.send(&f) == Next::Stop {
                    return 0;
                }
            }
            Ok(Event::Cleaned) => s.cleaned(),
            // an end without `bye` is the hub's link-lost; the attempts run on in their units
            Ok(Event::End) | Err(mpsc::RecvTimeoutError::Disconnected) => return 0,
            Ok(Event::Broken(e)) => {
                annall::eline!("sleipnir serve: the channel: {e}");
                return 1;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if s.tick() == Next::Stop {
            return 0;
        }
    }
}

/// A `serve` that ends lets the jobs it paused go on.
impl<W: Write> Drop for Serve<W> {
    fn drop(&mut self) {
        self.resume_all(false);
    }
}

impl<W: Write> Serve<W> {
    /// `serve` on this machine's platform.
    pub fn new(cfg: Config, output: W) -> villa::Result<Serve<W>> {
        let platform = platform::native(&cfg)?;
        Serve::with_platform(cfg, output, platform)
    }

    /// `serve` on PLATFORM.
    pub fn with_platform(
        cfg: Config,
        output: W,
        platform: Box<dyn Platform>,
    ) -> villa::Result<Serve<W>> {
        // git run in a cache or job folder climbs to a repository above the runner folder (the 2026-11-12 reset of the
        // org folder): the folder is in no git work tree
        if let Some(tree) = crate::sync::git::git_above(&cfg.root) {
            return Err(villa::Error::refused(format!(
                "the runner folder {} is inside the git work tree {}: a git run in a cache would climb into it; choose a folder outside every repository",
                cfg.root.display(),
                tree.display()
            )));
        }
        fs::create_dir_all(attempts::jobs(&cfg.root))
            .map_err(|e| villa::Error::io(format!("{}: {e}", cfg.root.display())).with_source(e))?;
        let scheduler = cfg.scheduler();
        let mut limits = cfg.limits(platform.limits(cfg.profile))?;
        if cfg.light {
            limits = limits.light_runner();
        }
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
            cfg,
            w: FrameWriter::new(output),
            platform,
            limits,
            scheduler,
            bundle,
            live: BTreeMap::new(),
            units_ask: BTreeMap::new(),
            parked: BTreeMap::new(),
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
            paused: Vec::new(),
            resume: forseti::Resume::default(),
            head: None,
            weights: BTreeMap::new(),
            io_weights: BTreeMap::new(),
            p12_waiting: false,
            p12_cores: 0,
            jobserver: None,
            io_capped: Vec::new(),
            last_ready: now,
            last_ping: now,
            last_frame: now,
            last_units: now,
            last_cleanup: now,
            cleaning: false,
            clean_again: false,
            events: None,
            images: BTreeSet::new(),
            heartbeat: Default::default(),
            heartbeat_written: None,
            sent_preempting: false,
            sent_idle: None,
            island_held: None,
            disk: disk::DiskState::load(&root, now),
            telemetry: None,
            telemetry_pushed: None,
            telemetry_rates: telemetry::Rates::default(),
            waited: BTreeSet::new(),
        };
        if let Some(i) = &s.cfg.island {
            s.platform.island_check(i)?;
        }
        s.load_running();
        // a ladder that is gone pauses nothing more: what an earlier `serve` left paused goes on
        s.resume_all(true);
        // a timing job that ended while no `serve` ran (killed, a restart) gave nothing back: the work slice's CPUs
        // come back here, before anything else starts
        s.island_sync();
        Ok(s)
    }

    /// This hub's attempts in the folder.
    fn ours(&self) -> Vec<attempts::Found> {
        attempts::scan(&self.cfg.root, &|u| self.platform.active(u))
            .into_iter()
            .filter(|f| f.meta.hub_id == self.cfg.hub_id)
            .collect()
    }

    /// Takes on this hub's running attempts (another `serve` started them), so admission counts them.
    /// Its last start too: the gap between starts holds across `serve` processes.
    fn load_running(&mut self) {
        for f in self.ours() {
            if f.meta.started > self.last_start.at {
                self.last_start = forseti::LastStart {
                    at: f.meta.started,
                    small: f.meta.expected.as_ref().is_some_and(forseti::admit::small),
                };
            }
            if f.state == AttemptState::Running {
                let key = (f.meta.r.job.clone(), f.meta.r.attempt);
                self.live.entry(key).or_insert(Live::new(f.dir, f.meta));
            }
        }
    }

    /// The timing job holding the island: a live attempt in the timing lane not started yet, or still up.
    fn island_holder(&self) -> Option<forseti::JobId> {
        self.live
            .values()
            .find(|l| {
                matches!(l.meta.spec.lane, forseti::Lane::Timing { pinned: Some(_) })
                    && l.meta.unit.as_ref().is_none_or(|u| self.platform.active(u))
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
        let Some(island) = self.cfg.island.clone() else {
            return;
        };
        let want = self.island_holder().is_some();
        if self.island_held == Some(want) {
            return;
        }
        match self.platform.island(want.then_some(island.as_str())) {
            Ok(()) => self.island_held = Some(want),
            Err(e) => annall::eline!("sleipnir serve: the timing island {island}: {e}"),
        }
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

    fn handle(&mut self, f: Frame) -> Next {
        match f {
            Frame::Hello { version, hub_id } => self.hello(version, &hub_id),
            // the hub reads this runner's clock from the answer: NOW_MS as it is sent
            Frame::Ping { at, ms } => self.send(&Frame::Pong {
                at,
                ms,
                now_ms: now_ms(),
            }),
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
            } => self.blob(&r, sha256, offset, total, &bytes),
            Frame::Bundle {
                r,
                offset,
                total,
                sha256,
                bytes,
                ..
            } => self.bundle(&r, offset, total, sha256, &bytes),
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
            } => self.start(&r, image, env, (net_hosts, net, pins), &parser),
            Frame::UnitsAsk { r, argv } => {
                self.units_ask.insert((r.job, r.attempt), argv);
                Next::Go
            }
            Frame::UnitsPlan { r, argv, skip } => self.units_plan(&r, argv, skip),
            Frame::Attach { r, log_offset } => self.attach(&r, log_offset),
            Frame::Cancel { r } => self.cancel(&r),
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
            other => {
                if let Some(line) = other.loggable() {
                    annall::eline!("sleipnir serve: not handled here: {line}");
                }
                Next::Go
            }
        }
    }

    /// The hub's live switches for a light runner, from the next admission on: jobs may start on battery, the
    /// laptop-only mode ends at HEAVY_UNTIL, the per-job memory ceiling. Any other runner keeps its own rules.
    fn rules(
        &mut self,
        battery_ok: bool,
        heavy_until: Option<u64>,
        max_job_mib: Option<u64>,
    ) -> Next {
        if !self.cfg.light {
            annall::eline!("sleipnir serve: rules are a light runner's: ignored here");
            return Next::Go;
        }
        let next = self
            .limits
            .with_battery_ok(battery_ok)
            .with_heavy_until(heavy_until)
            .with_max_job_mib(max_job_mib);
        match next {
            Ok(l) => self.limits = l,
            Err(e) => annall::eline!("sleipnir serve: rules refused: {e}"),
        }
        Next::Go
    }

    fn hello(&mut self, version: u32, hub_id: &str) -> Next {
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
        self.telemetry_start();
        self.load_running();
        let missing = self.platform.contract().err().unwrap_or_default();
        let attempts = self.ours().iter().map(attempts::Found::info).collect();
        let ok = Frame::HelloOk {
            version: PROTO_VERSION,
            bundle: self.bundle.clone(),
            hub_id: self.cfg.hub_id.clone(),
            runner_id: self.cfg.name.clone(),
            boot_id: self.platform.boot_id(),
            linger: self.platform.survives_link(),
            attempts,
            missing,
        };
        if self.send(&ok) == Next::Stop || self.ready() == Next::Stop {
            return Next::Stop;
        }
        if self.inventory() == Next::Stop {
            return Next::Stop;
        }
        // a new link hears the whole disk
        self.disk.reported.clear();
        self.disk_report()
    }

    fn probe_result(&mut self) -> Next {
        let (facts, missing) = match self.platform.contract() {
            Ok(f) => (Some(f), vec![]),
            Err(m) => (None, m),
        };
        let (limits, features) = self.platform.job_runner();
        let mem_available_mib = self
            .platform
            .machine(now_s(), &self.limits)
            .map_or(0, |m| m.mem_available_mib);
        self.send(&Frame::ProbeResult {
            facts,
            missing,
            limits,
            features,
            mem_available_mib,
        })
    }

    /// Our running attempts as `forseti` counts them.
    fn running_jobs(&self) -> Vec<RunningJob> {
        self.live
            .values()
            .filter_map(|l| {
                let started = l.meta.started?;
                Some(RunningJob {
                    id: JobId(l.meta.r.job.clone()),
                    priority: l.meta.priority,
                    started,
                    reserve_mib: l.meta.grant.reserve_mib,
                    current_mib: self.platform.current_mib(&l.meta.r.job).unwrap_or(0),
                    cores: l.meta.grant.cores,
                    expected: l
                        .meta
                        .expected
                        .unwrap_or_else(|| admit::unknown(&l.meta.spec)),
                    restartable: l.meta.spec.restartable,
                    evicted_once: false,
                    // the ladder pauses builds and evicts the rest
                    long_build: l.meta.spec.kind == Kind::Build,
                })
            })
            .collect()
    }

    fn ready(&mut self) -> Next {
        self.last_ready = Instant::now();
        let mut m = match self.platform.machine(now_s(), &self.limits) {
            Ok(m) => m,
            Err(e) => {
                annall::eline!("sleipnir serve: the machine can't be read: {e}");
                return self.send(&Frame::Ready {
                    free_mib: 0,
                    mem_available_mib: 0,
                    free_cpu: 0.0,
                    psi: Default::default(),
                    running: vec![],
                    slots: vec![],
                    images: vec![],
                    on_battery: false,
                });
            }
        };
        m.running = self.running_jobs();
        let b = forseti::budget(&m, &self.limits);
        let running = self
            .live
            .values()
            .filter(|l| l.meta.started.is_some())
            .map(|l| l.meta.r.clone())
            .collect();
        self.ladder(&m);
        self.grow(&m.running);
        self.jobserver_tick(&m, &b);
        self.weigh(&m.running);
        self.io_tick(&m);
        // what makes a start warm here: the job's slot, and its image
        let images = self.images.iter().cloned().collect();
        self.send(&Frame::Ready {
            free_mib: b.mem_mib,
            mem_available_mib: m.mem_available_mib,
            free_cpu: b.cpu,
            psi: m.psi,
            running,
            slots: slot::present(&self.cfg.root),
            images,
            on_battery: !m.on_ac,
        })
    }

    /// Lets job ID go on after a pause.
    fn unpause(&mut self, id: &str) {
        match self.platform.unpause(id) {
            Ok(()) => self.mark(id, "resumed", ""),
            Err(e) => annall::eline!("sleipnir serve: {e}"),
        }
    }

    /// Lets every job go on that is paused: what this `serve` paused, and (at its start) what an earlier one left
    /// paused, which its attempt's `disturbed` mark says.
    fn resume_all(&mut self, left: bool) {
        for id in std::mem::take(&mut self.paused) {
            self.unpause(&id);
        }
        if left {
            let ids: Vec<String> = self
                .live
                .values()
                .filter(|l| {
                    eitri::read_string(
                        std::path::Path::new(&l.dir.join(jobexec::DISTURBED)),
                        eitri::SMALL_FILE,
                    )
                    .is_ok_and(|s| s.trim() == "paused")
                })
                .map(|l| l.meta.r.job.clone())
                .collect();
            for id in ids {
                self.unpause(&id);
            }
        }
    }

    /// Pauses job ID once, marking its attempt disturbed first.
    fn pause(&mut self, id: &str) {
        let Some(l) = self.live.values().find(|l| l.meta.r.job == id) else {
            return;
        };
        if self.paused.iter().any(|p| p == id) {
            return;
        }
        note("paused mark", jobexec::disturbed(&l.dir, "paused"));
        match self.platform.pause(id) {
            Ok(()) => {
                annall::eline!("sleipnir serve: the ladder pauses {id}");
                self.paused.push(id.to_string());
                self.mark(id, "paused", "memory pressure");
            }
            Err(e) => annall::eline!("sleipnir serve: {e}"),
        }
    }

    /// Grows each running job near its cap while the machine has room ([`admit::grow`]; the platform says which are
    /// near, [`Platform::grow_candidate`]). The grown grant is recorded in the attempt's folder.
    fn grow(&mut self, ours: &[RunningJob]) {
        let keys: Vec<(String, u32)> = self
            .live
            .iter()
            .filter(|(_, l)| l.meta.started.is_some() && !l.dir.join(RESULT).exists())
            .map(|(k, _)| k.clone())
            .collect();
        for key in keys {
            let Some(l) = self.live.get(&key) else {
                continue;
            };
            let id = l.meta.r.job.clone();
            if self.paused.contains(&id) {
                continue;
            }
            let Some(job) = self.platform.grow_candidate(
                &id,
                l.meta.grant.mem_cap_mib,
                l.meta.spec.mem_mib.max,
            ) else {
                continue;
            };
            let g = admit::Grow {
                job,
                reservation: admit::reservation_job(&id, l.meta.r.attempt),
                head: self.head,
            };
            match admit::grow(
                &*self.platform,
                &self.limits,
                &self.scheduler,
                ours,
                now_s(),
                &g,
                |r| self.platform.resize(r),
            ) {
                Ok(Some(r)) => {
                    annall::eline!(
                        "sleipnir serve: {id} grows from {} to {} MiB",
                        r.from_mib,
                        r.to_mib
                    );
                    if let Some(l) = self.live.get_mut(&key) {
                        l.meta.grant.mem_cap_mib = r.to_mib;
                        l.meta.grant.reserve_mib += r.delta_mib();
                        if let Err(e) = attempts::write_meta(&l.dir, &l.meta) {
                            annall::eline!("sleipnir serve: {id}'s grown grant: {e}");
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => annall::eline!("sleipnir serve: {id} can't grow: {}", e.why),
            }
        }
    }

    /// Running P4–P5 jobs yield CPU while a P1–P2 offer was refused for CPU since the last `ready`
    /// ([`resize::weights`]); a weight is set only when it changes.
    fn weigh(&mut self, ours: &[RunningJob]) {
        let running: Vec<(String, forseti::Priority)> = ours
            .iter()
            .filter_map(|r| Some((self.platform.weight_unit(&r.id.0)?, r.priority)))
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
            match self.platform.set_weight(&unit, w) {
                Ok(()) => {
                    self.weights.insert(unit, w);
                }
                Err(e) => annall::eline!("sleipnir serve: {e}"),
            }
        }
    }

    /// The machine's jobserver fifo for a job of SPEC that takes part in it (its pack says `jobserver`); the pool is
    /// made with the first such job and sized at once, then on every `ready` ([`Serve::jobserver_tick`]).
    fn jobserver_for(&mut self, spec: &forseti::JobSpec) -> Option<PathBuf> {
        if !spec.derived.jobserver {
            return None;
        }
        if self.jobserver.is_none() {
            // jobs of a `serve` before that still run may hold its tokens
            let alive = self
                .live
                .values()
                .any(|l| l.meta.started.is_some() && l.meta.spec.derived.jobserver);
            match crate::linux::jobserver::Pool::open(&self.cfg.root.join("jobserver"), alive) {
                Ok(pool) => self.jobserver = Some(pool),
                Err(e) => {
                    annall::eline!("sleipnir serve: {e}");
                    return None;
                }
            }
            if let Ok(m) = self.platform.machine(now_s(), &self.limits) {
                let mut m = m;
                m.running = self.running_jobs();
                let b = forseti::budget(&m, &self.limits);
                self.jobserver_tick(&m, &b);
            }
        }
        self.jobserver.as_ref().map(|p| p.path().to_path_buf())
    }

    /// Sizes the jobserver's pool to the budget now ([`forseti::jobserver::tokens`]): the CPU and memory the machine can
    /// still give it plus what its own jobs hold, less the cores a refused P1–P2 offer needs. A rise is tokens at once;
    /// a fall takes tokens back only as the jobs return them.
    fn jobserver_tick(&mut self, m: &forseti::MachineState, b: &forseti::Budget) {
        let cores = std::mem::take(&mut self.p12_cores);
        if self.jobserver.is_none() {
            return;
        }
        let mine: BTreeSet<String> = self
            .live
            .values()
            .filter(|l| l.meta.started.is_some() && l.meta.spec.derived.jobserver)
            .map(|l| l.meta.r.job.clone())
            .collect();
        let unit_mib = self
            .live
            .values()
            .filter(|l| l.meta.spec.derived.jobserver)
            .filter_map(|l| l.meta.spec.derived.unit_mib)
            .min()
            .unwrap_or(self.sizing.unit_mib);
        // the measured peaks of the pool's units, biggest first, from the estimates its jobs were admitted with
        self.pool_units.retain(|id, _| mine.contains(id));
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
        if let Some(pool) = self.jobserver.as_mut()
            && let Err(e) = pool.set_target(n)
        {
            annall::eline!("sleipnir serve: {e}");
        }
    }

    /// IO as a budget: every running job's `IOWeight` follows its priority, and under IO pressure the lowest-priority
    /// `io_heavy` job is capped (`io.max`) until the pressure falls ([`forseti::io::steps`]). A weight or cap the
    /// platform can't set is said once, never silently dropped.
    fn io_tick(&mut self, m: &forseti::MachineState) {
        let running: Vec<(String, forseti::Priority)> = m
            .running
            .iter()
            .filter_map(|r| Some((self.platform.weight_unit(&r.id.0)?, r.priority)))
            .collect();
        self.io_weights
            .retain(|u, _| running.iter().any(|(w, _)| w == u));
        for (unit, p) in running {
            let w = forseti::io::weight_of(p);
            if self.io_weights.get(&unit) == Some(&w) {
                continue;
            }
            if let Err(e) = self.platform.set_io_weight(&unit, w) {
                annall::eline!("sleipnir serve: {e}");
            }
            // tried: a platform without weights is said once, not at every `ready`
            self.io_weights.insert(unit, w);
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
            match step {
                forseti::io::IoStep::Cap { job, mbps } => match self
                    .platform
                    .io_cap(&job.0, Some(mbps))
                {
                    Ok(()) => {
                        annall::eline!("sleipnir serve: IO pressure caps {job} at {mbps:.0} MiB/s");
                        self.io_capped.push(job);
                    }
                    Err(e) => annall::eline!("sleipnir serve: {e}"),
                },
                forseti::io::IoStep::Lift(job) => {
                    if let Err(e) = self.platform.io_cap(&job.0, None) {
                        annall::eline!("sleipnir serve: {e}");
                    }
                    self.io_capped.retain(|j| *j != job);
                }
            }
        }
    }

    /// Writes REASON in DIR, then kills job ID's command: job-exec sees it end and writes the verdict the reason
    /// names.
    fn kill(&self, dir: &Path, id: &str, reason: &str) {
        if let Err(e) = jobexec::kill_reason(dir, reason) {
            annall::eline!("sleipnir serve: the kill reason of {id}: {e}");
        }
        if let Err(e) = self.platform.kill(id) {
            annall::eline!("sleipnir serve: {e}");
        }
        self.mark(id, "killed", reason);
    }

    fn refuse(&mut self, r: JobRef, why: impl Into<String>) -> Next {
        self.send(&Frame::Refuse {
            r,
            why: why.into(),
            reason: None,
        })
    }

    fn offer(
        &mut self,
        r: JobRef,
        spec: forseti::JobSpec,
        priority: forseti::Priority,
        expected: Option<forseti::Expected>,
        input_key: String,
        sizing: Option<forseti::Basis>,
    ) -> Next {
        if r.job.is_empty() || !r.job.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return self.refuse(r, "a job id is letters and digits");
        }
        // a slot instance moves to new inputs only once no running job reads it at others (a writer reads its own
        // copy); with the family at its limit and every instance read at other inputs, the job waits and holds nothing
        let family = SlotFamily::of(&spec).id();
        let holders: Vec<(&str, &str)> = self
            .live
            .values()
            .filter(|l| {
                l.meta.started.is_some()
                    && !l.meta.spec.writes_tree
                    && l.meta
                        .slot
                        .as_deref()
                        .and_then(slot::split_instance)
                        .is_some_and(|(f, _)| f == family)
                    && !l.dir.join(RESULT).exists()
            })
            .map(|l| (l.meta.r.job.as_str(), l.meta.input_key.as_str()))
            .collect();
        if !input_key.is_empty()
            && let Some(holder) = slot::wait_for(&holders, &input_key, self.slot_limit())
        {
            let reason = forseti::WaitReason::State {
                dir: self.cfg.root.join("slots").join(&family),
                holder: JobId(holder.to_string()),
            };
            return self.send(&Frame::Refuse {
                r,
                why: format!("every checkout slot of its family is in use by jobs at other inputs ({holder} first)"),
                reason: Some(reason),
            });
        }
        let dir = attempts::dir(&self.cfg.root, &r.job, r.attempt);
        if let Ok(meta) = attempts::read_meta(&dir) {
            // the same offer again (a lost answer): the same answer; anything else in that folder stays
            if meta.hub_id == self.cfg.hub_id && meta.r == r {
                return self.send(&Frame::Admit {
                    r,
                    grant: meta.grant,
                });
            }
            return self.refuse(
                r,
                "this runner already holds that job's attempt from another placement",
            );
        }
        if let Some(output) = self.outputs_busy(&spec) {
            return self.send(&Frame::Refuse {
                r,
                why: format!("every build folder of its `{output}` output is held by running jobs"),
                reason: Some(forseti::WaitReason::OutputBusy { output }),
            });
        }
        if self.stop_admitting {
            return self.refuse(r, "the runner's memory ladder stops admissions");
        }
        // below the evict floor the guard runs first; while its pass runs the offer waits
        if self.guard_before_admission() {
            return self.send(&Frame::Refuse {
                r,
                why: "the disk guard is freeing space".into(),
                reason: Some(forseti::WaitReason::DiskLow),
            });
        }
        let offer = admit::Offer {
            id: &r.job,
            attempt: r.attempt,
            spec: &spec,
            priority,
            expected,
            island: self.island_state(),
            disk_unused_gib: self.disk_unused_gib(),
            basis: sizing,
            probes_running: u32::try_from(self.live.values().filter(|l| l.meta.probe).count())
                .unwrap_or(u32::MAX),
        };
        let ours = self.running_jobs();
        let unit_peaks: Vec<u64> = match &offer.basis {
            Some(forseti::Basis {
                estimate: forseti::Estimate::Known { units, .. },
                ..
            }) => units.iter().map(|u| u.1).collect(),
            _ => vec![],
        };
        match admit::admit(
            &*self.platform,
            &self.limits,
            &self.scheduler,
            &ours,
            self.last_start,
            now_s(),
            &offer,
        ) {
            Err(no) => {
                // a P1–P2 job waiting for CPU: the running P4–P5 jobs yield at the next `ready`
                if no.reason == Some(forseti::WaitReason::Threads)
                    && matches!(priority, forseti::Priority::P1 | forseti::Priority::P2)
                {
                    self.p12_waiting = true;
                    self.p12_cores = self.p12_cores.max(spec.cores.min);
                }
                // once per wait: the offer comes again until it is admitted
                if self.waited.insert(r.job.clone()) {
                    self.mark(&r.job, "waited", &no.why);
                }
                self.send(&Frame::Refuse {
                    r,
                    why: no.why,
                    reason: no.reason,
                })
            }
            Ok(admitted) => {
                let grant = admitted.grant;
                let meta = Meta {
                    hub_id: self.cfg.hub_id.clone(),
                    r: r.clone(),
                    spec,
                    priority,
                    grant,
                    jobs: admitted.jobs,
                    probe: admitted.probe,
                    expected,
                    bundle: self.bundle.clone(),
                    unit: None,
                    admitted: now_s(),
                    started: None,
                    input_key,
                    slot: None,
                };
                let made = ["src", platform::OUTPUTS_DIR]
                    .iter()
                    .try_for_each(|d| fs::create_dir_all(dir.join(d)))
                    .and_then(|()| attempts::write_meta(&dir, &meta));
                if let Err(e) = made {
                    self.unreserve(&r);
                    return self.refuse(r, format!("the attempt's folder: {e}"));
                }
                self.register_job(&dir, &meta.spec);
                self.live
                    .insert((r.job.clone(), r.attempt), Live::new(dir, meta));
                self.waited.remove(&r.job);
                if !unit_peaks.is_empty() {
                    self.pool_units.insert(r.job.clone(), unit_peaks);
                }
                self.mark(&r.job, "admitted", "");
                self.send(&Frame::Admit { r, grant })
            }
        }
    }

    fn unreserve(&self, r: &JobRef) {
        note(
            "reservation",
            self.platform
                .reservations()
                .remove(&self.scheduler, &admit::reservation_job(&r.job, r.attempt)),
        );
    }

    /// The live attempt R names, nonce and hub included.
    fn find(&self, r: &JobRef) -> Option<&Live> {
        self.live
            .get(&(r.job.clone(), r.attempt))
            .filter(|l| l.meta.r == *r)
    }

    fn start(
        &mut self,
        r: &JobRef,
        image: Option<String>,
        env: Vec<(String, String)>,
        (net_hosts, net, pins): (Vec<String>, Vec<String>, Pins),
        parser: &str,
    ) -> Next {
        let Some(l) = self.find(r) else {
            annall::eline!("sleipnir serve: start for an attempt not admitted here: {r:?}");
            return Next::Go;
        };
        if l.meta.started.is_some() || l.fetching {
            return Next::Go;
        }
        let (dir, mut meta) = (l.dir.clone(), l.meta.clone());
        let mut env = env;
        let timing = matches!(meta.spec.lane, forseti::Lane::Timing { pinned: Some(_) })
            && self.cfg.island.is_some();
        if let Some(island) = self.cfg.island.clone().filter(|_| timing) {
            // its harness checks its CPUs by this before it measures
            env.push(("DRGNX_PERF_ISLAND".into(), island));
        }
        // synced inputs: the attempt reads its slot (or a private copy of it); none: an empty source
        let mut slot_held = None;
        let mut git_ro = None;
        let mut tree = vec![];
        let src = match &l.sync {
            Some(s) => self
                .checkout(&dir, &meta, s)
                .map(|c| {
                    meta.slot = Some(c.slot);
                    slot_held = c.held;
                    git_ro = c.git_ro;
                    tree = c.tree;
                    c.src
                })
                .map_err(villa::Error::unavailable),
            None => Ok(dir.join("src")),
        };
        // the slot instance and its build dir join the disk register, or are used again
        if let Some((_, n)) = meta.slot.as_deref().and_then(slot::split_instance) {
            self.register_slot(&meta.spec, n);
        }
        let jobserver = self.jobserver_for(&meta.spec);
        // work leaves the island before the timing job starts on it
        if timing {
            self.island_sync();
        }
        // the output folders: mountpoints in the source, and the pool's folders for the pooled outputs
        let lent = src
            .as_ref()
            .ok()
            .and_then(|s| self.lend(&dir, &meta, s, tree));
        let pooled: Vec<(String, PathBuf)> = lent
            .iter()
            .flat_map(|p| p.leases.iter().map(|l| (l.output.clone(), l.path.clone())))
            .collect();
        let mut prep = Prepared {
            dir,
            meta,
            src,
            image,
            env,
            net_hosts,
            net,
            pins,
            parser: parser.to_string(),
            git_ro,
            jobserver,
            pooled,
            lent,
            slot_held,
        };
        // a stage that keeps pass records per unit: list its units in the attempt's own container, tell the hub, and
        // wait for its plan (`units-plan`) before the job runs
        let key = (r.job.clone(), r.attempt);
        if let (Some(argv), Ok(src)) = (self.units_ask.remove(&key), prep.src.as_ref()) {
            let listed = if argv.is_empty() {
                Ok(String::new())
            } else {
                self.platform.list_units(
                    &LaunchReq {
                        dir: &prep.dir,
                        meta: &prep.meta,
                        src,
                        image: prep.image.clone(),
                        env: &prep.env,
                        net_hosts: &prep.net_hosts,
                        pins: prep.pins.clone(),
                        parser: &prep.parser,
                        git_ro: prep.git_ro.as_deref(),
                        jobserver: prep.jobserver.as_deref(),
                        pooled: &prep.pooled,
                    },
                    &argv,
                )
            };
            // what the attempt holds is in its record already, so a cancel or an end while it waits lets go of it
            if let Some(l) = self.live.get_mut(&key) {
                l.slot_held = prep.slot_held.take();
                l.pool = prep.lent.take();
                l.meta.slot = prep.meta.slot.clone();
            }
            let frame = match listed {
                Ok(text) => Frame::Units {
                    r: r.clone(),
                    text,
                    err: None,
                },
                Err(e) => Frame::Units {
                    r: r.clone(),
                    text: String::new(),
                    err: Some(e.to_string()),
                },
            };
            self.parked.insert(key, (prep, now_s()));
            return self.send(&frame);
        }
        self.launch_prepared(r, prep)
    }

    /// The hub's plan for a parked attempt (`units-plan`): its command in place of the job's own, or nothing to run
    /// (`skip`: every unit has a record, so the attempt passes with no rows), or the job as it is.
    fn units_plan(&mut self, r: &JobRef, argv: Option<Vec<String>>, skip: bool) -> Next {
        let key = (r.job.clone(), r.attempt);
        if self.find(r).is_none() {
            return Next::Go;
        }
        let Some((mut prep, _)) = self.parked.remove(&key) else {
            return Next::Go;
        };
        if skip {
            let (dir, meta) = (prep.dir.clone(), prep.meta.clone());
            self.write_result(&dir, &meta, Verdict::Pass);
            if let Some(l) = self.live.get_mut(&key) {
                l.pump = Some(0);
            }
            return Next::Go;
        }
        if let Some(argv) = argv {
            prep.meta.spec.command = argv;
        }
        self.launch_prepared(r, prep)
    }

    /// Parked attempts the hub never answered within [`UNITS_WAIT_S`] run as they are: the cache is off for them.
    fn units_unparked(&mut self) -> Vec<Next> {
        let now = now_s();
        let late: Vec<(String, u32)> = self
            .parked
            .iter()
            .filter(|(_, (_, since))| now.saturating_sub(*since) > UNITS_WAIT_S)
            .map(|(k, _)| k.clone())
            .collect();
        let mut out = vec![];
        for key in late {
            if let Some((prep, _)) = self.parked.remove(&key) {
                let r = prep.meta.r.clone();
                annall::eline!(
                    "sleipnir serve: {}: no units plan from the hub: running it whole",
                    r.job
                );
                out.push(self.launch_prepared(&r, prep));
            }
        }
        out
    }

    /// Launches the prepared attempt: `started` on success, `infra: setup` otherwise.
    fn launch_prepared(&mut self, r: &JobRef, p: Prepared) -> Next {
        let Prepared {
            dir,
            mut meta,
            src,
            image,
            env,
            net_hosts,
            net,
            pins,
            parser,
            git_ro,
            jobserver,
            pooled,
            lent,
            slot_held,
        } = p;
        let ran_in = image.clone();
        let launched = src.and_then(|src| {
            // the runner's own check of the hub's hosts, whatever the hub sent (a pack job: only what its entry declares
            // and the project's `net` list covers)
            crate::net::check_launch_hosts(
                meta.spec.derived.expand,
                &meta.spec.derived.hosts,
                &net_hosts,
                &net,
            )?;
            self.platform.launch(&LaunchReq {
                dir: &dir,
                meta: &meta,
                src: &src,
                image,
                env: &env,
                net_hosts: &net_hosts,
                pins,
                parser: &parser,
                git_ro: git_ro.as_deref(),
                jobserver: jobserver.as_deref(),
                pooled: &pooled,
            })
        });
        match launched {
            Ok((unit, pid)) => {
                let at = now_s();
                meta.unit = Some(unit.clone());
                meta.started = Some(at);
                if let Err(e) = attempts::write_meta(&dir, &meta) {
                    annall::eline!("sleipnir serve: the attempt's record: {e}");
                }
                self.hand_reservation(&meta, pid);
                self.last_start = forseti::LastStart {
                    at: Some(at),
                    small: meta.expected.as_ref().is_some_and(forseti::admit::small),
                };
                self.images.extend(ran_in);
                if let Some(l) = self.live.get_mut(&(r.job.clone(), r.attempt)) {
                    l.meta = meta;
                    l.pump = Some(0);
                    // a parked attempt put what it holds in its record already
                    if slot_held.is_some() {
                        l.slot_held = slot_held;
                    }
                    if lent.is_some() {
                        l.pool = lent;
                    }
                }
                self.send(&Frame::Started {
                    r: r.clone(),
                    unit,
                    at,
                })
            }
            Err(why) => {
                // never run some other way: the attempt ends `infra: setup` (or `infra: pack`, the pack's own refusal,
                // which is never a strike), with the reason in its log
                self.setup_failed(
                    &dir,
                    &meta,
                    &why.to_string(),
                    forseti::classify::cant_start(&why),
                );
                if let Some(l) = self.live.get_mut(&(r.job.clone(), r.attempt)) {
                    l.pump = Some(0);
                }
                Next::Go
            }
        }
    }

    /// Leases an instance of the attempt's slot family at its synced inputs S (`slot::lease`: the same tree's, the
    /// worktree's own, a new one under the limit, else a free one; never one a job of any `serve` reads at others):
    /// the source it runs on (the slot itself, read-only, or a private copy of it in DIR for a job that writes the
    /// tree), the instance's id, for a job that reads the slot its read lock, which this `serve` keeps until the
    /// attempt ends (its job-exec takes its own: `slot::hold_for_job`, named in DIR), and the read-only git dir of a
    /// `git = "ro"` job.
    fn checkout(&self, dir: &Path, meta: &Meta, s: &SyncIn) -> Result<CheckedOut, String> {
        let root = &self.cfg.root;
        let key = SlotFamily::of(&meta.spec);
        let sync_err = |e: crate::sync::SyncError| format!("the checkout: {e}");
        let m = Mirror::ensure(root, &s.repo).map_err(sync_err)?;
        crate::sync::mirror::used(root, &s.repo);
        let store = Store::open(root).map_err(|e| format!("the blob store: {e}"))?;
        let overlay = Overlay {
            entries: &s.manifest,
            extras: &[],
            blobs: &store,
        };
        let worktree = Some(meta.spec.tree.as_path()).filter(|t| !t.as_os_str().is_empty());
        let lease = slot::lease(
            root,
            &key,
            &meta.input_key,
            worktree,
            self.slot_limit(),
            |p| slot::update(p, &m.git_dir, &s.commit, &overlay),
        )
        .map_err(sync_err)?
        .ok_or("the checkout: every slot of its family is in use by jobs at other inputs")?;
        let (p, held, id) = (lease.paths, lease.held, key.instance_id(lease.n));
        // the files the job reads, for the output pool's manifests
        let tree = if outputs::pooled(&meta.spec.derived, meta.spec.trust) {
            slot::tree_blobs(&p).map_err(sync_err)?
        } else {
            vec![]
        };
        let git_ro = if meta.spec.derived.git_ro {
            let git = dir.join("git");
            slot::git_ro(&git, &p, &m.git_dir, &s.commit).map_err(sync_err)?;
            Some(git)
        } else {
            None
        };
        if meta.spec.writes_tree {
            let copy = dir.join("tree");
            slot::private_copy(&p, &copy).map_err(sync_err)?;
            // what the job's changes are read against at its end: the slot as it is now, which another attempt may
            // move meanwhile (a reflink where the file system has them)
            if !meta.spec.writes.is_empty() {
                slot::private_copy(&p, &dir.join(BASE)).map_err(sync_err)?;
            }
            // it reads its own copies from here on: the slot may move
            return Ok(CheckedOut {
                src: copy,
                slot: id,
                held: None,
                git_ro,
                tree,
            });
        }
        slot::write_job_hold(dir, &p, &meta.input_key)
            .map_err(|e| format!("the checkout: {}: {e}", slot::JOB_HOLD))?;
        Ok(CheckedOut {
            src: p.slot,
            slot: id,
            held: Some(held),
            git_ro,
            tree,
        })
    }

    /// The output pool of this runner, with the `runner.conf`'s numbers (`[outputs]`).
    fn pool(&self) -> Option<outputs::Pool> {
        let conf = eitri::read_string(
            std::path::Path::new(&self.cfg.root.join("runner.conf")),
            eitri::SMALL_FILE,
        )
        .unwrap_or_default();
        let cap = platform::output_cap_gb(&conf).saturating_mul(crate::sync::guard::GB);
        match outputs::Pool::open(&self.cfg.root, platform::outputs_max(&conf), cap) {
            Ok(p) => Some(p),
            Err(e) => {
                annall::eline!("sleipnir serve: the output pool: {e}");
                None
            }
        }
    }

    /// The attempt's output folders: a mountpoint in SRC for each output the tool reaches through a mount, and, for
    /// pooled outputs, a folder borrowed from the pool for each (all or none), named in DIR for its job-exec to hold.
    /// None when nothing is pooled, or when every folder of one is held: the job then builds in folders of its own
    /// (the hub's wait for a busy pool is the offer's, [`Serve::outputs_busy`]).
    fn lend(
        &self,
        dir: &Path,
        meta: &Meta,
        src: &Path,
        tree: Vec<(String, String)>,
    ) -> Option<PoolLent> {
        // a stage in its own layer gets its mountpoints there (the runtime makes them in the layer); only a private
        // copy, mounted as it is, needs them in the source
        for d in &meta.spec.derived.outputs {
            if d.point == forseti::Point::Mount && meta.spec.writes_tree {
                note(
                    "an output's mountpoint",
                    fs::create_dir_all(src.join(&d.path)),
                );
            }
        }
        if !outputs::pooled(&meta.spec.derived, meta.spec.trust) {
            return None;
        }
        let mut pool = self.pool()?;
        let wants: Vec<_> = meta
            .spec
            .derived
            .outputs
            .iter()
            .map(|d| (outputs::key_of(&meta.spec, d, &tree), d.clone()))
            .collect();
        let worktree = meta.spec.tree.display().to_string();
        match pool.borrow_all(&wants, src, &worktree, &tree) {
            Ok(leases) => {
                note("the pool's hold file", outputs::write_hold(dir, &leases));
                Some(PoolLent {
                    leases,
                    worktree,
                    tree,
                })
            }
            Err(e) => {
                annall::eline!(
                    "sleipnir serve: {}: no pool folder ({e:?}): its outputs are folders of its own",
                    meta.r.job
                );
                None
            }
        }
    }

    /// The attempt ended with RESULT: a pass or a red leaves its folders' manifests as built; any other end leaves them
    /// unknown (the next borrow touches them whole).
    fn release_pool(&self, p: PoolLent, result: &serde_json::Value) {
        if !matches!(result["verdict"].as_str(), Some("Pass" | "Red")) {
            return;
        }
        let Some(mut pool) = self.pool() else { return };
        for l in p.leases {
            note("the output pool", pool.release(l, &p.worktree, &p.tree));
        }
    }

    /// The output a pooled job of SPEC would wait on: every folder of its partition is held and no new one may be
    /// made. Outputs tied to lock files are not asked here (the lock files are not read yet): a job that finds them
    /// busy at its start builds in folders of its own.
    fn outputs_busy(&self, spec: &forseti::JobSpec) -> Option<String> {
        if !outputs::pooled(&spec.derived, spec.trust) {
            return None;
        }
        let pool = self.pool()?;
        spec.derived
            .outputs
            .iter()
            .filter(|d| d.reuse == forseti::Reuse::Always)
            .find(|d| pool.busy(&outputs::key_of(spec, d, &[])))
            .map(|d| d.name.clone())
    }

    /// The attempt's reservation passes to its job-exec (PID), which outlives this `serve`.
    fn hand_reservation(&self, meta: &Meta, pid: u32) {
        let Ok(start_time) = self.platform.start_time(pid) else {
            annall::eline!(
                "sleipnir serve: {}'s job-exec pid {pid}: its reservation stays with this serve",
                meta.r.job
            );
            return;
        };
        let r = Reservation {
            scheduler: self.scheduler.clone(),
            pid,
            boot_id: self.platform.boot_id(),
            start_time,
            job: admit::reservation_job(&meta.r.job, meta.r.attempt),
            reserve_mib: meta.grant.reserve_mib,
            current_mib: 0,
            expires: now_s() + meta.spec.timeout_s + admit::RESERVATION_SLACK_S,
        };
        if let Err(e) = self.platform.reservations().put(&r) {
            annall::eline!("sleipnir serve: the reservation of {}: {e}", meta.r.job);
        }
    }

    /// Ends an attempt that couldn't start: `infra: REASON` (setup, or the pack's refusal), WHY in its log.
    fn setup_failed(&self, dir: &Path, meta: &Meta, why: &str, reason: &str) {
        annall::eline!("sleipnir serve: {}: {why}", meta.r.job);
        note(
            "attempt log",
            eitri::open_append(std::path::Path::new(&dir.join(LOG)), Some(0o644))
                .map_err(io::Error::from)
                .and_then(|mut f| writeln!(f, "sleipnir serve: the attempt can't start: {why}")),
        );
        self.write_result(dir, meta, Verdict::Infra(reason.into()));
    }

    fn write_result(&self, dir: &Path, meta: &Meta, verdict: Verdict) {
        let infra = match &verdict {
            Verdict::Infra(why) => Some(format!("infra: {why}")),
            _ => None,
        };
        let r = ResultJson {
            verdict,
            step: None,
            infra,
            counts: Default::default(),
            rows: vec![],
            failing: vec![],
            machine: self.cfg.name.clone(),
            grant: meta.grant,
            wall_s: 0.0,
            cpu_s: 0.0,
            mem_peak_mib: 0,
            io_mib: 0,
            mem_overshoot_mib: None,
            peaks: vec![],
            disturbed: false,
            log: dir.join(LOG).display().to_string(),
        };
        if let Err(e) = r.write(dir) {
            annall::eline!("sleipnir serve: {}'s result: {e}", meta.r.job);
        }
    }

    fn attach(&mut self, r: &JobRef, offset: u64) -> Next {
        let key = (r.job.clone(), r.attempt);
        if !self.live.contains_key(&key) {
            // a finished attempt of ours, from an earlier serve
            let dir = attempts::dir(&self.cfg.root, &r.job, r.attempt);
            match attempts::read_meta(&dir) {
                Ok(meta) if meta.hub_id == self.cfg.hub_id && meta.r == *r => {
                    self.live.insert(key.clone(), Live::new(dir, meta));
                }
                _ => {
                    annall::eline!(
                        "sleipnir serve: attach for an attempt this runner doesn't hold: {r:?}"
                    );
                    return Next::Go;
                }
            }
        }
        match self.live.get_mut(&key) {
            Some(l) if l.meta.r == *r => l.pump = Some(offset),
            _ => annall::eline!("sleipnir serve: attach with another nonce: {r:?}"),
        }
        Next::Go
    }

    fn cancel(&mut self, r: &JobRef) -> Next {
        let Some(l) = self.find(r) else {
            return Next::Go;
        };
        let (dir, meta) = (l.dir.clone(), l.meta.clone());
        self.units_ask.remove(&(r.job.clone(), r.attempt));
        self.parked.remove(&(r.job.clone(), r.attempt));
        note(
            "cancelled mark",
            eitri::replace_file(std::path::Path::new(&dir.join(CANCELLED)), b""),
        );
        if meta.started.is_some() {
            self.kill(&dir, &meta.r.job, "cancelled");
        } else {
            self.unreserve(r);
            self.write_result(&dir, &meta, Verdict::Cancelled);
            if let Some(l) = self.live.get_mut(&(r.job.clone(), r.attempt)) {
                l.pump = Some(0);
            }
        }
        Next::Go
    }

    fn done(&mut self, r: &JobRef) -> Next {
        let dir = attempts::dir(&self.cfg.root, &r.job, r.attempt);
        match attempts::read_meta(&dir) {
            Ok(meta) if meta.hub_id == self.cfg.hub_id && meta.r == *r => {
                note(
                    "collected mark",
                    eitri::replace_file(std::path::Path::new(&dir.join(COLLECTED)), b""),
                );
                self.live.remove(&(r.job.clone(), r.attempt));
                self.cleanup();
            }
            _ => {
                annall::eline!(
                    "sleipnir serve: done for an attempt this runner doesn't hold: {r:?}"
                )
            }
        }
        Next::Go
    }

    /// A key for a started attempt of ours goes to its job helper, now or once the helper listens; it is never
    /// written, logged or kept past the attempt. Only its name is ever said.
    fn key(&mut self, k: Key) -> Next {
        let key = (k.r.job.clone(), k.r.attempt);
        match self.live.get_mut(&key) {
            Some(l) if l.meta.r == k.r && l.meta.started.is_some() => {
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
    fn hand_keys(&mut self, key: &(String, u32)) {
        let Some(l) = self.live.get_mut(key) else {
            return;
        };
        let platform = &self.platform;
        let dir = l.dir.clone();
        l.keys.retain(
            |k| match platform.hand_key(&dir, &k.name, k.value.expose().as_bytes()) {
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
                    annall::eline!("sleipnir serve: key {} for {}: {e}", k.name, k.r.job);
                    false
                }
            },
        );
    }

    /// Sends the attempt's new `key-use` lines (names and times only) as `key-use` frames, each once.
    fn send_key_uses(&mut self, dir: &Path, r: &JobRef) -> Next {
        let Ok(text) =
            eitri::read_string(std::path::Path::new(&dir.join(KEY_USE)), eitri::SMALL_FILE)
        else {
            return Next::Go;
        };
        let sent: usize = eitri::read_string(
            std::path::Path::new(&dir.join(KEY_USE_SENT)),
            eitri::SMALL_FILE,
        )
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
        let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
        for (i, line) in lines.iter().enumerate().skip(sent) {
            let v: serde_json::Value = serde_json::from_str(line).unwrap_or_default();
            let frame = Frame::KeyUse {
                r: r.clone(),
                name: v["name"].as_str().unwrap_or_default().to_string(),
                at: v["at"].as_u64().unwrap_or(0),
            };
            if self.send(&frame) == Next::Stop {
                return Next::Stop;
            }
            note(
                "key-use mark",
                eitri::replace_file(
                    std::path::Path::new(&dir.join(KEY_USE_SENT)),
                    AsRef::<[u8]>::as_ref(&(i + 1).to_string()),
                ),
            );
        }
        Next::Go
    }

    /// The admitted attempt R that hasn't started yet, by its folder's key, nonce and hub included.
    fn syncing(&self, r: &JobRef) -> Option<(String, u32)> {
        let key = (r.job.clone(), r.attempt);
        self.live
            .get(&key)
            .filter(|l| l.meta.r == *r && l.meta.started.is_none() && !l.dir.join(RESULT).exists())
            .map(|_| key)
    }

    /// The hub's `sync-have` for attempt R: the repository whose mirror is REPO, COMMIT and the overlay MANIFEST. The
    /// answer says what the runner lacks.
    fn sync_have(
        &mut self,
        r: JobRef,
        repo: String,
        commit: String,
        manifest: Vec<ManifestEntry>,
    ) -> Next {
        let Some(key) = self.syncing(&r) else {
            annall::eline!("sleipnir serve: sync-have for an attempt not waiting here: {r:?}");
            return Next::Go;
        };
        if let Err(e) = mirror::check_id(&repo) {
            return self.sync_failed(&key, &format!("the repository id: {e}"));
        }
        if let Some(l) = self.live.get_mut(&key) {
            l.sync = Some(SyncIn {
                repo,
                commit,
                manifest: manifest.into_iter().map(entry).collect(),
            });
        }
        self.sync_need(&r)
    }

    /// Says what attempt R still lacks of its inputs: the overlay's blobs the store hasn't, whether the mirror lacks
    /// the commit, and the commits the mirror's refs hold.
    fn sync_need(&mut self, r: &JobRef) -> Next {
        let Some(key) = self.syncing(r) else {
            return Next::Go;
        };
        let Some(s) = self.live.get(&key).and_then(|l| l.sync.as_ref()) else {
            return Next::Go;
        };
        let root = &self.cfg.root;
        let need = (|| -> crate::sync::Result<(Vec<Sha256>, bool, Vec<String>)> {
            let m = Mirror::ensure(root, &s.repo)?;
            let store = Store::open(root)?;
            let shas: Vec<[u8; 32]> = s
                .manifest
                .iter()
                .filter_map(|e| match e {
                    Entry::File { sha256, .. } => Some(*sha256),
                    Entry::Deleted { .. } => None,
                })
                .collect();
            let blobs = store.missing(&shas).into_iter().map(Sha256).collect();
            Ok((blobs, !m.has_commit(&s.commit)?, m.ref_tips()?))
        })();
        match need {
            Ok((blobs, commit, refs)) => self.send(&Frame::SyncNeed {
                r: r.clone(),
                blobs,
                commit,
                refs,
            }),
            Err(e) => self.sync_failed(&key, &e.to_string()),
        }
    }

    /// One chunk of blob SHA for attempt R, at OFFSET of TOTAL bytes (0: the bytes are the whole blob). A blob is
    /// kept only whole and when its bytes hash to its name; a chunk that doesn't fit is dropped, and the next
    /// `sync-need` asks for the blob again.
    fn blob(&mut self, r: &JobRef, sha: Sha256, offset: u64, total: u64, bytes: &[u8]) -> Next {
        if self.syncing(r).is_none() {
            annall::eline!("sleipnir serve: a blob for an attempt not waiting here: {r:?}");
            return Next::Go;
        }
        let root = &self.cfg.root;
        let kept = (|| -> crate::sync::Result<()> {
            let store = Store::open(root)?;
            if total == 0 || (offset == 0 && bytes.len() as u64 == total) {
                return store.put(&sha.0, bytes);
            }
            let part = root
                .join("blobs")
                .join(format!(".{}.part", crate::sync::hex(&sha.0)));
            if offset == 0 {
                eitri::replace_file(std::path::Path::new(&part), b"")?;
            }
            let mut f = eitri::open_append(std::path::Path::new(&part), None)?;
            let end = offset + bytes.len() as u64;
            if f.metadata()?.len() != offset || end > total {
                note("partial blob", fs::remove_file(&part));
                return Err(crate::sync::refused(
                    part.as_os_str().as_encoded_bytes(),
                    "a blob's chunk out of order",
                ));
            }
            f.write_all(bytes)?;
            if end == total {
                let whole = fs::read(&part);
                note("partial blob", fs::remove_file(&part));
                store.put(&sha.0, &whole?)?;
            }
            Ok(())
        })();
        if let Err(e) = kept {
            annall::eline!("sleipnir serve: {}'s blob: {e}", r.job);
        }
        Next::Go
    }

    /// A chunk of the bundle (by its hash SHA) at OFFSET of TOTAL for attempt R: appended to the partial file, which
    /// a dropped link leaves to resume from; the whole bundle is checked and fetched into the mirror, then the attempt
    /// says again what it lacks.
    fn bundle(
        &mut self,
        r: &JobRef,
        offset: u64,
        total: u64,
        sha: Option<Sha256>,
        bytes: &[u8],
    ) -> Next {
        let Some(key) = self.syncing(r) else {
            annall::eline!("sleipnir serve: a bundle for an attempt not waiting here: {r:?}");
            return Next::Go;
        };
        let root = self.cfg.root.clone();
        let Some(l) = self.live.get_mut(&key) else {
            return Next::Go;
        };
        let (Some(sha), Some(repo)) = (sha, l.sync.as_ref().map(|s| s.repo.clone())) else {
            annall::eline!("sleipnir serve: a bundle chunk without its hash or its inputs: {r:?}");
            return Next::Go;
        };
        if l.bundle.as_ref().is_none_or(|(s, _)| *s != sha) {
            let want = BundleRef {
                sha256: sha.0,
                size: total,
            };
            match Receiver::open(&root, &repo, want) {
                Ok(rx) => l.bundle = Some((sha, rx)),
                Err(e) => return self.sync_failed(&key, &format!("the bundle: {e}")),
            }
        }
        let Some((_, rx)) = l.bundle.as_mut() else {
            return Next::Go;
        };
        let held = rx.offset();
        if offset > held {
            // a gap: this chunk is dropped; the hub sends the bundle again from its start, and what is held is skipped
            annall::eline!(
                "sleipnir serve: a bundle chunk at {offset}, past the {held} bytes held"
            );
            return Next::Go;
        }
        let skip = (held - offset) as usize;
        if skip < bytes.len()
            && let Err(e) = rx.append(&bytes[skip..])
        {
            l.bundle = None;
            return self.sync_failed(&key, &format!("the bundle: {e}"));
        }
        if rx.offset() < total {
            return Next::Go;
        }
        let Some((_, rx)) = l.bundle.take() else {
            return Next::Go;
        };
        match rx.finish() {
            Ok(()) => self.sync_need(r),
            Err(e) => self.sync_failed(&key, &format!("the bundle: {e}")),
        }
    }

    /// The hub's `origin-fetch` for attempt R: the mirror REPO fetches from URL in a thread of its own (pings go on
    /// meanwhile); its end comes back to the loop ([`Serve::fetched`]).
    fn origin_fetch(&mut self, r: JobRef, repo: String, url: String, cred: Option<String>) -> Next {
        let Some(key) = self.syncing(&r) else {
            annall::eline!("sleipnir serve: origin-fetch for an attempt not waiting here: {r:?}");
            return Next::Go;
        };
        let Some(l) = self.live.get_mut(&key) else {
            return Next::Go;
        };
        if l.sync.as_ref().is_none_or(|s| s.repo != repo) {
            return self.sync_failed(&key, "an origin fetch for another repository");
        }
        if l.fetching {
            return Next::Go;
        }
        // the credential the fetch names came in the `key` frame before it; it goes with the fetch
        let held = l.origin_cred.take();
        let cred = match (cred, held) {
            (None, _) => None,
            (Some(name), Some(k)) if k.name == name => Some(origin_cred(&url, k)),
            (Some(name), _) => {
                let why = format!("the origin fetch names the key {name}, which didn't come");
                return self.sync_failed(&key, &why);
            }
        };
        let Some(l) = self.live.get_mut(&key) else {
            return Next::Go;
        };
        l.fetching = true;
        let root = self.cfg.root.clone();
        let fetch = move || {
            Mirror::ensure(&root, &repo)
                .and_then(|m| m.fetch_origin(&url, cred))
                .map_err(|e| e.to_string())
        };
        match self.events.clone() {
            Some(tx) => {
                let started = saman::spawn_thread("origin-fetch", move || {
                    saman::delivered(tx.send(Event::Fetched(r, fetch())), "origin fetch result");
                });
                if let Err(e) = started {
                    annall::eline!("sleipnir serve: origin-fetch: {e}");
                    return Next::Stop;
                }
                Next::Go
            }
            None => {
                let done = fetch();
                self.fetched(&r, done)
            }
        }
    }

    /// Attempt R's origin fetch ended: the attempt says again what it lacks, or ends `infra: setup` saying why.
    fn fetched(&mut self, r: &JobRef, result: Result<(), String>) -> Next {
        let key = (r.job.clone(), r.attempt);
        if let Some(l) = self.live.get_mut(&key) {
            l.fetching = false;
        }
        match result {
            Ok(()) => self.sync_need(r),
            Err(e) => match self.syncing(r) {
                Some(key) => self.sync_failed(&key, &format!("the origin fetch: {e}")),
                None => Next::Go,
            },
        }
    }

    /// The attempt at KEY can't get its inputs: it ends `infra: setup`, with WHY in its log; its result goes to the
    /// hub as any other.
    fn sync_failed(&mut self, key: &(String, u32), why: &str) -> Next {
        let Some(l) = self.live.get(key) else {
            return Next::Go;
        };
        let (dir, meta) = (l.dir.clone(), l.meta.clone());
        self.setup_failed(&dir, &meta, &format!("its inputs: {why}"), infra::SETUP);
        if let Some(l) = self.live.get_mut(key) {
            l.pump = Some(0);
            l.bundle = None;
        }
        Next::Go
    }

    /// A cleanup pass ([`Platform::cleanup_pass`]), on a thread of its own when the loop has its events: one at a time,
    /// and one asked for while a pass runs runs when that one ends ([`Event::Cleaned`]).
    fn cleanup(&mut self) {
        if self.cleaning {
            self.clean_again = true;
            return;
        }
        let owner = cleanup::Owner {
            hub_id: &self.cfg.hub_id,
            prefix: &self.cfg.prefix,
            own_bundle: &self.bundle,
        };
        let pass = self.platform.cleanup_pass(&self.cfg.root, &owner);
        match self.events.clone() {
            Some(tx) => {
                let started = saman::spawn_thread("serve-cleanup", move || {
                    pass();
                    saman::delivered(tx.send(Event::Cleaned), "cleanup end");
                });
                match started {
                    Ok(_) => self.cleaning = true,
                    Err(e) => annall::eline!("sleipnir serve: serve-cleanup: {e}"),
                }
            }
            None => pass(),
        }
    }

    /// A cleanup pass ended: the one asked for meanwhile starts.
    fn cleaned(&mut self) {
        self.cleaning = false;
        if std::mem::take(&mut self.clean_again) {
            self.cleanup();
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
        match eitri::replace_file(std::path::Path::new(&path), AsRef::<[u8]>::as_ref(&body)) {
            Ok(()) => self.heartbeat_written = Some(Instant::now()),
            Err(e) => annall::eline!("sleipnir serve: the heartbeat {}: {e}", path.display()),
        }
    }

    /// With `--watchdog`: what it noticed, sent up once each: the provider's notice as `preempting {at}`, the idle
    /// time as `idle {since}` (GCP, where the hub ends the machine).
    fn watchdog_news(&mut self) -> Next {
        let Some(dir) = self.cfg.watchdog.clone() else {
            return Next::Go;
        };
        let read = |name: &str| -> Option<u64> {
            crate::watchdog::read_small(&dir.join(name))?
                .trim()
                .parse()
                .ok()
        };
        if !self.sent_preempting
            && let Some(at) = read(crate::watchdog::PREEMPTING)
        {
            self.sent_preempting = true;
            if self.send(&Frame::Preempting { at }) == Next::Stop {
                return Next::Stop;
            }
        }
        let idle = read(crate::watchdog::IDLE);
        if idle != self.sent_idle {
            self.sent_idle = idle;
            if let Some(since) = idle {
                return self.send(&Frame::Idle { since });
            }
        }
        Next::Go
    }

    fn tick(&mut self) -> Next {
        if self.last_frame.elapsed() >= LINK_LOST_AFTER {
            annall::eline!(
                "sleipnir serve: no frame for {} s: the link is lost",
                LINK_LOST_AFTER.as_secs()
            );
            return Next::Stop;
        }
        if !self.hello {
            return Next::Go;
        }
        self.island_sync();
        self.telemetry_push();
        // an attempt whose units plan never came runs as it is
        for next in self.units_unparked() {
            if next == Next::Stop {
                return Next::Stop;
            }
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
        // orphans (a labelled container whose job slice is gone) end within ten minutes, job ends or not
        if self.last_cleanup.elapsed() >= CLEANUP_EVERY {
            self.last_cleanup = Instant::now();
            self.cleanup();
        }
        // the disk guard's timer pass, beside the cleanup's (a pass a moment ago counts)
        if self.disk.last_pass.elapsed() >= CLEANUP_EVERY
            && !self.disk.guarding
            && self.guard_timer() == Next::Stop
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
        let keys: Vec<(String, u32)> = self.live.keys().cloned().collect();
        let mut ended = false;
        for key in keys {
            match self.pump(&key, check_units) {
                Ok(true) => ended = true,
                Ok(false) => {}
                Err(()) => return Next::Stop,
            }
        }
        if ended {
            self.cleanup();
            return self.ready();
        }
        if self.last_ready.elapsed() >= READY_EVERY {
            return self.ready();
        }
        Next::Go
    }

    /// Sends what the attempt's log has past its offset; once it has a result and the log is all sent, its rows and
    /// `finished`. True when it finished; an error when the channel broke.
    fn pump(&mut self, key: &(String, u32), check_unit: bool) -> Result<bool, ()> {
        let Some(l) = self.live.get(key) else {
            return Ok(false);
        };
        let (dir, meta) = (l.dir.clone(), l.meta.clone());
        let has_result = dir.join(RESULT).exists();
        if !has_result && check_unit && meta.started.is_some() {
            let up = meta
                .unit
                .as_deref()
                .is_some_and(|u| self.platform.active(u));
            // the unit ended without job-exec's result: killed from outside
            if !up && !dir.join(RESULT).exists() {
                note(
                    "attempt log",
                    eitri::open_append(std::path::Path::new(&dir.join(LOG)), None)
                        .map_err(io::Error::from)
                        .and_then(|mut f| {
                            writeln!(
                                f,
                                "sleipnir serve: the attempt's unit ended without a result"
                            )
                        }),
                );
                self.write_result(&dir, &meta, Verdict::Infra(infra::KILLED.into()));
            }
        }
        // the job read its slot for the last time: the slot may move
        if dir.join(RESULT).exists()
            && let Some(l) = self.live.get_mut(key)
        {
            l.slot_held = None;
        }
        if self.live.get(key).is_some_and(|l| !l.keys.is_empty()) {
            self.hand_keys(key);
        }
        let Some(mut offset) = self.live.get(key).and_then(|l| l.pump) else {
            return Ok(false);
        };
        if self.send_key_uses(&dir, &meta.r) == Next::Stop {
            return Err(());
        }
        let has_result = dir.join(RESULT).exists();
        let mut sent = 0;
        let mut at_end = false;
        let mut feed = testfeed::take(self.live.get_mut(key), &dir, &meta, offset);
        if let Ok(mut f) = fs::File::open(dir.join(LOG)) {
            let len = f.metadata().map(|m| m.len()).unwrap_or(0);
            while sent < CHUNKS_PER_TICK {
                let want = len.saturating_sub(offset).min(MAX_CHUNK as u64) as usize;
                if want == 0 {
                    at_end = true;
                    break;
                }
                let mut buf = vec![0u8; want];
                let n = f
                    .seek(SeekFrom::Start(offset))
                    .and_then(|_| read_some(&mut f, &mut buf))
                    .unwrap_or(0);
                if n == 0 {
                    at_end = true;
                    break;
                }
                buf.truncate(n);
                feed.iter_mut().for_each(|f| f.feed(&buf, now_ms()));
                let frame = Frame::Log {
                    r: meta.r.clone(),
                    offset,
                    at_ms: now_ms(),
                    bytes: buf,
                };
                if self.send(&frame) == Next::Stop {
                    return Err(());
                }
                offset += n as u64;
                sent += 1;
            }
        } else {
            at_end = true;
        }
        if let Some(l) = self.live.get_mut(key) {
            l.pump = Some(offset);
        }
        let finished = has_result && at_end;
        let frames = testfeed::frames(self.live.get_mut(key), feed, &dir, &meta.r, finished);
        if frames.iter().any(|f| self.send(f) == Next::Stop) {
            return Err(());
        }
        if !finished {
            return Ok(false);
        }
        self.finish(key, &dir, &meta).map(|()| true)
    }

    fn finish(&mut self, key: &(String, u32), dir: &Path, meta: &Meta) -> Result<(), ()> {
        let mut result: serde_json::Value = fs::read(dir.join(RESULT))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(serde_json::Value::Null);
        if dir.join(CANCELLED).exists()
            && let Some(o) = result.as_object_mut()
        {
            // the hub's own cancel: whatever the kill made of it
            o.insert("verdict".into(), serde_json::json!("Cancelled"));
            o.insert("infra".into(), serde_json::Value::Null);
            note(
                "cancelled result",
                eitri::replace_file(
                    std::path::Path::new(&dir.join(RESULT)),
                    AsRef::<[u8]>::as_ref(&serde_json::to_vec_pretty(&result).unwrap_or_default()),
                ),
            );
        }
        if let Some(p) = self.live.get_mut(key).and_then(|l| l.pool.take()) {
            self.release_pool(p, &result);
        }
        if meta.spec.derived.build.is_some() {
            // an artifact build's output is committed only when the job passed (a failure leaves nothing); a key the
            // store held already is the same artifact, so the pass stands, with its reason
            let passed = result["verdict"].as_str() == Some("Pass");
            match (
                self.platform.artifact_done(dir, &meta.spec, passed),
                result.as_object_mut(),
            ) {
                (Err(e), Some(o)) => {
                    note("artifact commit", Err::<(), _>(&e));
                    if passed {
                        o.insert("verdict".into(), serde_json::json!({ "Infra": "artifact" }));
                        o.insert("infra".into(), serde_json::json!("infra: artifact"));
                    }
                }
                (Ok(platform::ArtifactEnd::AlreadyPresent), Some(o)) if passed => {
                    o.insert("reason".into(), serde_json::json!("already-present"));
                }
                _ => {}
            }
            // the runner's own word that it holds the artifact now (the passed build's, or the one it held already)
            if result["verdict"].as_str() == Some("Pass")
                && let Some(b) = &meta.spec.derived.build
                && self.send(&disk::committed(&meta.spec.project, meta.spec.role, &b.key))
                    == Next::Stop
            {
                return Err(());
            }
        }
        // a job that failed after its proxy refused a target names it, and the command that allows it
        if result["verdict"].as_str() != Some("Pass")
            && let Ok(text) = eitri::fs::read_to_string(dir.join(crate::net::REFUSED_FILE))
        {
            let why = crate::net::refusal_why(meta.spec.project.as_str(), &text);
            if !why.is_empty()
                && let Some(o) = result.as_object_mut()
            {
                o.insert("net_refused".into(), serde_json::json!(why));
            }
        }
        note(
            "private caches",
            self.platform.attempt_ended(
                dir,
                &meta.spec,
                &format!("{}.{}", meta.r.job, meta.r.attempt),
            ),
        );
        if self.give_back(&meta.r, dir, &meta.spec) == Next::Stop {
            return Err(());
        }
        // what it took on the disk, for the hub's history (§4.8: the job's disk need learned)
        let disk_gib = self.measured_gib(dir, meta.slot.as_deref());
        if let Some(o) = result.as_object_mut() {
            o.insert("disk_gib".into(), serde_json::json!(disk_gib));
            // the sizing facts of the run, for the hub's history (job-sizing design §5.1)
            o.insert("jobs".into(), serde_json::json!(meta.jobs));
            o.insert("probe".into(), serde_json::json!(meta.probe));
        }
        let rows = result["rows"].as_array().cloned().unwrap_or_default();
        for row in rows {
            let frame = Frame::Row {
                r: meta.r.clone(),
                name: row["name"].as_str().unwrap_or_default().to_string(),
                verdict: row["verdict"].as_str().unwrap_or_default().to_string(),
            };
            if self.send(&frame) == Next::Stop {
                return Err(());
            }
        }
        self.unreserve(&meta.r);
        self.live.remove(key);
        if self.send(&Frame::Finished {
            r: meta.r.clone(),
            result,
        }) == Next::Stop
        {
            return Err(());
        }
        Ok(())
    }
}

/// The pristine copy of the slot a job that writes the tree is compared with at its end, in the attempt's folder.
const BASE: &str = "base";
/// A returned patch larger than this stays on the runner, for a `fetch` (the hub's limit too).
pub const PATCH_MAX: u64 = 16 << 20;
/// Returned outputs larger than this stay on the runner, for a `fetch`.
pub const OUTPUTS_MAX: u64 = 256 << 20;

impl<W: Write> Serve<W> {
    /// What attempt R of a job that wrote its private copy gives back, before its `finished`: its changes to SPEC's
    /// `writes` as a patch, and its `outputs` and `reports/` as an archive (`sync::returned`), each written beside
    /// the attempt (`returned.patch`, `returned.tar`, for a `fetch`) and sent in `returned` pieces; one over its limit
    /// is only named (`kept`). Nothing for a job that writes nothing.
    fn give_back(&mut self, r: &JobRef, dir: &Path, spec: &forseti::JobSpec) -> Next {
        use crate::sync::returned;
        if !spec.writes_tree {
            return Next::Go;
        }
        let copy = dir.join("tree");
        let unread = |e: io::Error| {
            (
                Vec::new(),
                vec![(String::new(), format!("could not be read: {e}"))],
            )
        };
        let mut parts = Vec::new();
        if !spec.writes.is_empty() {
            let c = returned::changes(&dir.join(BASE), &copy, &spec.writes)
                .map_or_else(unread, |c| (c.patch, c.left));
            parts.push(("patch", "returned.patch", PATCH_MAX, c));
        }
        let o = returned::outputs(&copy, &spec.outputs).map_or_else(unread, |o| (o.tar, o.left));
        parts.push(("outputs", "returned.tar", OUTPUTS_MAX, o));
        for (what, file, max, (bytes, left)) in parts {
            if let Err(e) = eitri::replace_file(
                std::path::Path::new(&dir.join(file)),
                AsRef::<[u8]>::as_ref(&bytes),
            ) {
                annall::eline!("sleipnir serve: {}: {e}", dir.join(file).display());
            }
            let total = bytes.len() as u64;
            let kept = total > max;
            let sha256 = Sha256(crate::sync::sha256(&bytes));
            let mut offset = 0usize;
            let mut left = Some(left);
            loop {
                let end = if kept {
                    0
                } else {
                    (offset + MAX_CHUNK).min(bytes.len())
                };
                let frame = Frame::Returned {
                    r: r.clone(),
                    what: what.into(),
                    offset: offset as u64,
                    total,
                    sha256,
                    left: left.take().unwrap_or_default(),
                    kept,
                    bytes: if kept {
                        Vec::new()
                    } else {
                        bytes[offset..end].to_vec()
                    },
                };
                if self.send(&frame) == Next::Stop {
                    return Next::Stop;
                }
                if kept || end >= bytes.len() {
                    break;
                }
                offset = end;
            }
        }
        Next::Go
    }
}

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
