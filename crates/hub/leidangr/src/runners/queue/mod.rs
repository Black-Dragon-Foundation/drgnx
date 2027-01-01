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
use super::fitness::{self, FitEffect, FitEvent, LinkFacts};
use super::health::{self, Facts, Health, Judged};
use super::job::publish::Request;
use super::job::{self as jb, Class, End, Held, How, Job as QJob, Phase, Refusal, Site, Why};
use super::keys::{self, Keys};
use super::link::{LinkEvent, Route, Session};
use super::local::{Admission, LocalRunner};
use super::redact::{self, Redactor};
use super::returned;
use super::sync::{self, Frozen, SyncPlan};
// the sibling modules the split-off files name as `super::…`
use super::{check, checks, disk, graph, telemetry, unitcache, waits};
use crate::exec::Starter;
use forseti::{
    Accept, Candidate, Drr, Expect, Expected, Grant, HistRow, Job, JobId, JobSpec, JobState,
    JobTrust, Kind, Lane, Learned, Os, Pick, PlaceCtx, Priority, ProjectId, Range, RunnerState,
    RunnerTrust, RunningJob, WaitReason, Warmth, Weight,
};
use hofr::{Frame, JobRef, ManifestEntry, Nonce, PROTO_VERSION, Sha256};
use jord::linux::podman::Feature;
use place::{jobs_of, waits};
use runstav::methods::runners::{TestRow, TestVerdict};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::sync::mpsc;

mod allowed;
pub(crate) mod asks;
mod core;
mod disk_limit;
mod disk_runs;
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
mod keyed;
mod kinds;
mod live;
mod log_aside;
mod owner;
mod pins;
mod place;
mod refusals;
mod results;
mod rooms;
mod routes;
mod row_reads;
mod slot;
mod stored;
mod tests_feed;
mod units;
mod views;
mod wake;
mod watch;
mod words;

pub use self::core::{Alive, Submitted};
use self::core::{Core, Msg};
use self::refusals::{class_of, refusal, requeue_of, state_refusal, wait_name};
use self::routes::{QRoute, Routes};
use self::stored::StoredRun;
use allowed::not_allowed;
pub use allowed::{host_value, net_value};
pub use disk_runs::DiskRuns;
pub use handle::QueueOwner;
#[cfg(any(test, feature = "test-support"))]
pub use handle::TestQueue;
pub use inputs::build_id as artifact_build_id;
pub use live::{Activity, LiveRow, quiet_since};
pub use owner::{FORCED_EXIT, Out};
pub use results::Built;
pub use slot::Slot;
#[cfg(test)]
use slot::{OWNER_THREADS, OwnerCount};
pub use tests_feed::{Sink as TestsSink, TestsFeed};
pub use watch::RECENT_FRAMES;
pub(super) use words::inputs_text;
pub(super) use words::turned_down_words;
pub use words::wait_text;
use words::{frame_control, frame_terms, unreach_class};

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

    /// Whether this mode sends jobs away that OTHER keeps here.
    fn wider_than(self, other: SendMode) -> bool {
        let rank = |m| match m {
            SendMode::None => 0,
            SendMode::Heavy => 1,
            SendMode::All => 2,
        };
        rank(self) > rank(other)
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
    /// did. While it is set, placement passes the soft holds of this job (a pressure and the battery; not the room that a
    /// machine keeps for another job) and the machine's admission is told so.
    pub forced_by: Option<String>,
    /// Each `jobs move --restart` of this job: who, when, and the attempt it ended.
    pub restarts: Vec<RestartNote>,
    pub heavy: bool,
    /// The keys it needs, by name.
    pub keys: Vec<String>,
    pub local_only: bool,
    pub background: bool,
    pub writes: Vec<String>,
    /// The priority the start asked for (the user's connections only, or a check's stage), kept as it was asked: the
    /// job's live priority is its `own`, which `jobs priority` and a bump change; nothing writes this field again.
    pub asked_priority: Option<u8>,
    pub send: SendMode,
    /// The starter's `machines` matrix cell allows sending it away.
    pub machines_cell: bool,
    /// The cell was not asked, because the send mode at the start kept the job here: a wider mode set later does not
    /// send it away ([`Queue::send_modes_in`]).
    pub cell_unasked: bool,
    /// The image a runner runs a command job in (`runners.image`), or a container job's own.
    pub image: Option<String>,
    /// The reference (`NAME@sha256:…`) of each digest toolchain of a stage and its artifacts' builds, by its digest: the
    /// job's spec keeps the digest only ([`Placement::image_of`]).
    pub images: BTreeMap<String, String>,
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
    /// The jobs it needs (`exec/start`'s `needs`): it starts once each passed, and ends as infra if one did not, or as not
    /// run if that one's tree does not compile.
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
    pub sizing: Option<crate::runners::sizing_table::ProjectSizing>,
    /// The worktree and the tag of the check a stage's job belongs to (`jobs check WORKTREE tag=TAG`): what `jobs --once`
    /// shows next to the job. None: the job is no stage of a check.
    #[serde(default)]
    pub worktree: Option<String>,
    #[serde(default)]
    pub tag: Option<String>,
    /// The runner the next attempt tries first (a frozen job's move): no pin, no word of the user's.
    #[serde(default)]
    pub try_first: Option<frozen::TryFirst>,
    /// Where the result is that the job starts from (its name is in the spec, [`forseti::StartFrom`]), and what builds it
    /// again; none: the job names no result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_on: Option<StartOn>,
}

/// The build that a job starts from, as the hub needs it until the job starts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StartOn {
    /// The runner that has the result; none: the build did not end.
    #[serde(default)]
    pub on: Option<String>,
    /// Why each result that the job waited for was lost, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lost: Vec<forseti::results::Gone>,
    /// The build, to run it again: its own job leaves its work at its end. The jobs of one check share it.
    pub build: Arc<BuildJob>,
}

/// A build as its check submitted it, without its id and its inputs: those are the ones of the job that needs it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BuildJob {
    pub session: Option<String>,
    pub own: Priority,
    pub spec: JobSpec,
    pub place: Placement,
    pub pending: Option<crate::exec::Pending>,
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
            asked_priority: None,
            send: SendMode::Heavy,
            machines_cell: true,
            cell_unasked: false,
            image: None,
            images: BTreeMap::new(),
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
            start_on: None,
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
        artifacts: Default::default(),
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
    pub pending: Option<crate::exec::Pending>,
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
    /// What the machine is for: sent to its `serve` in the `machine` frame before each `hello` and at each change.
    pub role: forseti::MachineRole,
    /// The opt-in container features the user allowed there, as (project, feature) (`runners/feature`): taken with the
    /// link in the same message, so no placement pass sees a linked runner without them.
    pub enabled: BTreeSet<(Feature, ProjectId)>,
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
    /// Its disk is under the stop floor: the line that says so ([`super::disk::low_line`]).
    pub low_disk: Option<String>,
    /// Another runner has its account: who, and what to do ([`Queue::needs_redial`] is false then).
    pub account_taken: Option<String>,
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
        disk_full: None,
        frozen_attempt: None,
        freeze_reruns: 0,
        lends: vec![],
        reds: vec![],
        words: None,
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
    /// What the queue knows of its link now (a restart or a new link ends them). Its state is never kept: it is
    /// computed from these and its fitness in jobs.db at each read ([`Core::state_of`], audit D2/M5).
    link: LinkFacts,
    /// When a health check is due: 0 is none due. Only an event makes one due (a new link, a new bundle, a strike, the
    /// user's `check now`, a check the link cut short, jobs switched on), and a check that passes leaves none due; one
    /// that did not pass (no answer, or a fail) is due again after [`health::RETRY_S`].
    next_check: u64,
    /// The last check could not tell because the runner was over a pressure target ([`health::Facts::pressed`]): the first
    /// state that says it is under it makes the next check due, which `next_check` bounds.
    check_when_calm: bool,
    check: Option<Check>,
    /// The runner's clock against the hub's, from its last `pong`.
    skew: Option<health::Skew>,
    /// The oldest call its `serve` had in flight at its last `pong` (serve frame loop design, item 5): none, none.
    slow: Option<hofr::SlowCall>,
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
    /// Its last `state` (the controller's frame, with its slots, images, battery and disk): a placement hint only, replaced
    /// whole by a newer one and gone with its link. No permanent decision reads it.
    ready: Option<ReadyNow>,
    /// The version of that `state`: the hub takes a state or a pull only if its version is not older.
    version: forseti::attempt::Version,
    /// The pull that stands (the free-for-jobs figure it said): kept until a job answers it, or a `state` that is not `fill`
    /// ends it. The hub gives a job only to a runner that pulls; the runner is the one that decides it can start one.
    pull: Option<i64>,
    /// What the runner was last told of waiting jobs (`job-waiting`: whether one waits that it could take, and the free
    /// disk that the first job held for its disk needs): sent again only when it changes, and after each `hello-ok`.
    waiting_told: Option<(bool, Option<u64>)>,
    /// The priority that the runner was last told for each job it has, with the attempt it was told for (its offer, or a
    /// `priority` frame): sent again only when it changes, and once for each open attempt on a new link.
    prio_told: BTreeMap<String, (u32, Priority)>,
    /// The results that it has for jobs to start from (`held` frame), whole, the oldest first: each frame replaces it, and
    /// the link's loss drops it, so no check uses a build that nobody can say is there.
    held: Vec<forseti::results::HeldResult>,
    /// The needed results the runner was last told (`results` frame): sent again only when they change. None: nothing told
    /// on this link.
    needed_told: Option<BTreeSet<forseti::results::Name>>,
    /// The input keys its attempts synced, newest last (at most [`SYNCED_KEPT`]): their bytes are there.
    synced: Vec<String>,
    /// The features its last probe offered (`probe-result`): what it has as a candidate (none before its first probe).
    features: Vec<String>,
    /// Whether a probe has answered: what `features` lacks is then known to be missing there, not unknown yet.
    probed: bool,
    /// What its last probe read of the machine; none before the first probe. The one store of these facts: the
    /// registry's record keeps only the runner's identity and what the user set (the runner faults of 2026-12-20).
    probe_facts: Option<ProbeFacts>,
    /// The host's interfaces from its last probe (`runner net`); replaced by each probe that has facts.
    net: Vec<hofr::net::NetFact>,
    /// The key facts of its last probe (recorded keys): replaced whole by each probe-result; none: unknown (no facts, or
    /// none read). The probe-result handler is the one writer.
    key_facts: Option<BTreeMap<String, String>>,
    /// `runner upgrade` drains it first: offered no job meanwhile ([`Queue::upgrade_drain`]).
    upgrade: Option<UpgradeDrain>,
    /// The hub restarts its `serve` on purpose now (an upgrade, the update's bundle copy, a changed flag: every
    /// `Registry::connect`): a link lost meanwhile is no strike and no loss of the day. Set and ended only by
    /// [`Queue::restart_planned`] and [`Queue::restart_done`].
    restarting: bool,
    /// The jobs it refused after it started one for a reason that no pull can know (its slot family, its
    /// threads, its island, its lock, its disk, its admission), each with its reason: none is given to it again until an
    /// attempt finishes there, its link is new, or it says a newer state that fills again ([`Queue::busy_may_end`]). A
    /// refusal for the checkout slots of a family ends with an attempt of that family or a new link only
    /// ([`Queue::slot_may_end`]). Event-driven: no timer retries it, and no loop of jobs and refusals (the concurrency
    /// audit, C3).
    busy_held: BTreeMap<String, WaitReason>,
    /// The offers that it has not answered and during which an attempt of their slot family ended there: a refusal for the
    /// slots that answers one of them was judged before that end, and holds nothing.
    slot_ended: Vec<JobRef>,
    /// The jobs it refused for a reason that does not end by itself ([`Class::Never`]: its light-only mode, a mode, an
    /// OS), each with its reason: the job is no candidate there, and its `why` says so, until the runner's state
    /// changes: a new link, or a change of its battery ([`Queue::never_may_end`]). Event-driven: no timer clears it.
    never_held: BTreeMap<String, WaitReason>,
    /// The link ([`Session::id`]) its last `hello-ok` came on (0: none yet): before it, the runner is no candidate,
    /// no copy there is a source, and it hears no pins (artifact placement spec §12).
    hello_link: u64,
    /// The machine's one ceiling, MiB, as its last `hello-ok` or `ceiling` frame said it ([`forseti::ceiling::machine`],
    /// computed by the runner's `serve`): the hub computes no other. None: it has said none yet (or 0: its machine could not be read).
    ceiling_mib: Option<u64>,
}

impl Remote {
    /// Whether it said hello on its current link and is heard: what it holds is known, and it may take work.
    fn up(&self) -> bool {
        self.hello_link == self.session.id() && self.link.up()
    }
}

/// `runner upgrade`'s drain of a runner: since its first tick, and the upgrade's answer, once, when its jobs have
/// ended (`Ok`) or the drain's limit passed with these attempts still running (`Err`). The upgrade dropped (stopped),
/// the drain ends and the runner is offered jobs again.
struct UpgradeDrain {
    since: Option<u64>,
    told: Option<tokio::sync::oneshot::Sender<Result<(), Vec<String>>>>,
}

impl Remote {
    /// An attempt's grace there: the registry's ([`RemoteRunner::grace_s`]) while its `hello` says it lingers, else 0.
    fn grace(&self) -> u64 {
        if self.linger { self.r.grace_s } else { 0 }
    }
}

/// How many synced input keys the queue remembers per runner.
const SYNCED_KEPT: usize = 64;

/// A runner's last `state`.
struct ReadyNow {
    /// The controller's state frame: its state, `free for jobs`, mode, role, ceiling and the terms. A hint.
    state: forseti::control::StateFrame,
    /// What its disk has for jobs.
    disk: Option<forseti::attempt::DiskRoom>,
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

/// What a runner's last `ready` said of its load, with the jobs the store holds frozen there ([`Core::load_in`]).
#[derive(Clone, Debug, PartialEq)]
pub struct RunnerLoad {
    pub ours_mib: u64,
    pub others_mib: u64,
    pub frozen: Vec<String>,
    pub mode: forseti::ceiling::Mode,
}

/// What the placing of a job on a runner expected of it, as the machine lines count it: since when (its `job`, then its
/// start), how long it is expected to take there, and what it needed when it was given. Which runner holds it is the
/// store's phase, never kept here ([`Core::on_runners`]).
#[derive(Clone, Debug)]
struct OnMachine {
    since: u64,
    expected_s: f64,
    need_mib: u64,
    cores: u32,
    /// Its start found its slot and image in place: its history row says so (`in_place`).
    in_place: bool,
}

/// A health check under way: its canary's attempt, and what it found.
struct Check {
    started: u64,
    /// The canary's job id, once offered; none until then, and again after a refusal.
    canary: Option<String>,
    last_offer: u64,
    /// The refusal of the last canary: the next one is offered on the event its reason waits for ([`Refused`]), and at
    /// no other time (a runner refuses each one for the same reason until that fact changes).
    refused: Option<Refused>,
    facts: Facts,
}

/// What a runner's last probe read of its machine (`probe-result`, or the probe of its `add`): replaced whole by each
/// probe that has facts, kept over a lost link with its time AT (the queue's clock), none before the first probe.
#[derive(Clone, Debug, PartialEq)]
pub struct ProbeFacts {
    pub cores: u32,
    pub mem_mib: u64,
    pub disk_free_gb: u64,
    pub podman: String,
    pub landlock_abi: u32,
    pub at: u64,
}

/// What the queue knows now of a runner's machine ([`Queue::runner_facts`]): its last probe's facts (none: not probed
/// yet) and features, and its disk's free space, GB, from its last `state` frame or else from the probe.
#[derive(Clone, Debug, PartialEq)]
pub struct RunnerFacts {
    pub probe: Option<ProbeFacts>,
    pub features: Vec<String>,
    pub disk_free_gb: Option<u64>,
}

/// A canary's refusal: what the runner had told then. A refusal on battery waits for the battery to change; any other
/// (the memory room, the start gap, the disk) waits for the runner's next `state` frame, a newer version than at the
/// refusal (the runner faults of 2026-12-20: a canary turned down under load waited for a battery change that never came).
struct Refused {
    on_battery: Option<bool>,
    /// The version of the runner's last `state` at the refusal; none: a refusal on battery.
    state_version: Option<forseti::attempt::Version>,
}

impl Check {
    /// Whether a canary may be offered at NOW, the runner's battery being ON_BATTERY and its last `state` frame of
    /// version STATE_VERSION.
    fn may_offer(
        &self,
        on_battery: Option<bool>,
        state_version: forseti::attempt::Version,
        now: u64,
    ) -> bool {
        self.canary.is_none()
            && now >= self.last_offer + 2
            && self.facts.canary.is_none()
            && self.refused.as_ref().is_none_or(|r| match r.state_version {
                Some(v) => state_version > v,
                None => r.on_battery != on_battery,
            })
    }
}

/// A health check's canary job id on RUNNER: letters and digits, as a runner takes a job id, and never a job of the
/// job layer's (theirs start with `x`). The end is random, from the attempt's NONCE: two checks in one second have two
/// ids, because a runner refuses an id that another placement holds, and that refusal is a strike.
fn canary_id(runner: &str, now: u64, nonce: &Nonce) -> String {
    let name: String = runner.chars().filter(char::is_ascii_alphanumeric).collect();
    let hex = nonce.hex();
    format!("health{name}{now}{}", hex.get(..8).unwrap_or(&hex))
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

/// The history row a runner's result leaves: a pass or a red, and an `oom`, a timeout or an eviction (their peak is a lower
/// bound of the need: the row is censored, [`forseti::RowSizing`]); none otherwise. A run that was paused is marked
/// `disturbed`: its time says nothing, and its peak is a lower bound too.
fn hist_row(spec: &JobSpec, machine: &str, result: &Value, now: u64) -> Option<HistRow> {
    use forseti::Verdict;
    let verdict = verdict_of(result)?;
    let ended_short = matches!(
        verdict,
        Verdict::Oom | Verdict::Timeout | Verdict::Shed | Verdict::ContentionOom
    );
    let full_run = matches!(verdict, Verdict::Pass | Verdict::Red);
    if !(ended_short || full_run) {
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
    let in_place = result["in_place"].as_bool() == Some(true);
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
        disturbed: result["disturbed"].as_bool() == Some(true),
        at: now,
        // set by the queue for a runner's start it knew to find its slot and image there
        in_place,
        // the runner measures the job's folder at its end (build dir and outputs)
        disk_gib: result["disk_gib"].as_u64(),
        io_mib: result["io_mib"].as_u64().unwrap_or(0),
        sz: forseti::RowSizing {
            work: forseti::history::work_of(spec),
            // the runner's peak is the job's non-reclaimable memory (`HistRow::mem_peak_mib`)
            mem_basis: forseti::history::MEM_BASIS,
            // an `oom` ended at its cap; an eviction while the job used more than it reserved ended at its use then
            censored_mem: matches!(verdict, Verdict::Oom)
                || (matches!(verdict, Verdict::Shed) && peak > grant.reserve_mib),
            jobs: result["jobs"].as_u64().unwrap_or(0) as u32,
            // a start that found its slot and images in place reused a folder; the epoch is the slot's key. A job that
            // borrows no kept output folder reused nothing, so its run is cold (held-inputs findings, P3: one run makes
            // its key known, and it is sized by its use, not as a probe). A start on its build's result is always warm
            reuse: if forseti::named_start(spec)
                || (in_place
                    && !spec.derived.outputs.is_empty()
                    && spec.derived.outputs_mode != forseti::OutputsMode::Scratch)
            {
                forseti::history::Reuse::SameEpoch
            } else {
                forseti::history::Reuse::None
            },
            censored_cpu: grant.cores > 0 && cpu_s >= 0.9 * f64::from(grant.cores) * wall_s,
            units,
            // the most compilers a job in the jobserver ran at one look (its result's `parallel`); none: it took no part
            peak_par: result["parallel"]["peak_rustc"].as_u64().unwrap_or(0) as u32,
            // the most tokens its pool held (`parallel.tokens`: `[at, tokens]` at each change); 0: none recorded
            tokens: result["parallel"]["tokens"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| t[1].as_u64())
                .max()
                .unwrap_or(0) as u32,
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

/// The two verdicts of an attempt that ended OF_ATTEMPT, whose RESULT holds every attempt's rows ([`merged`]). This is the
/// one place that makes the job's: a pass is what the rows of every attempt say, any other verdict stands. RESULT says the
/// job's verdict from here on, so whatever reads it reads that one.
fn verdicts_of(of_attempt: forseti::Verdict, result: &mut Value) -> jb::Verdicts {
    let job = match &of_attempt {
        forseti::Verdict::Pass => verdict_of(result).unwrap_or_else(no_verdict),
        other => other.clone(),
    };
    if let Some(o) = result.as_object_mut() {
        o.insert("verdict".into(), json!(job));
    }
    jb::Verdicts {
        attempt: of_attempt,
        job,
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
    /// The resource graph the events (`graph_event`) leave at their end, replayed row by row: the graph is held, never
    /// the events.
    pub graph: super::graph::Graph,
}

/// What `rq_rows`, `rq_history` and `graph_event` of `jobs.db` hold (read on the queue's owner, over the job store's one
/// connection, before its restore), and the machines the sessions' rows in SESSIONS (`runtime.db`, none: no sessions'
/// file) name.
pub async fn kept(queue: &Queue, sessions: Option<&dyn crate::exec::SessionMachines>) -> Kept {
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
                "select key, machine, in_place, wall, cpu, peak_mib, verdict, at, io_mib, censored_mem, cap_mib, \
                 reserve_mib, cores, jobs, reuse, censored_cpu, units, mem_basis, \
                 peak_par, tokens_max, disturbed, work from rq_history order by at, rowid",
            )?;
            let rows = st
                .query_map([], |r| {
                    Ok(StoredRun {
                        key: r.get(0)?,
                        machine: r.get(1)?,
                        in_place: r.get(2)?,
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
                        censored_cpu: r.get(15)?,
                        units: r.get(16)?,
                        mem_basis: r.get(17)?,
                        peak_par: r.get(18)?,
                        tokens_max: r.get(19)?,
                        disturbed: r.get(20)?,
                        work: r.get(21)?,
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
        Some(sessions) => sessions.read().await.unwrap_or_else(|e| {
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
    /// The file must be there at each open of it ([`urdr::StoreSpec::must_exist`]).
    pub store_must_exist: bool,
    /// The hub's one disks register: the job store's urdr store is on it, so the disk's pressure has one owner.
    pub disks: urdr::disk::Disks,
}

/// The queue.
pub struct Queue {
    local: LocalRunner,
    /// The relays of the debug jobs' streams ([`crate::runners::debug_stream`]).
    pub(crate) debug: crate::runners::debug_stream::Relays,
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
    /// The thread of the hub's disk sources pass ([`Queue::disk_effect`]): a slow disk holds only the next pass.
    disk: files::Files,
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
    /// Why the owner thread ended by itself, written by it once, before it drops what waits on it ([`Queue::down`]).
    down: std::sync::OnceLock<String>,
    /// True once [`Queue::down`] has its reason: a follower that waits for no commit wakes by it.
    went_down: tokio::sync::watch::Sender<bool>,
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

/// The forced end of the process, asked for with the job store's urdr store's state (`Stuck`): the hub's ends the
/// process through its control thread. It need not return; when it does (a test's), the owner goes on waiting for the
/// store thread.
pub type ForcedEnd = Arc<dyn Fn(&urdr::StoreState) + Send + Sync>;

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
    /// The jobs that have not ended, and those whose end is not committed yet (in a list of all).
    pub jobs: Vec<Arc<jb::Job>>,
    /// The facts of the other ended ones (none in a listing of the live jobs): the caller reads the records of the jobs it
    /// shows ([`Queue::ended_records`]).
    pub ended: Vec<jb::EndedFacts>,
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
/// `.kept`: its size, when it stayed on the runner for a fetch; `.review`: the line of a patch that was not applied).
pub fn returned_file(dir: &std::path::Path, what: &str, ext: &str) -> PathBuf {
    dir.join(format!("returned.{what}{ext}"))
}

/// Every [`returned_file`] of WHAT in DIR goes.
fn forget_returned(b: &saman::Blocking, dir: &std::path::Path, what: &str) {
    for ext in ["", ".part", ".left", ".kept", ".review"] {
        let file = returned_file(dir, what, ext);
        annall::done(eitri::fs::remove_file(b, file), "std::fs::remove_file");
    }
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

/// The verdict in a runner's `result.json`.
pub fn verdict_of(result: &Value) -> Option<forseti::Verdict> {
    serde_json::from_value(result.get("verdict")?.clone()).ok()
}

/// The verdict of a result that names none: nothing says that the job passed.
fn no_verdict() -> forseti::Verdict {
    forseti::Verdict::Infra("no verdict".into())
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
        Self::for_test_keyed(b2, cfg, Arc::default())
    }

    /// [`Queue::for_test`] over KEYS.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test_keyed(
        b2: &saman::Blocking,
        cfg: QueueCfg,
        keys: Arc<Keys>,
    ) -> (TestQueue, mpsc::UnboundedReceiver<LinkEvent>) {
        // the open thread reads the clock its caller reads, and the owner, writer and file threads it starts read it too:
        // `saman::spawn_thread` carries it
        let opened = saman::spawn_thread("runners-queue-for-test", move |b| {
            Queue::open_keyed(b, cfg, keys)
        })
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
        Self::open_keyed(b, cfg, Arc::default())
    }

    /// [`Queue::open`] over KEYS, the job keys the hub holds: the queue reads them and records where they went.
    pub fn open_keyed(
        b: &saman::Blocking,
        cfg: QueueCfg,
        keys: Arc<Keys>,
    ) -> villa::Result<(QueueOwner, mpsc::UnboundedReceiver<LinkEvent>)> {
        // the hub opened (and migrated) this file before the queue: a store that can't open is no queue at all
        let store = jb::Store::open_writer_at(b, &cfg.store, cfg.store_must_exist, &cfg.disks)
            .map_err(|e| Self::store_refused(&cfg, &e))?;
        // what the load used and freed goes back once, here, while no other thread of the queue waits for memory
        match draugr::heap::trim() {
            Err(e) if e.kind() != villa::Kind::Unavailable => {
                tracing::warn!("runners: {}", e.message());
            }
            _ => {}
        }
        Self::over(cfg, store, keys)
    }

    /// [`Queue::open`] on the file of a queue that ENDED ([`Queue::stop`]): the next queue of a file opens with the end of
    /// the one before it (the lease rule in the types, [`jb::Store::open_writer_after`]).
    pub fn open_after(
        b: &saman::Blocking,
        cfg: QueueCfg,
        ended: &jb::Ended,
    ) -> villa::Result<(QueueOwner, mpsc::UnboundedReceiver<LinkEvent>)> {
        let store = jb::Store::open_writer_after(b, &cfg.store, ended, &cfg.disks)
            .map_err(|e| Self::store_refused(&cfg, &e))?;
        Self::over(cfg, store, Arc::default())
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
        keys: Arc<Keys>,
    ) -> villa::Result<(QueueOwner, mpsc::UnboundedReceiver<LinkEvent>)> {
        // the user's switches are this machine's registry record's: CFG's local runner was given them before this open
        // (`registry::seed_local`)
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
            debug: Default::default(),
            hub_id: cfg.hub_id,
            exec_root: cfg.exec_root,
            feed: Default::default(),
            tests_feed: Default::default(),
            kinds: Default::default(),
            links,
            clock: tokio::sync::watch::channel(Clock::default()).0,
            heard: tokio::sync::Notify::new(),
            lost: tokio::sync::Notify::new(),
            keys,
            redact: Mutex::default(),
            redact_step: saman::Serial::new(),
            local_use: Mutex::default(),
            keep_machine: Mutex::default(),
            check_cb: Mutex::default(),
            returner: Mutex::default(),
            watch: watch::Watch::default(),
            mail,
            files: files::Files::start("queue-files").map_err(|e| {
                villa::Error::unavailable(format!("the queue's file thread: {}", e.message()))
            })?,
            disk: files::Files::start("queue-disk").map_err(|e| {
                villa::Error::unavailable(format!("the queue's disk thread: {}", e.message()))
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
            down: std::sync::OnceLock::new(),
            went_down: tokio::sync::watch::Sender::new(false),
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

    /// Every job the job store holds, ended or not, as the owner decided them, read with no ask: for the readers that hold
    /// a lock and cannot wait for the owner. The owner is not asked and holds no lock here. No body is copied.
    pub fn read_jobs(&self) -> Vec<Arc<QJob>> {
        self.views_now(|v| v.jobs(false))
    }

    /// The jobs as the last acknowledged batch left them: what a restart reads and decides from (the file's state).
    pub fn read_jobs_acked(&self) -> Vec<Arc<QJob>> {
        self.views_now(|v| v.jobs(true))
    }

    /// [`Queue::read_jobs_acked`] of the jobs that KEEP takes ([`jb::store::Views::jobs_where`]): the views are copied out
    /// (their maps' pointers), so KEEP may read files and no lock is held meanwhile.
    pub fn read_jobs_acked_where(&self, keep: impl Fn(&str, bool) -> bool) -> Vec<Arc<QJob>> {
        self.views_now(Clone::clone).jobs_where(true, keep)
    }

    /// [`Queue::read_jobs`] of the jobs that have not ended: a session's running jobs.
    pub fn read_live_jobs(&self) -> Vec<Arc<QJob>> {
        self.views_now(jb::store::Views::live_jobs)
    }

    /// How many records the views have given to their readers.
    #[cfg(test)]
    pub(crate) fn records_given(&self) -> usize {
        self.views_now(|v| v.given.load(std::sync::atomic::Ordering::SeqCst))
    }

    /// Whether the job store holds job ID, read as [`Queue::read_jobs`] reads.
    pub fn read_has(&self, id: &str) -> bool {
        self.views_now(|v| v.has(id))
    }

    fn views_now<R>(&self, read: impl FnOnce(&jb::store::Views) -> R) -> R {
        let slot = saman::lock(&self.views).clone();
        let views = saman::lock(&slot);
        read(&views)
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
        let fit = st.store.fitness(name);
        use runstav::methods::runners::RunnerStatus as S;
        let state = match &st.state_of(name)? {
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
                strikes_at: fit.last_two(),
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
            strikes: fit.count(),
            last: fit.last().map(String::from),
            checked: match fit.health() {
                Health::Healthy { at } => Some(*at),
                _ => None,
            },
            low_disk: Self::low_disk(st, name, crate::clock::wall_secs() as u64),
            account_taken: r
                .link
                .account()
                .map(|who| sleipnir::serve::account::taken_text(name, who)),
        })
    }

    /// Runner NAME's bundle is new (it was added, or upgraded): unproven in its fitness, offered no job until its health
    /// check, due now, passes.
    pub(super) fn set_unproven_in(&self, st: &mut Core, name: &str) {
        st.fitness_event(name, &FitEvent::NewBundle, crate::clock::wall_secs() as u64);
        if let Some(r) = st.runners.get_mut(name) {
            r.next_check = 1;
        }
    }

    /// Runner NAME is gone: its fitness row goes with it.
    pub(super) fn forget_health_in(&self, st: &mut Core, name: &str) {
        if let Err(e) = st.store.set_fitness(name, None) {
            tracing::warn!("runners: {name}: its fitness in jobs.db: {}", e.message());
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

    /// The hub restarts runner NAME's `serve` on purpose from now ([`Queue::restart_planned`]).
    pub(super) fn restart_planned_in(&self, st: &mut Core, name: &str) {
        if let Some(r) = st.runners.get_mut(name) {
            r.restarting = true;
        }
    }

    /// The hub's restart of runner NAME's `serve` is over ([`Queue::restart_done`]).
    pub(super) fn restart_done_in(&self, st: &mut Core, name: &str) {
        if let Some(r) = st.runners.get_mut(name) {
            r.restarting = false;
        }
    }

    /// Runner NAME's health check is due at the next tick.
    pub(super) fn check_now_in(&self, st: &mut Core, name: &str) {
        if let Some(r) = st.runners.get_mut(name) {
            r.next_check = 1;
        }
    }

    /// Whether runner NAME has no link and wants one: it is out of reach, or benched with its link gone (a benched
    /// runner returns by a health check, which needs a link). One that waits on a login or on its user does not, nor one
    /// whose account another runner has: a dial could take the account while that runner starts again.
    pub(super) fn needs_redial_in(&self, st: &mut Core, name: &str) -> bool {
        st.runners.get(name).is_some_and(|r| {
            matches!(
                st.state_of(name),
                Some(
                    RunnerState::Unreachable { .. }
                        | RunnerState::Sleeping { .. }
                        | RunnerState::Benched(_)
                        | RunnerState::Unproven { .. }
                        | RunnerState::Ready
                )
            ) && r.session.ended()
                && r.link.account().is_none()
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
        // the machine's role and keys first: the runner's `hello-ok` then carries the ceiling they give
        session.send(st.machine_frame(&r.name, r.role));
        session.send(Frame::Hello {
            version: PROTO_VERSION,
            hub_id: self.hub_id.clone(),
        });
        let name = r.name.clone();
        // a new link keeps what the last probe read, with its time, until this link's first probe replaces it
        let (features, probed, probe_facts) = st
            .runners
            .remove(&name)
            .map(|old| (old.features, old.probed, old.probe_facts))
            .unwrap_or_default();
        st.runners.insert(
            name,
            Remote {
                r,
                session,
                // its fitness (a bench, its strikes) is jobs.db's and holds; only the link starts again
                link: LinkFacts::new_link(),
                next_check: 0,
                check_when_calm: false,
                check: None,
                skew: None,
                slow: None,
                slow_told: None,
                watch: None,
                heard_at: None,
                linger: true,
                ready: None,
                synced: vec![],
                features,
                probed,
                probe_facts,
                net: vec![],
                key_facts: None,
                upgrade: None,
                restarting: false,
                version: Default::default(),
                pull: None,
                waiting_told: None,
                prio_told: BTreeMap::new(),
                held: vec![],
                needed_told: None,
                busy_held: BTreeMap::new(),
                slot_ended: Vec::new(),
                never_held: BTreeMap::new(),
                hello_link: 0,
                ceiling_mib: None,
            },
        );
    }

    /// Runner NAME's features as a test sets them, as if its probe had offered them.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn set_features_in(&self, st: &mut Core, name: &str, features: Vec<String>) {
        if let Some(r) = st.runners.get_mut(name) {
            r.features = features;
            r.probed = true;
        }
    }

    /// A probe's answer for runner NAME at NOW (its link's `probe-result`, or the probe of its `add`): its FEATURES and,
    /// when it read them, its FACTS replace what the last probe said. The one writer of [`Remote::probe_facts`].
    pub(super) fn take_probe_in(
        st: &mut Core,
        name: &str,
        facts: Option<&hofr::Facts>,
        features: Vec<String>,
        now: u64,
    ) {
        let Some(r) = st.runners.get_mut(name) else {
            return;
        };
        r.features = features;
        r.probed = true;
        // an answer without facts (the contract failed) read nothing: the last facts stay, with their time
        if let Some(f) = facts {
            r.probe_facts = Some(ProbeFacts {
                cores: f.cores,
                mem_mib: f.mem_mib,
                disk_free_gb: f.disk_free_gb,
                podman: f.podman_version.clone(),
                landlock_abi: f.landlock_abi,
                at: now,
            });
        }
    }

    /// What runner NAME's machine is, as the queue knows it now: its last probe's facts and features, and its disk's
    /// free space from its last `state` frame (newer than the probe's). None: no such runner.
    pub(super) fn runner_facts_in(st: &Core, name: &str) -> Option<RunnerFacts> {
        let r = st.runners.get(name)?;
        Some(RunnerFacts {
            probe: r.probe_facts.clone(),
            features: r.features.clone(),
            disk_free_gb: r
                .ready
                .as_ref()
                .and_then(|n| n.disk)
                .map(|d| d.free_mib.saturating_mul(1 << 20) / 1_000_000_000)
                .or(r.probe_facts.as_ref().map(|f| f.disk_free_gb)),
        })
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

    /// This machine's opt-in features per project are ENABLED now, as its registry record says (the record is the one
    /// store; this is its copy, written by the registry in the turn that writes the record). A change is a change of this
    /// machine's state: what it refused for a reason that did not end by itself is offered to it again.
    pub(super) fn set_local_features_in(
        &self,
        st: &mut Core,
        enabled: BTreeSet<(Feature, ProjectId)>,
    ) {
        st.local_enabled = enabled;
        Self::never_may_end(st, LOCAL);
        st.ask_place();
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

    /// Runner NAME's opt-in features per project, as the registry's record has them (`runner feature`; a link takes
    /// them with its [`RemoteRunner`]).
    pub(super) fn set_enabled_in(
        &self,
        st: &mut Core,
        name: &str,
        enabled: BTreeSet<(Feature, ProjectId)>,
    ) {
        if let Some(r) = st.runners.get_mut(name) {
            r.r.enabled = enabled;
        }
    }

    /// Runner NAME paused (ON) or not, as the registry's record says (the record is the one store; this is its copy,
    /// written by the registry in the turn that writes the record). This machine's copy is its runner's `jobs_on`.
    /// A paused runner is offered no job and its health check waits; its running jobs end as they would. Resume makes
    /// its check due at once and offers it again what it refused for its own state.
    pub(super) fn set_paused_in(&self, st: &mut Core, name: &str, on: bool) {
        if name == LOCAL {
            self.local.set_jobs_on(!on);
        } else if on {
            st.paused.insert(name.to_string());
        } else {
            st.paused.remove(name);
        }
        // this machine's copy is its runner's atomic, which no fingerprint of the state sees
        st.ask_place();
        if !on {
            Self::never_may_end(st, name);
            self.check_now_in(st, name);
            if name == LOCAL {
                self.local.ask_again();
            }
        }
    }

    /// Runner NAME takes no job on battery (ON), or does: its `serve` hears it at once.
    pub(super) fn set_battery_pause_in(&self, st: &mut Core, name: &str, on: bool) {
        if name == LOCAL {
            self.local.set_battery_ok(!on);
        } else if on {
            st.battery_paused.insert(name.to_string());
        } else {
            st.battery_paused.remove(name);
        }
        self.send_rules(st, name);
        st.ask_place();
    }

    /// Whether runner NAME is paused ([`Self::set_paused_in`]).
    pub(super) fn paused_in(&self, st: &Core, name: &str) -> bool {
        if name == LOCAL {
            !self.local.jobs_on()
        } else {
            st.paused.contains(name)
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
                                r.link.needs_login(command);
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
        let session = Session::start(
            &cfg.name,
            self.link_of(&cfg.name),
            channels,
            self.route(),
            self.link_events(),
        );
        let name = cfg.name.clone();
        // one message: a runner the queue knows takes the new session, else the first link adds it
        let linked = self
            .ask_owner(move |b, q, st| {
                if !q.set_session_in(b, st, &name, session.clone(), Some(remote.clone())) {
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
    /// An unproven bundle stays out until its check passes: the bench is the only thing the user lifts.
    pub(super) fn unbench_in(&self, st: &mut Core, name: &str) {
        if st.runners.contains_key(name) {
            st.fitness_event(name, &FitEvent::Unbench, crate::clock::wall_secs() as u64);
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
    /// `hello-ok`; its strikes stay. False when no runner of that name is known. REMOTE (a dial's) is the record as it
    /// stands now: the queue's view takes it whole (a new image, role, trust or opt-in), so a new link never runs on the
    /// view of the first one.
    ///
    /// The old session ends without a `Lost` (closing it stops its reader), so a health check that ran on it is dropped
    /// here, as `link_lost` drops one, never judged: a fresh check is due at once on the new link.
    pub(super) fn set_session_in(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        name: &str,
        session: Session,
        remote: Option<RemoteRunner>,
    ) -> bool {
        let gate = st.gate.clone();
        let Some(r) = st.runners.get_mut(name) else {
            return false;
        };
        if let Some(remote) = remote {
            r.r = remote;
        }
        let role = r.r.role;
        let machine = st.machine_frame(name, role);
        let Some(r) = st.runners.get_mut(name) else {
            return false;
        };
        session.set_gate(gate);
        session.send(machine);
        session.send(Frame::Hello {
            version: PROTO_VERSION,
            hub_id: self.hub_id.clone(),
        });
        r.session = session;
        r.link = LinkFacts::new_link();
        if name == LOCAL {
            self.local.set_account_taken(None);
        }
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

    /// Runner NAME's role is ROLE, and its keys are as the settings say now: one `machine` frame on its session, with no
    /// new link (`serve` is the one reader of the keys). False when it is unknown.
    pub(super) fn set_machine_in(
        &self,
        st: &mut Core,
        name: &str,
        role: forseti::MachineRole,
    ) -> bool {
        let frame = st.machine_frame(name, role);
        match st.runners.get_mut(name) {
            Some(r) => {
                r.r.role = role;
                r.session.send(frame);
                true
            }
            None => false,
        }
    }

    /// How many jobs are offered to, or running on, runner NAME.
    pub(super) fn runner_jobs_in(&self, st: &mut Core, name: &str) -> u32 {
        st.on_runner(name) as u32
    }

    /// The terms of runner NAME's free for jobs at its last state: what the runner list says its lack of room from.
    pub(super) fn free_terms_in(
        &self,
        st: &mut Core,
        name: &str,
    ) -> Option<forseti::control::FreeTerms> {
        Some(st.runners.get(name)?.ready.as_ref()?.state.terms)
    }

    /// What runner NAME's ladder read at its last ready: what our jobs use there and what the rest of the machine uses
    /// (MiB), and the jobs the store holds frozen there (the job store's `Frozen` phase, the one truth).
    pub(super) fn load_in(&self, st: &mut Core, name: &str) -> Option<RunnerLoad> {
        let r = st.runners.get(name)?.ready.as_ref()?;
        let (ours, others, mode) = (r.ours_mib, r.others_mib, r.state.mode);
        let frozen = st
            .store
            .live_arcs()
            .into_iter()
            .filter(
                |j| matches!(&j.phase, Phase::Frozen { site: Site::Runner(r), .. } if r == name),
            )
            .map(|j| j.id.clone())
            .collect();
        Some(RunnerLoad {
            ours_mib: ours,
            others_mib: others,
            frozen,
            mode,
        })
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
        // its record goes with it: a runner added again by the name is not paused
        st.paused.remove(name);
        st.battery_paused.remove(name);
        // its copies are gone with it; a copy from or to it ends
        let now = crate::clock::wall_secs() as u64;
        self.copies_removed(b, st, name, now);
        self.results_removed(b, st, name, now);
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

    /// Attempt N of JOB on RUNNER gave ROW the result VERDICT: kept with its job's rows, and in `rq_rows`.
    fn record_row(
        &self,
        st: &mut Core,
        (job, n): (&str, u32),
        row: &str,
        verdict: &str,
        runner: &str,
    ) {
        st.rows
            .entry(job.to_string())
            .or_default()
            .record(n, row, verdict, runner);
        let (job, attempt, row, verdict, machine) = (
            job.to_string(),
            n,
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

    /// The rows the hub's copy of the LOG of attempt N on RUNNER shows (up to its last whole line, read on the queue's file
    /// thread), read with PARSER and recorded as that attempt's: a runner sends its `row` frames at an attempt's end, and a
    /// lost attempt sends none.
    fn rows_from_log(
        &self,
        st: &mut Core,
        (job, n): (&str, u32),
        runner: &str,
        parser: &str,
        log: &[u8],
    ) {
        use sleipnir::jobs::parse;
        let Ok(parser) = parse::Parser::from_name(parser) else {
            return;
        };
        for row in parse::parse(&parser, log).rows {
            let verdict = serde_json::to_value(parse::RowVerdict::of(&row))
                .ok()
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_default();
            self.record_row(st, (job, n), &row.name, &verdict, runner);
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
        let units = serde_json::to_string(&r.sz.units).unwrap_or_else(|_| "[]".into());
        // the row and the prune of its key on its machine are one write: the table keeps what the list keeps
        let mut steps = kinds::Steps::begin("run record");
        let settings = st.settings_of(&machine, None);
        steps.step("settings read");
        let dropped = st.learn(row, &settings);
        steps.step("history learned");
        steps.end(&key);
        Self::persist(
            st,
            Box::new(move |c| {
                c.execute(
                "insert into rq_history(key, machine, in_place, wall, cpu, peak_mib, verdict, at, io_mib) \
                 values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                (
                    &key,
                    &machine,
                    r.in_place,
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
                 reuse = ?6, censored_cpu = ?7, units = ?8, mem_basis = ?9, \
                 peak_par = ?10, tokens_max = ?11, disturbed = ?12, work = ?13 where rowid = last_insert_rowid()",
                (
                    r.sz.censored_mem,
                    r.grant.mem_cap_mib as i64,
                    r.grant.reserve_mib as i64,
                    i64::from(r.grant.cores),
                    i64::from(r.sz.jobs),
                    r.sz.reuse.word(),
                    r.sz.censored_cpu,
                    units,
                    i64::from(r.sz.mem_basis),
                    i64::from(r.sz.peak_par),
                    i64::from(r.sz.tokens),
                    r.disturbed,
                    &r.sz.work,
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
        (st.graph, st.graph_stored) = super::graph::split(k.graph);
        // what the register does not hold any more goes at the first look
        for machine in st.graph_stored.keys() {
            st.disk.mark_changed(machine);
        }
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
        files: &[forseti::passkey::TreeFile],
        now: u64,
        max_age: Option<u64>,
    ) -> jb::Later<Option<Vec<String>>> {
        let facts = Self::key_facts_of(st, &id.arch);
        st.store
            .green_later(id, tree_key, files, now, max_age, facts)
    }

    /// The units of traced stage ID at TREE_KEY that are green by the whole-tree pass and not by a manifest
    /// ([`jb::Store::green_by_tree_later`]): the rule `jobs green` names for them.
    pub(super) fn green_by_tree_in(
        &self,
        st: &mut Core,
        id: &forseti::stage::StageId,
        tree_key: &str,
        files: &[forseti::passkey::TreeFile],
    ) -> jb::Later<Option<Vec<String>>> {
        let facts = Self::key_facts_of(st, &id.arch);
        st.store.green_by_tree_later(id, tree_key, files, facts)
    }

    /// The passes that answer stage ID at TREE_KEY whole ([`jb::Store::reuse_later`]).
    pub(super) fn reuse_in(
        &self,
        st: &mut Core,
        id: &forseti::stage::StageId,
        tree_key: &str,
        files: &[forseti::passkey::TreeFile],
    ) -> jb::Later<Option<jb::Reused>> {
        let facts = Self::key_facts_of(st, &id.arch);
        st.store.reuse_later(id, tree_key, files, facts)
    }

    /// The pass that answers a check's job in place of a run: [`Queue::reuse`], unless the check asks for a fresh run
    /// (FRESH) or the job is a timing job (TIMING), which a pass never answers. Whose pass it is lies in the stage's
    /// identity (its role): a gate's stage is answered by a gate's passes and an author's by an author's.
    pub(super) fn reusable_in(
        &self,
        st: &mut Core,
        id: &forseti::stage::StageId,
        tree_key: &str,
        files: &[forseti::passkey::TreeFile],
        fresh: bool,
        timing: bool,
    ) -> jb::Later<Option<jb::Reused>> {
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

    /// The [`forseti::MAC_ID`] feature that every Mac runner offers. None: there is no Mac runner, one offers none (not
    /// probed, or it does not say its Command Line Tools version), or two differ: then no record answers a Mac stage.
    pub(super) fn mac_id_in(&self, st: &mut Core) -> Option<String> {
        let mut one: Option<&String> = None;
        for r in st.runners.values().filter(|r| r.r.os == Os::Macos) {
            let id = r.features.iter().find(|f| f.starts_with(forseti::MAC_ID))?;
            if one.replace(id).is_some_and(|other| other != id) {
                return None;
            }
        }
        one.cloned()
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

    /// MACHINE's link timers (`jobs.sizing.link`) as the settings say now: a new link to it starts with them.
    pub fn link_of(&self, machine: &str) -> forseti::sizing::Link {
        self.local.sizing_of(machine).link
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
        if let Some(n) = spec.needs.iter().find(|n| !st.store.holds(&n.0)) {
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
            pending: None,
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
    pub(super) fn enter_in(&self, b: &saman::Blocking, st: &mut Core, s: Submit, now: u64) -> bool {
        self.enter_once_in(b, st, s, None, now)
    }

    /// [`enter_in`](Self::enter_in) of a REQUEST that may come again ([`Store::enter_once`]).
    pub(super) fn enter_once_in(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        mut s: Submit,
        request: Option<&Request>,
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
        let fx = st.store.enter_once(j, s.inputs.as_ref(), request, &ctx);
        let mut out = vec![];
        let entered = match fx {
            Ok(fx) => {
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

#[cfg(test)]
mod tests;
