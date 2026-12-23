//! `sleipnir serve`: the runner's end of the hub's control channel (`docs/develop/sleipnir.md`, "serve").
//!
//! ```text
//! sleipnir serve --root DIR --prefix P --hub-id H
//! ```
//!
//! It lives on stdin and stdout and exits at their end (or at `bye`, or when no frame came for 45 s): nothing is
//! installed or enabled, and between connections the runner has only its folder and, with linger, the attempts still
//! running in their own units. At every `hello` it re-probes linger and the runner contract and lists its attempts
//! from `<root>/jobs/`. It sends `ready` every 2 s and at every job end. An `offer` is admitted by `forseti` on the
//! controller's last `state` frame ([`admit`]); an admitted attempt's inputs come by `sync-have`, answered with what the
//! runner lacks (`sync-need`: the overlay's blobs, the commit), which comes as blobs, an origin fetch (in a thread of
//! its own, so pings go on) or a bundle; a `start` checks the attempt's slot out (`crate::sync::slot`) and runs it as a
//! transient unit running `sleipnir job-exec`;
//! logs are read from the attempt's log file by offset, never from a pipe; `finished` carries `result.json`. The
//! cleanup ([`cleanup`]) runs at start, at the hello and at every attempt's end, and touches only this hub's prefixed and labelled items.
//!
//! One owner, no waits on the machine: one thread reads frames, the loop handles them, the events of `serve`'s own
//! threads and ticks, and every call that may block runs on a blocking class and comes back as an event ([`calls`]).

mod act;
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
mod control_link;
mod copies;
pub mod disk;
mod disk_line;
mod frame_loop;
mod give_back;
#[cfg(any(test, feature = "fake-platform"))]
mod hand;
#[cfg(any(test, feature = "fake-platform"))]
pub use hand::{Hand, HandEvent, PendingCall};
mod launch;
mod listing;
#[cfg(test)]
mod loop_tests;
mod merges;
mod net_link;
pub mod outbox;
mod parallel;
mod phase;
pub mod platform;
#[cfg(test)]
mod platform_tests;
mod pool;
pub mod presence;
mod pump;
mod starting;
mod sync_in;
pub mod telemetry;
mod telemetry_link;
// not on musl: the static runner bundle cannot `dlopen` NVIDIA's glibc library (docs/develop/sleipnir.md, "Resource telemetry")
#[cfg(not(target_env = "musl"))]
pub mod telemetry_nvml;
pub mod telemetry_store;
mod testfeed;
mod units;
mod wait;
#[cfg_attr(not(target_os = "linux"), path = "watch_none.rs")]
mod watch;
mod work;

use crate::linux::jobexec;
use crate::proto::{
    AttemptState, Frame, FrameWriter, JobRef, Key, ManifestEntry, Missing, PROTO_VERSION, Sha256,
};
use crate::sync::bundle::Receiver;
use crate::sync::capture::Entry;
use crate::sync::outputs::again::Lent as PoolLent;
use crate::sync::slot;
use attempts::Meta;
use forseti::{Limits, MachineRole, Verdict};
use platform::Platform;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, UNIX_EPOCH};
use stund::Instant;
use work::{Hello, Sample};

/// A write in a job's folder that a kill does first, off the loop (the controller's record of a shed).
type BeforeKill = Box<dyn FnOnce(&saman::Blocking, &Path) + Send>;

/// `ready` this often.
pub const READY_EVERY: Duration = Duration::from_secs(2);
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
/// The most log chunks one attempt sends per tick, so one busy log never starves the others.
const CHUNKS_PER_TICK: usize = 8;

/// How `serve` was started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub root: PathBuf,
    pub prefix: String,
    pub hub_id: String,
    /// The machine's name in results (its host name).
    pub name: String,
    /// A cloud machine's watchdog folder (`--watchdog DIR`): `serve` writes the hub's heartbeat for it and sends what
    /// it notices (`preempting`, `idle`).
    pub watchdog: Option<PathBuf>,
    /// What `runner add` allowed beyond a Mac's dedicated standard account (`--allow-own-account`, `--allow-admin`);
    /// Linux takes an administrator's account without it, and neither ever takes root.
    pub allow: crate::darwin::probe::Allow,
    /// The IO gate's limit, percent (`--io-pct`, 1 to 100); none: the role's.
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
    /// `--root DIR --prefix P --hub-id H [--watchdog DIR] [--allow-own-account] [--allow-admin] [--io-pct N]
    /// [--island CPUS] [--feature PROJECT:FEATURE]… [--name N] [--light]`. The role and the reserves are
    /// not flags: the hub sends them in the `machine` frame ([`Frame::Machine`]). The last two flags make the hub's own
    /// runner a process: its name and the light rules (the hub starts it, see [`Config::to_args`]).
    pub fn parse(b: &saman::Blocking, args: &[&str]) -> villa::Result<Config> {
        let (mut root, mut prefix, mut hub_id) = (None, None, None);
        let (mut watchdog, mut island) = (None, None);
        let mut io_pct: Option<u64> = None;
        let (mut name, mut light) = (None, false);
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
        Ok(Config {
            root,
            prefix,
            hub_id,
            name,
            watchdog,
            allow,
            io_pct,
            island,
            features,
            exe: None,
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

    /// BASE (the platform's limits for a role) with the machine's reserve for the user (SIZING: `reserve-mib` and
    /// `reserve-threads` of a shared machine, `dedicated-reserve-mib` and `dedicated-reserve-threads` of a dedicated
    /// one) and the IO limit the hub passed.
    pub fn limits(&self, base: Limits, sizing: &forseti::SizingSettings) -> villa::Result<Limits> {
        let (mib, threads) = match base.role {
            MachineRole::Shared => (sizing.reserve_mib, sizing.reserve_threads),
            MachineRole::Dedicated => (
                Some(sizing.dedicated_reserve_mib),
                Some(sizing.dedicated_reserve_threads),
            ),
        };
        base.with_reserve(mib, threads)
            .and_then(|l| l.with_io_pct(self.io_pct.map(|n| n as f64)))
            .map_err(|e| villa::Error::invalid(e.to_string()))
    }
}

/// The bundle folder this `serve` runs from, `<ROOT>/bin/<version>/`, read from its binary's path EXE (the one rule for
/// it: the name a job's record carries, and the folder the `installed-bundle` feature gives); none outside a bundle.
pub(crate) fn installed_bundle(root: &Path, exe: &Path) -> Option<PathBuf> {
    let bin = root.join("bin");
    exe.parent()
        .filter(|p| p.parent() == Some(bin.as_path()))
        .map(Path::to_path_buf)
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
    /// The output folders the pool lent it, from the start until its result. A `serve` that starts again takes them up
    /// from the attempt's folder ([`crate::sync::outputs::again`]).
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
    /// The controller's record of it: a write-through copy of the file [`jobexec::CONTROL`] in its folder. Only
    /// `act.rs` changes it (`HeldControl`'s field is private there), through `set_control`, called only by `acted` once
    /// the act took (act, check, then record); a `serve` that starts again reads the file.
    control: act::HeldControl,
}

/// Says `Cleaned` to the loop when a cleanup thread ends, by return or by unwind (the audit, C20).
struct CleanEnd(mpsc::Sender<Event>);

impl Drop for CleanEnd {
    fn drop(&mut self) {
        saman::delivered(self.0.send(Event::Cleaned), "cleanup end");
    }
}

/// How long an attempt whose units were listed waits for the hub's plan before it runs as it is, seconds.
const UNITS_WAIT_S: u64 = 60;
/// How long after a look of the pool folders that met a file error the next one starts ([`Serve::settled`]).
const LOOK_AGAIN: Duration = Duration::from_secs(60);

/// An attempt ready to launch: everything `start` made of it. One that keeps pass records per unit waits parked with
/// this until the hub's plan.
struct Prepared {
    dir: PathBuf,
    meta: Meta,
    src: villa::Result<PathBuf>,
    image: Option<String>,
    /// What the runner itself sets for the job.
    env: Vec<crate::ownvar::OwnVar>,
    net_hosts: Vec<String>,
    /// The `start` frame's project `net` entries: what [`crate::net::check_launch_hosts`] checks `net_hosts` against.
    net: Vec<String>,
    pins: Pins,
    parser: String,
    git_ro: Option<slot::GitRo>,
    jobserver: Option<PathBuf>,
    /// The job's guard, MiB ([`Ctx::guard_mib`]).
    guard_mib: u64,
    pooled: Vec<crate::sync::outputs::Pooled>,
    lent: Option<PoolLent>,
    slot_held: Option<slot::Held>,
    /// The view table of its run (phase B of an output-keyed stage); none until the hub's plan made one.
    view: Option<platform::ViewMount>,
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
    /// Why the job is not recorded: its slot does not hold the tree the hub keyed ([`crate::sync::listing`]).
    no_trace: Option<forseti::recorded::NoTraceReason>,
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
            control: act::HeldControl::default(),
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
    /// The platform's memory-pressure trigger fired, or a disk pass that waits for a quiet disk asks for one re-read (a
    /// pressure that falls sends no event): `ready` is read ([`Serve::pressure_event`]).
    Pressure,
    /// The platform's source of presence says the machine's sessions ([`Serve::presence_event`]).
    Presence(presence::Seen),
    /// The kernel gave this lock file of an output folder: the process of an ended job let it go ([`Serve::output_let`]).
    OutputLet(PathBuf),
    /// The kernel gave the lock of the runner folder to a start that waited for it ([`starting`]). The loop never has one:
    /// it begins with the lock held.
    RootLock(Result<eitri::claim::Claim, eitri::claim::ClaimError>),
}

impl Event {
    /// The owner's beat label of this event ([`calls::OWNER_LABELS`]): a stand-still of the loop names the kind of event
    /// it handles, not only "event" (the desktop, 2026-12-22: four stand-stills of 1.0 to 1.2 s said "in a event").
    fn beat(&self) -> usize {
        match self {
            Event::Frame(_) => 0,
            Event::End | Event::Broken(_) => 1,
            Event::Done(..) => 4,
            Event::Telemetry(_) => 5,
            Event::Cleaned => 6,
            Event::Freeing { .. } => 7,
            Event::Changed(_) => 8,
            Event::UnitChanged(_) => 9,
            Event::Drained => 10,
            Event::Pressure => 11,
            Event::Presence(_) => 12,
            Event::OutputLet(_) => 13,
            // the start's own label
            Event::RootLock(_) => 3,
        }
    }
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
    /// The `bin/<name>` folder this one runs from (empty outside a bundle).
    bundle: String,
    live: BTreeMap<(String, u32), Live>,
    /// The units commands the hub sent (`units-ask`) for attempts that have not started, by attempt.
    units_ask: BTreeMap<(String, u32), (Vec<String>, Option<crate::proto::OutputSpec>)>,
    /// Attempts between the listing and the run: waiting for the hub's plan, building, hashing ([`phase::Phase`], whose
    /// `transition` is the one writer of its state).
    parked: BTreeMap<(String, u32), phase::Phase<Box<Prepared>>>,
    /// The jobs given back to the hub because they wait for an output folder, and the folders they named ([`give_back`]).
    folder_waits: give_back::FolderWaits,
    /// The hub's attaches that got no answer (a blocking class was full, or the read failed), by attempt: asked again at
    /// each tick until one is answered. Never kept past this `serve`: the hub attaches again at its next hello.
    owed_attach: BTreeMap<(String, u32), (JobRef, u64)>,
    hello: bool,
    /// The machine's job-sizing settings (the controller's targets and knobs among them).
    sizing: forseti::SizingSettings,
    /// The ceiling the hub was last told (`hello-ok`'s, then each [`Frame::Ceiling`]), MiB; 0: none yet.
    ceiling_told: u64,
    /// The CPU and IO weight the pool last wrote on the runner slice (the allocator design, 5.3.6); none: none written yet,
    /// or the last write failed. The pool is its one writer ([`Serve::pool_runner_weight`]).
    runner_weights: Option<u32>,
    /// What the jobserver keeps of each job that takes part, by job, from its admission to its end ([`pool::Entry`]).
    pool_jobs: BTreeMap<String, pool::Entry>,
    /// The offers that wait for the one being admitted, oldest first: each is weighed against what runs here when its turn
    /// comes ([`Serve::offers_go`]), so a burst never counts one old copy of the running jobs.
    offers_wait: std::collections::VecDeque<admission::OfferAsk>,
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
    /// The controller's state, its last look and the jobs refused ([`control_link`]).
    link: control_link::Link,
    /// Whether a look at the machine is due now (an admission, a refusal or an end asks for it: the look finds the change
    /// and the `state` frame goes).
    ready_due: bool,
    /// A settle of the pool folders (the merges and the walks they owe) is due: a job ended while one ran, so the one in
    /// flight may not hold that job's folder. The end of the one in flight starts it (an event, no timer).
    settle_due: bool,
    /// The owed settle's class refused it (full): it waits for a call's end, an event, and is never lost.
    settle_refused: bool,
    /// When the next look of the pool folders is due because an act of the last one met a file error, or because
    /// a waiter's thread could not start; none while no such error is open. One for the runner, not one for each folder
    /// ([`Serve::look_later`]).
    look_again: Option<stund::Deadline>,
    /// The private output folders whose removal the guard's class refused (full), by attempt folder: owed, never lost.
    /// Its one writer is the removal's end ([`Serve::private_dropped`]); a settle's end gives them to the class again.
    private_owed: BTreeMap<PathBuf, Vec<String>>,
    /// The settle scheduler's executor: its budget and the merge calls in flight (their one owner).
    merges: merges::Merges,
    /// An offer was refused for the work disk's health (read-only, btrfs with no space to allocate) and no offer was admitted
    /// since: every disk event reports the disk, so the hub hears when the disk is fine again (an event, never a timer).
    health_owed: bool,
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
    /// Whether a person works at this machine: the one owner of the mode, told by the platform's source as an event.
    presence: presence::Presence,
    /// The items a copy was told busy on and whose one waiter thread has not sent `item-free` yet ([`copies`]).
    item_waits: BTreeSet<String>,
    /// The lock files of output folders that have a waiter ([`Serve::wait_output`]): one each at most.
    output_waits: BTreeSet<PathBuf>,
    /// How many attempts this `serve` told the hub `finished` ([`Serve::give_back`] reads whether one ended since a choice).
    ends: u64,
    /// A removal of the finished folders was asked while one ran: its end starts the next ([`Serve::remove_gone`]).
    gone_again: bool,
    /// The lock of the runner folder for this hub, held for this `serve`'s life ([`starting`]).
    root_lock: starting::RootLock,
    /// When the link's reader last heard anything (a loop with a reader; none by hand): a loop that stood still has not
    /// handled it yet, and the link is no silent one for that ([`Serve::last_heard`]).
    arrived: Option<Arrived>,
}

/// When the link's reader last heard anything: the reader is its one writer.
type Arrived = std::sync::Arc<std::sync::Mutex<Instant>>;

pub use frame_loop::{run, run_on, start_log};

/// The lock file of the runner folder ROOT for hub HUB.
fn root_lock_of(root: &Path, hub: &str) -> PathBuf {
    root.join(format!("serve-{}.lock", crate::sync::cache::component(hub)))
}

/// The end of a start whose link has ended.
fn link_gone() -> villa::Error {
    villa::Error::cancelled("the link ended during the start")
}

/// A `serve` that ends leaves a call that hangs on its thread. The jobs its controller slowed or froze stay so: their
/// records say it, and the next `serve` takes them up ([`attempts::Found::control`]).
impl<W: Write + 'static> Drop for Serve<W> {
    fn drop(&mut self) {
        self.events = None;
        self.calls.shut();
    }
}

impl<W: Write + 'static> Serve<W> {
    /// The end of the serve (a call that hangs stays on its thread).
    pub fn end(mut self, b: &saman::Blocking) {
        // no sync: a stop without a reboot loses no page of the cache, and the reboot rule covers a reboot (a sync here
        // held the runner folder for minutes while the next serve waited, 2026-12-22)
        self.root_lock.say(b, "ending");
        self.net_stop(b);
    }

    /// When the link last said anything: as its reader heard it, else as the loop handled it.
    fn last_heard(&self) -> Instant {
        self.arrived
            .as_ref()
            .map_or(self.last_frame, |a| self.last_frame.max(*saman::lock(a)))
    }

    /// `serve` on this machine's platform.
    pub fn new(b: &saman::Blocking, cfg: Config, output: W) -> villa::Result<Serve<W>> {
        let platform = platform::native(b, &cfg)?;
        Serve::with_platform(b, cfg, output, platform)
    }

    /// `serve` on PLATFORM, with no link to look at while it starts: a runner folder that another `serve` holds is refused
    /// at once.
    pub fn with_platform(
        b: &saman::Blocking,
        cfg: Config,
        output: W,
        platform: Box<dyn Platform>,
    ) -> villa::Result<Serve<W>> {
        Serve::begin(b, cfg, output, platform, &mut starting::Unlinked)
    }

    /// `serve` on PLATFORM, its start run by START: the lock of the runner folder, and at each step whether it goes on. A
    /// start that stops leaves what a crash there leaves: every record is written whole, and the next start goes on.
    fn begin(
        b: &saman::Blocking,
        cfg: Config,
        output: W,
        platform: Box<dyn Platform>,
        start: &mut dyn starting::Starting,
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
        let root_lock = start.lock(b, &root_lock_of(&cfg.root, &cfg.hub_id), &|who| {
            format!(
                "another serve of hub {} holds the runner folder {} ({who})",
                cfg.hub_id,
                cfg.root.display()
            )
        })?;
        root_lock.say(b, "starting");
        // the link may have ended while this one waited: the lock goes back before anything is done
        if !start.step("the machine") {
            return Err(link_gone());
        }
        // the light rules first: the reserve the hub passed is set on top of them, never under
        // a runner is a shared machine until the hub's `machine` frame says what it is for ([`Frame::Machine`])
        let sizing = forseti::SizingSettings::default();
        let mut base = platform.limits(b, MachineRole::Shared);
        if cfg.light {
            base = base.light_runner();
        }
        let limits = cfg.limits(base, &sizing)?;
        let mut link = control_link::Link::start(b, &cfg.root, now_s().saturating_mul(1000));
        link.targets = sizing.control.clone().with_io_pct(limits.io_full_pct);
        let exe = cfg.exe_path()?;
        let bundle = installed_bundle(&cfg.root, &exe)
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default();
        let now = Instant::now();
        let root = cfg.root.clone();
        // the machine's boot id: the restart pass compares it with the register's last (the reboot rule)
        let boot = platform.boot_id(b);
        let disk = disk::DiskState::load(b, &root, &boot, now, &mut |step| start.step(step));
        if !start.step("the running attempts") {
            return Err(link_gone());
        }
        let mut s = Serve {
            root_lock,
            arrived: None,
            cfg: cfg.into(),
            w: FrameWriter::new(output),
            calls: Default::default(),
            platform: platform.into(),
            limits,
            bundle,
            live: BTreeMap::new(),
            units_ask: BTreeMap::new(),
            parked: BTreeMap::new(),
            folder_waits: give_back::FolderWaits::default(),
            owed_attach: BTreeMap::new(),
            hello: false,
            sizing,
            ceiling_told: 0,
            runner_weights: None,
            pool_jobs: BTreeMap::new(),
            offers_wait: std::collections::VecDeque::new(),
            last_ready: now,
            fallback_said: false,
            end_tries: BTreeMap::new(),
            last_ping: now,
            last_frame: now,
            last_units: now,
            last_pump: None,
            watch: None,
            watch_off: None,
            link,
            ready_due: false,
            settle_due: false,
            settle_refused: false,
            look_again: None,
            private_owed: BTreeMap::new(),
            merges: merges::Merges::new(),
            health_owed: false,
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
            disk,
            telemetry: None,
            telemetry_pushed: None,
            net_watch: None,
            telemetry_rates: telemetry::Rates::default(),
            waited: BTreeSet::new(),
            presence: Default::default(),
            item_waits: BTreeSet::new(),
            output_waits: BTreeSet::new(),
            ends: 0,
            gone_again: false,
        };
        if let Some(i) = &s.cfg.island {
            s.platform.island_check(b, i)?;
        }
        s.load_running(b);
        // what an earlier `serve` left paused with no record of the controller's and no mark of the user's goes on
        s.resume_left(b);
        // a timing job that ended while no `serve` ran (killed, a restart) gave nothing back: the work slice's CPUs
        // come back here, before anything else starts
        s.island_sync();
        s.root_lock.say(b, "serving");
        Ok(s)
    }

    /// What a call reads of this `serve` ([`work::Ctx`]): its config, the machine, its limits now and its bundle.
    fn ctx(&self) -> work::Ctx {
        work::Ctx {
            cfg: self.cfg.clone(),
            platform: self.platform.clone(),
            limits: self.limits,
            sizing: self.sizing.clone(),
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
        let ctx = self.ctx();
        let found = ctx.ours(b, &self.held());
        let lent = ctx.lent_again(b, &found);
        self.take_running(found, lent);
    }

    /// [`Serve::load_running`] of FOUND, this hub's attempts in the folder as a scan found them, with the pool folders LENT
    /// of the running ones.
    fn take_running(
        &mut self,
        found: Vec<attempts::Found>,
        mut lent: BTreeMap<calls::AttemptKey, PoolLent>,
    ) {
        for f in found {
            // a build that ended while no `serve` ran is taken up too: its end (the artifact's commit) is still owed
            let owes_commit = f.state == AttemptState::Finished
                && !f.meta.record.ended()
                && f.meta.spec.derived.build.is_some();
            if f.state == AttemptState::Running || owes_commit {
                let key = (f.meta.r.job.clone(), f.meta.r.attempt);
                // a hold stands across this restart with its deadline: it is in the record the scan settled
                // an attempt the user's `jobs pause` froze is frozen still (its record's `by_user`): only the hub's `thaw`
                // lets it go on. The hub learns it from the hello's list ([`attempts::Found::frozen`], the record), never
                // from a frame again
                // what the controller did to it (slowed, frozen) stands across the restart: the record says it, and the
                // controller's start rebuilds its state from the facts that carry it
                let control = act::HeldControl::restored(f.control);
                let pool = lent.remove(&key);
                let l = self.live.entry(key).or_insert(Live::new(f.dir, f.meta));
                l.control = control;
                if pool.is_some() {
                    l.pool = pool;
                }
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
            // the role and the keys come before the hello: its `hello-ok` carries the ceiling they give
            Frame::Machine { role, sizing } => self.machine(b2, role, *sizing),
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
            Frame::Job {
                r,
                spec,
                priority,
                expected,
                input_key,
                est,
                head,
            } => {
                // the pull it answers is spent; the head it carries is the drain rule's input
                self.pull_answered();
                self.head_told(head.map(|h| *h));
                self.offer(r, *spec, priority, expected, input_key, est)
            }
            // the hub has no job for the pull: the pull stands; the frame only tells the head
            Frame::NoJob { head } => self.head_told_step(head),
            Frame::JobWaiting { yes, head } => self.job_waiting(yes, head),
            Frame::Demand { folders } => self.demand_told(b2, folders),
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
            Frame::UnitsAsk { r, argv, output } => {
                self.units_ask.insert((r.job, r.attempt), (argv, output));
                Next::Go
            }
            Frame::UnitsPlan {
                r,
                why,
                argv,
                skip,
                then,
                views,
            } => {
                let plan = launch::Plan {
                    argv,
                    skip,
                    then,
                    views,
                    why,
                };
                self.units_plan(&r, plan)
            }
            Frame::Attach { r, log_offset } => self.attach(&r, log_offset),
            Frame::Cancel { r } => self.cancel(&r),
            // `jobs resume` of a job the user paused (a thaw for an attempt that is not the live one, or not paused by the
            // user, changes nothing: the controller's freezes are its own)
            Frame::Thaw { r } => {
                if self
                    .live
                    .values()
                    .any(|l| l.meta.r == r && l.control.by_user.is_some())
                {
                    self.user_resume(&r);
                }
                Next::Go
            }
            // `jobs pause` of a running job: the hub's freeze, held until the hub's `thaw`
            Frame::Freeze { r, by } => {
                if self.live.values().any(|l| l.meta.r == r) {
                    self.user_pause(&r, by);
                }
                Next::Go
            }
            Frame::Rules {
                battery_ok,
                heavy_until,
            } => self.rules(battery_ok, heavy_until),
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
        // the jobs refused for an earlier link are no more (a restart has none: they are in memory)
        self.link.forget_waits();
        self.folder_waits.clear();
        self.telemetry_start(b);
        self.net_start();
        let (ctx, held) = (self.ctx(), self.held());
        self.call(
            &calls::PROBE,
            "hello",
            None,
            move |b| {
                let found = ctx.ours(b, &held);
                Hello {
                    missing: {
                        let mut m = ctx.platform.contract(b).err().unwrap_or_default();
                        m.extend(disk::unreadable_state(b, &ctx.cfg.root));
                        m
                    },
                    lent: ctx.lent_again(b, &found),
                    found,
                    boot_id: ctx.platform.boot_id(b),
                    linger: ctx.platform.survives_link(b),
                    ceiling_mib: ctx.ceiling_mib(b),
                }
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
        self.take_running(h.found, h.lent);
        // the pool writes the jobs' slice's ceiling at each hello; the runner slice's weights are the mode's, written at
        // the first look and at each change of mode (5.3.6), never here
        if h.ceiling_mib > 0 {
            self.ceiling_told = h.ceiling_mib;
            self.pool_write(pool::Order::WorkMax { mib: h.ceiling_mib }, |_| {});
        }
        let ok = Frame::HelloOk {
            version: PROTO_VERSION,
            bundle: self.bundle.clone(),
            hub_id: self.cfg.hub_id.clone(),
            runner_id: self.cfg.name.clone(),
            boot_id: h.boot_id,
            linger: h.linger,
            attempts,
            missing: h.missing,
            ceiling_mib: h.ceiling_mib,
        };
        if self.send(&ok) == Next::Stop || self.ready(b) == Next::Stop {
            return Next::Stop;
        }
        if self.inventory() == Next::Stop {
            return Next::Stop;
        }
        // a new link hears the settle scheduler's whole view: the hub's copy is this frame's, never an older link's
        if self.merges_view_sent() == Next::Stop {
            return Next::Stop;
        }
        // a walk a stopped runner left owed (a folder settling) runs now
        if self.settle_folders(b) == Next::Stop {
            return Next::Stop;
        }
        // the pool its running jobs hold tokens of is this `serve`'s again
        if self.pool_adopt() == Next::Stop {
            return Next::Stop;
        }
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
                missing.extend(disk::unreadable_state(b, &ctx.cfg.root));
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

    /// `ready`: the machine read on its class ([`work::Ctx::sample`]), then the jobserver, the weights and the IO steps
    /// of that read, and the controller with its frame. One read at a time.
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
        self.call(
            &calls::SAMPLE,
            "ready",
            None,
            move |b| ctx.sample(b, &started),
            |s, _, done| match done {
                Ok(sample) => s.readied(sample),
                Err(e) => {
                    annall::eline!("sleipnir serve: the machine read: {e}");
                    Next::Go
                }
            },
        )
    }

    /// The machine read S: what it sets off here, and `ready`.
    fn readied(&mut self, s: Sample) -> Next {
        let mut m = match s.m {
            Ok(m) => m,
            Err(e) => {
                annall::eline!("sleipnir serve: the machine can't be read: {e}");
                // a machine not read admits nothing: the hub hears it in the state, never a stale free memory
                return self.unread();
            }
        };
        m.running = s.running;
        // the controller reads the same look: its event, and the `state` frame when the frame changed; the offers that
        // waited for a first look are judged on it
        if self.looked(&m, s.read, s.pressure, s.slots, s.disk) == Next::Stop {
            return Next::Stop;
        }
        // the settle scheduler's quiet band follows the same look's IO pressure
        self.merges_pressure_looked();
        // the pool after the controller: its token total of this look sizes the fifos (5.3.4); memory is the controller's
        // start rule alone, never a second gate on tokens (5.3.3, 5.7)
        self.pool_tick(&m);
        self.offers_go()
    }

    /// Writes REASON in DIR, then kills attempt R's command (on the control class, holding attempt KEY when one is
    /// named; FIRST, when one is given, writes in DIR before: the controller's record of a shed): job-exec sees it end
    /// and writes the verdict the reason names. The platform kills the attempt's own container (its run id).
    fn kill(
        &mut self,
        key: Option<calls::AttemptKey>,
        first: Option<BeforeKill>,
        dir: &Path,
        r: &JobRef,
        reason: &str,
    ) {
        let ctx = self.ctx();
        let (dir, job, why) = (dir.to_path_buf(), r.run_id(), reason.to_string());
        let (id, reason) = (r.job.clone(), reason.to_string());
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
        self.record_write(key, |_, _| Next::Go)
    }

    /// [`Serve::attempt_step`] (B: the loop's), then THEN on the loop once the record is on the disk (at once when the
    /// phase did not change): what the hub hears of the step (an end's `finished`) goes after the record that says it, so
    /// no write of the attempt's record comes after the hub's word (the idle minute's flake, gate c53-all).
    fn attempt_step_then(
        &mut self,
        b: &saman::Blocking,
        key: &calls::AttemptKey,
        event: forseti::attempt::Event,
        then: impl FnOnce(&mut Serve<W>, &saman::Blocking) -> Next + 'static,
    ) -> Next {
        let Some(l) = self.live.get_mut(key) else {
            return then(self, b);
        };
        let before = l.meta.record.phase;
        if let Err(bad) = l.meta.record.step(event) {
            annall::eline!("sleipnir serve: {}.{}: {bad}", key.0, key.1);
            return then(self, b);
        }
        if l.meta.record.phase == before {
            return then(self, b);
        }
        self.record_write(key, then)
    }

    /// Attempt KEY's record, as it stands, written on the control class; THEN on the loop after the write.
    fn record_write(
        &mut self,
        key: &calls::AttemptKey,
        then: impl FnOnce(&mut Serve<W>, &saman::Blocking) -> Next + 'static,
    ) -> Next {
        let Some(l) = self.live.get(key) else {
            return Next::Go;
        };
        let (dir, record) = (l.dir.clone(), l.meta.record.clone());
        let what = format!("{}.{}'s record", key.0, key.1);
        self.call(
            &calls::CONTROL,
            "attempt record",
            Some(key.clone()),
            move |b| attempts::write_record(b, &dir, &record),
            move |s, b, done| {
                match done {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => annall::eline!("sleipnir serve: {what}: {e}"),
                    Err(e) => annall::eline!("sleipnir serve: {what}: {e}"),
                }
                then(s, b)
            },
        )
    }

    /// The hub's list of the attempts it holds here ([`Frame::Named`]) is the truth: a launched attempt of ours it does
    /// not name is held for its grace (its time box) and then reaped; one it names is taken back from a hold. The grace of
    /// an attempt already held does not grow at the next list. The hold and its deadline are in the attempt's record, so a
    /// restart of this `serve` keeps them. A kept result is in no `serve`'s memory (it leaves `live` once kept), so the
    /// list reaches it in its folder: one the list does not name is closed as dropped by the hub (the same record step,
    /// on the control class, as [`Serve::done`]), and the cleanup takes its folder; else a hub that forgot the job would
    /// find it listed at every hello.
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
        self.drop_unnamed_kept(named, now)
    }

    /// The kept results in the folder that NAMED (the hub's list at NOW) does not name: their records close as dropped by
    /// the hub, and the cleanup runs when one closed ([`Serve::named`]).
    fn drop_unnamed_kept(&mut self, named: Vec<JobRef>, now: u64) -> Next {
        use forseti::attempt::{Event, Phase};
        let (ctx, held) = (self.ctx(), self.held());
        let live: BTreeSet<calls::AttemptKey> = self.live.keys().cloned().collect();
        self.call(
            &calls::CONTROL,
            "drop unnamed kept",
            None,
            move |b| {
                let mut closed = 0u32;
                for f in ctx.ours(b, &held) {
                    let key = (f.meta.r.job.clone(), f.meta.r.attempt);
                    if live.contains(&key)
                        || !matches!(f.meta.record.phase, Phase::Kept { .. })
                        || attempts::is_named(&named, &f.meta.r)
                    {
                        continue;
                    }
                    let mut record = f.meta.record.clone();
                    let event = Event::Named {
                        named: false,
                        now,
                        grace_s: 0,
                    };
                    if record.step(event).is_err() || record.phase == f.meta.record.phase {
                        continue;
                    }
                    match attempts::write_record(b, &f.dir, &record) {
                        Ok(()) => closed += 1,
                        Err(e) => annall::eline!("sleipnir serve: {key:?}'s record: {e}"),
                    }
                }
                closed
            },
            |s, b, done| {
                match done {
                    Ok(0) => {}
                    Ok(_) => s.cleanup(b),
                    Err(e) => annall::eline!("sleipnir serve: the kept results: {e}"),
                }
                Next::Go
            },
        )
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
        let (dir, r) = (l.dir.clone(), l.meta.r.clone());
        self.kill(Some(key.clone()), None, &dir, &r, "cancelled");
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
            self.folder_waits.withdrawn(&r.job);
            if self.link.released(&r.job) {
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
        if let Some(phase) = self.parked.remove(&key) {
            // the machine's end of a wait that the hub stopped: what the wait held goes with its prepared launch; a build
            // or a hashing that runs is killed with the attempt's other commands (the one end step, `Serve::kill`), and
            // its answer finds no phase
            let (_, acts) = phase.transition(phase::Event::Stop);
            if acts.iter().any(|a| matches!(a, phase::Act::KillRun)) {
                self.kill(Some(key.clone()), None, &dir, r, "cancelled");
            }
        }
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

    /// Attempt KEY is no longer live here (its end was sent, it was collected, or its end was given up): the one way out of
    /// the live map. A settle is owed with it: whatever pool layer its lease held (a cancel, a launch that failed, an end
    /// given up, an attempt taken back at a restart with no lease) is let go with the lease's lock, and the settle closes
    /// it and merges or drops what waits on it ([`crate::sync::outputs::Pool::end_layers`]).
    pub(super) fn forget(&mut self, key: &calls::AttemptKey) {
        self.live.remove(key);
        self.settle_due = true;
    }

    /// The hub collected attempt R: its record is closed in its folder (on the control class, the same
    /// [`forseti::attempt::Attempt::step`] as [`Serve::attempt_step`]: a kept attempt is no longer live), then it goes
    /// from here, the cleanup runs, and the private folders of its declared outputs go ([`Serve::drop_private_outputs`]).
    /// A record that is closed already (a reaped attempt) takes no second close.
    fn done(&mut self, r: &JobRef) -> Next {
        use forseti::attempt::Event;
        let dir = attempts::dir(&self.cfg.root, &r.job, r.attempt);
        let hub_id = self.cfg.hub_id.clone();
        let r = r.clone();
        let key = (r.job.clone(), r.attempt);
        let at = dir.clone();
        self.call(
            &calls::CONTROL,
            "done",
            Some(key.clone()),
            {
                let r = r.clone();
                move |b: &saman::Blocking| match attempts::read_meta(b, &dir) {
                    Ok(mut meta) if meta.hub_id == hub_id && meta.r == r => {
                        let outputs: Vec<String> = meta
                            .spec
                            .derived
                            .outputs
                            .iter()
                            .map(|d| d.name.clone())
                            .collect();
                        if meta.record.over() {
                            return Some(Ok(outputs));
                        }
                        let closed = meta.record.step(Event::Collect).map_err(|e| e.to_string());
                        let written = closed.and_then(|()| {
                            attempts::write_record(b, &dir, &meta.record).map_err(|e| e.to_string())
                        });
                        Some(written.map(|()| outputs))
                    }
                    _ => None,
                }
            },
            move |s, b, done| match done {
                Ok(Some(Ok(outputs))) => {
                    s.forget(&key);
                    s.cleanup(b);
                    s.drop_private_outputs(at, outputs)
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

    /// The private folders (`outputs/NAME` of the attempt's folder DIR) of the declared OUTPUTS of a collected attempt
    /// removed, on the guard's class (the disk's one remover): the hub has its result, and no later job reads a private
    /// folder (a pooled one is the pool's). Its log, its result and its records stay for their `keep` (desktop,
    /// 2026-12-21: the private `target` folders of collected jobs held 75 GiB for a day).
    fn drop_private_outputs(&mut self, dir: PathBuf, outputs: Vec<String>) -> Next {
        if outputs.is_empty() {
            return Next::Go;
        }
        let (owed_dir, owed) = (dir.clone(), outputs.clone());
        self.call(
            &calls::GUARD,
            "private outputs",
            None,
            move |b| {
                for name in outputs {
                    // a declared name is one plain folder name; any other is no folder of ours
                    let mut parts = Path::new(&name).components();
                    if !matches!(
                        (parts.next(), parts.next()),
                        (Some(std::path::Component::Normal(_)), None)
                    ) {
                        continue;
                    }
                    let rel = Path::new(platform::OUTPUTS_DIR).join(&name);
                    match crate::sync::guard::remove_beneath(b, &dir, &rel) {
                        Ok(()) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => annall::eline!(
                            "sleipnir serve: {}: its private `{name}` folder: {e}",
                            dir.display()
                        ),
                    }
                }
            },
            move |s, _, done| s.private_dropped(owed_dir, owed, done),
        )
    }

    /// The end DONE of the removal of DIR's private OUTPUTS. A removal the guard's class refused (it is full) is owed:
    /// it goes into the owed set (its one writer is this end and the settle's end, [`Serve::private_owed_go`]), and the
    /// next settle's end gives it to the class again. Nothing is lost and no timer waits.
    fn private_dropped(
        &mut self,
        dir: PathBuf,
        outputs: Vec<String>,
        done: villa::Result<()>,
    ) -> Next {
        if let Err(e) = done {
            annall::eline!(
                "sleipnir serve: the private output folders of {} are owed to the next settle: {e}",
                dir.display()
            );
            self.private_owed.insert(dir, outputs);
        }
        Next::Go
    }

    /// The owed removals of private output folders given to the guard's class again (a settle ended): each leaves the
    /// owed set as its call goes, and comes back to it only if the class refuses it again.
    fn private_owed_go(&mut self) -> Next {
        let owed = std::mem::take(&mut self.private_owed);
        for (dir, outputs) in owed {
            if self.drop_private_outputs(dir, outputs) == Next::Stop {
                return Next::Stop;
            }
        }
        Next::Go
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
        // the live map owns whether an attempt is alive: what it holds (its record still counts) is never stopped
        let held: Vec<String> = self
            .live
            .values()
            .filter(|l| l.meta.record.counts())
            .map(|l| l.meta.r.run_id())
            .collect();
        let owner = cleanup::Owner {
            hub_id: &self.cfg.hub_id,
            prefix: &self.cfg.prefix,
            held: &held,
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
        let offer = matches!(f, Frame::Job { .. });
        if offer {
            self.heartbeat.offer = now;
        }
        // at most one write per default look of the watchdog: a watchdog started with another `--poll` reads a
        // contact that is at most this old, against idle and unattended bounds of minutes
        let due = self
            .heartbeat_written
            .is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(crate::watchdog::POLL_S));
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
        // the link's timers are the machine frame's `jobs.sizing.link` (the defaults, the hub's too, before it comes)
        let link = self.sizing.link.sane();
        if self.last_heard().elapsed() >= link.lost() {
            annall::eline!(
                "sleipnir serve: no frame for {} s: the link is lost",
                link.lost_s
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
        if self.last_ping.elapsed() >= link.ping() {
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
        // the deadline of a look that met a file error ([`Serve::settled`]) passed: one look is owed, and it may start the
        // merges that met one
        if self.look_again.is_some_and(|d| d.passed(Instant::now())) {
            self.look_again = None;
            self.merges.try_again();
            self.settle_due = true;
            self.settle_refused = false;
        }
        // a folder waited too long for the sync that covers its files: one look is owed, and it starts that sync
        if self.sync_look().is_some_and(|d| d.passed(Instant::now())) {
            self.settle_due = true;
        }
        // an owed settle of the pool folders (a job ended while one ran): the one in flight ended, so it starts now
        if self.settle_due
            && !self.settle_refused
            && !self.running("settle")
            && self.settle_folders(b) == Next::Stop
        {
            return Next::Stop;
        }
        // timer: no kernel event says that the measured use of a started attempt changed (`memory.current` does not
        // notify); an admission or a refusal for room asks for the read at once (`ready_due`), a PSI trigger replaces the
        // interval in batch 8
        // (a job that waits for room: the controller's re-read deadline, `settle_tick`)
        if self.settle_tick() == Next::Stop {
            return Next::Stop;
        }
        let timer_due = self.ready_wake() != wait::ReadyWake::Event
            && !self.started().is_empty()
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

/// The estimate of a key with history (rows): its p95 is MEM_P95_MIB. A job with rows starts at once; one with none waits a
/// window after the last such start (5.3.3).
#[cfg(test)]
pub(crate) fn warm_est(mem_p95_mib: u64) -> forseti::estimate::KeyEstimate {
    forseti::estimate::KeyEstimate {
        mem_p95_mib: Some(mem_p95_mib),
        wall_p50_s: Some(30.0),
        wall_p95_s: Some(60.0),
        cpu_p50: Some(1.0),
        par_peak: None,
        protected: false,
    }
}

/// The image of the tests' jobs: pinned by digest, as every image that a hub sends.
#[cfg(test)]
pub(crate) const TESTS_IMAGE: &str =
    "img@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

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
        artifacts: Default::default(),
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
        assert_eq!(job_caps(256, "img".into(), pins.clone()).pins, pins);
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
