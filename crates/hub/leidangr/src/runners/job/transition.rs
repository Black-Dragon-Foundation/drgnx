//! The job's one writer's rule: [`transition`], pure. The store ([`super::store`]) applies its result in one
//! transaction; nothing else changes a job's phase.

use super::phase::{
    By, CacheStats, Class, End, Failure, Found, FrozenWhy, Held, How, Job, Kind, Lost, Phase, Proc,
    Requeue, Room, Site, Stop, Why,
};
use forseti::Verdict;
use forseti::phase_row::PhaseRow;

/// Whether VERDICT is the end of an attempt of JOB that runs once more: the progress guard stopped an artifact's build as
/// `stuck (stall)` (no new output, CPU or IO for its stall limit), the build may run again, and it was not run again for a
/// stall before. A stall of a build is a peer that stood still (a download that hangs); one more run most often meets a
/// peer that answers. The build runs again while its count is under MAX (`jobs.sizing.stall-max`, one by default). The
/// one rule that the transition and the store's count read.
pub fn stall_retry(job: &Job, verdict: &Verdict, max: u32) -> bool {
    job.kind == Kind::Build
        && job.spec.restartable
        && job.stalls < max
        && matches!(verdict, Verdict::Infra(why) if why == forseti::classify::infra::STUCK_STALL)
}

/// Whether VERDICT is the end of an attempt of JOB that goes back to the queue: the attempt could not start on its runner
/// (`infra: setup`, e.g. podman slow under load), which says nothing of the job. Like a lost runner or a preemption it is
/// no end and no strike for the runner; the job may be sent back MAX times (`jobs.sizing.infra-setup-max`, a count,
/// never a time; two by default). The one rule that the transition, the store's count and the queue's strike read.
///
/// An artifact's build that the runner's side killed (`killed`, `killed from outside: WHO`, `oomd/killed`) goes back on
/// the same count: a build makes the same files on each run, so a kill says nothing of it (the runner faults of
/// 2026-12-20: a `hub-grammars` build killed under load failed the check that waited on it). A killed command still
/// ends: its tests may be what made the kill.
///
/// A job that its runner stopped because the disk was under its stop floor (`disk`) goes back too, of any kind: the disk was
/// full of what other jobs need. It is offered when there is space, and the count ends one that fills the disk each time. A
/// job that wrote more than its own `disk_gib` says so in its reason, and ends.
pub fn infra_retry(job: &Job, verdict: &Verdict, max: u32) -> bool {
    use forseti::classify::infra;
    let Verdict::Infra(why) = verdict else {
        return false;
    };
    let killed =
        why == infra::KILLED || why == infra::OOMD_KILLED || why.starts_with(infra::KILLED_OUTSIDE);
    job.spec.restartable
        && !matches!(job.kind, Kind::Server | Kind::Canary)
        && job.infra_requeues < max
        && (why == infra::SETUP || why == infra::DISK || (killed && job.kind == Kind::Build))
}

/// Whether VERDICT is the end of an attempt of JOB that its runner stopped because the tool compiled, although the job
/// starts from its build's result: it runs one time more, as a build. The job then may compile, so it is one time at most.
pub fn as_build(job: &Job, verdict: &Verdict) -> bool {
    forseti::named_start(&job.spec)
        && matches!(verdict, Verdict::Infra(why) if why == forseti::classify::infra::NOT_FRESH)
}

/// Whether VERDICT is the end of an attempt of JOB that runs once more because the runner's controller froze that attempt
/// (allocator design, 5.3.5): a freeze can break what a job waits on (a peer's time-out, a lock's lease), so a fail after
/// one says nothing sure of the job. The rerun is once per job, exempt from the retry limits, and counts as no fail. The
/// one rule that the transition and the store's count read.
pub fn freeze_rerun(job: &Job, verdict: &Verdict) -> bool {
    job.spec.restartable
        && !matches!(job.kind, Kind::Server | Kind::Canary)
        && job.frozen_attempt == Some(job.attempt)
        && job.freeze_reruns == 0
        && matches!(
            verdict,
            Verdict::Red | Verdict::Crash | Verdict::Timeout | Verdict::Suspect(_)
        )
}

/// What a transition needs besides the job and the event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ctx {
    /// The queue's clock, seconds since the epoch.
    pub now: u64,
    /// `jobs.wait-limit`, seconds: how long a job may wait on machines that may still take it.
    pub wait_limit_s: u64,
    /// How long a stopped attempt's end is awaited before the job ends cancelled anyway, seconds.
    pub stop_wait_s: u64,
    /// `jobs.sizing.infra-setup-max` for the job and runner this context is made for ([`infra_retry`]).
    pub infra_setup_max: u32,
    /// `jobs.sizing.stall-max` for the job and runner this context is made for ([`stall_retry`]).
    pub stall_max: u32,
}

/// How long an attempt on a runner keeps its place after a hub restart, until its runner lists it again.
pub const RESTART_GRACE_S: u64 = 600;
/// How long a job may wait on machines that may still take it, by default (`jobs.wait-limit`): an hour.
pub const WAIT_LIMIT_S: u64 = 3600;
/// How long a stopped attempt's end is awaited before its job ends cancelled anyway.
pub const STOP_WAIT_S: u64 = 30;

/// An attempt that ended `oom`: what it had, and the inputs of [`forseti::rerun::next`] (a count only, 5.3.7).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OomRun {
    /// The cap and `{jobs}` the attempt ran with.
    pub grant: forseti::OomGrant,
    /// The most memory a job may be given (MiB).
    pub ceiling_mib: u64,
    /// The most the attempt held, MiB (0: not measured).
    pub peak_mib: u64,
    /// For an attempt that reached its own cap: the largest cap any machine that could take the job gives it.
    pub most_mib: Option<u64>,
    pub mode: forseti::RerunMode,
    /// `oom-rerun-max`.
    pub max: u32,
    /// The job is protected (shed `evict-max` times): the runner did not shed it before the kernel's OOM, so the machine
    /// can not give it what it needs, and its `oom` ends it at once (allocator design, 5.3.5).
    pub protected: bool,
}

/// WHY with the attempt's measured peak, where the runner gave one.
fn measured(mut why: forseti::OomEnd, peak: u64) -> forseti::OomEnd {
    if let forseti::OomEnd::NeedsMoreThanTheMachine { peak_mib, .. } = &mut why {
        *peak_mib = (peak > 0).then_some(peak);
    }
    why
}

/// An attempt its runner's memory ladder evicted: the rule that decides between another run and the end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvictRun {
    /// `evict-max`: after this many evictions the next attempt is a probe; one more eviction (of the probe) ends the job
    /// instead of sending it back to the queue.
    pub max: u32,
    /// What the hub knows of the machine's memory then, for the end's text.
    pub state: String,
}

/// The freeze a frozen phase keeps through a loss of its runner ([`Phase::Detached::kept`]).
fn kept_freeze(p: &Phase) -> Option<super::phase::Kept> {
    match p {
        Phase::Frozen {
            since,
            deadline,
            why,
            ..
        } => Some(super::phase::Kept {
            since: *since,
            deadline: *deadline,
            why: why.clone(),
        }),
        _ => None,
    }
}

/// What a runner reports of an attempt it holds frozen ([`Event::Reattached`]): why, and the seconds of its time box left.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reported {
    pub why: FrozenWhy,
    pub box_left_s: u64,
}

/// What happens to a job.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// A job it needs ended so (the store sends it to every consumer in the same transaction). NO_TREE: that job says that
    /// the tree does not compile ([`Job::no_tree`]).
    NeedEnded {
        job: String,
        verdict: Verdict,
        no_tree: Option<By>,
        /// The runner that it ran on, when it passed on one: a build's result is there.
        ran_on: Option<String>,
    },
    /// The result that it starts from, of job LOST, is lost for WHY: job AGAIN builds it again, and it waits for that one.
    BuildAgain {
        lost: String,
        again: String,
        why: forseti::results::Gone,
    },
    /// The result that it starts from was lost too often: it ends `infra`, with each reason in WHY.
    BuildLost { why: String },
    /// A path it holds exclusively is held by HOLDER: it waits, holding nothing, until the holder lets go.
    Holds {
        path: std::path::PathBuf,
        holder: String,
    },
    /// The holder of a path it holds exclusively let go of it.
    HolderGone,
    /// The tick looked at it and it waits, for WHY.
    Waits(Why),
    /// The tick placed it: started here, or offered to a runner, as ATTEMPT. ROOM: what it holds here (its grant), kept
    /// on the job in the same transaction; none on a runner.
    Placed {
        site: Site,
        attempt: u32,
        room: Option<Room>,
    },
    /// Its runner admitted (or started) the offered attempt.
    Accepted,
    /// The start of its [`Phase::Starting`] attempt is out: launched here, or offered to its runner.
    Started,
    /// Its attempt went back to the queue, for REQUEUE.
    Requeued(Requeue),
    /// Its current attempt ended, with the job's VERDICT over the rows of every attempt, and for one that is not a pass
    /// what it failed with (a missing one is filled from the verdict, so a ran job's end always has it).
    Verdict {
        verdict: Verdict,
        /// The verdict of the attempt alone ([`Verdicts`]): whether it goes back to the queue is decided from this one.
        attempt: Verdict,
        /// The runner of the attempt that ran, when it is not the phase's ([`super::passes::Evidence::ran_on`]).
        ran_on: Option<String>,
        failure: Option<Failure>,
        /// What its compiler cache did for it, as its runner read it; kept in the end.
        cache: Option<CacheStats>,
        /// The phases of its attempt as its runner measured them; kept in the end.
        phases: Vec<PhaseRow>,
    },
    /// Its current attempt ended `oom` ([`OomRun`]): it goes back to the queue larger, or it ends `oom` for its reason.
    Oom(OomRun),
    /// Its current attempt was evicted by its runner's memory ladder ([`EvictRun`]): the machine was short of memory, which
    /// says nothing of the job. It goes back to the queue, counted, until `evict-max` evictions end it `evicted`.
    Evicted(EvictRun),
    /// Its running attempt is frozen for WHY: a fact (the runner froze it at once for safety and says so; on the hub's own
    /// machine the ladder proposed it and the hub's freeze follows as an effect). DEADLINE: the end of its time box.
    Froze { why: FrozenWhy, deadline: u64 },
    /// Its frozen attempt is let go on (the machine is calm again): decided by the store's writer only.
    Thawed,
    /// BY (`jobs pause`) pauses it: a queued job is held, a running one here is frozen, one on a runner is asked to freeze
    /// ([`Effect::FreezeAsk`]) and is `Frozen` when its runner says so (`Froze` with BY).
    Paused { by: String },
    /// `jobs resume`: a paused job is queued again, a user-frozen attempt goes on.
    Resumed,
    /// Its runner can't be heard: GRACE_UNTIL when its attempt keeps running there, none when it ends with the link.
    LinkLost { grace_until: Option<u64> },
    /// Its runner listed the detached attempt again. FROZEN: the runner's own report of whether it holds the attempt frozen
    /// (`hello-ok`'s list): the one source of that fact after a loss, so the phase follows it, never the hub's guess.
    Reattached { frozen: Option<Reported> },
    /// The detached attempt's grace ended.
    GraceEnded,
    /// The user (or the hub) stops it.
    Stop(Stop),
    /// The user answered its card.
    CardAnswered(bool),
    /// The clock moved: deadlines, graces and stop waits.
    Clock,
    /// The hub started again; FOUND: what the kernel says of its process here ([`super::adopt`]): alive (adopted), or lost
    /// with its reason. A job with no process here takes it too, and ignores it.
    HubRestarted { found: Found },
    /// Its process started here: the store keeps it as the job's [`Job::proc`], what a restarted hub finds it by and stops
    /// it by. Its phase doesn't change.
    Launched(Proc),
    /// Its process here exited with this code (none: a signal, or never started): kept as [`Job::exit`] before the
    /// verdict that ends the job. Its phase doesn't change.
    Exited(Option<i32>),
    /// What the runner did for attempt ATTEMPT's outputs (its result's `lend`: the folders it lent, warm or cold, and the
    /// rule that chose each, or why it built in folders of its own): kept as one of the job's [`Job::lends`], in the
    /// transaction beside its end, so `jobs why` shows it after the attempt is forgotten, whatever the end. Its phase
    /// doesn't change.
    Lent {
        attempt: u32,
        fact: sleipnir::sync::outputs::Lend,
    },
    /// What its runner read when it stopped the attempt for a full disk (its result's `disk_full`): kept as
    /// [`Job::disk_full`] before the verdict that sends the job back or ends it. Its phase doesn't change.
    DiskFull(forseti::disk::hold::Full),
    /// Placement chose MACHINE for it, and the artifacts it uses named in WAITS are made present there first: it is held
    /// there ([`Held::Inputs`]); held already, WAITS is what is left.
    HoldInputs { machine: String, waits: Vec<String> },
    /// The artifacts it was held for are present on its machine, or a way to one went and the machines are costed
    /// again: it is placed again.
    InputsReady,
    /// The artifact INPUT it uses could not be made (its fetch or build job JOB ended red): it ends `infra`, naming the
    /// input and the last line of the error LAST. No machine is at fault, so no machine is named.
    InputFailed {
        input: String,
        job: String,
        last: Option<String>,
    },
}

impl Event {
    /// A verdict with no failure of its own: a pass, or an end whose reason the store fills from the verdict. The job's is
    /// the attempt's.
    pub fn verdict(verdict: Verdict) -> Event {
        Event::Verdict {
            attempt: verdict.clone(),
            verdict,
            ran_on: None,
            failure: None,
            cache: None,
            phases: vec![],
        }
    }
}

/// The two verdicts of an attempt's end. They differ only when the attempt passed and a row of an attempt before it did
/// not: the job is red then, and the attempt, its runner and its retry are judged by the pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdicts {
    /// What the attempt that ended did: whether it goes back to the queue, and whether its runner has a strike.
    pub attempt: Verdict,
    /// What the job's end says, over the rows of every attempt.
    pub job: Verdict,
}

/// An attempt whose rows are all of the job's: both verdicts are the one.
impl From<Verdict> for Verdicts {
    fn from(v: Verdict) -> Verdicts {
        Verdicts {
            attempt: v.clone(),
            job: v,
        }
    }
}

/// What the caller carries out once the transition is stored.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Effect {
    /// Cancel ATTEMPT of the job on RUNNER.
    Cancel { runner: String, attempt: u32 },
    /// Stop the job's unit here.
    Kill,
    /// Freeze the job's unit here (the cgroup freezer): the hub's own machine only; a runner froze its attempt before it
    /// said so.
    Freeze { attempt: u32 },
    /// Let the frozen attempt go on: on a runner by a `thaw` frame, here by thawing the unit.
    Thaw { site: Site, attempt: u32 },
    /// Ask RUNNER to freeze ATTEMPT for BY (`freeze` frame): the runner answers with the fact (`froze`).
    FreezeAsk {
        runner: String,
        attempt: u32,
        by: String,
    },
    /// The job ended: its end goes to the job layer and to its consumers.
    Ended(Verdict),
    /// Drop every map keyed by (job, ATTEMPT).
    Forget { attempt: u32 },
}

/// How long JOB may wait on machines: its own time box, at most `jobs.wait-limit`.
pub fn wait_limit(job: &Job, ctx: &Ctx) -> u64 {
    job.spec.timeout_s.min(ctx.wait_limit_s).max(1)
}

/// Whether, at NOW, JOB's scope here has ended it by itself: its time box and the slack are over since its process
/// started. A job with no scope (no systemd) or no time box has nothing that ends it so.
fn box_over(job: &Job, now: u64) -> bool {
    job.spec.timeout_s > 0
        && job.proc.as_ref().is_some_and(|p| {
            p.unit.is_some()
                && now >= p.at as u64 + job.spec.timeout_s + crate::exec::unit::BOX_SLACK_S
        })
}

/// A new wait of JOB at CTX's now, for WHY: a card, or a wait the jobs ahead bound, has no deadline
/// ([`Why::has_deadline`]).
pub fn ready(job: &Job, why: Why, ctx: &Ctx) -> Phase {
    let deadline = why.has_deadline().then(|| ctx.now + wait_limit(job, ctx));
    Phase::Ready {
        why,
        since: ctx.now,
        deadline,
    }
}

/// Whether a verdict lets the jobs that need it go on.
pub fn passed(v: &Verdict) -> bool {
    matches!(v, Verdict::Pass | Verdict::Cached(_))
}

/// How a job ends at NOW because job NEED, which it needs, ended VERDICT, not passed. The tree of NO_TREE does not compile:
/// the job is not run, as each other stage that the hub stops for that. Else the job has no result, and NEED is the
/// reason. The one rule for a need that ends and for one that had ended at the submit.
pub fn failed_need(
    need: &str,
    verdict: &Verdict,
    no_tree: Option<&By>,
    now: u64,
) -> (Verdict, How) {
    match no_tree {
        Some(by) => (
            Verdict::Cancelled,
            How::Cancelled(Stop {
                by: by.clone(),
                at: now,
            }),
        ),
        None => (
            Verdict::Infra(format!("needed job {need} failed")),
            How::Need {
                job: need.to_string(),
                verdict: verdict.clone(),
            },
        ),
    }
}

/// NEEDS with AGAIN, the job that builds again what LOST built, in the place of LOST.
fn with_again(needs: &[String], lost: &str, again: &str) -> Vec<String> {
    let mut left: Vec<String> = needs.to_vec();
    left.retain(|n| n != lost && n != again);
    left.push(again.to_string());
    left
}

fn refused(why: impl Into<String>) -> villa::Error {
    villa::Error::invalid(why.into())
}

/// What a job that ran and did not pass ended with: the failure the attempt told, else one made from the verdict, so a
/// ran job's end always has it. Other ends (a stop, a lost runner, a wait) have none: their [`How`] says it.
fn failure_of_end(
    job: &Job,
    verdict: &Verdict,
    how: &How,
    given: Option<Failure>,
) -> Option<Failure> {
    if given.is_some() || !matches!(how, How::Ran(_)) || passed(verdict) {
        return given;
    }
    Some(match verdict {
        Verdict::Timeout => Failure::TimedOut {
            limit_s: job.spec.timeout_s,
        },
        Verdict::Infra(text) => {
            let class = text
                .split([' ', ':', '('])
                .next()
                .filter(|c| !c.is_empty())
                .unwrap_or("infra");
            let detail = match (&job.disk_full, class) {
                (Some(f), "disk") => disk_full_words(f, job.infra_requeues),
                _ => text.clone(),
            };
            Failure::Infra {
                class: class.into(),
                detail,
            }
        }
        _ => Failure::Step {
            step: 1,
            steps: 1,
            exit: None,
            signal: None,
            tail: vec![],
        },
    })
}

/// The end of a job that its runner stopped for a full disk (F) after it was sent back SENT times.
fn disk_full_words(f: &forseti::disk::hold::Full, sent: u32) -> String {
    let gb = |mib: u64| mib as f64 / 1024.0;
    format!(
        "disk: its runner stopped it because the disk was full, after it ran again {sent} times: {:.1} GB was free, the floor is {:.1} GB, and it had written {:.1} GB",
        gb(f.free_mib),
        gb(f.stop_mib),
        gb(f.wrote_mib)
    )
}

/// JOB's next phase after EV at CTX, and what to carry out; an error for an event its phase can't take (the job is then
/// unchanged).
pub fn transition(job: &Job, ev: &Event, ctx: &Ctx) -> villa::Result<(Phase, Vec<Effect>)> {
    let now = ctx.now;
    let attempt = job.attempt;
    let gone = Event::HubRestarted {
        found: Found::Lost(Lost::ProcessGone),
    };
    // a job that ran here and left its own exit goes on (the last arm of the restart below) until the job layer ends it by
    // that exit; in any other phase the exit says nothing: its process is gone
    let ran_here = matches!(
        job.phase,
        Phase::Running {
            site: Site::Local,
            ..
        }
    );
    let ev = match ev {
        Event::HubRestarted {
            found: Found::Exited,
        } if !ran_here => &gone,
        ev => ev,
    };
    let end_with = |verdict: Verdict,
                    how: How,
                    given: Option<Failure>,
                    cache: Option<CacheStats>,
                    phases: Vec<PhaseRow>|
     -> (Phase, Vec<Effect>) {
        let mut fx = vec![Effect::Ended(verdict.clone())];
        if attempt > 0 {
            fx.push(Effect::Forget { attempt });
        }
        let failure = failure_of_end(job, &verdict, &how, given);
        (
            Phase::Ended(End {
                verdict,
                at: now,
                how,
                failure,
                cache,
                phases,
            }),
            fx,
        )
    };
    let end = |verdict: Verdict, how: How| end_with(verdict, how, None, None, vec![]);
    let requeue = |r: Requeue| -> (Phase, Vec<Effect>) {
        (
            ready(job, Why::New(Some(r)), ctx),
            vec![Effect::Forget { attempt }],
        )
    };
    let lost = |runner: &str| -> (Phase, Vec<Effect>) {
        // a canary that loses its runner ends: it is never in the queue (the check offers a new one)
        if job.spec.restartable && job.kind != Kind::Canary {
            requeue(Requeue::RunnerLost)
        } else {
            end(
                Verdict::Infra("runner lost".into()),
                How::Lost(runner.into()),
            )
        }
    };
    // the end of a job its runner's ladder evicted once more after `evict-max` evictions (its probe attempt, which reserves
    // its whole cap, was evicted too), or that may not run again: `evicted`, with the count and what the machine had
    let evicted_end = |site: Site, run: &EvictRun| -> (Phase, Vec<Effect>) {
        let n = job.evictions.saturating_add(1);
        let times = if n == 1 {
            "once".to_string()
        } else {
            format!("{n} times")
        };
        // a user's pause is no shelter at the last level: it ends the same, and says whose pause it was
        let paused = match &job.phase {
            Phase::Frozen {
                why: FrozenWhy::User { by },
                ..
            } => format!(" (evicted while paused by {by})"),
            _ => String::new(),
        };
        let detail = format!(
            "shed {times} by its runner for memory (evict-max {}); {}{paused}",
            run.max, run.state
        );
        end_with(
            Verdict::Shed,
            How::Ran(site),
            Some(Failure::Infra {
                class: "evicted".into(),
                detail,
            }),
            None,
            vec![],
        )
    };
    let same = || Ok((job.phase.clone(), vec![]));
    match (&job.phase, ev) {
        (Phase::Ended(_), Event::HubRestarted { .. } | Event::Clock) => same(),
        (Phase::Ended(_), _) => Err(refused(format!("job {} has ended", job.id))),

        (Phase::Held(_) | Phase::Ready { .. }, Event::Stop(stop)) => {
            Ok(end(Verdict::Cancelled, How::Cancelled(stop.clone())))
        }
        (
            Phase::Offered { runner, attempt }
            | Phase::Detached {
                runner, attempt, ..
            },
            Event::Stop(stop),
        )
        | (
            Phase::Running {
                site: Site::Runner(runner),
                attempt,
            }
            | Phase::Frozen {
                site: Site::Runner(runner),
                attempt,
                ..
            }
            | Phase::Starting {
                site: Site::Runner(runner),
                attempt,
                ..
            },
            Event::Stop(stop),
        ) => Ok((
            Phase::Stopping {
                stop: stop.clone(),
                site: Site::Runner(runner.clone()),
                attempt: *attempt,
                since: now,
            },
            vec![Effect::Cancel {
                runner: runner.clone(),
                attempt: *attempt,
            }],
        )),
        (
            Phase::Running {
                site: Site::Local,
                attempt,
            }
            | Phase::Frozen {
                site: Site::Local,
                attempt,
                ..
            }
            | Phase::Starting {
                site: Site::Local,
                attempt,
                ..
            },
            Event::Stop(stop),
        ) => Ok((
            Phase::Stopping {
                stop: stop.clone(),
                site: Site::Local,
                attempt: *attempt,
                since: now,
            },
            vec![Effect::Kill],
        )),
        (Phase::Stopping { .. }, Event::Stop(_)) => same(),

        // a need that ends while its dependent is paused: the pause stays, with the needs left (a failed need ends it)
        (
            Phase::Held(Held::Paused { by, at, needs }),
            Event::NeedEnded {
                job: need,
                verdict,
                no_tree,
                ..
            },
        ) if needs.contains(need) => {
            if !passed(verdict) {
                let (verdict, how) = failed_need(need, verdict, no_tree.as_ref(), now);
                return Ok(end(verdict, how));
            }
            Ok((
                Phase::Held(Held::Paused {
                    by: by.clone(),
                    at: *at,
                    needs: needs.iter().filter(|n| *n != need).cloned().collect(),
                }),
                vec![],
            ))
        }
        (
            Phase::Held(Held::Needs(left)),
            Event::NeedEnded {
                job: need,
                verdict,
                no_tree,
                ..
            },
        ) => {
            if !passed(verdict) {
                let (verdict, how) = failed_need(need, verdict, no_tree.as_ref(), now);
                return Ok(end(verdict, how));
            }
            let rest: Vec<String> = left.iter().filter(|n| *n != need).cloned().collect();
            if rest.is_empty() {
                Ok((ready(job, Why::New(None), ctx), vec![]))
            } else {
                Ok((Phase::Held(Held::Needs(rest)), vec![]))
            }
        }
        (_, Event::NeedEnded { .. }) => same(),
        // the result that it starts from is lost before it started: it waits for the build that runs again, a paused job
        // stays paused
        (Phase::Held(Held::Paused { by, at, needs }), Event::BuildAgain { lost, again, .. }) => {
            Ok((
                Phase::Held(Held::Paused {
                    by: by.clone(),
                    at: *at,
                    needs: with_again(needs, lost, again),
                }),
                vec![],
            ))
        }
        (Phase::Held(h), Event::BuildAgain { lost, again, .. }) => Ok((
            Phase::Held(Held::Needs(with_again(h.needs(), lost, again))),
            vec![],
        )),
        (Phase::Ready { .. }, Event::BuildAgain { again, .. }) => {
            Ok((Phase::Held(Held::Needs(vec![again.clone()])), vec![]))
        }
        // a job that started has its files, and an ended one needs none
        (_, Event::BuildAgain { .. }) => same(),
        (Phase::Ready { .. } | Phase::Held(_), Event::BuildLost { why }) => Ok(end(
            Verdict::Infra(why.clone()),
            How::BuildLost { why: why.clone() },
        )),
        (_, Event::BuildLost { .. }) => same(),
        (
            Phase::Ready { .. } | Phase::Held(Held::StatePath { .. }),
            Event::Holds { path, holder },
        ) => Ok((
            Phase::Held(Held::StatePath {
                path: path.clone(),
                holder: holder.clone(),
            }),
            vec![],
        )),
        (Phase::Held(Held::StatePath { .. }), Event::HolderGone) => {
            Ok((ready(job, Why::New(None), ctx), vec![]))
        }
        // placement chose a machine and its inputs are made present there first (artifact placement spec §5.3)
        (
            Phase::Ready { .. } | Phase::Held(Held::Inputs { .. }),
            Event::HoldInputs { machine, waits },
        ) => Ok((
            Phase::Held(Held::Inputs {
                machine: machine.clone(),
                waits: waits.clone(),
            }),
            vec![],
        )),
        (Phase::Held(Held::Inputs { .. }), Event::InputsReady) => {
            Ok((ready(job, Why::New(None), ctx), vec![]))
        }
        (
            Phase::Ready { .. },
            Event::InputFailed {
                input,
                job: made_by,
                last,
            },
        ) => Ok(end(
            Verdict::Infra(match last {
                Some(l) => format!("input {input} failed: {l}"),
                None => format!("input {input} failed"),
            }),
            How::InputFailed {
                input: input.clone(),
                job: made_by.clone(),
                last: last.clone(),
            },
        )),

        (
            Phase::Ready {
                since, deadline, ..
            },
            Event::Waits(why),
        ) => match why {
            Why::Machines(each)
                if !each.iter().any(|r| r.class == Class::Transient) && !why.awaits_switch() =>
            {
                let text = super::render::machines(each);
                Ok(end(
                    Verdict::Infra(format!("no machine can take it: {text}")),
                    How::NoMachine(each.clone()),
                ))
            }
            // a card waits for the user, a wait the jobs ahead bound for their ends: neither has a deadline
            w if !w.has_deadline() => Ok((
                Phase::Ready {
                    why: why.clone(),
                    since: *since,
                    deadline: None,
                },
                vec![],
            )),
            // the deadline counts from the wait's start; a wait that had none (a card, the jobs ahead) starts again
            _ => match deadline {
                None => Ok((ready(job, why.clone(), ctx), vec![])),
                d => Ok((
                    Phase::Ready {
                        why: why.clone(),
                        since: *since,
                        deadline: *d,
                    },
                    vec![],
                )),
            },
        },
        (
            Phase::Ready {
                why: Why::Card(card),
                ..
            },
            Event::CardAnswered(yes),
        ) => {
            if *yes {
                Ok((ready(job, Why::New(None), ctx), vec![]))
            } else {
                Ok(end(
                    Verdict::Infra("you denied it".into()),
                    How::Denied(card.clone()),
                ))
            }
        }
        (
            Phase::Ready { .. },
            Event::Placed {
                site, attempt: n, ..
            },
        ) => {
            if *n <= attempt {
                return Err(refused(format!(
                    "attempt {n} of job {} is not new (it had {attempt})",
                    job.id
                )));
            }
            // stored before the launch or the offer leaves: a restart finds it starting, never running unasked
            Ok((
                Phase::Starting {
                    site: site.clone(),
                    attempt: *n,
                    since: now,
                    unit: format!("{}.{n}", job.id),
                },
                vec![],
            ))
        }
        // the launch or the offer is out
        (Phase::Starting { site, attempt, .. }, Event::Started) => Ok((
            match site {
                Site::Local => Phase::Running {
                    site: Site::Local,
                    attempt: *attempt,
                },
                Site::Runner(r) => Phase::Offered {
                    runner: r.clone(),
                    attempt: *attempt,
                },
            },
            vec![],
        )),
        (
            Phase::Offered { .. } | Phase::Running { .. } | Phase::Stopping { .. },
            Event::Started,
        ) => same(),
        (
            Phase::Offered { runner, attempt }
            | Phase::Starting {
                site: Site::Runner(runner),
                attempt,
                ..
            },
            Event::Accepted,
        ) => Ok((
            Phase::Running {
                site: Site::Runner(runner.clone()),
                attempt: *attempt,
            },
            vec![],
        )),
        (Phase::Running { .. }, Event::Accepted) => same(),
        // `jobs pause` / `jobs resume` (one writer): a queued job is held until it is resumed; a running attempt here is
        // frozen at once, one on a runner is asked to freeze and becomes `Frozen` with the runner's `froze` fact
        (Phase::Held(Held::Paused { .. }) | Phase::Frozen { .. }, Event::Paused { .. }) => same(),
        // a runner that starts again tells its frozen attempts again: a job already frozen stays so
        (Phase::Frozen { .. }, Event::Froze { .. }) => same(),
        // a job that waits for other jobs is paused too: it keeps the needs left, and their ends still come to it
        (Phase::Ready { .. } | Phase::Held(Held::Needs(_)), Event::Paused { by }) => Ok((
            Phase::Held(Held::Paused {
                by: by.clone(),
                at: now,
                needs: match &job.phase {
                    Phase::Held(h) => h.needs().to_vec(),
                    _ => vec![],
                },
            }),
            vec![],
        )),
        (
            Phase::Running {
                site,
                attempt: running,
            },
            Event::Paused { by },
        ) if !matches!(job.kind, Kind::Server | Kind::Canary) => Ok(match site {
            Site::Local => (
                Phase::Frozen {
                    site: site.clone(),
                    attempt: *running,
                    since: now,
                    deadline: now.saturating_add(job.spec.timeout_s),
                    why: FrozenWhy::User { by: by.clone() },
                },
                vec![Effect::Freeze { attempt: *running }],
            ),
            Site::Runner(runner) => (
                job.phase.clone(),
                vec![Effect::FreezeAsk {
                    runner: runner.clone(),
                    attempt: *running,
                    by: by.clone(),
                }],
            ),
        }),
        (_, Event::Paused { .. }) => Err(refused(format!(
            "job {} can't be paused now: {}",
            job.id,
            super::render::phase(&job.phase)
        ))),
        // resumed: held for the needs left, else queued
        (Phase::Held(Held::Paused { needs, .. }), Event::Resumed) if !needs.is_empty() => {
            Ok((Phase::Held(Held::Needs(needs.clone())), vec![]))
        }
        (Phase::Held(Held::Paused { .. }), Event::Resumed) => {
            Ok((ready(job, Why::New(None), ctx), vec![]))
        }
        (
            Phase::Frozen {
                site,
                attempt: frozen,
                why: FrozenWhy::User { .. },
                ..
            },
            Event::Resumed,
        ) => Ok((
            Phase::Running {
                site: site.clone(),
                attempt: *frozen,
            },
            vec![Effect::Thaw {
                site: site.clone(),
                attempt: *frozen,
            }],
        )),
        (_, Event::Resumed) => Err(refused(format!(
            "job {} is not paused: {}",
            job.id,
            super::render::phase(&job.phase)
        ))),
        // an attempt its runner's controller froze (allocator design, 5.3.5): the fact that it is, the runner's word that it
        // let it go on (`thawed`), and the hub's backstop deadline (the time box and `freeze-max` past the freeze), which
        // ends it only when the runner never says more. A server and a canary have no time box to end them by, so they never
        // freeze.
        (
            Phase::Running {
                site,
                attempt: running,
            },
            Event::Froze { why, deadline },
        ) if !matches!(job.kind, Kind::Server | Kind::Canary) => Ok((
            Phase::Frozen {
                site: site.clone(),
                attempt: *running,
                since: now,
                deadline: *deadline,
                why: why.clone(),
            },
            if *site == Site::Local {
                vec![Effect::Freeze { attempt: *running }]
            } else {
                vec![]
            },
        )),
        (
            Phase::Frozen {
                site,
                attempt: frozen,
                ..
            },
            Event::Thawed,
        ) => Ok((
            Phase::Running {
                site: site.clone(),
                attempt: *frozen,
            },
            // a runner's controller thawed the job itself and says so: only a job frozen here needs the hub's thaw
            if *site == Site::Local {
                vec![Effect::Thaw {
                    site: site.clone(),
                    attempt: *frozen,
                }]
            } else {
                vec![]
            },
        )),
        (
            Phase::Frozen {
                site,
                attempt: frozen,
                deadline,
                why,
                ..
            },
            Event::Clock,
        ) if now >= *deadline && why.has_deadline() => {
            let detail = format!("its time box ended while it was frozen ({})", why.text());
            let (ended, mut fx) = end_with(
                Verdict::Infra(forseti::classify::infra::EXTERNAL_LOAD.into()),
                How::Ran(site.clone()),
                Some(Failure::Infra {
                    class: forseti::classify::infra::EXTERNAL_LOAD.into(),
                    detail,
                }),
                None,
                vec![],
            );
            fx.insert(
                0,
                match site {
                    Site::Local => Effect::Kill,
                    Site::Runner(runner) => Effect::Cancel {
                        runner: runner.clone(),
                        attempt: *frozen,
                    },
                },
            );
            Ok((ended, fx))
        }
        // a server is never placed: nothing puts it back in the queue
        (_, Event::Requeued(_)) if job.kind == Kind::Server => Err(refused(format!(
            "job {} is the user's server: it never goes back to the queue",
            job.id
        ))),
        // a canary is never queued: a refused or lost one ends, and the runner's next check makes a new one
        (_, Event::Requeued(_)) if job.kind == Kind::Canary => Err(refused(format!(
            "job {} is a runner's canary: it never goes back to the queue",
            job.id
        ))),
        // an attempt here leaves only at its process's exit (its verdict, or a stop and then it), never back to the
        // queue with its process still holding the room
        (
            Phase::Offered { .. }
            | Phase::Running {
                site: Site::Runner(_),
                ..
            }
            | Phase::Starting {
                site: Site::Runner(_),
                ..
            }
            | Phase::Frozen {
                site: Site::Runner(_),
                ..
            }
            | Phase::Detached { .. },
            Event::Requeued(r),
        ) => Ok(requeue(r.clone())),
        // an `oom` goes back larger when the rule gives a strictly larger attempt; else it ends for the rule's reason. A
        // server or a canary is never queued again, so its `oom` is its end.
        (Phase::Stopping { stop, .. }, Event::Oom(_)) => {
            Ok(end(Verdict::Cancelled, How::Cancelled(stop.clone())))
        }
        (
            Phase::Running { .. }
            | Phase::Starting { .. }
            | Phase::Frozen { .. }
            | Phase::Offered { .. }
            | Phase::Detached { .. },
            Event::Oom(run),
        ) => {
            let site = match &job.phase {
                Phase::Running { site, .. }
                | Phase::Starting { site, .. }
                | Phase::Frozen { site, .. } => site.clone(),
                Phase::Offered { runner, .. } | Phase::Detached { runner, .. } => {
                    Site::Runner(runner.clone())
                }
                _ => Site::Local,
            };
            if matches!(job.kind, Kind::Server | Kind::Canary) {
                return Ok(end(Verdict::Oom, How::Ran(site)));
            }
            if run.protected {
                return Ok(end(
                    Verdict::Oom,
                    How::Oom(measured(
                        forseti::rerun::machine_end(Some(&run.grant), run.ceiling_mib),
                        run.peak_mib,
                    )),
                ));
            }
            let mut prior = job.oom_grants.clone();
            prior.push(run.grant);
            Ok(
                match forseti::rerun::next(run.mode, run.max, &prior, run.ceiling_mib, run.most_mib)
                {
                    forseti::Rerun::Again => requeue(Requeue::Oom),
                    forseti::Rerun::End(why) => {
                        end(Verdict::Oom, How::Oom(measured(why, run.peak_mib)))
                    }
                },
            )
        }
        // an attempt its runner's controller shed: the machine was short of memory, which says nothing of the job. It
        // goes back to the queue with its reason and no end, so the jobs that need it keep waiting for it; the `evict-max`th
        // eviction, and one of a job that may not run again (or is never queued), end it `evicted`
        (
            Phase::Running {
                site: Site::Runner(_),
                ..
            }
            | Phase::Starting {
                site: Site::Runner(_),
                ..
            }
            | Phase::Frozen {
                site: Site::Runner(_),
                ..
            }
            | Phase::Offered { .. }
            | Phase::Detached { .. },
            Event::Evicted(run),
        ) if job.spec.restartable
            && !matches!(job.kind, Kind::Server | Kind::Canary)
            && job.evictions.saturating_add(1) <= run.max =>
        {
            Ok(requeue(Requeue::Shed))
        }
        (
            Phase::Running { site, .. } | Phase::Starting { site, .. } | Phase::Frozen { site, .. },
            Event::Evicted(run),
        ) => Ok(evicted_end(site.clone(), run)),
        (Phase::Offered { runner, .. } | Phase::Detached { runner, .. }, Event::Evicted(run)) => {
            Ok(evicted_end(Site::Runner(runner.clone()), run))
        }
        (Phase::Stopping { stop, .. }, Event::Evicted(_)) => {
            Ok(end(Verdict::Cancelled, How::Cancelled(stop.clone())))
        }
        // an attempt that failed after the runner's controller froze it: once per job it runs again, no fail counted
        (
            Phase::Running {
                site: Site::Runner(_),
                ..
            }
            | Phase::Starting {
                site: Site::Runner(_),
                ..
            }
            | Phase::Frozen {
                site: Site::Runner(_),
                ..
            }
            | Phase::Detached { .. },
            Event::Verdict { attempt, .. },
        ) if freeze_rerun(job, attempt) => Ok(requeue(Requeue::AfterFreeze)),
        // an artifact's build the progress guard stopped as `stall`: the attempt is forgotten and the build runs once more
        (
            Phase::Running {
                site: Site::Runner(_),
                ..
            }
            | Phase::Starting {
                site: Site::Runner(_),
                ..
            }
            | Phase::Offered { .. }
            | Phase::Detached { .. },
            Event::Verdict { attempt, .. },
        ) if stall_retry(job, attempt, ctx.stall_max) => Ok(requeue(Requeue::Stalled)),
        // a stage whose tool compiled over its build's result: it runs one time more, as a build
        (
            Phase::Running {
                site: Site::Runner(_),
                ..
            }
            | Phase::Starting {
                site: Site::Runner(_),
                ..
            }
            | Phase::Offered { .. }
            | Phase::Detached { .. },
            Event::Verdict { attempt, .. },
        ) if as_build(job, attempt) => Ok(requeue(Requeue::AsBuild)),
        // an attempt that could not start on its runner (`infra: setup`): the machine was slow, which says nothing of the
        // job. It goes back to the queue with its reason and no end, so the jobs that need it keep waiting for it; the end
        // after `infra-setup-max` sends is the job's
        (
            Phase::Running {
                site: Site::Runner(_),
                ..
            }
            | Phase::Starting {
                site: Site::Runner(_),
                ..
            }
            | Phase::Offered { .. }
            | Phase::Detached { .. },
            Event::Verdict { attempt, .. },
        ) if infra_retry(job, attempt, ctx.infra_setup_max) => Ok(requeue(match attempt {
            Verdict::Infra(why) if why == forseti::classify::infra::DISK => Requeue::DiskFull,
            Verdict::Infra(why) if why != forseti::classify::infra::SETUP => {
                Requeue::Killed(why.clone())
            }
            _ => Requeue::Setup,
        })),
        (
            Phase::Running { site, .. } | Phase::Starting { site, .. } | Phase::Frozen { site, .. },
            Event::Verdict {
                verdict,
                failure,
                cache,
                phases,
                ..
            },
        ) => Ok(end_with(
            verdict.clone(),
            How::Ran(site.clone()),
            failure.clone(),
            *cache,
            phases.clone(),
        )),
        (
            Phase::Offered { runner, .. } | Phase::Detached { runner, .. },
            Event::Verdict {
                verdict,
                ran_on,
                failure,
                cache,
                phases,
                ..
            },
        ) => Ok(end_with(
            verdict.clone(),
            // the rows may be done while another runner has the offer: the end names the one that ran
            How::Ran(Site::Runner(ran_on.as_ref().unwrap_or(runner).clone())),
            failure.clone(),
            *cache,
            phases.clone(),
        )),
        (Phase::Stopping { stop, .. }, Event::Verdict { .. }) => {
            Ok(end(Verdict::Cancelled, How::Cancelled(stop.clone())))
        }
        (
            Phase::Offered { runner, attempt }
            | Phase::Running {
                site: Site::Runner(runner),
                attempt,
            }
            | Phase::Frozen {
                site: Site::Runner(runner),
                attempt,
                ..
            }
            | Phase::Starting {
                site: Site::Runner(runner),
                attempt,
                ..
            },
            Event::LinkLost { grace_until },
        ) => Ok(match grace_until {
            Some(g) => (
                Phase::Detached {
                    runner: runner.clone(),
                    attempt: *attempt,
                    grace_until: *g,
                    since: now,
                    // a frozen attempt keeps its start and its time box's end through the loss: the hub's deadline needs them
                    kept: kept_freeze(&job.phase),
                },
                vec![],
            ),
            None => lost(runner),
        }),
        (Phase::Detached { .. }, Event::LinkLost { .. }) => same(),
        (
            Phase::Stopping {
                stop,
                site: Site::Runner(_),
                ..
            },
            Event::LinkLost { .. },
        ) => Ok(end(Verdict::Cancelled, How::Cancelled(stop.clone()))),
        // the runner's list decides: it holds the attempt frozen (the freeze goes on, its time box as before the loss, or as the
        // runner says when the hub did not know it was frozen) or running
        (
            Phase::Detached {
                runner,
                attempt,
                kept,
                ..
            },
            Event::Reattached { frozen },
        ) => Ok((
            match frozen {
                Some(r) => Phase::Frozen {
                    site: Site::Runner(runner.clone()),
                    attempt: *attempt,
                    since: kept.as_ref().map_or(now, |k| k.since),
                    deadline: kept
                        .as_ref()
                        .map_or(now.saturating_add(r.box_left_s), |k| k.deadline),
                    why: r.why.clone(),
                },
                None => Phase::Running {
                    site: Site::Runner(runner.clone()),
                    attempt: *attempt,
                },
            },
            vec![],
        )),
        (Phase::Detached { runner, .. }, Event::GraceEnded) => Ok(lost(runner)),

        (
            Phase::Ready {
                why,
                deadline: Some(d),
                ..
            },
            Event::Clock,
        ) if now > *d => {
            let machines = match why {
                Why::Machines(each) => each.clone(),
                _ => vec![],
            };
            let limit_s = wait_limit(job, ctx);
            let text = super::render::machines(&machines);
            Ok(end(
                Verdict::Infra(format!("waited past the limit ({limit_s} s): {text}")),
                How::WaitedPast { limit_s, machines },
            ))
        }
        // a stop here ends at its process's exit (its verdict), which holds its room until then; the job that is still
        // there when the wait ends gets its kill asked again, and waits again
        (
            Phase::Stopping {
                stop,
                attempt,
                since,
                site: Site::Local,
            },
            Event::Clock,
        ) if now >= since + ctx.stop_wait_s => Ok((
            Phase::Stopping {
                stop: stop.clone(),
                site: Site::Local,
                attempt: *attempt,
                since: now,
            },
            vec![Effect::Kill],
        )),
        // a stop on a runner ends after its wait however the runner answers
        (
            Phase::Stopping {
                stop,
                since,
                site: Site::Runner(_),
                ..
            },
            Event::Clock,
        ) if now >= since + ctx.stop_wait_s => {
            Ok(end(Verdict::Cancelled, How::Cancelled(stop.clone())))
        }
        (
            Phase::Detached {
                runner,
                grace_until,
                ..
            },
            Event::Clock,
        ) if now >= *grace_until => Ok(lost(runner)),
        (_, Event::Clock) => same(),
        // a runner's word of the attempt's outputs is data of the job, from any phase
        (_, Event::Lent { .. } | Event::DiskFull(_)) => same(),

        // a start here is out once its process is: the process that runs it is the store's, in this one transition
        (
            Phase::Starting {
                site: Site::Local,
                attempt,
                ..
            },
            Event::Launched(_),
        ) => Ok((
            Phase::Running {
                site: Site::Local,
                attempt: *attempt,
            },
            vec![],
        )),
        // a process is the job's only while an attempt runs here: the store keeps it beside the phase
        (p, Event::Launched(_) | Event::Exited(_)) if p.here() => same(),

        // a runner's health canary is worth no reattach, from any phase: the runner's next check makes a new one
        (_, Event::HubRestarted { .. }) if job.kind == Kind::Canary => Ok(end(
            Verdict::Infra("the jobs service restarted".into()),
            How::HubRestarted,
        )),
        // a start on a runner that may have left is the runner's to tell: its `hello` lists it (reattached) or not (lost)
        (
            Phase::Offered { runner, attempt }
            | Phase::Running {
                site: Site::Runner(runner),
                attempt,
            }
            | Phase::Frozen {
                site: Site::Runner(runner),
                attempt,
                ..
            }
            | Phase::Starting {
                site: Site::Runner(runner),
                attempt,
                ..
            },
            Event::HubRestarted { .. },
        ) => Ok((
            Phase::Detached {
                runner: runner.clone(),
                attempt: *attempt,
                grace_until: now + RESTART_GRACE_S,
                since: now,
                kept: kept_freeze(&job.phase),
            },
            vec![],
        )),
        (
            Phase::Running {
                site: Site::Local, ..
            },
            Event::HubRestarted {
                found: Found::Lost(lost),
            },
        ) => Ok(end(
            Verdict::Infra(if job.kind == Kind::Server {
                format!("the jobs service restarted: the server {} was gone", job.id)
            } else {
                "the jobs service restarted".into()
            }),
            How::ProcessLost(match lost {
                Lost::ProcessGone if box_over(job, now) => Lost::TimeBoxOver,
                other => *other,
            }),
        )),
        // a frozen attempt here: its unit lives (it stays frozen, and the freeze is asked again: the effect is idempotent),
        // or the machine started again and nothing of it lives: a job that may run again goes back to the queue as a new
        // attempt, never straight to running; one that may not ends
        (
            Phase::Frozen {
                site: Site::Local,
                attempt: frozen,
                ..
            },
            Event::HubRestarted {
                found: Found::Alive,
            },
        ) => Ok((job.phase.clone(), vec![Effect::Freeze { attempt: *frozen }])),
        (
            Phase::Frozen {
                site: Site::Local, ..
            },
            Event::HubRestarted {
                found: Found::Lost(lost),
            },
        ) => Ok(if job.spec.restartable {
            requeue(Requeue::Rebooted)
        } else {
            end(
                Verdict::Infra("the jobs service restarted".into()),
                How::ProcessLost(*lost),
            )
        }),
        (
            Phase::Stopping {
                stop,
                site: Site::Local,
                ..
            },
            Event::HubRestarted {
                found: Found::Lost(_) | Found::NotStarted,
            },
        ) => Ok(end(Verdict::Cancelled, How::Cancelled(stop.clone()))),
        // its unit lives: the stop goes on, and its kill is asked again (the hub that asked first may not have run it)
        (
            Phase::Stopping {
                site: Site::Local, ..
            },
            Event::HubRestarted {
                found: Found::Alive,
            },
        ) => Ok((job.phase.clone(), vec![Effect::Kill])),
        // a user's server never queues: one that never started is gone with the hub that was to start it
        (
            Phase::Starting {
                site: Site::Local, ..
            },
            Event::HubRestarted {
                found: Found::Lost(_) | Found::NotStarted,
            },
        )
        | (
            Phase::Running {
                site: Site::Local, ..
            },
            Event::HubRestarted {
                found: Found::NotStarted,
            },
        ) if job.kind == Kind::Server => Ok(end(
            Verdict::Infra(format!(
                "the jobs service restarted: the server {} never started",
                job.id
            )),
            How::HubRestarted,
        )),
        // the store holds its process and its wrapper never had the word: nothing of it ran, so it waits again
        (
            Phase::Running {
                site: Site::Local, ..
            }
            | Phase::Frozen {
                site: Site::Local, ..
            },
            Event::HubRestarted {
                found: Found::NotStarted,
            },
        ) => Ok(requeue(Requeue::NotStarted)),
        // a launch here that may have left: its unit lives (adopted: it runs), or no process of it lives and it goes back
        // to the queue (it never ran), so one process runs at most
        (
            Phase::Starting {
                site: Site::Local,
                attempt,
                ..
            },
            Event::HubRestarted { found },
        ) => Ok(if *found == Found::Alive {
            (
                Phase::Running {
                    site: Site::Local,
                    attempt: *attempt,
                },
                vec![],
            )
        } else {
            requeue(Requeue::NotStarted)
        }),
        // a queued job stays queued, its wait as it was; its why line says the hub restarted until the next place pass
        // reads the machines again
        // (a job already back in the queue for a reason keeps it: a second restart changes nothing)
        (
            Phase::Ready {
                why:
                    Why::New(None)
                    | Why::Behind(_)
                    | Why::Drain(_)
                    | Why::DrainGaveUp(_)
                    | Why::Machines(_),
                since,
                deadline,
            },
            Event::HubRestarted { .. },
        ) => Ok((
            Phase::Ready {
                why: Why::New(Some(Requeue::HubRestarted)),
                since: *since,
                deadline: *deadline,
            },
            vec![],
        )),
        (_, Event::HubRestarted { .. }) => same(),

        (p, ev) => Err(refused(format!(
            "job {} is {}: {ev:?} doesn't apply",
            job.id,
            p.word()
        ))),
    }
}
