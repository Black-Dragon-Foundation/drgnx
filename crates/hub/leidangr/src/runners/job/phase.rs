//! A job's one state: its [`Phase`], with its reason as data. Text is rendered from it ([`super::render`]), never
//! stored.

use super::super::queue::Placement;
use forseti::{JobSpec, Priority, Verdict, WaitReason};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Where an attempt runs: this machine, or a runner.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Site {
    Local,
    Runner(String),
}

impl Site {
    /// The machine's name as rows show it (`local`, or the runner's).
    pub fn name(&self) -> &str {
        match self {
            Site::Local => super::super::queue::LOCAL,
            Site::Runner(r) => r,
        }
    }
}

/// How a machine's refusal of a job ends.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Class {
    /// By itself (room frees, a link comes back, the head starts).
    Transient,
    /// Only when the user runs the command it carries (`ratatoskr runner unbench r1`).
    NeedsUser(String),
    /// Never, for this job (trust, the OS, a pin elsewhere, an artifact on a gone runner).
    Never,
}

/// One machine's refusal of a job now: why, how it ends, and when the machine was last heard from (none: this machine,
/// or never).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Refusal {
    pub machine: String,
    pub reason: WaitReason,
    pub class: Class,
    pub last_seen: Option<u64>,
}

impl Refusal {
    /// The machine refuses only while the jobs it runs or holds for take its room (memory, slots, the head's
    /// reservation, a drain, its island, threads, disk bandwidth, an output folder, the job's last attempt): each of
    /// those has its own time box, and their ends free it, so the wait needs no limit of its own. The same holds while the
    /// hub's own store or file work is behind.
    pub fn bounded_by_others(&self) -> bool {
        self.class == Class::Transient
            && matches!(
                self.reason,
                WaitReason::NoRoom { .. }
                    | WaitReason::OverCeiling { .. }
                    | WaitReason::HeadProtection(_)
                    | WaitReason::IslandBusy
                    | WaitReason::DrainWaits
                    | WaitReason::Threads
                    | WaitReason::Busy
                    | WaitReason::NoPull
                    | WaitReason::PriorityRoom { .. }
                    | WaitReason::PausedFirst(_)
                    | WaitReason::OutputBusy { .. }
                    | WaitReason::MergeWaiting { .. }
                    | WaitReason::StoreBehind { .. }
                    | WaitReason::LastAttempt { .. }
                    | WaitReason::LogAside
                    | WaitReason::DiskLimit { .. }
            )
    }
}

/// Why a job that waited goes back to the queue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Requeue {
    RunnerLost,
    Preempted,
    Refused,
    /// Its runner refused the offer with a wait (no room, a disk pass): before any admission, so the
    /// offer was no start and the job keeps its attempt number ([`super::store::Store::apply`]). Rows an older hub wrote
    /// say it so, with no reason; [`Requeue::WaitedFor`] names it.
    Waited,
    /// [`Requeue::Waited`], with the runner's reason named (`disk-read-only`, `no-room`): what `jobs why` and the hub's log
    /// show of the refusal.
    WaitedFor(String),
    Moved,
    Evicted,
    /// The hub restarted while its launch here was starting, and no process of it lived: it never ran.
    NotStarted,
    /// Its attempt ended `oom` and the re-run rule gives a strictly larger next attempt ([`forseti::rerun`]); counted
    /// apart from evictions and from the attempt count.
    Oom,
    /// Its runner's controller shed it ([`forseti::Verdict::Shed`]): the machine was short of memory, not the job at
    /// fault. It runs again when the machine takes it; the jobs that need it go on waiting.
    Shed,
    /// Its attempt failed after the controller froze it: it runs once more, exempt from the retry limits and counted as
    /// no fail (allocator design, 5.3.5; [`super::transition::freeze_rerun`]).
    AfterFreeze,
    /// The progress guard stopped its attempt as `stuck (stall)` (no new output, CPU or IO for the stall limit: a download
    /// that stands still): an artifact build runs once more, as a peer that stalls once may not the second time
    /// ([`super::transition::stall_retry`]).
    Stalled,
    /// Its tool compiled, and it starts from its build's result: its runner stopped it. It runs one time more, as a build
    /// with a build's reservation ([`super::transition::as_build`]).
    AsBuild,
    /// The machine the job ran on started again (its freezer and its unit are gone) while the attempt was frozen: it runs
    /// again as a new attempt, no strike ([`super::transition`]).
    Rebooted,
    /// The hub restarted (an update) while the job waited in the queue: it stays queued, and says so until the next place
    /// pass reads the machines again.
    HubRestarted,
    /// Its attempt ended `infra: setup` (the attempt could not start on a runner that is otherwise healthy: a slow podman
    /// under load): it goes back to the queue, no strike for the runner, up to `jobs.sizing.infra-setup-max`
    /// times ([`super::transition::infra_retry`]).
    Setup,
    /// Its artifact build was killed on the runner's side (the reason it ended with: `killed`, `killed from outside:
    /// WHO`, `oomd/killed`): it goes back to the queue on the count of [`Requeue::Setup`]
    /// ([`super::transition::infra_retry`]).
    Killed(String),
    /// Its runner stopped it because the disk was under its stop floor (`infra: disk`): that says nothing of the job. It
    /// waits for space, on the count of [`Requeue::Setup`] ([`super::transition::infra_retry`]).
    DiskFull,
}

/// Why a job is held before it may be placed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Held {
    /// The jobs it needs, not all ended.
    Needs(Vec<String>),
    /// A path it holds exclusively is held by HOLDER.
    StatePath { path: PathBuf, holder: String },
    /// Placement chose MACHINE for it; the artifacts it uses named in WAITS are made present there first (artifact
    /// placement spec §5.3): a copy or a build of each runs.
    Inputs { machine: String, waits: Vec<String> },
    /// BY paused it at AT (`jobs pause`): placement skips it until `jobs resume`, whatever the machines have. It has no
    /// deadline of its own: it waits for the user. NEEDS are the jobs it still waits for (paused from [`Held::Needs`]):
    /// their ends still come to it, and `jobs resume` holds it for the ones left.
    Paused {
        by: String,
        at: u64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        needs: Vec<String>,
    },
}

impl Held {
    /// The jobs that it waits for and that have not ended: of [`Held::Needs`], and of a [`Held::Paused`] dependent.
    pub fn needs(&self) -> &[String] {
        match self {
            Held::Needs(n) | Held::Paused { needs: n, .. } => n,
            Held::StatePath { .. } | Held::Inputs { .. } => &[],
        }
    }
}

/// Why a job that may be placed is not placed yet.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Why {
    /// Not looked at yet: entered, restored, or requeued (for its reason).
    New(Option<Requeue>),
    /// Behind a higher priority.
    Behind(Priority),
    /// A whole-machine run's drain holds machine M (the run itself waits for M to empty).
    Drain(String),
    /// The whole-machine run's drain of machine M gave up (M didn't empty in its bound): it starts again later.
    DrainGaveUp(String),
    /// The user's answer is pending on a card (an allow-list entry): it has no deadline.
    Card(WaitReason),
    /// Every machine, this one included, with why it refuses the job now.
    Machines(Vec<Refusal>),
}

impl Why {
    /// The wait ends when jobs ahead of it end (a machine's room, a room kept for another job, a drain): it has no deadline
    /// (`jobs.wait-limit` bounds only a wait that may never be met: a gap, a priority ahead, a machine that never
    /// comes, a refusal no card answers).
    pub fn bounded_by_others(&self) -> bool {
        match self {
            Why::Drain(_) => true,
            Why::Machines(each) => each.iter().any(Refusal::bounded_by_others),
            Why::New(_) | Why::Behind(_) | Why::DrainGaveUp(_) | Why::Card(_) => false,
        }
    }

    /// The wait is for the user's resume: a machine refuses because the user paused it (`runner pause`) and no other
    /// machine's refusal ends by itself, so only the user's command ends it. It has no deadline and the job never ends
    /// for it.
    pub fn awaits_switch(&self) -> bool {
        match self {
            Why::Machines(each) => {
                each.iter().any(|r| r.reason == WaitReason::PausedByUser)
                    && !each
                        .iter()
                        .filter(|r| r.reason != WaitReason::PausedByUser)
                        .any(|r| r.class == Class::Transient)
            }
            _ => false,
        }
    }

    /// The wait has a deadline: neither a card (the user's answer), nor the user's switch, nor one the jobs ahead bound.
    pub fn has_deadline(&self) -> bool {
        !matches!(self, Why::Card(_)) && !self.awaits_switch() && !self.bounded_by_others()
    }
}

/// Who stopped a job, and when.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stop {
    pub by: By,
    pub at: u64,
}

/// Who stopped a job. A name is kept as its string, as each row before the second case has it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum By {
    /// The user, a session or the hub, by its name.
    Named(String),
    /// The hub: stage STAGE of its check (job JOB) says that the tree does not compile, so this one would say the same
    /// ([`crate::runners::check::PackJob::compiles`]).
    DoesNotCompile { stage: String, job: String },
}

impl From<&str> for By {
    fn from(name: &str) -> Self {
        By::Named(name.into())
    }
}

impl From<&String> for By {
    fn from(name: &String) -> Self {
        By::Named(name.clone())
    }
}

impl std::fmt::Display for By {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            By::Named(n) => f.write_str(n),
            By::DoesNotCompile { stage, job } => write!(
                f,
                "the hub: the tree does not compile (`{stage}`, job {job})"
            ),
        }
    }
}

/// How a job ended, besides its verdict.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum How {
    /// It ran to its verdict there.
    Ran(Site),
    /// The user (or the hub, for its own reason) stopped it.
    Cancelled(Stop),
    /// A job it needed ended without passing.
    Need { job: String, verdict: Verdict },
    /// Every machine refuses it until the user acts, or for good: each with its command.
    NoMachine(Vec<Refusal>),
    /// An artifact it uses could not be made: INPUT's download or build, job JOB, failed; LAST is the last line of that
    /// job's output.
    InputFailed {
        input: String,
        job: String,
        last: Option<String>,
    },
    /// It waited past its limit (`jobs.wait-limit`, or its own time box): each machine with its last-seen time.
    WaitedPast {
        limit_s: u64,
        machines: Vec<Refusal>,
    },
    /// The user denied its card.
    Denied(WaitReason),
    /// Its runner went, and it could not run again.
    Lost(String),
    /// The build that it starts from was lost too often (`jobs.sizing.build-again-max`): WHY names each loss.
    BuildLost { why: String },
    /// The hub restarted and the job could not go on: a runner's health canary, or a server here that never started.
    HubRestarted,
    /// The hub restarted while it ran here, and the kernel no longer had its process ([`Lost`]).
    ProcessLost(Lost),
    /// It ended `oom` and no larger attempt is left to run ([`forseti::OomEnd`]): the machine cannot give more, or the
    /// mode's re-runs are used.
    Oom(forseti::OomEnd),
}

/// What a job that ran and did not pass failed with, as data: the step, the exit, the words it left. Kept in its [`End`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Failure {
    /// Step STEP of STEPS ended with EXIT (none: a signal, or none left), or SIGNAL. TAIL: the last lines of its output.
    Step {
        step: u32,
        steps: u32,
        exit: Option<i32>,
        signal: Option<i32>,
        tail: Vec<String>,
    },
    /// The tree does not compile, as LINE, the last line of its output, says by its preset's `compile-errors`; EXIT and TAIL
    /// as in a step.
    DoesNotCompile {
        line: String,
        exit: Option<i32>,
        tail: Vec<String>,
    },
    /// The same for a fetch artifact's download; HOSTS are the hosts its network reaches.
    Fetch {
        hosts: Vec<String>,
        step: u32,
        steps: u32,
        exit: Option<i32>,
        tail: Vec<String>,
    },
    /// Its tests ran: RAN of them, FAILED did not pass, FIRST names the first failing ones.
    Tests {
        ran: u32,
        failed: u32,
        first: Vec<String>,
    },
    /// The machine or the hub failed it: a short CLASS (`setup`, `proxy`, `stuck`) and the DETAIL in words.
    Infra { class: String, detail: String },
    /// It ran past its time box.
    TimedOut { limit_s: u64 },
}

/// The most lines, and the most bytes, of output a [`Failure`] keeps.
pub const TAIL_LINES: usize = 20;
pub const TAIL_BYTES: usize = 4096;

/// The last [`TAIL_LINES`] lines of LINES that fit in [`TAIL_BYTES`] together (the first line that does not fit ends the
/// tail, so a line is never cut).
pub fn tail_of(lines: &[String]) -> Vec<String> {
    let mut kept: Vec<String> = vec![];
    let mut bytes = 0;
    for l in lines.iter().rev().take(TAIL_LINES) {
        if bytes + l.len() > TAIL_BYTES {
            break;
        }
        bytes += l.len();
        kept.push(l.clone());
    }
    kept.reverse();
    kept
}

/// A job's end: kept in the store for `jobs.ended-days`, never changed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct End {
    pub verdict: Verdict,
    pub at: u64,
    pub how: How,
    /// What a job that ran and did not pass failed with. Always set for `How::Ran` and a verdict that is not a pass (the
    /// store's transition fills a missing one from the verdict); none for every other end, and for a row an older hub
    /// wrote.
    #[serde(default)]
    pub failure: Option<Failure>,
    /// What the job's compiler cache did for it (hits and misses), as its runner read them after the job: written in the
    /// verdict's transition with the rest of the end; none for a job with no cache stats, and for a row an older hub wrote.
    #[serde(default)]
    pub cache: Option<CacheStats>,
    /// The phases of the attempt as its runner measured them (`result.json`'s `phases`), kept with the end; none for a job
    /// with no runner, and for a row an older hub wrote. The hub's own phases are read off the phase history
    /// ([`super::phase_rows`]), never kept here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub phases: Vec<forseti::phase_row::PhaseRow>,
}

impl End {
    /// The runner it ran on; none: it did not run on one.
    pub fn runner(&self) -> Option<&str> {
        match &self.how {
            How::Ran(Site::Runner(name)) => Some(name),
            _ => None,
        }
    }

    /// The stage and the job that said that the tree does not compile, when this job did not run, or was stopped, for that
    /// ([`By::DoesNotCompile`]): it is no red and no pass, and its machine did not fail.
    pub fn not_run(&self) -> Option<(&str, &str)> {
        match &self.how {
            How::Cancelled(Stop {
                by: By::DoesNotCompile { stage, job },
                ..
            }) => Some((stage, job)),
            _ => None,
        }
    }

    /// The last non-empty line of the output kept for its failure (a fetch's or a step's tail).
    pub fn last_line(&self) -> Option<&str> {
        let tail = match self.failure.as_ref()? {
            Failure::Fetch { tail, .. }
            | Failure::Step { tail, .. }
            | Failure::DoesNotCompile { tail, .. } => tail.as_slice(),
            Failure::Infra { detail, .. } => std::slice::from_ref(detail),
            _ => return None,
        };
        tail.iter()
            .rev()
            .find(|l| !l.trim().is_empty())
            .map(String::as_str)
    }
}

/// What a job's compiler cache did for it ([`End::cache`]); the runner's own type, as its `result.json` carries it.
pub use sleipnir::jobs::cachestats::CacheStats;

/// Why an attempt is frozen: a typed reason with the numbers it was read at (never free text that may be missing).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FrozenWhy {
    /// The runner's controller froze it (allocator design, 5.3.5): SIGNAL was over its target at PCT percent (none: the
    /// memory alone), and the job needed NEED_MIB. The runner thaws it when the pressure and the memory allow. After
    /// `freeze-max` it goes on whatever they say; on a machine with a user at it, it ends in the one-job kill and a rerun.
    Control {
        need_mib: u64,
        signal: Option<forseti::control::Signal>,
        pct: u32,
        /// A freeze for the disk: the job's disk work then, MB/s; none: another freeze, or it was not measured.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        disk_mbs: Option<u64>,
    },
    /// BY paused the running attempt (`jobs pause`): only `jobs resume` lets it go on, never the calm of the memory.
    User { by: String },
    /// The runner's controller froze it to make room for a waiting job of priority FOR_PRIO (the priority-room design):
    /// it needed NEED_MIB. It thaws when that job no longer waits and the memory allows it, or at `freeze-max`; it is
    /// never killed for priority.
    Priority {
        need_mib: u64,
        for_prio: forseti::Priority,
    },
}

impl FrozenWhy {
    /// Whether the clock ends the job at the freeze's deadline: not a pause by the user, which lasts until the user ends it.
    pub fn has_deadline(&self) -> bool {
        !matches!(self, FrozenWhy::User { .. })
    }

    /// The reason as `jobs why` shows it.
    pub fn text(&self) -> String {
        match self {
            FrozenWhy::User { by } => format!("paused by {by}"),
            FrozenWhy::Control {
                signal: Some(forseti::control::Signal::IoFullSystem),
                disk_mbs: Some(mbs),
                ..
            } => format!(
                "paused by its runner: the disk was full of its work ({mbs} MB/s); it goes on when the disk is calm"
            ),
            FrozenWhy::Control {
                signal: Some(forseti::control::Signal::IoFullSystem),
                pct,
                ..
            } => format!(
                "paused by its runner: the disk was full of work ({pct}%); it goes on when the disk is calm"
            ),
            FrozenWhy::Control { signal, pct, .. } => {
                let read = signal
                    .map(|s| format!(" ({} pressure {pct}%)", s.pressure_name()))
                    .unwrap_or_default();
                format!(
                    "paused by its runner: the memory was short{read}; it goes on when its memory fits again"
                )
            }
            FrozenWhy::Priority { for_prio, .. } => format!(
                "paused by its runner for a waiting P{} job; it goes on when that job has its room and its own memory \
                 fits",
                for_prio.number()
            ),
        }
    }
}

/// A freeze as the hub keeps it while the attempt's link is lost ([`Phase::Detached::kept`]): when it began, the end of its
/// time box (which counts through the freeze and the loss) and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kept {
    pub since: u64,
    pub deadline: u64,
    pub why: FrozenWhy,
}

/// A job's phase: the only state a job has.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Phase {
    Held(Held),
    /// May be placed; waits for WHY since SINCE, until DEADLINE (none: a card, which waits for the user).
    Ready {
        why: Why,
        since: u64,
        deadline: Option<u64>,
    },
    /// Placed on SITE as ATTEMPT at SINCE, and stored before its launch here or its offer to a runner: the start may have
    /// left or not. UNIT is the id of its start row (`<job>.<attempt>`), which a launch here carries in its unit's name. The
    /// launch or the offer, once out, makes it [`super::Event::Started`] (running here, offered there).
    Starting {
        site: Site,
        attempt: u32,
        since: u64,
        unit: String,
    },
    /// Offered to RUNNER as ATTEMPT; not admitted yet.
    Offered {
        runner: String,
        attempt: u32,
    },
    Running {
        site: Site,
        attempt: u32,
    },
    /// Its runner can't be heard; the attempt keeps running there for its grace. When that ends is the attempt's own fact
    /// (`attempts::AttemptState::Detached`): this phase means that the attempt protocol holds the attempt open, or that the
    /// rows of its log are being read before the job goes back to the queue (`queue::row_reads`).
    Detached {
        runner: String,
        attempt: u32,
        /// When it could not be heard any more (seconds since the epoch; 0 in a row an older hub wrote).
        #[serde(default)]
        since: u64,
        /// The freeze its attempt was under when the link was lost: only what the hub's deadline needs (its start and the end
        /// of its time box). Whether it is frozen still is the runner's, told by its next hello ([`super::Event::Reattached`]).
        #[serde(default)]
        kept: Option<Kept>,
    },
    /// Frozen on SITE for WHY (the freezer holds its processes; the unit and its room stay) since SINCE. At DEADLINE (seconds
    /// since the epoch) it ends `infra: external-load`, unless the user paused it ([`FrozenWhy::has_deadline`]). It goes on when it
    /// thaws, to another runner when it moves, and a stop ends it like a running one (job-sizing design §5.5).
    Frozen {
        site: Site,
        attempt: u32,
        since: u64,
        deadline: u64,
        why: FrozenWhy,
    },
    /// Stopped on SITE; the attempt's end is awaited until SINCE + the stop wait.
    Stopping {
        stop: Stop,
        site: Site,
        attempt: u32,
        since: u64,
    },
    Ended(End),
}

impl Phase {
    /// The phase's word, as the `job` table's `phase` column keeps it.
    pub fn word(&self) -> &'static str {
        match self {
            Phase::Held(_) => "held",
            Phase::Ready { .. } => "ready",
            Phase::Starting { .. } => "starting",
            Phase::Offered { .. } => "offered",
            Phase::Running { .. } => "running",
            Phase::Detached { .. } => "detached",
            Phase::Frozen { .. } => "frozen",
            Phase::Stopping { .. } => "stopping",
            Phase::Ended(_) => "ended",
        }
    }

    pub fn ended(&self) -> Option<&End> {
        match self {
            Phase::Ended(e) => Some(e),
            _ => None,
        }
    }

    /// The machine the job's attempt is on (offered, running, detached or stopping there), or ran on.
    pub fn site(&self) -> Option<Site> {
        match self {
            Phase::Offered { runner, .. } | Phase::Detached { runner, .. } => {
                Some(Site::Runner(runner.clone()))
            }
            Phase::Starting { site, .. }
            | Phase::Running { site, .. }
            | Phase::Frozen { site, .. }
            | Phase::Stopping { site, .. } => Some(site.clone()),
            Phase::Ended(End {
                how: How::Ran(site),
                ..
            }) => Some(site.clone()),
            _ => None,
        }
    }
}

/// What a job is, for the views and for what its end means.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    /// A command the user or a session started.
    Command,
    /// A check's stage.
    Stage,
    /// The build of an artifact (its key in [`Job::builds`]).
    Build,
    /// The copy of an artifact from one machine to another, relayed by the hub (artifact placement spec §6): its
    /// state is the artifact store's `Copying` row, its relay [`crate::runners::artifact::copy::Relay`].
    Copy,
    /// A runner's health check or canary.
    Canary,
    /// The user's server (no time box: the editor's, which run for days): it runs here from its start, is never
    /// placed and takes no room; its running is a wait on the user, who stops it ([`super::Store::serve`]).
    Server,
}

/// What a job placed here holds of this machine while its attempt runs or stops here: its grant, what its history
/// expects of it, and since when. This machine's room in use is the store's jobs here and their rooms, read at every
/// look; the room goes in the transition that sees the process exit, never before.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Room {
    pub reserve_mib: u64,
    pub cores: u32,
    /// Its expected wall time here, seconds.
    pub expected_s: f64,
    /// When it was placed here (seconds since the epoch).
    pub since: u64,
    /// Its effective priority when it was placed (what eviction reads; a consumer's need lifts it at each look).
    pub priority: Priority,
}

/// A job as the store holds it: what it is, and its phase.
/// [`Job::lends`] as a file holds them: a fact of a shape this build does not know is left out, so that it never makes
/// its job unreadable.
fn known_lends<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<(u32, sleipnir::sync::outputs::Lend)>, D::Error> {
    let kept = Vec::<(u32, serde_json::Value)>::deserialize(d)?;
    Ok(kept
        .into_iter()
        .filter_map(|(attempt, fact)| Some((attempt, serde_json::from_value(fact).ok()?)))
        .collect())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub kind: Kind,
    pub session: Option<String>,
    pub own: Priority,
    pub submitted: u64,
    pub spec: JobSpec,
    pub place: Placement,
    /// What the job layer starts it from.
    pub(crate) pending: Option<crate::exec::Pending>,
    /// The key of its frozen inputs (kept whole in `job_input`, [`super::Store::input`]); none: it runs here, in its
    /// worktree as it is.
    pub input: Option<String>,
    /// The artifact key it builds, for a [`Kind::Build`].
    pub builds: Option<String>,
    /// The stage it runs and the tree it runs at, for a check's stage: what its passes are kept under
    /// ([`super::passes`]).
    #[serde(default)]
    pub stage: Option<super::passes::StageRef>,
    /// Why a `shared` runner may not get its overlay (`sync::overlay_for`), scanned once at submit.
    #[serde(default)]
    pub shared_why: Option<String>,
    /// Why it was placed where its attempt runs ([`super::super::queue`]'s `why_placed`); none until placed.
    #[serde(default)]
    pub placed_why: Option<String>,
    /// What it holds here, written by the placing here ([`super::Event::Placed`]'s room) in the same transaction;
    /// none for a job never placed here (a server takes no room).
    #[serde(default)]
    pub room: Option<Room>,
    /// The process of an attempt that runs here in place (a session's, a user's, a server): what the hub needs to find it
    /// again after a restart and to stop it. Written by [`super::Event::Launched`] when the process starts.
    #[serde(default)]
    pub proc: Option<Proc>,
    /// The exit code of the process that ran here (a runner's verdict has none): written before the job's end.
    #[serde(default)]
    pub exit: Option<i32>,
    /// The grant of each attempt that ended `oom`, oldest first: the re-run rule's memory, so a restart neither repeats
    /// an attempt nor resets the count (job-sizing design §5.6). Not the attempt counter: that is `attempt`.
    #[serde(default)]
    pub oom_grants: Vec<forseti::OomGrant>,
    /// How many attempts its runners shed: at `evict-max` the job is protected (no runner sheds it again, and its `oom`
    /// ends it), one more ends the job, and a restart keeps the count.
    #[serde(default)]
    pub evictions: u32,
    /// How many attempts the progress guard stopped as `stuck (stall)` and the job ran again for
    /// ([`super::transition::stall_retry`]): a restart keeps the count, so the job is run once more at most.
    #[serde(default)]
    pub stalls: u32,
    /// How many attempts ended `infra: setup` and the job went back to the queue for
    /// ([`super::transition::infra_retry`]): a restart keeps the count, so a job is sent back at most
    /// `jobs.sizing.infra-setup-max` times, and the next such end fails it typed.
    #[serde(default)]
    pub infra_requeues: u32,
    /// What its runner read when it last stopped the job for a full disk ([`super::Event::DiskFull`]), with the most that
    /// one of its runs had written: the need of the next run ([`Job::disk_need_mib`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_full: Option<forseti::disk::hold::Full>,
    /// The attempt the runner's controller last froze (its `froze`); a fail of that attempt runs once more
    /// ([`super::transition::freeze_rerun`]).
    #[serde(default)]
    pub frozen_attempt: Option<u32>,
    /// How many times the job ran again after a fail that followed a freeze: once at most.
    #[serde(default)]
    pub freeze_reruns: u32,
    /// What each attempt's runner said it did for the job's outputs, by attempt number ([`Event::Lent`]): the fact `jobs why`
    /// shows. Kept with the job, in the transaction of the attempt's end, so it outlives the attempt's own record.
    #[serde(default, deserialize_with = "known_lends")]
    pub lends: Vec<(u32, sleipnir::sync::outputs::Lend)>,
    /// The red ends of a [`Kind::Build`] before its last start, one for each tree, oldest first ([`Job::red_ends`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reds: Vec<RedEnd>,
    /// The two words of its pack that an ended job is still asked for ([`Job::drop_work`]); none while it goes on, and
    /// for a job that had no pack.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<PackWords>,
    pub attempt: u32,
    pub phase: Phase,
}

/// The stage name and the compile word of a job's pack ([`crate::runners::check::PackJob::stage`] and `compiles`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackWords {
    pub stage: String,
    pub compiles: String,
}

/// A build that ended red: the tree it ran on, and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedEnd {
    /// The key of the inputs it ran on ([`Job::input`]).
    pub input: Option<String>,
    /// The last line of its output, as [`End::last_line`] gives it.
    pub error: String,
}

/// How many trees' red ends a build keeps: one more drops the oldest, and that tree may build it one more time.
pub const RED_ENDS: usize = 32;

/// A process that runs on this machine, in place: its pid and start time (a reused pid is never taken for it), its
/// process group and the boot it started in, its transient unit, its relay's sidecar and whether its keys are the hub's,
/// and the graph entity that records it. jobs.db is the one store of a job's process: a restarted hub's job store asks
/// the kernel about it ([`super::adopt`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Proc {
    pub pid: i32,
    pub start_time: u64,
    /// Its process group (the job's process leads its own group).
    #[serde(default)]
    pub pgid: i32,
    /// The kernel's boot id when it started: another boot's process is gone (a row without one is too).
    #[serde(default)]
    pub boot_id: String,
    pub unit: Option<String>,
    /// A networked job's sidecar (its container name): a restarted hub ends such a job rather than adopting it.
    pub relay: Option<String>,
    /// A keyed job: its key socket and its log's redactor are this hub's, so a restarted hub ends it rather than adopting it.
    pub keyed: bool,
    /// The graph entity (`exec:...`), once recorded.
    pub entity: Option<String>,
    /// When the process started (seconds since the epoch).
    pub at: f64,
}

/// What the kernel says of a job's process when the hub starts again ([`super::adopt::found`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Found {
    /// Its process lives, with its recorded start time, in this boot: the job is adopted.
    Alive,
    /// Its process is gone and left its own whole exit file: a running job stays as it is until the job layer ends it by
    /// that file; any other phase takes it as [`Lost::ProcessGone`].
    Exited,
    /// Its process is gone, and its wrapper never had the word to start: nothing of the job ran. A job of a plain launch
    /// goes back to the queue, however far its record went.
    NotStarted,
    /// Its process is gone: the job ends (or runs again) with this reason.
    Lost(Lost),
}

/// Why a restarted hub does not find a job's process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Lost {
    /// No process with its pid and start time lives (it ended, or its pid is another process's now; that one is never
    /// signalled).
    ProcessGone,
    /// The machine started again since: its boot id is not this boot's.
    Rebooted,
    /// Its process is gone, and its time box ended while no hub ran: what holds the limit without the hub (its scope's
    /// `RuntimeMaxSec`) ended it at the latest.
    TimeBoxOver,
}

impl Phase {
    /// Held or ready: not placed yet.
    pub fn queued(&self) -> bool {
        matches!(self, Phase::Held(_) | Phase::Ready { .. })
    }

    /// The runner an attempt of the job is on now (offered, running, detached or stopping there).
    pub fn runner(&self) -> Option<&str> {
        match self {
            Phase::Offered { runner, .. } | Phase::Detached { runner, .. } => Some(runner),
            Phase::Starting {
                site: Site::Runner(r),
                ..
            }
            | Phase::Running {
                site: Site::Runner(r),
                ..
            }
            | Phase::Frozen {
                site: Site::Runner(r),
                ..
            }
            | Phase::Stopping {
                site: Site::Runner(r),
                ..
            } => Some(r),
            _ => None,
        }
    }

    /// Its attempt runs here now (starting, running or stopping).
    pub fn here(&self) -> bool {
        matches!(
            self,
            Phase::Starting {
                site: Site::Local,
                ..
            } | Phase::Running {
                site: Site::Local,
                ..
            } | Phase::Frozen {
                site: Site::Local,
                ..
            } | Phase::Stopping {
                site: Site::Local,
                ..
            }
        )
    }
}

impl Job {
    /// The disk that must be free over the stop floor for its next run, MiB: what its pack declares, and at least what a run
    /// had written when its runner stopped it for a full disk.
    pub fn disk_need_mib(&self) -> u64 {
        let wrote = self.disk_full.map_or(0, |f| f.wrote_mib);
        wrote.max(u64::from(self.spec.disk_gib) * 1024)
    }

    /// What only a run needs goes at the job's end, from the memory and from the row: its pack (the biggest part of a
    /// stage's record). Its words stay.
    pub fn drop_work(&mut self) {
        self.place.start_on = None;
        if let Some(p) = self.place.pack.take() {
            self.words = Some(PackWords {
                stage: p.stage,
                compiles: p.compiles,
            });
        }
    }

    /// Whether the job starts from the result of job BUILD.
    pub fn starts_from(&self, build: &str) -> bool {
        let from = self.spec.derived.start_from.as_ref();
        from.is_some_and(|f| f.job == build)
    }

    /// The runner that has the result the job starts from, when NEED is its build and ended as END on one.
    pub fn result_on(&self, need: &str, end: &End) -> Option<String> {
        let runner = end.runner().filter(|_| self.starts_from(need))?;
        Some(runner.to_string())
    }

    /// The result of job LOST, which the job starts from, is lost for WHY: it starts from that of job AGAIN.
    pub(super) fn build_again(&mut self, lost: &str, again: &str, why: forseti::results::Gone) {
        if let Some(f) = &mut self.spec.derived.start_from {
            f.job = again.to_string();
        }
        self.spec.needs.retain(|n| n.0 != lost && n.0 != again);
        self.spec.needs.push(forseti::JobId(again.to_string()));
        self.place.needs.retain(|n| n != lost && n != again);
        self.place.needs.push(again.to_string());
        if let Some(s) = &mut self.place.start_on {
            s.on = None;
            s.lost.push(why);
        }
    }

    /// The name of the stage it runs; none for a job with no pack.
    pub fn stage_name(&self) -> Option<&str> {
        let pack = self.place.pack.as_ref().map(|p| p.stage.as_str());
        pack.or(self.words.as_ref().map(|w| w.stage.as_str()))
    }

    /// What says that two stages compile the same ([`crate::runners::check::PackJob::compiles`]); empty: nothing.
    pub fn compiles(&self) -> &str {
        let pack = self.place.pack.as_ref().map(|p| p.compiles.as_str());
        pack.or(self.words.as_ref().map(|w| w.compiles.as_str()))
            .unwrap_or_default()
    }

    /// Who said that the job's tree does not compile, when the job ended for that: this job, or the one it was stopped for.
    /// A job that needs this one cannot run then, and nothing but the code is the cause.
    pub fn no_tree(&self) -> Option<By> {
        let end = self.phase.ended()?;
        if let Some((stage, job)) = end.not_run() {
            return Some(By::DoesNotCompile {
                stage: stage.into(),
                job: job.into(),
            });
        }
        let stage = self.stage_name()?;
        matches!(end.failure, Some(Failure::DoesNotCompile { .. })).then(|| By::DoesNotCompile {
            stage: stage.to_string(),
            job: self.id.clone(),
        })
    }

    /// The artifact keys the job uses: it runs only where every one of them is.
    pub fn uses(&self) -> Vec<String> {
        self.spec
            .artifacts
            .iter()
            .map(|a| a.key.0.clone())
            .collect()
    }

    /// The red ends of this build, the one it is at now with those before it: at most [`RED_ENDS`], one for each tree,
    /// oldest first.
    pub fn red_ends(&self) -> Vec<RedEnd> {
        let mut reds = self.reds.clone();
        if let Phase::Ended(end) = &self.phase
            && self.kind == Kind::Build
            && end.verdict == Verdict::Red
        {
            reds.retain(|r| r.input != self.input);
            reds.push(RedEnd {
                input: self.input.clone(),
                error: end.last_line().unwrap_or("red").to_owned(),
            });
            let over = reds.len().saturating_sub(RED_ENDS);
            reds.drain(..over);
        }
        reds
    }
}
