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

use super::artifact::store as astore;
use super::attempts::{self, Effect, Event as AEvent, Listed, Rows};
use super::health::{self, Facts, Health, Judged, StrikeCtx, Strikes};
use super::job::{self as jb, Class, End, Held, How, Job as QJob, Phase, Refusal, Site, Why};
use super::keys::{self, Keys};
use super::link::{LinkEvent, Route, Session};
use super::local::LocalRunner;
use super::redact::{self, Redactor};
use super::returned;
use super::sync::{self, Frozen, SyncPlan};
// the sibling modules the split-off files name as `super::…`
use super::{check, checks, disk, graph, local, telemetry, unitcache, waits};
use crate::exec::Starter;
use forseti::{
    Accept, Candidate, Drr, Expect, Expected, HistRow, Job, JobId, JobSpec, JobState, JobTrust,
    Kind, Lane, Learned, Os, Pick, PlaceCtx, Priority, ProjectId, Range, RunnerState, RunnerTrust,
    RunningJob, WaitReason, Warmth, Weight,
};
use place::{jobs_of, waits};
use runstav::methods::runners::{TestRow, TestVerdict};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sleipnir::linux::podman::Feature;
use sleipnir::proto::{Frame, JobRef, ManifestEntry, Nonce, PROTO_VERSION, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::sync::mpsc;

mod allowed;
mod asks;
mod core;
mod failure;
mod files;
mod frames;
mod frozen;
pub(crate) mod gate;
#[cfg(any(test, feature = "test-support"))]
mod hand;
mod handle;
mod inputs;
mod jobs;
mod kinds;
mod live;
mod owner;
mod place;
mod refusals;
mod routes;
mod stored;
mod tests_feed;
mod views;
mod wake;
mod watch;

use self::core::{Core, Msg};
use self::refusals::{class_of, refusal, requeue_of, state_refusal, wait_name};
use self::routes::{QRoute, Routes};
use self::stored::StoredRun;
use allowed::not_allowed;
pub use allowed::{host_value, net_value};
pub use handle::QueueOwner;
#[cfg(any(test, feature = "test-support"))]
pub use handle::TestQueue;
pub use inputs::build_id as artifact_build_id;
pub use live::{Activity, LiveRow, quiet_since};
pub use owner::Out;
pub use tests_feed::{Sink as TestsSink, TestsFeed};
pub use watch::RECENT_FRAMES;

/// How many messages the owner thread's mailbox holds that took a permit (`Submit`s, `Logged` and `Clock` frames).
const MAILBOX: usize = 1024;
/// How many messages the owner takes in one batch.
const BATCH: usize = 256;

pub use wake::{Clock, SAMPLE};
/// This machine's name in rows and placement.
pub const LOCAL: &str = "local";

/// The architecture of this machine, its own fact (a runner's comes from its probe).
pub const LOCAL_ARCH: &str = std::env::consts::ARCH;

/// The `kv` key prefix of this machine's opt-in features of a project (`local-feature/<project>`).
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

/// Who a record names for what the user's own connection did ([`Placement::moved_by`], [`Placement::forced_by`]); an
/// agent's session is named `agent NAME (session SID)`.
pub const USER: &str = "user";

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

    /// The mode placement reads. `heavy` keeps a light job on this machine only while this machine can take jobs now
    /// (LOCAL_TAKES, [`Queue::local_takes_jobs`]): with its jobs switched off (`runner switch --jobs off`), its runner
    /// benched or not ready, or the machine on battery with `--battery-ok off`, every job goes to a runner
    /// (docs/guide/jobs.md), so `heavy` then sends all. `none` stays `none`: the project's own word that nothing
    /// leaves, and the job waits for this machine.
    fn forseti(self, local_takes: bool) -> forseti::place::Send {
        match self {
            SendMode::All => forseti::place::Send::All,
            SendMode::Heavy if !local_takes => forseti::place::Send::All,
            SendMode::Heavy => forseti::place::Send::Heavy,
            SendMode::None => forseti::place::Send::None,
        }
    }
}

/// One restart of a running job on another machine (`jobs move J --machine M --restart`), as the job's record keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestartNote {
    /// Who asked: `user`, or `agent NAME (session SID)`.
    pub by: String,
    /// When (seconds since the epoch).
    pub at: u64,
    /// The attempt it ended, and the machine it ran on.
    pub attempt: u32,
    pub from: String,
}

/// Where and how a job is placed, as its start asked and its project's settings say.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Placement {
    pub machine: Machine,
    /// The machine is the user's choice (their start, a move, or the session's preference they set): its job's row
    /// says "pinned by you".
    pub by_user: bool,
    /// Who moved the job to its machine (`jobs move`): `user`, or `agent NAME (session SID)`; none: nobody did.
    pub moved_by: Option<String>,
    /// Who started it past a soft hold (`jobs start --force`): the same words as [`Placement::moved_by`]; none: nobody
    /// did. While it is set, placement passes the soft holds of this job (the head's reservation, a probe that waits, a
    /// pressure and the battery) and the machine's admission is told so.
    pub forced_by: Option<String>,
    /// Each `jobs move --restart` of this job: who, when, and the attempt it ended.
    pub restarts: Vec<RestartNote>,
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
    /// The project's own `jobs.sizing` table, when its settings set one (job-sizing design §5.9): the queue lets it make
    /// the rules safer, never looser ([`forseti::SizingSettings::only_safer`]).
    #[serde(default)]
    pub sizing: Option<Value>,
    /// The worktree and the tag of the check a stage's job belongs to (`jobs check WORKTREE tag=TAG`): what `jobs --once`
    /// shows next to the job. None: the job is no stage of a check.
    #[serde(default)]
    pub worktree: Option<String>,
    #[serde(default)]
    pub tag: Option<String>,
    /// The runner the next attempt tries first (a frozen job's move): no pin, no word of the user's.
    #[serde(default)]
    pub try_first: Option<frozen::TryFirst>,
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
            moved_by: None,
            forced_by: None,
            restarts: Vec::new(),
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
            sizing: None,
            worktree: None,
            tag: None,
            try_first: None,
        }
    }
}

impl Placement {
    /// Whether a job placed so could leave this machine at all, so its inputs are frozen for a runner.
    pub fn may_leave(&self) -> bool {
        self.machine != Machine::Local && !self.local_only && self.send != SendMode::None
    }
}

/// Why a submitted job of kind canary is refused (`Queue::check_kind`).
pub const CANARY_IS_THE_HUBS: &str =
    "canary is the hub's own kind: only the hub's health check makes one";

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

/// How an attempt that ran here ended: what [`Queue::ended`] takes, the same facts a runner's `finished` frame carries.
#[derive(Clone, Debug)]
pub struct Exited {
    pub verdict: forseti::Verdict,
    /// The process's exit code; none: it left none (killed, never started).
    pub exit: Option<i32>,
    /// How long it ran, seconds.
    pub wall_s: f64,
    /// The rows of its log that ran (`vordr::rows`, as a runner's result carries them).
    pub rows: Vec<Value>,
    /// What it failed with, for a verdict that is not a pass.
    pub failure: Option<jb::Failure>,
    /// What its compiler cache did for it, when its result says.
    pub cache: Option<jb::CacheStats>,
}

impl Exited {
    /// An end with no rows and no exit code, after WALL_S seconds.
    pub fn new(verdict: forseti::Verdict, wall_s: f64) -> Exited {
        Exited {
            verdict,
            exit: None,
            wall_s,
            rows: vec![],
            failure: None,
            cache: None,
        }
    }

    /// The result a runner's `finished` frame would give for it.
    pub fn result(&self) -> Value {
        json!({"verdict": self.verdict, "wall_s": self.wall_s, "rows": self.rows})
    }

    /// A runner's RESULT as the end of an attempt here: its verdict and rows; none when it names no verdict.
    pub fn of(result: &Value) -> Option<Exited> {
        Some(Exited {
            verdict: verdict_of(result)?,
            exit: None,
            wall_s: result["wall_s"].as_f64().unwrap_or(0.0),
            rows: result
                .get("rows")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            failure: None,
            cache: cache_of(result),
        })
    }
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

/// A runner as the queue sees it: its state with its data (a bench's reason and strike times), its strikes and the last
/// one's reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunnerRow {
    pub state: runstav::methods::runners::RunnerStatus,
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
    /// The job store froze (FROZEN) or let go on (not) the job's unit here for other programs' memory load: the job layer
    /// carries it out on the unit's cgroup (the store is the one truth; the freezer follows it).
    Freeze { id: String, frozen: bool },
    /// The store's [`jb::Effect::Kill`]: the job layer kills the process group of the job's unit here.
    Kill { id: String },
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
fn new_job(b2: &saman::Blocking, s: &Submit, now: u64) -> QJob {
    let shared_why = s.inputs.as_ref().and_then(|f| {
        sync::overlay_for(b2, f, RunnerTrust::Shared)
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
        stage: s.place.pack.as_ref().map(|p| jb::StageRef {
            digest: p.stage_id.digest(),
            tree: p.tree_key.clone(),
        }),
        shared_why,
        placed_why: None,
        room: None,
        proc: None,
        exit: None,
        oom_grants: vec![],
        evictions: 0,
        stalls: 0,
        infra_requeues: 0,
        lends: vec![],
        attempt: 0,
        phase: Phase::Held(Held::Needs(vec![])),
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
    /// When a health check is due: 0 is none due. Only an event makes one due (a new link, a new bundle, a strike, the
    /// user's `check now`, a check the link cut short, jobs switched on), and a check that passes leaves none due; one
    /// that did not pass (no answer, or a fail) is due again after [`health::RETRY_S`].
    next_check: u64,
    check: Option<Check>,
    /// The runner's clock against the hub's, from its last `pong`.
    skew: Option<health::Skew>,
    /// The oldest call its `serve` had in flight at its last `pong` (serve frame loop design, item 5): none, none.
    slow: Option<sleipnir::proto::SlowCall>,
    /// The slow call last warned of ([`health::slow_warning`]): one WARN per call.
    slow_told: Option<u64>,
    /// Why its `serve` has no file watches, from its last `pong` (it then looks at its attempts every tick); none: it
    /// has them. Shown in `runner list`, and one WARN when it begins.
    watch: Option<String>,
    /// The hub's time (the queue's clock, seconds) at the last event of its link, any frame: none until one came.
    heard_at: Option<u64>,
    /// What its last `hello` said of linger: without it the runner's jobs end with its login, so an attempt there gets
    /// no grace.
    linger: bool,
    /// Its last `ready`: its slots and images, its load and its CPU; its memory is the room below.
    ready: Option<ReadyNow>,
    /// The last `room` the hub took from it (the runner's own count of what a job may take, what it holds, whether it
    /// admits). Replaced whole by a newer one, never changed by a delta, and gone with its link. The hub offers a job
    /// only where this covers the job's need.
    room: Option<forseti::attempt::RoomView>,
    /// The input keys its attempts synced, newest last (at most [`SYNCED_KEPT`]): their bytes are there.
    synced: Vec<String>,
    /// The features its last probe offered (`probe-result`): what it has as a candidate (none before its first probe).
    features: Vec<String>,
    /// Whether a probe has answered: what `features` lacks is then known to be missing there, not unknown yet.
    probed: bool,
    /// The host's interfaces from its last probe (`runner net`); replaced by each probe that has facts.
    net: Vec<sleipnir::proto::net::NetFact>,
    /// The opt-in container features the user allowed there, as (project, feature) (`runners/feature`).
    enabled: BTreeSet<(Feature, ProjectId)>,
    /// `runner upgrade` drains it first: offered no job meanwhile ([`Queue::upgrade_drain`]).
    upgrade: Option<UpgradeDrain>,
    /// It refused an offer for the gap between starts ([`WaitReason::Gap`]): no start is offered to it before this time
    /// (seconds since the epoch; 0: none). The runner's own word, kept until it passes; a restart forgets it, and the
    /// runner says it once more.
    gap_until: u64,
    /// The jobs it refused because its probe slots are full ([`WaitReason::Probe`]), each with its reason: none is
    /// offered to it again until the count of its probes can change, which is an attempt that finished there or a new
    /// link ([`Queue::probe_may_end`]). Event-driven: no timer clears it.
    probe_held: BTreeMap<String, WaitReason>,
    /// The jobs it refused for a pressure over its limit ([`WaitReason::Pressure`]), each with its reason: none is
    /// offered to it again until a job ends there, its link is new ([`Queue::mem_may_end`]), or a `ready` reads the
    /// pressure under its limit ([`Queue::pressure_may_end`]). A refusal for room is not here: the room says it
    /// ([`Runner::room`]). Event-driven: no timer retries it, and no offer loop.
    pressure_held: BTreeMap<String, WaitReason>,
    /// The jobs it refused for a reason that its own running jobs end: its threads or its slot family are in use
    /// ([`WaitReason::Threads`], [`WaitReason::State`]), its island or an output folder is busy ([`WaitReason::IslandBusy`],
    /// [`WaitReason::OutputBusy`]), or its admission has no place for the offer ([`WaitReason::Busy`]). None is offered
    /// to it again until an attempt finishes there, its link is new, it says a newer room, or its `ready` reads a core
    /// more free than at the refusal ([`Queue::busy_may_end`]); a `Busy` one also ends when it answers another offer.
    /// Event-driven: no timer retries it, and no offer loop (the concurrency audit, C3).
    busy_held: BTreeMap<String, WaitReason>,
    /// The free CPU its last `ready` said when it last refused a job for [`Runner::busy_held`].
    busy_cpu: f64,
    /// The jobs it refused for a reason that does not end by itself ([`Class::Never`]: its light-only mode, a mode, an
    /// OS), each with its reason: the job is no candidate there, and its `why` says so, until the runner's state
    /// changes: a new link, or a change of its battery ([`Queue::never_may_end`]). Event-driven: no timer clears it.
    never_held: BTreeMap<String, WaitReason>,
    /// The link ([`Session::id`]) its last `hello-ok` came on (0: none yet): before it, the runner is no candidate,
    /// no copy there is a source, and it hears no pins (artifact placement spec §12).
    hello_link: u64,
}

impl Remote {
    /// Whether it said hello on its current link and is heard: what it holds is known, and it may take work.
    fn up(&self) -> bool {
        self.hello_link == self.session.id()
            && !matches!(
                self.state,
                RunnerState::Unreachable { .. } | RunnerState::Sleeping { .. }
            )
    }
}

/// `runner upgrade`'s drain of a runner: since its first tick, and the upgrade's answer, once, when its jobs have
/// ended (`Ok`) or the drain's limit passed with these attempts still running (`Err`). The upgrade dropped (stopped),
/// the drain ends and the runner is offered jobs again.
struct UpgradeDrain {
    since: Option<u64>,
    told: Option<tokio::sync::oneshot::Sender<Result<(), Vec<String>>>>,
}

/// A linked runner's state from its STRIKES and its HEALTH: benched while a bench holds, unproven until a check
/// passes on its bundle, unanswered while UNKNOWN_CHECKS (`jobs.sizing.unknown-checks`) in a row get no answer, else ready.
fn linked_state(strikes: &Strikes, health: &Health, n: u32) -> RunnerState {
    match (strikes.benched(), strikes.unanswered(n), health) {
        (Some(why), _, _) => RunnerState::Benched(why.to_string()),
        (None, Some((since, why)), Health::Healthy { .. }) => RunnerState::Unanswered {
            since,
            why: why.to_string(),
        },
        (None, _, Health::Healthy { .. }) => RunnerState::Ready,
        (None, _, Health::Unproven) => RunnerState::Unproven { failed: None },
        (None, _, Health::Failed(why)) => RunnerState::Unproven {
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
    /// When the runner read its machine for it, the hub's clock in ms (the runner's time less its skew); none: it did
    /// not say.
    sampled_ms: Option<u64>,
    /// What our jobs use there and what the rest of the machine uses, MiB (its ladder's reading).
    ours_mib: u64,
    others_mib: u64,
}

/// A job offered to, or running on, a runner, as backfill counts it: since when (its offer, then its start), how long
/// it is expected to take there, and what it needed when it was offered. What it holds is the runner's word (its `room`'s
/// `held`), read by [`Core::held_mib`]; the need counts until the runner has said.
#[derive(Clone, Debug)]
struct OnMachine {
    machine: String,
    since: u64,
    expected_s: f64,
    need_mib: u64,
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
    /// The refusal of the last canary: the next one is offered when the runner's battery differs from what it was, and
    /// at no other time (a runner on battery refuses each one for the same reason; the fact changing is the event).
    refused: Option<Refused>,
    facts: Facts,
}

/// A canary's refusal: what the runner had told of its battery then.
struct Refused {
    on_battery: Option<bool>,
}

impl Check {
    /// Whether a canary may be offered at NOW, the runner's battery being ON_BATTERY.
    fn may_offer(&self, on_battery: Option<bool>, now: u64) -> bool {
        self.canary.is_none()
            && now >= self.last_offer + 2
            && self.facts.canary.is_none()
            && self
                .refused
                .as_ref()
                .is_none_or(|r| r.on_battery != on_battery)
    }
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

/// How often this machine's disk guard passes, seconds (a runner's serve does it as often).
const LOCAL_DISK_EVERY_S: u64 = 600;

/// How long a pass is kept: it goes with its job ([`jb::Store::prune`]), so this is how old an ended job `jobs records
/// prune` drops.
const PASSES_KEPT_S: u64 = forseti::passkey::PRUNE_DAYS * 24 * 3600;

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

/// Whether a job's suite supports row selection: a dialect that renders the selection, listed rows, and a command with
/// [`ROWS`] as one item; and either a parser that reads rows, or an `args:` dialect, which only fills [`ROWS`] in the
/// command whatever the parser (a stage with the `exit` parser and no `select` takes no rows).
pub fn selects_rows(spec: &JobSpec, suite: Option<&Suite>) -> bool {
    suite.is_some_and(|s| {
        let reads_rows = !matches!(s.parser.as_str(), "" | "exit");
        let fills_args = s.dialect.as_deref().is_some_and(|d| d.starts_with("args:"));
        (reads_rows || fills_args)
            && s.dialect.is_some()
            && !s.listed.is_empty()
            && spec.command.iter().any(|a| a == ROWS)
    })
}

/// The history row a runner's result leaves: a pass or a red, undisturbed (a disturbed run's time says little, and
/// `rq_history` keeps no mark for it), and an `oom`, a timeout or an eviction (their peak is a lower bound of the
/// need: the row is censored, [`forseti::RowSizing`]); none otherwise.
fn hist_row(spec: &JobSpec, machine: &str, result: &Value, now: u64) -> Option<HistRow> {
    use forseti::Verdict;
    let verdict = verdict_of(result)?;
    let ended_short = matches!(verdict, Verdict::Oom | Verdict::Timeout | Verdict::Evicted);
    let full_run = matches!(verdict, Verdict::Pass | Verdict::Red);
    if !(ended_short || (full_run && result["disturbed"].as_bool() != Some(true))) {
        return None;
    }
    let peak = result["mem_peak_mib"].as_u64().unwrap_or(0);
    let grant = forseti::Grant {
        cores: result["grant"]["cores"].as_u64().unwrap_or(0) as u32,
        mem_cap_mib: result["grant"]["mem_cap_mib"].as_u64().unwrap_or(0),
        reserve_mib: result["grant"]["reserve_mib"].as_u64().unwrap_or(0),
    };
    let wall_s = result["wall_s"].as_f64()?;
    let cpu_s = result["cpu_s"].as_f64().unwrap_or(0.0);
    let warm = result["warm"].as_bool() == Some(true);
    // the biggest of each unit's processes, biggest first, the 20 biggest
    let mut units: std::collections::BTreeMap<String, u64> = Default::default();
    for p in result["peaks"].as_array().into_iter().flatten() {
        let name = match p["unit"].as_str().filter(|u| !u.is_empty()) {
            Some(u) => u,
            None => p["comm"].as_str().unwrap_or_default(),
        };
        let mib = p["peak_mib"].as_u64().unwrap_or(0);
        let e = units.entry(name.to_string()).or_default();
        *e = (*e).max(mib);
    }
    let mut units: Vec<(String, u64)> = units.into_iter().collect();
    units.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    units.truncate(20);
    Some(HistRow {
        key: forseti::history_key(spec),
        machine: machine.into(),
        grant,
        wall_s,
        cpu_s,
        mem_peak_mib: peak,
        verdict: verdict.clone(),
        disturbed: false,
        at: now,
        // set by the queue for a runner's start it knew to be warm (its slot and image there)
        warm,
        // the runner measures the job's folder at its end (build dir and outputs)
        disk_gib: result["disk_gib"].as_u64(),
        io_mib: result["io_mib"].as_u64().unwrap_or(0),
        sz: forseti::RowSizing {
            // the runner's peak is the job's non-reclaimable memory (`HistRow::mem_peak_mib`)
            mem_basis: forseti::history::MEM_BASIS,
            // an `oom` ended at its cap; an eviction while the job used more than it reserved ended at its use then
            censored_mem: matches!(verdict, Verdict::Oom)
                || (matches!(verdict, Verdict::Evicted) && peak > grant.reserve_mib),
            jobs: result["jobs"].as_u64().unwrap_or(0) as u32,
            // a start that found its slot and images in place reused a folder; the epoch is the slot's key
            reuse: if warm {
                forseti::history::Reuse::SameEpoch
            } else {
                forseti::history::Reuse::None
            },
            // no output folder is borrowed and no rebuild set known when a job is offered: it runs, and is judged, cold
            predicted: Some(forseti::Predicted::Cold),
            warm_figure_mib: 0,
            censored_cpu: grant.cores > 0 && cpu_s >= 0.9 * f64::from(grant.cores) * wall_s,
            units,
            // the most compilers a job in the jobserver ran at one look (its result's `parallel`); none: it took no part
            peak_par: result["parallel"]["peak_rustc"].as_u64().unwrap_or(0) as u32,
        },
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
    /// The resource graph the events (`graph_event`) leave at their end, replayed row by row: the graph is held, never
    /// the events.
    pub graph: super::graph::Graph,
}

/// What `rq_rows`, `rq_history` and `graph_event` of `jobs.db` hold (read on the queue's owner, over the job store's one
/// connection, before its restore), and the machines the sessions' rows in SESSIONS (`runtime.db`, none: no sessions'
/// file) name.
pub async fn kept(queue: &Queue, sessions: Option<&urdr::Handle>) -> Kept {
    let rows = ask_rows(queue, |c| {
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
        tracing::warn!("runners: the rows in jobs.db: {e}");
        vec![]
    });
    let history = ask_rows(queue, |c| {
            let mut st = c.prepare(
                "select key, machine, warm, wall, cpu, peak_mib, verdict, at, io_mib, censored_mem, cap_mib, \
                 reserve_mib, cores, jobs, reuse, predicted, warm_figure_mib, censored_cpu, units, mem_basis, \
                 peak_par from rq_history order by at, rowid",
            )?;
            let rows = st
                .query_map([], |r| {
                    Ok(StoredRun {
                        key: r.get(0)?,
                        machine: r.get(1)?,
                        warm: r.get(2)?,
                        wall: r.get(3)?,
                        cpu: r.get(4)?,
                        peak: r.get(5)?,
                        verdict: r.get(6)?,
                        at: r.get(7)?,
                        io_mib: r.get(8)?,
                        censored_mem: r.get(9)?,
                        cap_mib: r.get(10)?,
                        reserve_mib: r.get(11)?,
                        cores: r.get(12)?,
                        jobs: r.get(13)?,
                        reuse: r.get(14)?,
                        predicted: r.get(15)?,
                        warm_figure_mib: r.get(16)?,
                        censored_cpu: r.get(17)?,
                        units: r.get(18)?,
                        mem_basis: r.get(19)?,
                        peak_par: r.get(20)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("runners: the history in jobs.db: {e}");
            vec![]
        })
        .into_iter()
        .filter_map(StoredRun::row)
        .collect();
    let prefs = match sessions {
        Some(sessions) => sessions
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
            }),
        None => vec![],
    };
    let graph = ask_rows(queue, |c| super::graph::at_db(c, u64::MAX, None))
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("runners: the graph's events in jobs.db: {e}");
            Default::default()
        });
    Kept {
        rows,
        history,
        prefs,
        graph,
    }
}

/// F over the job store's connection, read by the writer after every batch sent before it, asked on the queue's owner
/// before its restore has run ([`kept`]). The owner never reads the file itself.
async fn ask_rows<R: Send + 'static>(
    queue: &Queue,
    f: impl FnOnce(&urdr::Connection) -> Result<R, urdr::Error> + Send + 'static,
) -> villa::Result<R> {
    let answer = queue.setup_ask(move |_, _, st| st.store.later(f)).await?;
    answer
        .await
        .map_err(|_| villa::Error::cancelled("the job store's writer ended"))?
        .map_err(|e| villa::Error::io(format!("jobs.db: {e}")))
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
    /// The `jobs.db` file the job store ([`super::job::Store`]) opens its one connection on: `<state>/hub/jobs.db`. Every
    /// table of the file (the jobs, and the queue's own rows) is written through that connection and no other.
    pub store: PathBuf,
}

/// The queue.
pub struct Queue {
    local: LocalRunner,
    hub_id: String,
    exec_root: PathBuf,
    /// The connections that follow a job's log, told by each log writer ([`crate::exec::feed`]).
    feed: crate::exec::feed::LogFeed,
    /// The connections that follow running jobs' test progress, told by the owner at each change.
    tests_feed: TestsFeed,
    /// What the owner thread spent on each kind of message ([`kinds`]), for the stall dump and the warning of a slow batch.
    kinds: kinds::Kinds,
    links: mpsc::UnboundedSender<LinkEvent>,
    /// What the owner publishes for the tasks that wait on the clock at the end of each batch: the least time the queue
    /// waits for, and whether a job runs here ([`Queue::clock_rx`]).
    clock: tokio::sync::watch::Sender<Clock>,
    /// Told at every link event, so a caller waiting for a new link to settle ([`Queue::settled`]) looks again.
    heard: tokio::sync::Notify,
    /// Told when a runner's link is lost or says `bye` ([`Queue::link_lost`]), so the redial loop wakes for it.
    lost: tokio::sync::Notify,
    /// The job keys the hub holds, and their audit.
    keys: Arc<Keys>,
    /// The logs of keyed attempts, redacted as they are written (by attempt).
    redact: Mutex<HashMap<(String, u32), Redacting>>,
    /// A keyed log chunk's step (`routes.rs`): the redactor takes it and the hub's copy gets its output, one chunk at a
    /// time. `redact` is locked for the redactor's own step, never across the copy's file.
    redact_step: saman::Serial,
    /// What each job here uses (MiB), read at each tick ([`Queue::read_local_use`]); none: the jobs here count as
    /// using nothing beyond their reservations.
    local_use: Mutex<Option<LocalUseKept>>,
    /// Told of the machine a session was moved to, to keep it with the session's row ([`Queue::keep_machines_with`]).
    keep_machine: Mutex<Option<MachineSink>>,
    /// Told of every check that ends ([`Queue::on_check_ended`]).
    check_cb: Mutex<Vec<CheckEndedCb>>,
    /// What puts a runner's returned data back, for the job layer ([`Queue::on_returned`]); none: the job layer does it
    /// after the end ([`Outcome::Done`]'s `back`).
    returner: Mutex<Option<files::Returner>>,
    /// The last frames, for `debug stacks` ([`Queue::recent_frames`]).
    watch: watch::Watch,
    /// The owner thread `runners-queue`'s mailbox (`owner.rs`).
    mail: saman::owner::Mailbox<Msg>,
    /// What each batch gives the job layer, until its task takes the receiver ([`Queue::take_out`]).
    out_rx: Mutex<Option<mpsc::UnboundedReceiver<Out>>>,
    /// How many passes the owner made (a test reads it to say that a batch asked for none, [`Queue::batch_end`]).
    #[cfg(any(test, feature = "test-support"))]
    passes: std::sync::atomic::AtomicU64,
    /// The pass count at the last look of [`Queue::batch_end`].
    #[cfg(any(test, feature = "test-support"))]
    passes_seen: std::sync::atomic::AtomicU64,
    /// The time of day a hand-fed queue's owner reads (0: the clock's own): the test helpers move it to the `now` they are
    /// given, never back. The owner reads one clock, the one the test names; a virtual clock that jumped would expire the
    /// bounded waits of every thread that reads it.
    #[cfg(any(test, feature = "test-support"))]
    test_now: std::sync::atomic::AtomicU64,
    /// A hand-fed queue passes only for a message that drives it (a tick, a due, a sample, the restore, a settle that asks
    /// for the pass): what the others ask waits for it, so a test stages its facts first, as the hub's job layer ticks on its
    /// own events.
    #[cfg(any(test, feature = "test-support"))]
    step: std::sync::atomic::AtomicBool,
    /// A `Tick` is in the mailbox: another is not sent ([`Queue::tick_soon`]).
    tick_pending: std::sync::atomic::AtomicBool,
    /// How many messages the owner holds until its restore has run.
    held: std::sync::atomic::AtomicUsize,
    /// Which `Core` the slots belong to: a release from an older one is ignored ([`Slot`]).
    generation: std::sync::atomic::AtomicU64,
    /// Where a runner's log frames go, written by the owner and read by every link's read loop (`routes.rs`). A rebuild
    /// keeps this one table ([`Queue::rebuild`]).
    routes: Arc<Routes>,
    /// The thread of the queue's file work, in order, after each piece's ack ([`files`]).
    files: files::Files,
    /// The job store's file: the rebuild after a panic opens it again ([`Queue::rebuild`]).
    store_file: PathBuf,
    /// Where the job store publishes its commits, kept for a store that is opened again ([`Queue::on_job_change`]).
    bus: Mutex<Option<straumr::Bus>>,
    /// The owner thread, until it is joined ([`Queue::stop`]); it gives the end of the job store's writer.
    owner: Mutex<Option<std::thread::JoinHandle<Option<jb::Ended>>>>,
    /// The slot where the owner publishes the jobs for the readers that cannot wait for it ([`Queue::read_jobs`]): the
    /// jobs as it decided them and as the writer last acknowledged them. A rebuild puts the fresh store's slot here.
    views: Mutex<jb::ViewSlot>,
    /// An `Acked` is in the mailbox: another is not sent ([`Queue::ack_wake`]).
    ack_pending: Arc<std::sync::atomic::AtomicBool>,
    /// The text of the owner's last panic, written by the owner when it catches one ([`owner::serve`]); read by an asker
    /// whose ask ended with no answer, to say why ([`Queue::owner_ended`]).
    panicked: Mutex<Option<String>>,
    /// How many launches are in flight: the slots made and not yet passed to a process or dropped ([`Queue::launching`]).
    launching: std::sync::atomic::AtomicUsize,
    /// Told when a launch ends, so [`Queue::launches_settled`] looks again.
    launch_ended: tokio::sync::Notify,
    /// What ends the process when the job store's writer is stuck past its close's bound ([`Queue::set_forced_end`]).
    forced_end: std::sync::OnceLock<ForcedEnd>,
    /// [`Queue::stop`] has run: what holds the queue weakly ends with it ([`Queue::is_stopped`]).
    stopped: std::sync::atomic::AtomicBool,
    /// The task that keeps this machine's runner process, until the queue's stop ends it ([`Queue::keep_runner`]).
    runner: Mutex<Option<eykt::clock::Spawned<()>>>,
    /// A test makes the next rebuild panic ([`Queue::rebuild`]).
    #[cfg(test)]
    fail_rebuild: std::sync::atomic::AtomicBool,
    /// A test makes the owner panic after the next submit entered the store ([`Queue::panics_after_next_submit`]).
    #[cfg(test)]
    panic_after_submit: std::sync::atomic::AtomicBool,
    /// How many rebuilds a minute the owner makes in a test ([`owner::REBUILDS_PER_MINUTE`] in the hub).
    #[cfg(test)]
    rebuild_cap: std::sync::atomic::AtomicUsize,
}

/// Keeps the machine (`local` or a runner's name) a session's next jobs go to, by session id.
pub type MachineSink = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// The forced end of the process, asked for with the job store's writer's state (`Stuck`): the hub's ends the process
/// through its control thread. It need not return; when it does (a test's), the owner goes on waiting for the writer.
pub type ForcedEnd = Arc<dyn Fn(&jb::WriterState) + Send + Sync>;

/// A listener of finished checks.
type CheckEndedCb = Box<dyn Fn(&runstav::methods::runners::CheckEnded) + Send + Sync>;

/// The reader of a job's use on this machine, by job id: its slice's memory less page cache, in MiB. It reads files:
/// it takes the reading thread's token.
pub type LocalUse = Box<dyn Fn(&saman::Blocking, &str) -> Option<u64> + Send + Sync>;

/// [`LocalUse`] as the queue keeps it: shared, so a tick takes it out of its lock before it reads.
type LocalUseKept = Arc<dyn Fn(&saman::Blocking, &str) -> Option<u64> + Send + Sync>;

/// The reader of `jobs.wait-limit` in seconds, as the settings say now ([`Queue::read_wait_limit`]).
pub type WaitLimit = std::sync::Arc<dyn Fn() -> u64 + Send + Sync>;

/// The reader of `jobs.quiet-minutes` in whole minutes, as the settings say now ([`Queue::read_quiet_minutes`]).
pub type QuietRead = std::sync::Arc<dyn Fn() -> u64 + Send + Sync>;

/// How long a job may show no life before it is called quiet, minutes, when the settings are not read (the default of
/// `jobs.quiet-minutes`).
pub const QUIET_MINUTES: u64 = 10;

/// The jobs of a listing and, for each that has not ended, its row and live facts ([`Queue::listed`]).
pub struct JobList {
    pub jobs: Vec<Arc<jb::Job>>,
    pub rows: HashMap<String, (Option<Row>, LiveRow)>,
}

/// The reader of the job store's `retention.*` and `jobs.ended-days` bounds as the settings say now
/// ([`Queue::read_retention`]).
pub type RetentionRead = std::sync::Arc<dyn Fn() -> jb::retention::Bounds + Send + Sync>;

/// The reader of the `jobs.sizing` table as the settings say now ([`Queue::read_sizing`]).
pub type SizingRead = std::sync::Arc<dyn Fn() -> Value + Send + Sync>;

/// The log file of attempt R of a job whose current attempt is CURRENT.
fn log_file(root: &std::path::Path, r: &JobRef, late: bool) -> PathBuf {
    let dir = root.join(&r.job);
    if late {
        dir.join(format!("log.{}", r.attempt))
    } else {
        dir.join("log")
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
fn append_end(b: &saman::Blocking, path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    eitri::fs::append(b, path, true)?.write_all(bytes)
}

fn nonce(b2: &saman::Blocking) -> Nonce {
    let mut b = [0u8; 16];
    use std::io::Read;
    if let Err(e) = eitri::fs::open(b2, "/dev/urandom").and_then(|mut f| f.read_exact(&mut b)) {
        panic!("runners: no random bytes for a nonce: {e}");
    }
    Nonce(b)
}

/// Why a runner turned a health check's canary down, in the words the check's result carries ("on battery").
pub(super) fn turned_down_words(r: &WaitReason) -> String {
    match r {
        WaitReason::OnBattery => "on battery".into(),
        other => wait_text(other),
    }
}

/// The words a waiting job shows.
pub fn wait_text(r: &WaitReason) -> String {
    match r {
        WaitReason::Needs(j) => format!("waits for job {j}"),
        WaitReason::Behind(p) => format!("behind priority {} work", p.number()),
        WaitReason::NoRoom { need_mib, free_mib } => {
            format!("needs {need_mib} MiB of memory; {free_mib} MiB is free for jobs")
        }
        WaitReason::LadderStop => {
            "its runner's memory ladder stops admissions until memory pressure eases".into()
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
        WaitReason::DiskFloorStop { free_mib, stop_mib } => format!(
            "the disk has {:.1} GB free, at its floor of {:.1} GB: nothing starts until space is free",
            *free_mib as f64 / 1024.0,
            *stop_mib as f64 / 1024.0
        ),
        WaitReason::DiskNeed {
            free_mib,
            need_mib,
            reserved_mib,
            stop_mib,
        } => format!(
            "needs {:.1} GB of disk; {:.1} GB is free, {:.1} GB of it reserved by jobs admitted before it, and the floor is {:.1} GB",
            *need_mib as f64 / 1024.0,
            *free_mib as f64 / 1024.0,
            *reserved_mib as f64 / 1024.0,
            *stop_mib as f64 / 1024.0
        ),
        WaitReason::OnBattery => "this machine is on battery".into(),
        WaitReason::Pressure { what, value, limit } => {
            format!("{what} pressure is {value:.0} % (the limit is {limit:.0} %)")
        }
        WaitReason::Gap { secs } => format!("the next start is in {secs} s"),
        WaitReason::Threads => "every job slot of the machine is in use".into(),
        WaitReason::Busy => "its runner is answering other offers".into(),
        WaitReason::Trust(why) => why.clone(),
        WaitReason::Pinned(to) => {
            format!("fixed to {to}, which can't take it now (a pin, not a limit of the others)")
        }
        WaitReason::NeedsLogin => "its runner needs a login".into(),
        WaitReason::NeedsKeys => "its runner needs keys".into(),
        WaitReason::CloudCap(why) => why.clone(),
        WaitReason::Benched => "its runner is benched".into(),
        WaitReason::OldProtocol => "its runner speaks an old protocol".into(),
        WaitReason::Unproven => "its runner's health check has not passed yet".into(),
        WaitReason::Unanswered(why) => format!(
            "its runner's health checks got no answer, so its health is not known: {why}"
        ),
        WaitReason::Mode => "the project's send mode keeps it on this machine".into(),
        WaitReason::LightOnly => {
            "the machine takes light jobs only now (its light-only mode); a heavy job waits for its window".into()
        }
        WaitReason::JobsOff => "this machine's jobs are switched off".into(),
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
        WaitReason::NotAllowed(needs) => needs
            .iter()
            .map(|n| n.text.as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        WaitReason::OutputBusy { output } => {
            format!("every build folder of its `{output}` output is held by a running job")
        }
        WaitReason::Probe { key } => format!(
            "a heavy job with no measured cold run is running ({key}): only one runs on a machine at a time"
        ),
        WaitReason::DiskAlloc => {
            "btrfs has under 4 GiB unallocated: a heavy job waits (`runner disk` shows the balance command)".into()
        }
        WaitReason::DiskNetwork => {
            "the runner's work disk is a network filesystem: a heavy job never places there".into()
        }
        WaitReason::DiskReadOnly => {
            "the runner's work disk went read-only (a remount after errors): it waits".into()
        }
        WaitReason::InputsMaking { machine, inputs } => {
            let each: Vec<String> = inputs
                .iter()
                .map(|(name, w)| format!("{name} {}", way_text(w)))
                .collect();
            format!("held on {machine} while its inputs are made there: {}", each.join("; "))
        }
        WaitReason::InputUnreachable { name, why } => {
            format!("its input {name} can't be made: {}", unreach_text(why))
        }
        WaitReason::InputEvicted { name, machine } => {
            format!("its input {name} was evicted on {machine}; it is made again")
        }
        WaitReason::StoreBehind { depth, age_ms } => format!(
            "the hub's job store is behind ({depth} writes wait, the oldest for {} s): no new start until it catches up",
            age_ms / 1000
        ),
    }
}

/// How one input is made present, in words.
fn way_text(w: &forseti::Way) -> String {
    let mins = |s: f64| (s / 60.0).ceil().max(1.0);
    match w {
        forseti::Way::Present => "is there".into(),
        forseti::Way::Copying {
            from,
            done,
            total,
            eta_s,
        } => format!(
            "is copied from {from} ({} of {} MiB, about {:.0} min)",
            done >> 20,
            total >> 20,
            mins(*eta_s)
        ),
        forseti::Way::Building { job, eta_s } => {
            format!("is built by job {job} (about {:.0} min)", mins(*eta_s))
        }
        forseti::Way::Waiting { job, on } => {
            format!("is copied once job {job} on {on} has built it")
        }
    }
}

/// Why an input can't be made present, in words. The command that ends a refusal is its class's ([`unreach_class`]),
/// which the refusal's words add once (`job::render::refusal`).
fn unreach_text(u: &forseti::Unreach) -> String {
    match u {
        forseti::Unreach::NoGrant { feature, .. } => {
            format!("its build needs {feature}, not granted")
        }
        forseti::Unreach::NoAllow { class, value, .. } => {
            format!("{value} is not on the project's {class} list")
        }
        forseti::Unreach::TrustForbids { machine, trust } => {
            format!("{machine} ({trust}) may not hold it")
        }
        forseti::Unreach::BuildFails { job, error } => {
            format!("its build (job {job}) failed: {error}")
        }
        forseti::Unreach::NoRoom {
            machine,
            need,
            free,
        } => format!(
            "{machine} has room for {} MiB more, it needs {} MiB",
            free >> 20,
            need >> 20
        ),
        forseti::Unreach::NoSource => "no machine holds it and none may build it".into(),
        forseti::Unreach::CantStart { machine, why } => {
            format!("{machine} can't start its build now: {}", wait_text(why))
        }
    }
}

/// How a machine's refusal for input reason U ends.
fn unreach_class(u: &forseti::Unreach) -> Class {
    match u {
        forseti::Unreach::NoGrant { command, .. } | forseti::Unreach::NoAllow { command, .. } => {
            Class::NeedsUser(command.clone())
        }
        // the light-only rule ends with the laptop's heavy mode, the battery with mains power, memory when it frees
        forseti::Unreach::NoRoom { .. } | forseti::Unreach::CantStart { .. } => Class::Transient,
        forseti::Unreach::TrustForbids { .. }
        | forseti::Unreach::BuildFails { .. }
        | forseti::Unreach::NoSource => Class::Never,
    }
}

/// The verdict in a runner's `result.json`.
pub fn verdict_of(result: &Value) -> Option<forseti::Verdict> {
    serde_json::from_value(result.get("verdict")?.clone()).ok()
}

/// What the compiler cache did for the job, in a runner's `result.json`; none when it names none (a cache with no hits and
/// no misses did nothing the user can read).
pub fn cache_of(result: &Value) -> Option<jb::CacheStats> {
    serde_json::from_value::<jb::CacheStats>(result.get("cache")?.clone())
        .ok()
        .filter(|c| c.hits + c.misses > 0)
}

impl Queue {
    /// [`Queue::open`] for a test: a queue that does not open fails the test. It is a [`TestQueue`]: its owner ends with
    /// it (the way a test ends its queue earlier is [`TestQueue::end`]). The open runs on a thread of its own, which
    /// gives it its token: a test may call this inside its own `block_on`, as it calls the hand-fed methods.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test(
        b2: &saman::Blocking,
        cfg: QueueCfg,
    ) -> (TestQueue, mpsc::UnboundedReceiver<LinkEvent>) {
        // the open thread reads the clock its caller reads, and the owner, writer and file threads it starts read it too:
        // `saman::spawn_thread` carries it
        let opened = saman::spawn_thread("runners-queue-for-test", move |b| Queue::open(b, cfg))
            .and_then(|t| {
                saman::join(b2, t).map_err(|_| villa::Error::internal("the queue's open panicked"))
            });
        match opened {
            Ok(Ok((owner, rx))) => {
                let q = owner.share();
                q.step.store(true, std::sync::atomic::Ordering::SeqCst);
                // a test on the real clock gets the time its helpers name; one on a clock of its own keeps that clock
                #[cfg(feature = "test-hooks")]
                let virtual_clock = crate::clock::is_virtual();
                #[cfg(not(feature = "test-hooks"))]
                let virtual_clock = false;
                if crate::clock::wall_secs() > 1.0e9 && !virtual_clock {
                    q.test_now.store(1, std::sync::atomic::Ordering::SeqCst);
                }
                (TestQueue::of(owner), rx)
            }
            Ok(Err(e)) | Err(e) => panic!("runners: the queue did not open: {}", e.message()),
        }
    }

    /// The queue's one owner handle, and the receiver of its runners' link events (the job layer pumps them into
    /// [`Queue::on_link`]). A store or an owner thread that does not open is an error, never a panic: the hub's start
    /// goes on with its runners down and says why ([`crate::exec::Runner::open`]).
    pub fn open(
        b: &saman::Blocking,
        cfg: QueueCfg,
    ) -> villa::Result<(QueueOwner, mpsc::UnboundedReceiver<LinkEvent>)> {
        // the hub opened (and migrated) this file before the queue: a store that can't open is no queue at all
        let store =
            jb::Store::open_writer(b, &cfg.store).map_err(|e| Self::store_refused(&cfg, &e))?;
        Self::over(cfg, store)
    }

    /// [`Queue::open`] on the file of a queue that ENDED ([`Queue::stop`]): the next queue of a file opens with the end of
    /// the one before it (the lease rule in the types, [`jb::Store::open_writer_after`]).
    pub fn open_after(
        b: &saman::Blocking,
        cfg: QueueCfg,
        ended: &jb::Ended,
    ) -> villa::Result<(QueueOwner, mpsc::UnboundedReceiver<LinkEvent>)> {
        let store = jb::Store::open_writer_after(b, &cfg.store, ended)
            .map_err(|e| Self::store_refused(&cfg, &e))?;
        Self::over(cfg, store)
    }

    fn store_refused(cfg: &QueueCfg, e: &villa::Error) -> villa::Error {
        villa::Error::unavailable(format!(
            "the job store at {}: {}",
            cfg.store.display(),
            e.message()
        ))
    }

    /// The queue over STORE (the writer of the file CFG names), its owner thread started.
    fn over(
        cfg: QueueCfg,
        store: jb::Store,
    ) -> villa::Result<(QueueOwner, mpsc::UnboundedReceiver<LinkEvent>)> {
        // the user's switches are kept in the store (`runner switch`): this machine's runner hears them first
        let switches = store.boot_switches();
        cfg.local.set_jobs_on(switches.jobs_on);
        cfg.local.set_battery_ok(switches.battery_ok);
        cfg.local.set_heavy_until(switches.heavy_until);
        cfg.local.set_max_job_mib(switches.max_job_mib);
        let (links, rx) = mpsc::unbounded_channel();
        let (mail, inbox) = saman::owner::Mailbox::new("runners-queue", MAILBOX);
        let ack_pending = Arc::new(std::sync::atomic::AtomicBool::new(false));
        store.on_ack(Self::ack_wake(&mail, &ack_pending));
        let views = store.views();
        let (out_tx, out_rx) = mpsc::unbounded_channel();
        // the state is the owner thread's alone: it goes into the thread, and no other thread holds it
        let core = Self::core_over(store);
        let routes = core.routes.clone();
        let q = Queue {
            local: cfg.local,
            hub_id: cfg.hub_id,
            exec_root: cfg.exec_root,
            feed: Default::default(),
            tests_feed: Default::default(),
            kinds: Default::default(),
            links,
            clock: tokio::sync::watch::channel(Clock::default()).0,
            heard: tokio::sync::Notify::new(),
            lost: tokio::sync::Notify::new(),
            keys: Arc::default(),
            redact: Mutex::default(),
            redact_step: saman::Serial::new(),
            local_use: Mutex::default(),
            keep_machine: Mutex::default(),
            check_cb: Mutex::default(),
            returner: Mutex::default(),
            watch: watch::Watch::default(),
            mail,
            files: files::Files::start().map_err(|e| {
                villa::Error::unavailable(format!("the queue's file thread: {}", e.message()))
            })?,
            out_rx: Mutex::new(Some(out_rx)),
            #[cfg(any(test, feature = "test-support"))]
            passes: Default::default(),
            #[cfg(any(test, feature = "test-support"))]
            passes_seen: Default::default(),
            #[cfg(any(test, feature = "test-support"))]
            test_now: Default::default(),
            #[cfg(any(test, feature = "test-support"))]
            step: Default::default(),
            tick_pending: Default::default(),
            held: Default::default(),
            generation: std::sync::atomic::AtomicU64::new(1),
            routes,
            store_file: cfg.store,
            bus: Mutex::default(),
            owner: Mutex::default(),
            views: Mutex::new(views),
            ack_pending,
            panicked: Mutex::default(),
            launching: Default::default(),
            launch_ended: tokio::sync::Notify::new(),
            forced_end: std::sync::OnceLock::new(),
            stopped: Default::default(),
            runner: Mutex::default(),
            #[cfg(test)]
            fail_rebuild: Default::default(),
            #[cfg(test)]
            panic_after_submit: Default::default(),
            #[cfg(test)]
            rebuild_cap: std::sync::atomic::AtomicUsize::new(owner::REBUILDS_PER_MINUTE),
        };
        let q = Arc::new(q);
        let held = q.clone();
        // the owner holds the queue itself (one strong handle, dropped when its thread ends): the queue ends only through
        // [`Queue::stop`], which joins the thread and so the job store's writer; no last handle drops on the owner thread
        // and leaves the writer's file leased. It reads the clock its maker reads (a test's virtual one: `spawn_thread`
        // carries it).
        #[cfg(test)]
        let counted = OwnerCount::new();
        let thread = saman::spawn_thread("runners-queue", move |b| {
            #[cfg(test)]
            let _counted = counted;
            owner::serve(b, held, inbox, out_tx, core)
        })
        .map_err(|e| {
            villa::Error::unavailable(format!("the queue's owner thread: {}", e.message()))
        })?;
        *saman::lock(&q.owner) = Some(thread);
        Ok((QueueOwner { queue: Some(q) }, rx))
    }

    /// The queue's state over STORE: its disk register collects its row writes, and the owner runs them on the store's
    /// connection at the end of each batch ([`Queue::write_disk_rows`]).
    fn core_over(store: jb::Store) -> Core {
        let mut st = Core::new(store);
        st.disk = super::disk::DiskRegister::new().queued();
        st
    }

    /// The disk register's decided rows go to `jobs.db` through the job store's one connection.
    pub(super) fn write_disk_rows(st: &mut Core) {
        // staged in the open batch: the turn's end sends it
        for op in st.disk.take_rows() {
            if let Err(e) = st.store.write_rows(op) {
                tracing::warn!("runners: the disk rows are not kept: {}", e.message());
            }
        }
    }

    /// Every job the job store holds, read from the file as it was last committed, with no ask: for the readers that hold
    /// a lock and cannot wait for the owner (a session's running jobs). The owner is not asked and holds no lock here.
    pub fn read_jobs(&self) -> Vec<QJob> {
        let slot = saman::lock(&self.views).clone();
        let views = saman::lock(&slot);
        views.mem.values().map(|e| (*e.job).clone()).collect()
    }

    /// The jobs as the last acknowledged batch left them: what a restart reads and decides from (the file's state).
    pub fn read_jobs_acked(&self) -> Vec<QJob> {
        let slot = saman::lock(&self.views).clone();
        let views = saman::lock(&slot);
        views.acked.values().map(|e| (*e.job).clone()).collect()
    }

    /// What the writer calls at each ack and at its failure: one `Acked` in the owner's mailbox, however many acks come
    /// before the owner takes it. A tell has no permit, so a full mailbox never drops it.
    fn ack_wake(
        mail: &saman::owner::Mailbox<Msg>,
        pending: &Arc<std::sync::atomic::AtomicBool>,
    ) -> Arc<dyn Fn() + Send + Sync> {
        let (mail, pending) = (mail.clone(), pending.clone());
        Arc::new(move || {
            if !pending.swap(true, std::sync::atomic::Ordering::SeqCst) {
                mail.tell(Msg::Acked);
            }
        })
    }

    /// The last [`RECENT_FRAMES`] frames the queue was given, oldest first, as lines (a `key` frame is named, never shown).
    /// Read from a ring of its own, so it answers while the owner thread is busy.
    pub fn recent_frames(&self) -> Vec<String> {
        self.watch.recent()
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
    fn tell_disk_notices(&self, st: &mut Core) {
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
                json!({"source": "hub", "level": "info", "key": id, "life": "condition",
                       "text": n.text, "clear": true})
            } else {
                json!({"source": "hub", "level": "warning", "key": id, "life": "condition", "text": text})
            };
            self.keys.tell_event("notice", data);
        }
    }

    /// `runners/keys`: PAIRS held from now on. Started attempts still waiting for one get it now; a keyed attempt
    /// whose log waited for its keys (a hub restart) is attached again from where the hub's copy ends. The names now
    /// held.
    pub(super) fn take_keys_in(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        pairs: impl IntoIterator<Item = (String, secrecy::SecretString)>,
        now: u64,
    ) -> Vec<String> {
        let held = self.keys.take(pairs);
        let waiting: Vec<(String, u32)> = st.keyed.keys().cloned().collect();
        for (job, attempt) in waiting {
            self.send_keys(st, &job, attempt, now);
        }
        // the keyed attempts on runners with no redactor yet: once every key of theirs is held, their logs are taken
        // in again
        let mut attach = vec![];
        for j in st.store.live_arcs() {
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
            let from = self.new_redactor(b, st, &r, true);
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
    fn new_redactor(&self, b: &saman::Blocking, st: &Core, r: &JobRef, from_copy: bool) -> u64 {
        let names = st.job(&r.job).map(|j| j.place.keys).unwrap_or_default();
        let values: Vec<secrecy::SecretString> =
            names.iter().filter_map(|n| self.keys.value(n)).collect();
        let late = st
            .attempts
            .current(&r.job)
            .is_some_and(|(n, _)| n != r.attempt);
        let consumed = if from_copy {
            eitri::fs::metadata(b, log_file(&self.exec_root, r, late)).map_or(0, |m| m.len())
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
    fn send_keys(&self, st: &mut Core, job: &str, attempt: u32, now: u64) {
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
        let to = keys::KeysTo {
            link: &link,
            runner: &runner,
            trust: rr.r.trust,
            allowed: &[],
        };
        let out = keys::send(to, &r, &want, &self.keys, now);
        if let Some(why) = out.refused {
            tracing::warn!("runners: {job}: {why}");
        }
        st.keyed
            .entry((job.to_string(), attempt))
            .or_default()
            .extend(out.sent);
    }

    /// Writes the queue's own rows (OP) to `jobs.db` through the job store's connection, in one transaction.
    fn persist(st: &mut Core, op: jb::RowOp) {
        if let Err(e) = st.store.write_rows(op) {
            tracing::warn!("runners: the queue's rows are not kept: {}", e.message());
        }
    }

    /// Waits until every write made so far is on the file: the disk register's rows go into the open batch, and the answer
    /// waits in the gate for the ack of the last batch sent (a write of an earlier turn, too, which this turn's own
    /// `touched` does not see).
    pub async fn flush(&self) {
        let acked = self
            .setup_ask(|_, _, st| {
                Queue::write_disk_rows(st);
                let (tx, rx) = tokio::sync::oneshot::channel::<()>();
                st.gate.push(Box::new(move |_, _, _| {
                    saman::delivered(tx.send(()), "queue flush");
                }));
                rx
            })
            .await;
        match acked {
            Ok(rx) => annall::done(
                rx.await
                    .map_err(|_| villa::Error::cancelled("the job store's writer ended")),
                "queue flush",
            ),
            Err(e) => annall::done(Err::<(), _>(e), "queue flush"),
        };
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
    pub(super) fn has_runner_in(&self, st: &mut Core, name: &str) -> bool {
        st.runners.contains_key(name)
    }

    /// Runner NAME's row.
    pub(super) fn runner_in(&self, st: &mut Core, name: &str) -> Option<RunnerRow> {
        let r = st.runners.get(name)?;
        use runstav::methods::runners::RunnerStatus as S;
        let state = match &r.state {
            _ if r.upgrade.is_some() => S::DrainingForUpgrade,
            RunnerState::Unproven { failed } => S::Unproven {
                failed: failed.clone(),
            },
            RunnerState::Ready => S::Ready,
            RunnerState::OldProtocol { theirs, ours } => S::OldProtocol {
                theirs: *theirs,
                ours: *ours,
            },
            RunnerState::Benched(why) => S::Benched {
                reason: why.clone(),
                strikes_at: r.strikes.last_two(),
            },
            RunnerState::NeedsLogin(cmd) => S::NeedsLogin {
                command: cmd.clone(),
            },
            RunnerState::NeedsKeys => S::NeedsKeys,
            RunnerState::AwaitingConfirm => S::AwaitingConfirm,
            RunnerState::Unanswered { since, why } => S::Unanswered {
                since: *since,
                why: why.clone(),
            },
            RunnerState::Unreachable { .. } => S::Unreachable,
            RunnerState::Sleeping { .. } => S::Sleeping,
            RunnerState::Draining => S::Draining,
            RunnerState::Preempting => S::Preempting,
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
    pub(super) fn set_unproven_in(&self, st: &mut Core, name: &str) {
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

    /// Runner NAME is gone: its health row goes with it.
    pub(super) fn forget_health_in(&self, st: &mut Core, name: &str) {
        if let Err(e) = st.store.set_health(name, None) {
            tracing::warn!("runners: {name}: its health in runtime.db: {}", e.message());
        }
    }

    /// `runner upgrade`'s drain of runner NAME: no job is offered there from now, and the answer comes once its jobs
    /// have ended, or with the attempts still running once [`forseti::drain::DRAIN_ABANDON_S`] has passed (the drain
    /// then ends: it takes jobs again). Dropping the answer's receiver (the upgrade stopped) ends the drain too. A
    /// runner the queue doesn't know is drained at once. [`Queue::upgrade_done`] ends a drain that succeeded.
    pub(super) fn upgrade_drain_in(
        &self,
        st: &mut Core,
        name: &str,
    ) -> tokio::sync::oneshot::Receiver<Result<(), Vec<String>>> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        match st.runners.get_mut(name) {
            Some(r) => {
                r.upgrade = Some(UpgradeDrain {
                    since: None,
                    told: Some(tx),
                })
            }
            None => {
                annall::done(tx.send(Ok(())).map_err(|_| "gone"), "upgrade");
            }
        }
        st.ask_place();
        rx
    }

    /// Runner NAME's upgrade is over (its bundle swapped, or the swap failed): its drain ends.
    pub(super) fn upgrade_done_in(&self, st: &mut Core, name: &str) {
        if let Some(r) = st.runners.get_mut(name) {
            r.upgrade = None;
        }
    }

    /// Runner NAME's health check is due at the next tick.
    pub(super) fn check_now_in(&self, st: &mut Core, name: &str) {
        if let Some(r) = st.runners.get_mut(name) {
            r.next_check = 1;
        }
    }

    /// Whether runner NAME has no link and wants one: it is out of reach, or benched with its link gone (a benched
    /// runner returns by a health check, which needs a link). One that waits on a login or on its user does not.
    pub(super) fn needs_redial_in(&self, st: &mut Core, name: &str) -> bool {
        st.runners.get(name).is_some_and(|r| {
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
    pub(super) fn runners_in(&self, st: &mut Core) -> usize {
        st.runners.len()
    }

    /// How many runners other than this machine's own are known: the machines a job's inputs may need freezing for.
    pub(super) fn remote_runners_in(&self, st: &mut Core) -> usize {
        st.runners.keys().filter(|n| *n != LOCAL).count()
    }

    /// This machine's job slots, `(all, free)`: what it takes at once ([`LocalRunner::slots`], never fewer than run
    /// here now) and how many of them no queued job here holds.
    pub(super) fn local_slots_in(&self, b: &saman::Blocking, st: &mut Core) -> (usize, usize) {
        let running = st.local_running_now().len();
        let all = self.local.slots(b).max(running);
        (all, all - running)
    }

    /// This hub's id: what its `hello` says, and what the in-process runner's `serve` is configured with (a `serve`
    /// answers only the hub it is of).
    pub fn hub_id(&self) -> &str {
        &self.hub_id
    }

    /// The room job ID holds here until the slot is dropped (a launch that failed) or passes to its process
    /// ([`Slot::to_process`], then released at the process's exit).
    pub fn slot(self: &Arc<Self>, id: &str) -> Slot {
        self.launching
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Slot {
            q: self.clone(),
            id: id.into(),
            armed: true,
            counted: true,
            generation: self.generation.load(std::sync::atomic::Ordering::SeqCst),
        }
    }

    /// The connections that follow a job's log.
    pub fn feed(&self) -> &crate::exec::feed::LogFeed {
        &self.feed
    }

    /// The connections that follow running jobs' test progress.
    pub fn tests_feed(&self) -> &TestsFeed {
        &self.tests_feed
    }

    /// How many launches are in flight now: a slot made ([`Queue::slot`]) and not yet passed to its process or dropped.
    pub fn launching(&self) -> usize {
        self.launching.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Returns when no launch is in flight: the restart story after a rebuild reads the units that live only then, so
    /// a process a launch is starting is not missed.
    pub async fn launches_settled(&self) {
        loop {
            let ended = self.launch_ended.notified();
            tokio::pin!(ended);
            // registered before the look, so a launch that ends in between is not missed
            ended.as_mut().enable();
            if self.launching() == 0 {
                return;
            }
            ended.await;
        }
    }

    /// A launch is over: its slot passed to a process, was disarmed or was dropped.
    fn launch_over(&self) {
        self.launching
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        self.launch_ended.notify_waiters();
    }

    /// A runner the queue may place on, over SESSION: it says `hello` now and is ready at its `hello-ok`.
    pub(super) fn add_runner_in(&self, st: &mut Core, r: RemoteRunner, session: Session) {
        session.set_gate(st.gate.clone());
        session.send(Frame::Hello {
            version: PROTO_VERSION,
            hub_id: self.hub_id.clone(),
        });
        let name = r.name.clone();
        st.runners.insert(
            name,
            Remote {
                r,
                session,
                state: RunnerState::Unreachable { since: 0 },
                strikes: Strikes::default(),
                next_check: 0,
                check: None,
                skew: None,
                slow: None,
                slow_told: None,
                watch: None,
                heard_at: None,
                linger: true,
                ready: None,
                synced: vec![],
                features: vec![],
                probed: false,
                net: vec![],
                enabled: BTreeSet::new(),
                upgrade: None,
                gap_until: 0,
                probe_held: BTreeMap::new(),
                pressure_held: BTreeMap::new(),
                busy_held: BTreeMap::new(),
                busy_cpu: 0.0,
                room: None,
                never_held: BTreeMap::new(),
                hello_link: 0,
            },
        );
    }

    /// Runner NAME's features as its probe offered them (the registry's record at a link; each health check's probe
    /// after).
    pub(super) fn set_features_in(&self, st: &mut Core, name: &str, features: Vec<String>) {
        if let Some(r) = st.runners.get_mut(name) {
            r.features = features;
            r.probed = true;
        }
    }

    /// VALUE added to (ON) or removed from PROJECT's CLASS allow-list, kept in the job store (`runner_allow`); the list
    /// after.
    pub(super) fn set_allow_in(
        &self,
        st: &mut Core,
        project: &ProjectId,
        class: &str,
        value: &str,
        on: bool,
    ) -> villa::Result<Vec<String>> {
        let list = st.allow.set(project, class, value, on)?;
        st.store.put_allow(project.as_str(), class, &list)?;
        Ok(list)
    }

    /// PROJECT's CLASS allow-list.
    pub(super) fn allow_list_in(
        &self,
        st: &mut Core,
        project: &ProjectId,
        class: &str,
    ) -> Vec<String> {
        st.allow.list(project, class)
    }

    /// FEATURE switched ON or off on this machine for PROJECT's jobs, kept in the job store (`local_feature`); the set
    /// after.
    pub(super) fn set_local_feature_in(
        &self,
        st: &mut Core,
        project: &ProjectId,
        feature: Feature,
        on: bool,
    ) -> BTreeSet<(Feature, ProjectId)> {
        let entry = (feature, project.clone());
        if on {
            st.local_enabled.insert(entry);
        } else {
            st.local_enabled.remove(&entry);
        }
        let names: Vec<String> = st
            .local_enabled
            .iter()
            .filter(|(_, p)| p == project)
            .map(|(f, _)| f.name().to_string())
            .collect();
        if let Err(e) = st.store.put_local_features(project.as_str(), &names) {
            tracing::warn!(
                "runners: the local features of {}: {}",
                project.as_str(),
                e.message()
            );
        }
        st.local_enabled.clone()
    }

    /// This machine's opt-in features, per project.
    pub(super) fn local_features_in(&self, st: &mut Core) -> BTreeSet<(Feature, ProjectId)> {
        st.local_enabled.clone()
    }

    /// Whether this machine has FEATURE switched on for PROJECT's jobs.
    pub(super) fn local_feature_in(
        &self,
        st: &mut Core,
        project: &ProjectId,
        feature: Feature,
    ) -> bool {
        st.local_enabled.contains(&(feature, project.clone()))
    }

    /// Job ID's spec as the queue holds it (an artifact job's, which no start request carries).
    pub(super) fn spec_in(&self, st: &mut Core, id: &str) -> Option<JobSpec> {
        st.job(id).map(|j| j.spec)
    }

    /// Runner NAME's opt-in features per project, as the registry's record has them.
    pub(super) fn set_enabled_in(
        &self,
        st: &mut Core,
        name: &str,
        enabled: BTreeSet<(Feature, ProjectId)>,
    ) {
        if let Some(r) = st.runners.get_mut(name) {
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
                // the card's command: what the user runs to put it right
                let command = match &e {
                    LinkError::HostKeyChanged(_) => Some(Login::HostKeyChanged.command(&cfg.host)),
                    LinkError::NeedsLogin(l) => Some(l.command(&cfg.host)),
                    // nothing pins a new key by itself: the user checks the fingerprint, then adds the runner again
                    LinkError::PinChanged { old, new } => Some(format!(
                        "the host key is not the pinned one ({}; it presents {}): check it, then `drgnx runner remove {name} --yes` and `drgnx runner add {host} --trust {trust} --pin {pin}`",
                        old.join(", "),
                        new.as_deref().unwrap_or("another key"),
                        name = cfg.name,
                        host = cfg.host,
                        trust = match remote.trust {
                            RunnerTrust::Mine => "mine",
                            RunnerTrust::MyCloud => "my-cloud",
                            RunnerTrust::Shared => "shared",
                        },
                        pin = new.as_deref().unwrap_or("SHA256:<fingerprint>"),
                    )),
                    LinkError::JumpHostKey { host, .. } => Some(format!("ssh {host} true")),
                    _ => None,
                };
                if let Some(command) = command {
                    let name = cfg.name.clone();
                    let told = self
                        .ask_owner(move |_, _, st| {
                            if let Some(r) = st.runners.get_mut(&name) {
                                r.state = RunnerState::NeedsLogin(command);
                            }
                        })
                        .await;
                    if let Err(e) = told {
                        tracing::warn!(
                            "runners: {}: its login is not noted: {}",
                            cfg.name,
                            e.message()
                        );
                    }
                }
                return Err(e);
            }
        };
        let session = Session::start(&cfg.name, channels, self.route(), self.link_events());
        let name = cfg.name.clone();
        // one message: a runner the queue knows takes the new session, else the first link adds it
        let linked = self
            .ask_owner(move |b, q, st| {
                if !q.set_session_in(b, st, &name, session.clone()) {
                    q.add_runner_in(st, remote, session);
                }
            })
            .await;
        if let Err(e) = linked {
            tracing::warn!(
                "runners: {}: its link is not given to the queue: {}",
                cfg.name,
                e.message()
            );
        }
        Ok(())
    }

    /// The user's `runners/unbench`: NAME back in rotation, with no strikes.
    pub(super) fn unbench_in(&self, st: &mut Core, name: &str) {
        let health = st.store.health(name);
        let unknown_checks = st.settings_of(name, None).unknown_checks;
        if let Some(r) = st.runners.get_mut(name) {
            r.strikes.clear();
            // an unproven bundle stays out until its check passes: the bench was the only thing the user lifts
            if matches!(r.state, RunnerState::Benched(_)) {
                r.state = linked_state(&r.strikes, &health, unknown_checks);
            }
        }
    }

    /// Runner NAME's session now (to end it before a new link is made).
    pub(super) fn session_in(&self, st: &mut Core, name: &str) -> Option<Session> {
        st.runners.get(name).map(|r| r.session.clone())
    }

    /// Every runner's session now.
    pub(super) fn sessions_in(&self, st: &mut Core) -> Vec<Session> {
        st.runners.values().map(|r| r.session.clone()).collect()
    }

    /// Runner NAME on a new SESSION (a reconnect, or a changed profile): it says `hello` now and is ready at its
    /// `hello-ok`; its strikes stay. False when no runner of that name is known.
    ///
    /// The old session ends without a `Lost` (closing it stops its reader), so a health check that ran on it is dropped
    /// here, as `link_lost` drops one, never judged: a fresh check is due at once on the new link.
    pub(super) fn set_session_in(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        name: &str,
        session: Session,
    ) -> bool {
        let gate = st.gate.clone();
        let Some(r) = st.runners.get_mut(name) else {
            return false;
        };
        session.set_gate(gate);
        session.send(Frame::Hello {
            version: PROTO_VERSION,
            hub_id: self.hub_id.clone(),
        });
        r.session = session;
        r.state = RunnerState::Unreachable { since: 0 };
        let canary = r.check.take().and_then(|c| {
            r.next_check = 1;
            tracing::info!(
                "runners: {name}: a new link replaced the one of the health check; it runs again"
            );
            c.canary
        });
        if let Some(job) = canary {
            self.dropped_canary(b, st, &job, crate::clock::wall_secs() as u64);
        }
        true
    }

    /// Runner NAME's trust and accept as its registry record now says.
    pub(super) fn set_runner_in(
        &self,
        st: &mut Core,
        name: &str,
        trust: RunnerTrust,
        accept: Accept,
    ) -> bool {
        match st.runners.get_mut(name) {
            Some(r) => {
                r.r.trust = trust;
                r.r.accept = accept;
                true
            }
            None => false,
        }
    }

    /// How many jobs are offered to, or running on, runner NAME.
    pub(super) fn runner_jobs_in(&self, st: &mut Core, name: &str) -> u32 {
        st.on_runner(name) as u32
    }

    /// The memory runner NAME had available at its last ready, MiB: what the runner list counts its room for jobs from.
    pub(super) fn available_mib_in(&self, st: &mut Core, name: &str) -> Option<u64> {
        Some(st.runners.get(name)?.ready.as_ref()?.available_mib)
    }

    /// What runner NAME's ladder read at its last ready: what our jobs use there and what the rest of the machine uses
    /// (MiB), and the jobs the store holds frozen there (the job store's `Frozen` phase, the one truth).
    pub(super) fn load_in(&self, st: &mut Core, name: &str) -> Option<(u64, u64, Vec<String>)> {
        let r = st.runners.get(name)?.ready.as_ref()?;
        let (ours, others) = (r.ours_mib, r.others_mib);
        let frozen = st
            .store
            .live_arcs()
            .into_iter()
            .filter(
                |j| matches!(&j.phase, Phase::Frozen { site: Site::Runner(r), .. } if r == name),
            )
            .map(|j| j.id.clone())
            .collect();
        Some((ours, others, frozen))
    }

    /// Runner NAME forgotten (its session ends). Refused, with the reason, while a job is on it.
    pub(super) fn remove_runner_in(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        name: &str,
    ) -> villa::Result<()> {
        let busy = st.on_runner(name);
        if busy > 0 {
            return Err(villa::Error::invalid(format!(
                "{busy} job(s) are on {name}: stop them or wait for them to end"
            )));
        }
        st.runners.remove(name);
        // its copies are gone with it; a copy from or to it ends
        let now = crate::clock::wall_secs() as u64;
        self.copies_removed(b, st, name, now);
        self.relays_lost(b, st, name, now);
        Ok(())
    }

    /// Drops job ID's rows (`rq_rows`): it ended, and its result holds them.
    fn drop_rows(&self, st: &mut Core, id: &str) {
        st.rows.remove(id);
        let id = id.to_string();
        Self::persist(
            st,
            Box::new(move |c| {
                c.execute("delete from rq_rows where job = ?1", [&id])?;
                Ok(())
            }),
        );
    }

    /// Writes JOB's attempts through to the job store as the attempt protocol has them now (a restart reads them back).
    fn put_attempts(st: &mut Core, job: &str) {
        let rows = st.attempts.of(job);
        if let Err(e) = st.store.put_attempts(job, &rows) {
            tracing::warn!("runners: job {job}: its attempts not kept: {}", e.message());
        }
    }

    /// Attempt R on RUNNER gave ROW the result VERDICT: kept with its job's rows, and in `rq_rows`.
    fn record_row(&self, st: &mut Core, r: &JobRef, row: &str, verdict: &str, runner: &str) {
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
        Self::persist(
            st,
            Box::new(move |c| {
                c.execute(
                "insert or replace into rq_rows(job, attempt, row, verdict, machine) values (?1, ?2, ?3, ?4, ?5)",
                (job, attempt, row, verdict, machine),
            )?;
                Ok(())
            }),
        );
    }

    /// The rows the hub's copy of attempt N's LOG shows (up to its last whole line, read on the queue's file thread), read
    /// with PARSER and recorded as that attempt's: a runner sends its `row` frames at an attempt's end, and a lost attempt
    /// sends none.
    fn rows_from_log(&self, st: &mut Core, job: &str, n: u32, parser: &str, log: &[u8]) {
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
        for row in parse::parse(&parser, log).rows {
            let verdict = serde_json::to_value(parse::RowVerdict::of(&row))
                .ok()
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_default();
            self.record_row(st, &r, &row.name, &verdict, &runner);
        }
    }

    /// RESULT, a runner's verdict for a job of SPEC on MACHINE at NOW, as the history placement learns from
    /// (`rq_history`).
    fn record_run(&self, st: &mut Core, spec: &JobSpec, machine: &str, result: &Value, now: u64) {
        let Some(row) = hist_row(spec, machine, result, now) else {
            return;
        };
        let verdict = serde_json::to_string(&row.verdict).unwrap_or_default();
        let (key, machine, at) = (row.key.clone(), row.machine.clone(), row.at as f64);
        let r = row.clone();
        let (units, predicted) = (
            serde_json::to_string(&r.sz.units).unwrap_or_else(|_| "[]".into()),
            r.sz.predicted.map(|p| match p {
                forseti::Predicted::Cold => "cold",
                forseti::Predicted::Warm => "warm",
            }),
        );
        // the row and the prune of its key on its machine are one write: the table keeps what the list keeps
        let settings = st.settings_of(&machine, None);
        let dropped = st.learn(row, &settings);
        Self::persist(
            st,
            Box::new(move |c| {
                c.execute(
                "insert into rq_history(key, machine, warm, wall, cpu, peak_mib, verdict, at, io_mib) \
                 values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                (
                    &key,
                    &machine,
                    r.warm,
                    r.wall_s,
                    r.cpu_s,
                    r.mem_peak_mib as i64,
                    verdict,
                    at,
                    r.io_mib as i64,
                ),
            )?;
                // the sizing columns of the row just inserted
                c.execute(
                "update rq_history set censored_mem = ?1, cap_mib = ?2, reserve_mib = ?3, cores = ?4, jobs = ?5, \
                 reuse = ?6, predicted = ?7, warm_figure_mib = ?8, censored_cpu = ?9, units = ?10, mem_basis = ?11, \
                 peak_par = ?12 where rowid = last_insert_rowid()",
                (
                    r.sz.censored_mem,
                    r.grant.mem_cap_mib as i64,
                    r.grant.reserve_mib as i64,
                    i64::from(r.grant.cores),
                    i64::from(r.sz.jobs),
                    r.sz.reuse.word(),
                    predicted,
                    r.sz.warm_figure_mib as i64,
                    r.sz.censored_cpu,
                    units,
                    i64::from(r.sz.mem_basis),
                    i64::from(r.sz.peak_par),
                ),
            )?;
                for gone in dropped {
                    c.execute(
                        "delete from rq_history where rowid = (select rowid from rq_history \
                     where key = ?1 and machine = ?2 and at = ?3 order by rowid limit 1)",
                        (&key, &machine, gone as f64),
                    )?;
                }
                Ok(())
            }),
        );
    }

    /// The rows and the history the database kept (a hub restart): each job's rows come back, and placement learns
    /// again from the runs, in the order it first did.
    pub(super) fn restore_kept_in(&self, st: &mut Core, k: Kept) {
        for r in k.rows {
            st.rows
                .entry(r.job)
                .or_default()
                .record(r.attempt, &r.row, &r.verdict, &r.machine);
        }
        for h in k.history {
            let settings = st.settings_of(&h.machine, None);
            st.learn(h, &settings);
        }
        for (sid, machine) in k.prefs {
            st.prefs.insert(sid, Machine::parse(Some(&machine)));
        }
        // the graph of the last run's end is the baseline: what the hub starts with is then a change from it
        st.graph = k.graph;
    }

    /// The unit list the latest job of stage ID listed at the tree TREE_KEY: the units with their dependencies. None: none
    /// listed at this tree, so no key can be made (the passes are the job store's, [`jb::Store::unit_list_later`]; the
    /// writer reads them, the owner reads no file).
    pub(super) fn unit_list_in(
        &self,
        st: &mut Core,
        id: &forseti::stage::StageId,
        tree_key: &str,
    ) -> jb::Later<Option<Vec<forseti::passkey::UnitDef>>> {
        st.store.unit_list_later(&id.digest(), tree_key)
    }

    /// The units of stage ID at TREE_KEY (its files FILES) that `jobs green` finds no pass for within MAX_AGE of NOW
    /// ([`jb::Store::green_later`]); none: the stage's units were never listed at this tree.
    pub(super) fn green_missing_in(
        &self,
        st: &mut Core,
        id: &forseti::stage::StageId,
        tree_key: &str,
        files: &[(String, String)],
        now: u64,
        max_age: Option<u64>,
    ) -> jb::Later<Option<Vec<String>>> {
        st.store.green_later(id, tree_key, files, now, max_age)
    }

    /// The job and time of the pass that answers stage ID at TREE_KEY whole ([`jb::Store::reuse_later`]).
    pub(super) fn reuse_in(
        &self,
        st: &mut Core,
        id: &forseti::stage::StageId,
        tree_key: &str,
        files: &[(String, String)],
    ) -> jb::Later<Option<(String, u64)>> {
        st.store.reuse_later(id, tree_key, files)
    }

    /// The pass that answers a check's job in place of a run: [`Queue::reuse`], unless the check asks for a fresh run
    /// (FRESH) or the job is a timing job (TIMING), which a pass never answers. Whose pass it is lies in the stage's
    /// identity (its role): a gate's stage is answered by a gate's passes and an author's by an author's.
    pub(super) fn reusable_in(
        &self,
        st: &mut Core,
        id: &forseti::stage::StageId,
        tree_key: &str,
        files: &[(String, String)],
        fresh: bool,
        timing: bool,
    ) -> jb::Later<Option<(String, u64)>> {
        if fresh || timing {
            let (tx, rx) = tokio::sync::oneshot::channel();
            saman::delivered(tx.send(None), "a pass that is not asked");
            return rx;
        }
        self.reuse_in(st, id, tree_key, files)
    }

    /// The architecture a stage is planned for: what its entry names (`arch = "…"`), else the one placement would take:
    /// a `host` stage's is this machine's, any other's is its first runner's (the runners are the fleet; none: this
    /// machine, which is then the only one to run it). The plan makes it the stage's identity and the job's placement
    /// constraint, so a pass is of the machine kind that ran it and the hub's own arch decides nothing for a runner's job.
    /// The architecture the fleet's first runner has: the one placement takes for a stage that names none.
    pub(super) fn fleet_arch_in(&self, st: &mut Core) -> String {
        st.runners
            .values()
            .map(|r| r.r.arch.clone())
            .find(|a| !a.is_empty())
            .unwrap_or_else(|| LOCAL_ARCH.to_string())
    }

    /// [`Self::target_arch_on_owner`] with the fleet's architecture FLEET read before (a plan reads it once, then asks
    /// for every stage with no wait).
    pub fn target_arch_with(declared: Option<&str>, host: bool, fleet: &str) -> String {
        if let Some(a) = declared.filter(|a| !a.is_empty()) {
            return a.to_string();
        }
        if host {
            return LOCAL_ARCH.to_string();
        }
        fleet.to_string()
    }

    /// The machines that are the user's own: this one, and the runners of trust `mine`.
    fn mine_names(st: &Core) -> Vec<String> {
        st.runners
            .iter()
            .filter(|(_, r)| r.r.trust == RunnerTrust::Mine)
            .map(|(n, _)| n.clone())
            .collect()
    }

    /// `jobs records prune`: the passes go with their jobs, so this drops the jobs ended for [`PASSES_KEPT_S`] (14
    /// days); how many went.
    pub(super) fn prune_records_in(&self, st: &mut Core, now: u64) -> usize {
        st.store
            .prune(now.saturating_sub(PASSES_KEPT_S))
            .unwrap_or_default()
    }

    /// Count what each job here uses from now on, as READ says (design §0.3 R2, C1): the hub gives its jobs' slices.
    pub fn read_local_use(&self, read: LocalUse) {
        *saman::lock(&self.local_use) = Some(Arc::from(read));
    }

    /// The machine a session is moved to is kept with the session's row by KEEP (the sessions' store is not the
    /// queue's: the hub gives the writer of it).
    pub fn keep_machines_with(&self, keep: MachineSink) {
        *saman::lock(&self.keep_machine) = Some(keep);
    }

    /// `jobs.wait-limit` from now on, as READ says at each transition (never kept: a change applies at once).
    pub fn read_wait_limit(&self, read: WaitLimit) {
        self.setup_tell(move |_, _, st| st.wait_limit = Some(read));
    }

    /// `jobs.quiet-minutes` from now on, as READ says at each read of a quiet mark (never kept).
    pub fn read_quiet_minutes(&self, read: QuietRead) {
        self.setup_tell(move |_, _, st| st.quiet_minutes = Some(read));
    }

    /// The job store's bounds from now on, as READ says at each run of the retention (never kept: a change applies at
    /// once).
    pub fn read_retention(&self, read: RetentionRead) {
        self.setup_tell(move |_, _, st| st.retention = Some(read));
    }

    /// `jobs.sizing` from now on, as READ says at each sizing (never kept: a change applies at once).
    pub fn read_sizing(&self, read: SizingRead) {
        self.local.read_sizing(read.clone());
        self.setup_tell(move |_, _, st| st.sizing = Some(read));
    }

    /// Each job the store holds here counts what its slice uses now (this tick's reading, keyed by the store's jobs
    /// here, replacing the last): a job whose slice can't be read counts its whole reservation, and the queue says so
    /// once for it.
    fn count_local_use(&self, b: &saman::Blocking, st: &mut Core) {
        // the reader is taken out of the lock: it reads files, and nothing else waits for it
        let read = saman::lock(&self.local_use).clone();
        let Some(read) = read else { return };
        let here = st.local_running(&HashMap::new());
        let mut measured = BTreeMap::new();
        for rj in &here {
            let id = &rj.id.0;
            let mib = match read(b, id) {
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

    /// Whether a user may submit a job of SPEC's kind: [`forseti::Kind::Canary`] is the hub's own kind, made only by the
    /// health check (which never submits), so a submitted one is refused with [`CANARY_IS_THE_HUBS`].
    pub(super) fn check_kind(spec: &JobSpec) -> villa::Result<()> {
        if spec.kind == forseti::Kind::Canary {
            return Err(villa::Error::invalid(CANARY_IS_THE_HUBS));
        }
        Ok(())
    }

    /// Whether a job of SPEC (its name the job's id) may need what it names: each a job the queue holds or saw end,
    /// and none that waits on it (a cycle, named in order from the new job). The error is in the user's words.
    pub(super) fn check_needs_in(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        spec: &JobSpec,
    ) -> villa::Result<()> {
        if spec.needs.is_empty() {
            return Ok(());
        }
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
        jobs.push(Self::forseti_job(&new_job(b, &new, 0)));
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

    /// A job enters the queue at NOW, and a pass with a placement is asked for. With frozen inputs, its trust is theirs (design
    /// §6.6: from what the public origin has, and the keys it names), whatever the spec said, and they are kept in
    /// `rq_input`. Only the test door (`hand`) and the tests call it.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn submit_in(&self, b: &saman::Blocking, st: &mut Core, s: Submit, now: u64) {
        self.enter_in(b, st, s, now);
        st.ask_place();
    }

    /// [`submit`](Self::submit) without waking the tick: a caller that ticks at once itself (`exec`'s start, so a job
    /// admitted at once is its own to launch, never the background tick's) wakes it after that tick.
    /// Whether the job entered the store (a refusal is logged, and the job is not there).
    pub(super) fn enter_in(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        mut s: Submit,
        now: u64,
    ) -> bool {
        // the session's preference, the user's move: its job goes there when it names no machine and may go there
        if s.place.machine == Machine::Auto
            && let Some(to) = s
                .session
                .as_ref()
                .and_then(|sid| st.prefs.get(sid).cloned())
        {
            let probe = new_job(b, &s, now);
            if self.refusal_on(st, &probe, &to).is_none() {
                s.place.machine = to;
                s.place.by_user = true;
            }
        }
        if let Some(f) = &s.inputs {
            s.spec.trust = f.trust(&s.place.keys);
            // the tree's size class keys the job's history (design §5.3 item 5)
            s.spec.derived.tree_bucket = Some(forseti::tree_bucket(f.tree_bytes));
        }
        // each artifact the job uses has its row from now on; placement makes it present where the job goes (artifact
        // placement spec §5.3), so nothing is built at entry
        let j = new_job(b, &s, now);
        Self::ensure_rows(st, &j, now);
        let ctx = st.ctx_local(now);
        let fx = st.store.enter(j, s.inputs.as_ref(), &ctx);
        let mut out = vec![];
        let entered = match fx {
            Ok(fx) => {
                // its inputs are in the store with it: kept by their key from now on
                if let Some(f) = &s.inputs {
                    st.keep_inputs(f);
                }
                self.carry(b, st, fx, None, now, &mut out);
                true
            }
            Err(e) => {
                tracing::warn!("runners: job {}: {}", s.id, e.message());
                false
            }
        };
        st.outbox.extend(out);
        // what the queued job will need is kept on every runner from now on
        Self::send_pins_all(st);
        entered
    }
}

/// A job's room on this machine: dropping it gives the room back ([`Queue::release`]), until it passes to the job's
/// process ([`Slot::to_process`]).
pub struct Slot {
    q: Arc<Queue>,
    id: String,
    armed: bool,
    /// The slot counts as a launch in flight ([`Queue::launching`]) until its process runs or it is dropped.
    counted: bool,
    /// The queue's generation when the slot was made: the state's release after a rebuild is ignored.
    generation: u64,
}

impl Slot {
    /// The slot gives nothing back when dropped: its start goes to the job layer, which makes its own slot.
    fn disarm(mut self) {
        self.armed = false;
        self.end_launch();
    }

    /// The launch this slot stands for is over (once).
    fn end_launch(&mut self) {
        if std::mem::take(&mut self.counted) {
            self.q.launch_over();
        }
    }

    /// The job's process runs: its room is the store's until that process exits, which the job layer tells
    /// ([`Queue::release`] then). A hub that stops meanwhile (its tasks dropped) leaves the job running in the store,
    /// for the next hub's restart to adopt or end.
    pub fn to_process(mut self) {
        self.armed = false;
        self.end_launch();
        // the launch is carried out: its start is acknowledged in the store's outbox, by the owner (no permit: this runs
        // in a launch task, and in a `Drop`)
        let id = self.id.clone();
        self.q
            .tell_owner(move |b, q, st| q.started_in(b, st, &id, &jb::Site::Local));
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        if self.armed {
            if self.generation == self.q.generation.load(std::sync::atomic::Ordering::SeqCst) {
                let id = self.id.clone();
                self.q.tell_owner(move |b, q, st| q.release_in(b, st, &id));
            } else {
                // the state it belonged to is gone and the restart story took the job as it found it: only what is
                // not the state's goes, the reservation this machine's runner holds for the job
                // (the owner thread frees it: a drop never blocks)
                let id = self.id.clone();
                self.q.tell_owner(move |b, q, _| q.local.release(b, &id));
            }
        }
        self.end_launch();
    }
}

/// How many owner threads run now in this process: counted by their own closures, so it is exact once `join` returned
/// (the kernel lists a thread's task for a while after its end; a count over `/proc` is not exact).
#[cfg(test)]
static OWNER_THREADS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Held by an owner thread's closure from before its spawn to its end.
#[cfg(test)]
struct OwnerCount;

#[cfg(test)]
impl OwnerCount {
    fn new() -> OwnerCount {
        OWNER_THREADS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        OwnerCount
    }
}

#[cfg(test)]
impl Drop for OwnerCount {
    fn drop(&mut self) {
        OWNER_THREADS.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests;
