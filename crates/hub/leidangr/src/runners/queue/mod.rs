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

use super::artifacts;
use super::attempts::{self, Effect, Event as AEvent, Listed, Rows};
use super::health::{self, Facts, Health, StrikeCtx, Strikes};
use super::job::{self as jb, Class, End, Held, How, Job as QJob, Phase, Refusal, Site, Why};
use super::keys::{self, Keys};
use super::link::{LinkEvent, Route, Session};
use super::local::LocalRunner;
use super::redact::{self, Redactor};
use super::returned;
use super::sync::{self, Frozen, SyncPlan};
// the sibling modules the split-off files name as `super::…`
use super::{check, checks, disk, graph, local, records, telemetry, unitcache, waits};
use crate::exec::Starter;
use forseti::{
    Accept, Candidate, Drr, Expect, Expected, HistRow, Job, JobId, JobSpec, JobState, JobTrust,
    Kind, Lane, Learned, Os, Pick, PlaceCtx, Priority, ProjectId, Range, RunnerState, RunnerTrust,
    RunningJob, WaitReason, Warmth, Weight,
};
use place::{jobs_of, waits};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sleipnir::linux::podman::Feature;
use sleipnir::proto::{Frame, JobRef, ManifestEntry, Nonce, PROTO_VERSION, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::sync::mpsc;

mod frames;
mod jobs;
mod place;
mod views;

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
    /// The architecture it runs on (`x86_64`, `aarch64`): the plan's choice, as a stage's identity names it
    /// ([`forseti::stage::StageId::arch`]). Placement takes a machine of that arch and no other; none: any.
    #[serde(default)]
    pub arch: Option<String>,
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
            arch: None,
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
        stage: None,
        shared_why,
        placed_why: None,
        room: None,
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
        // a check that failed runs again by itself every 5 minutes; `runner check` runs it now
        WaitReason::Unproven => match state {
            Some(RunnerState::Unproven { failed: Some(_) }) => {
                Class::NeedsUser(format!("ratatoskr runner check {runner}"))
            }
            _ => Class::Transient,
        },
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
    /// `runner upgrade` drains it first: offered no job meanwhile ([`Queue::upgrade_drain`]).
    upgrade: Option<UpgradeDrain>,
}

/// `runner upgrade`'s drain of a runner: since its first tick, and the upgrade's answer, once, when its jobs have
/// ended (`Ok`) or the drain's limit passed with these attempts still running (`Err`). The upgrade dropped (stopped),
/// the drain ends and the runner is offered jobs again.
struct UpgradeDrain {
    since: Option<u64>,
    told: Option<tokio::sync::oneshot::Sender<Result<(), Vec<String>>>>,
}

/// A linked runner's state from its STRIKES and its HEALTH: benched while a bench holds, unproven until a check
/// passes on its bundle, else ready.
fn linked_state(strikes: &Strikes, health: &Health) -> RunnerState {
    match (strikes.benched(), health) {
        (Some(why), _) => RunnerState::Benched(why.to_string()),
        (None, Health::Healthy { .. }) => RunnerState::Ready,
        (None, Health::Unproven) => RunnerState::Unproven { failed: None },
        (None, Health::Failed(why)) => RunnerState::Unproven {
            failed: Some(why.clone()),
        },
    }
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
    /// The jobs' folders (`<state>/hub/exec`): a stage's log is its job's `log` there.
    logs: PathBuf,
    /// The ends the store gave outside a tick (a release, a stop), for the job layer at the next tick.
    outbox: Vec<Outcome>,
    /// When the store last dropped its old ended jobs ([`ENDED_KEPT_S`]).
    store_pruned: u64,
    /// The reader of `jobs.wait-limit` ([`Queue::read_wait_limit`]), asked at every transition; none: the default.
    wait_limit: Option<WaitLimit>,
    /// What each job here used at this tick's reading of its slice (MiB): an observation keyed by the store's jobs
    /// here, never what runs here (that is the store's, [`St::local_running`]).
    measured: BTreeMap<String, u64>,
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
    /// Podman is on this machine's PATH ([`Queue::set_local_podman`]): it runs container jobs and builds image
    /// artifacts ([`Queue::no_podman_here`]).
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
    /// What the announcements said last of each waiting job ([`super::waits::Said`]); its waits are the store's.
    said: super::waits::Said,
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
    /// The queue's state over STORE, nothing else known yet; LOGS: the jobs' folders (`<state>/hub/exec`).
    fn new(store: jb::Store, logs: PathBuf) -> St {
        St {
            store,
            logs,
            outbox: vec![],
            store_pruned: 0,
            wait_limit: None,
            measured: Default::default(),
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
            records: Default::default(),
            records_next: 0,
            unit_runs: Default::default(),
            unit_lists: Default::default(),
            checks: Default::default(),
            said: Default::default(),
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

    /// This machine's room in use: the store's jobs running or stopping here, each with the room its placing kept on
    /// it (a server takes none), lifted to its effective priority in EFF, and its use as this tick measured it. Read
    /// at every look: a job holds its room until the transition that sees its process exit.
    fn local_running(&self, eff: &HashMap<JobId, Priority>) -> Vec<RunningJob> {
        self.store
            .live()
            .into_iter()
            .filter(|j| j.phase.here())
            .filter_map(|j| {
                let room = j.room?;
                let lifted = eff.get(&JobId(j.id.clone())).copied();
                let mut rj = place::running(
                    &j.id,
                    lifted.map_or(room.priority, |p| p.max(room.priority)),
                    room.since,
                    room.reserve_mib,
                    room.cores,
                );
                rj.expected.minutes = room.expected_s / 60.0;
                rj.current_mib = self.measured.get(&j.id).copied().unwrap_or(0);
                Some(rj)
            })
            .collect()
    }

    /// [`St::local_running`] outside a tick: each job lifted as the store's jobs lift it now.
    fn local_running_now(&self) -> Vec<RunningJob> {
        let all: Vec<Job> = self.store.live().iter().map(Queue::forseti_job).collect();
        self.local_running(&forseti::effective_priorities(&all, &[], &[]))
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

    /// The store's rule's context at NOW: `jobs.wait-limit` as the settings say now.
    fn ctx(&self, now: u64) -> jb::Ctx {
        jb::Ctx {
            now,
            wait_limit_s: self
                .wait_limit
                .as_ref()
                .map_or(jb::WAIT_LIMIT_S, |read| read()),
            stop_wait_s: jb::STOP_WAIT_S,
        }
    }

    /// EV happens to job ID at NOW (the store's one writer): what it causes. An event the job's phase can't take (a
    /// frame that came after its end, a requeue of a job the user stopped) changes nothing.
    fn apply(&mut self, id: &str, ev: jb::Event, now: u64) -> Vec<(String, jb::Effect)> {
        let ctx = self.ctx(now);
        match self.store.apply(id, ev, &ctx) {
            Ok(fx) => fx,
            Err(e) => {
                tracing::debug!("runners: job {id}: {}", e.message());
                vec![]
            }
        }
    }

    /// Job ID ended with VERDICT (the store's [`jb::Effect::Ended`]): what its end means for the checks (an artifact
    /// job's end is its artifact's: present where it passed, else absent, [`jb::Store::artifact`]).
    fn on_end(&mut self, id: &str, verdict: &forseti::Verdict) {
        self.note_check_end(id, verdict);
    }

    /// What job ID's end means for the checks: an author's pass is kept for reuse (a red or an infra end is kept as a
    /// red, so it is never answered), and every check whose last stage this was is ready to be told.
    fn note_check_end(&mut self, id: &str, verdict: &forseti::Verdict) {
        let now = crate::clock::wall_secs() as u64;
        let (ran, failed) = self.counts(id);
        let pack = self.store.get(id).and_then(|j| j.place.pack.clone());
        if let Some(p) = pack.filter(|p| p.role == forseti::Role::Author) {
            let pass = matches!(
                verdict,
                forseti::Verdict::Pass | forseti::Verdict::Cached(_)
            );
            self.checks.record(
                &p.identity,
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
        // the checks are taken out while each stage's end is read from the rest of the state
        let mut checks = std::mem::take(&mut self.checks);
        let ends = checks.ended(id, &|job| self.stage_end(job));
        self.checks = checks;
        self.check_ends.extend(ends);
    }

    /// Job ID's test rows: how many ran and how many of them did not pass.
    fn counts(&self, id: &str) -> (u32, u32) {
        let rows = self.rows.get(id).map(Rows::union).unwrap_or_default();
        let failed = rows
            .values()
            .filter(|r| !matches!(r.verdict.as_str(), "pass" | "skip" | "skipped"))
            .count() as u32;
        (rows.len() as u32, failed)
    }

    /// How job ID ended, as its check's stage row says it, read from the store: its end, the machine its last attempt
    /// ran on and when that attempt started (its phase history), and its log in its folder (what ran here wrote, or the
    /// hub's copy of a runner's); none while it goes on.
    pub(super) fn stage_end(&self, id: &str) -> Option<super::checks::JobEnd> {
        let j = self.store.get(id)?;
        let end = j.phase.ended()?.clone();
        let events = self.store.events(id);
        let machine = events
            .iter()
            .rev()
            .find_map(|e| e.phase.site().map(|s| s.name().to_string()))
            .unwrap_or_default();
        let started = events
            .iter()
            .rev()
            .find(|e| matches!(e.phase, Phase::Running { .. }))
            .map_or(j.submitted, |e| e.at);
        let (ran, failed) = self.counts(id);
        let log = self.logs.join(id).join("log");
        Some(super::checks::JobEnd {
            verdict: end.verdict,
            tests: (ran > 0).then_some((ran, failed)),
            machine,
            started,
            ended: end.at,
            log: log.is_file().then(|| log.display().to_string()),
        })
    }

    /// The store's jobs in flight that carry a stage's identity: what a job of that identity joins.
    pub(super) fn in_flight(&self) -> Vec<super::checks::InFlight> {
        self.store
            .live()
            .into_iter()
            .filter_map(|j| {
                let p = j.place.pack.as_ref()?;
                Some(super::checks::InFlight {
                    identity: p.identity.clone(),
                    role: p.role,
                    job: super::checks::LiveJob {
                        id: j.id.clone(),
                        by: j.session.clone(),
                        at: j.submitted,
                    },
                })
            })
            .collect()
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
    /// The pass records (`pass_records`).
    pub records: Vec<super::records::Record>,
    /// The unit lists of the stages' last runs (`pass_units`).
    pub unit_lists: Vec<UnitList>,
    /// The resource graph's events (`graph_event`), oldest first.
    pub graph: Vec<super::graph::Event>,
}

/// What `rq_rows`, `rq_history` and `pass_records` hold.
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

/// The reader of `jobs.wait-limit` in seconds, as the settings say now ([`Queue::read_wait_limit`]).
pub type WaitLimit = std::sync::Arc<dyn Fn() -> u64 + Send + Sync>;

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
        WaitReason::Unproven => "its runner's health check has not passed yet".into(),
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
                // one machine's refusal: what it lacks ("no /dev/kvm"), the machine named beside it
                let words: Vec<String> = f.iter().map(|x| forseti::place::feature_words(x)).collect();
                format!("no {}", words.join(", "))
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
        let mut st = St::new(store, cfg.exec_root.clone());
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
            _ if r.upgrade.is_some() => "draining: its bundle is upgraded once its jobs end".into(),
            RunnerState::Unproven { failed: None } => "unproven: its health check runs".into(),
            RunnerState::Unproven { failed: Some(why) } => {
                format!("unproven: its health check failed: {why}")
            }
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
            checked: match st.store.health(name) {
                Health::Healthy { at } => Some(at),
                _ => None,
            },
        })
    }

    /// Runner NAME's bundle is new (it was added, or upgraded): unproven in the store, offered no job until its health
    /// check, due now, passes.
    pub fn set_unproven(&self, name: &str) {
        let mut st = self.lock();
        if let Err(e) = st.store.set_health(name, Some(&Health::Unproven)) {
            tracing::warn!("runners: {name}: its health in runtime.db: {}", e.message());
        }
        if let Some(r) = st.runners.get_mut(name) {
            if matches!(r.state, RunnerState::Ready | RunnerState::Unproven { .. }) {
                r.state = RunnerState::Unproven { failed: None };
            }
            r.next_check = 1;
        }
    }

    /// Runner NAME's bundle passed a check at AT, before the test (a runner recorded and proven).
    #[cfg(test)]
    pub(crate) fn proven(&self, name: &str, at: u64) {
        let h = Health::Healthy { at };
        self.lock().store.set_health(name, Some(&h)).unwrap();
    }

    /// Runner NAME is gone: its health row goes with it.
    pub fn forget_health(&self, name: &str) {
        if let Err(e) = self.lock().store.set_health(name, None) {
            tracing::warn!("runners: {name}: its health in runtime.db: {}", e.message());
        }
    }

    /// `runner upgrade`'s drain of runner NAME: no job is offered there from now, and the answer comes once its jobs
    /// have ended, or with the attempts still running once [`forseti::drain::DRAIN_ABANDON_S`] has passed (the drain
    /// then ends: it takes jobs again). Dropping the answer's receiver (the upgrade stopped) ends the drain too. A
    /// runner the queue doesn't know is drained at once. [`Queue::upgrade_done`] ends a drain that succeeded.
    pub fn upgrade_drain(
        &self,
        name: &str,
    ) -> tokio::sync::oneshot::Receiver<Result<(), Vec<String>>> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let mut st = self.lock();
        match st.runners.get_mut(name) {
            Some(r) => {
                r.upgrade = Some(UpgradeDrain {
                    since: None,
                    told: Some(tx),
                })
            }
            None => {
                crate::soft::done(tx.send(Ok(())).map_err(|_| "gone"), "upgrade");
            }
        }
        drop(st);
        self.wake.notify_one();
        rx
    }

    /// Runner NAME's upgrade is over (its bundle swapped, or the swap failed): its drain ends.
    pub fn upgrade_done(&self, name: &str) {
        if let Some(r) = self.lock().runners.get_mut(name) {
            r.upgrade = None;
        }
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
                    | RunnerState::Unproven { .. }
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
        let running = self.lock().local_running_now().len();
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

    /// The room job ID holds here until the slot is dropped (a launch that failed) or passes to its process
    /// ([`Slot::to_process`], then released at the process's exit).
    pub fn slot(self: &Arc<Self>, id: &str) -> Slot {
        Slot {
            q: self.clone(),
            id: id.into(),
            armed: true,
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
                upgrade: None,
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
        let mut st = self.lock();
        let health = st.store.health(name);
        if let Some(r) = st.runners.get_mut(name) {
            r.strikes.clear();
            // an unproven bundle stays out until its check passes: the bench was the only thing the user lifts
            if matches!(r.state, RunnerState::Benched(_)) {
                r.state = linked_state(&r.strikes, &health);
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

    /// `jobs.wait-limit` from now on, as READ says at each transition (never kept: a change applies at once).
    pub fn read_wait_limit(&self, read: WaitLimit) {
        self.lock().wait_limit = Some(read);
    }

    /// Each job the store holds here counts what its slice uses now (this tick's reading, keyed by the store's jobs
    /// here, replacing the last): a job whose slice can't be read counts its whole reservation, and the queue says so
    /// once for it.
    fn count_local_use(&self, st: &mut St) {
        let read = saman::lock(&self.local_use);
        let Some(read) = read.as_ref() else { return };
        let here = st.local_running(&HashMap::new());
        let mut measured = BTreeMap::new();
        for rj in &here {
            let id = &rj.id.0;
            let mib = match read(id) {
                Some(mib) => mib,
                None => {
                    if st.unread.insert(id.clone()) {
                        st.unread_said += 1;
                        tracing::warn!(
                            "runners: job {id}'s slice can't be read; it counts its whole reservation"
                        );
                    }
                    rj.reserve_mib
                }
            };
            measured.insert(id.clone(), mib);
        }
        st.unread.retain(|id| measured.contains_key(id));
        st.measured = measured;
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
                let st = &mut *st;
                let want = artifacts::want(
                    &mut st.store,
                    &st.entering,
                    &u,
                    &s.spec.project,
                    s.spec.role,
                    now,
                );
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
                                b.spec.role = s.spec.role;
                                let end = End {
                                    verdict: forseti::Verdict::Infra(text.clone()),
                                    at: now,
                                    how: How::Cancelled(jb::Stop {
                                        by: format!("the hub: {text}"),
                                        at: now,
                                    }),
                                };
                                match st.store.submit_ended(b, end) {
                                    Ok(fx) => self.carry(st, fx, None, now, &mut out),
                                    Err(e) => {
                                        tracing::warn!("runners: job {}: {}", job.0, e.message())
                                    }
                                }
                            }
                        }
                    }
                }
            }
            st.outbox.extend(out);
        }
        // the builds first: the store takes a job only once every job it needs is in it
        for b in builds {
            self.enter(b, now);
        }
        let mut st = self.lock();
        let j = new_job(&s, now);
        // a build its consumer claimed has its row ([`artifacts::want`]); one entered by itself claims its own
        if let Some(key) = j.builds.clone()
            && st.store.artifact_row(&key, j.spec.role).is_none()
        {
            let row = jb::ArtifactRow {
                key,
                role: j.spec.role,
                project: j.spec.project.0.clone(),
                kind: s
                    .spec
                    .derived
                    .build
                    .as_ref()
                    .map(|b| b.kind.clone())
                    .unwrap_or_default(),
                use_: String::new(),
                size: 0,
                builder: j.id.clone(),
                evicted_on: BTreeSet::new(),
                pins: BTreeSet::new(),
                last_used: now,
            };
            if let Err(e) = st.store.put_artifact(&row) {
                tracing::warn!("runners: artifact {}: {}", row.key, e.message());
            }
        }
        let ctx = st.ctx(now);
        let fx = st.store.enter(j, s.inputs.as_ref(), &ctx);
        st.entering.remove(&s.id);
        let mut out = vec![];
        match fx {
            Ok(fx) => self.carry(&mut st, fx, None, now, &mut out),
            Err(e) => tracing::warn!("runners: job {}: {}", s.id, e.message()),
        }
        st.outbox.extend(out);
    }

    /// Wakes the queue's tick: a job may wait.
    pub fn wake_tick(&self) {
        self.wake.notify_one();
    }
}

/// A job's room on this machine: dropping it gives the room back ([`Queue::release`]), until it passes to the job's
/// process ([`Slot::to_process`]).
pub struct Slot {
    q: Arc<Queue>,
    id: String,
    armed: bool,
}

impl Slot {
    /// The job's process runs: its room is the store's until that process exits, which the job layer tells
    /// ([`Queue::release`] then). A hub that stops meanwhile (its tasks dropped) leaves the job running in the store,
    /// for the next hub's restart to adopt or end.
    pub fn to_process(mut self) {
        self.armed = false;
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        if self.armed {
            self.q.release(&self.id);
        }
    }
}

#[cfg(test)]
mod tests;
