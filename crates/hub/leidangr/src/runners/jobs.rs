//! The `jobs/*` methods of runner jobs (docs/guide/jobs.md; not the plan jobs' `job/*`): a check started and followed,
//! the live jobs and machines, why a job waits, a name's history, pins, artifacts and a retired worktree. All are the
//! user's connections' (the registry's classes); `role: gate` and the pins are refused to an agent's session even there.

use crate::host::{Host, unanswered};
use runstav::methods::Empty;
use runstav::methods::exec::{ById, ExecStatus};
use runstav::methods::runners::{
    ArtifactLine, Artifacts, ArtifactsParams, CheckParams, CheckPriority, CheckRef, CheckRole,
    CheckStarted, CheckState, Checks, ChecksParams, DiskLearned, DiskLearnedParams, History,
    HistoryParams, JOBS_STATUS_DEFAULT_LIMIT, JOBS_STATUS_MAX_LIMIT, JobsPinParams, JobsStatus,
    JobsStatusParams, PEAKS_DEFAULT_LIMIT, PEAKS_MAX_LIMIT, PeakLine, Peaks, PeaksParams, Pins,
    RetireParams, Retired, TestsAnswer, TestsParams, TestsSubscribe, TestsSubscribed,
    TestsUnsubscribed, Why,
};
use runstav::page::{Multi, Page, PageInfo, page_offset};
use runstav::wire::{Error, ErrorCode};
use stofn::caller::Caller;

pub(super) fn error(code: ErrorCode, message: impl ToString) -> Error {
    Error::new(code, message.to_string())
}

/// The wire error for a queue ask that failed: the owner thread is gone, or never answered.
pub(crate) fn owner_error(e: villa::Error) -> Error {
    error(ErrorCode::Internal, e.message().to_string())
}

/// Whether C is an agent's session (whatever class its token is on).
pub(super) fn is_session(c: &Caller) -> bool {
    c.sid.is_some() || matches!(c.class, runstav::registry::Class::Agent)
}

/// Whether C may start a check of ROLE: a merge gate's check is the user's (or the manager's, which holds the user's
/// connection), never an agent session's.
pub fn authorize_role(c: &Caller, role: CheckRole) -> Result<(), Error> {
    if role == CheckRole::Gate && is_session(c) {
        return Err(error(
            ErrorCode::NotAllowed,
            "role: a gate check is the user's: an agent's check is an author's (run it without --role gate)",
        ));
    }
    Ok(())
}

/// Whether P asks for the `urgent` priority: by the request, or by one stage's word (`STAGE@urgent`). A pack's `priority`
/// is never `urgent` (the lint refuses it). The asker is judged by the matrix's `job.urgent` ([`check`]): the user's
/// connection always may, the manager under Balanced and Autonomous, no other agent by default.
pub fn urgent_asked(p: &CheckParams) -> bool {
    p.priority == Some(CheckPriority::Urgent)
        || p.stages.iter().any(|s| {
            crate::runners::check_priority::split_word(s.as_str()).1 == Some(CheckPriority::Urgent)
        })
}

/// Whether C may change what the hub keeps (a pin, a retire): the user's connection only.
pub fn user_only(c: &Caller, what: &str) -> Result<(), Error> {
    if is_session(c) {
        return Err(error(
            ErrorCode::NotAllowed,
            format!("{what}: only the user's connections change what the hub keeps"),
        ));
    }
    Ok(())
}

/// `jobs/check`.
pub async fn check<H: Host>(
    f: &H,
    call: &H::Call,
    c: &Caller,
    p: CheckParams,
) -> Result<CheckStarted, Error> {
    authorize_role(c, p.role.unwrap_or_default())?;
    if urgent_asked(&p) {
        super::controls::gate_control(f, call, norn::matrix::Action::JobUrgent).await?;
    }
    // the check's start is a large future (the freeze, the pack, the graph): on the heap, so the arm's own stays small
    Box::pin(crate::exec::check::start(f, call, c, p)).await
}

/// `jobs/check-state`.
pub async fn check_state<H: Host>(f: &H, _: &Caller, p: CheckRef) -> Result<CheckState, Error> {
    let q = crate::exec::queue(f)?;
    q.check_state(p.check.as_str())
        .await
        .map_err(owner_error)?
        .ok_or_else(|| {
            error(
                ErrorCode::InvalidParams,
                format!("no check {}", p.check.as_str()),
            )
        })
}

/// `jobs/checks`: the open checks and the last ended ones.
pub async fn checks<H: Host>(f: &H, _: &Caller, p: ChecksParams) -> Result<Checks, Error> {
    let q = crate::exec::queue(f)?;
    // how many ended checks: the ask's limit, else the setting as it is now
    let limit = match p.limit {
        Some(n) => n as usize,
        None => f.checks_shown().await.map_err(unanswered)?,
    };
    // the cursor is read before the rows, as for `jobs/status`
    let at = q.jobs_cursor().await.map_err(owner_error)?;
    let checks = q.checks(limit).await.map_err(owner_error)?;
    Ok(Checks { at, checks })
}

/// `jobs/status`: the jobs waiting or running, and the machines.
pub async fn status<H: Host>(f: &H, c: &Caller, p: JobsStatusParams) -> Result<JobsStatus, Error> {
    let scope = "jobs/status";
    let page = Page::resolve(
        p.limit,
        p.cursor.as_ref(),
        JOBS_STATUS_DEFAULT_LIMIT,
        JOBS_STATUS_MAX_LIMIT,
        scope,
    )?;
    let mut pager = Multi::new(&page, 2)?;
    let q = crate::exec::queue(f)?;
    // the cursor is read before the rows: a client that applies the store's changes above it, over rows read after it,
    // re-applies at worst a change the rows already hold, and never misses one
    let at = q.jobs_cursor().await.map_err(owner_error)?;
    // only the jobs that have not ended are read (the store holds thousands of ended ones, each 0.5 MB)
    // the user sees every job; a session only its own (the others hold the user's argv and folders)
    let jobs: Vec<_> = f
        .exec()
        .list(None, true)
        .await?
        .into_iter()
        .filter(|r| matches!(r.status, ExecStatus::Queued | ExecStatus::Running))
        .filter(|r| !is_session(c) || r.session == c.sid)
        .collect();
    let now = crate::clock::wall_secs() as u64;
    // a place is shown for the jobs the caller may see
    let waiters: Vec<_> = q
        .waiter_lines()
        .await
        .map_err(owner_error)?
        .into_iter()
        .filter(|w| jobs.iter().any(|j| j.id == w.job))
        .collect();
    // the jobs are named by their id, the waiters by their place in the queue's order
    let jobs = pager.take("jobs", jobs, |_, j: &runstav::methods::exec::ExecRow| {
        serde_json::json!(j.id)
    })?;
    let waiters = pager.take_indexed("waiters", waiters)?;
    let info = pager.finish(scope);
    Ok(JobsStatus {
        jobs,
        machines: q.machine_block(now).await.map_err(owner_error)?,
        waiters,
        at,
        next: info.next,
        remaining: info.remaining,
    })
}

/// `jobs/why`.
pub async fn why<H: Host>(f: &H, c: &Caller, p: ById) -> Result<Why, Error> {
    let q = crate::exec::queue(f)?;
    let now = crate::clock::wall_secs() as u64;
    let stall = q.stall_lines(c.conn_id, p.id.as_str(), now).await;
    let mut why = Why {
        steps: q.why(p.id.as_str()).await.map_err(owner_error)?,
        end: f.exec().job_end(p.id.as_str()).await,
        quiet_since: q
            .live_row(p.id.as_str(), now)
            .await
            .map_err(owner_error)?
            .quiet_since,
        lines: q
            .wait_lines(p.id.as_str(), now)
            .await
            .map_err(owner_error)?,
    };
    why.lines.extend(stall);
    Ok(why)
}

/// `jobs/reads`: what job ID's recording gave for each passed unit: a record, or why it has none.
pub async fn reads<H: Host>(
    f: &H,
    _: &Caller,
    p: runstav::methods::runners::ReadsParams,
) -> Result<runstav::methods::runners::Reads, Error> {
    let q = crate::exec::queue(f)?;
    let rows = q
        .reads_rows(p.id.0.as_str())
        .await
        .map_err(owner_error)?
        .ok_or_else(|| {
            error(
                ErrorCode::InvalidParams,
                format!("no job {}", p.id.0.as_str()),
            )
        })?;
    Ok(reads_of(rows, p.unit.as_ref().map(|u| u.0.as_str())))
}

/// The answer of `jobs/reads` from the rows of a job's recording `(unit, body)`, for the unit ONLY when given.
fn reads_of(rows: Vec<(String, String)>, only: Option<&str>) -> runstav::methods::runners::Reads {
    use crate::runners::job::recorded::{STAGE_ROW, StageStats};
    use runstav::methods::runners::{Reads, UnitReadsRow};
    let mut out = Reads {
        outcome: None,
        units: vec![],
        counts: vec![],
        answer_ns: vec![],
    };
    for (unit, body) in rows {
        if unit == STAGE_ROW {
            if let Ok(s) = serde_json::from_str::<StageStats>(&body) {
                out.outcome = Some(s.outcome);
                out.counts = s.counts.into_iter().collect();
                out.answer_ns = s.answer_ns;
            }
            continue;
        }
        if only.is_some_and(|u| u != unit) {
            continue;
        }
        let Ok(c) = serde_json::from_str::<forseti::recorded::UnitReport>(&body) else {
            continue;
        };
        out.units.push(UnitReadsRow {
            unit,
            recorded: c.recorded,
            entries: c.entries,
            aborted: c.aborted,
            green_by: match (c.recorded, c.tree_pass) {
                (true, _) => Some("manifest".to_string()),
                (false, true) => Some("tree-pass".to_string()),
                (false, false) => None,
            },
            losses: c
                .losses
                .iter()
                .map(|l| match &l.path {
                    Some(path) => format!("{:?} {path}", l.reason),
                    None => format!("{:?}", l.reason),
                })
                .collect(),
        });
    }
    out
}

#[cfg(test)]
mod reads_tests {
    use super::*;
    use forseti::recorded::{Loss, LossReason, UnitReport};

    /// [D] pure: `jobs/reads` says which rule makes each unit green, from the rows of the job's recording (the rows are
    /// what the job store keeps; the method's own work is this mapping, and the hub's wire adds nothing to it).
    #[test]
    fn reads_names_the_rule_of_each_unit() {
        let body = |r: &UnitReport| serde_json::to_string(r).unwrap();
        let rows = vec![
            (
                "a".to_string(),
                body(&UnitReport {
                    recorded: true,
                    entries: 2,
                    ..UnitReport::default()
                }),
            ),
            (
                "b".to_string(),
                body(&UnitReport {
                    losses: vec![Loss {
                        reason: LossReason::ForeignView,
                        path: None,
                    }],
                    tree_pass: true,
                    ..UnitReport::default()
                }),
            ),
            ("c".to_string(), body(&UnitReport::default())),
        ];
        let got = reads_of(rows, None);
        let by: Vec<(&str, Option<&str>)> = got
            .units
            .iter()
            .map(|u| (u.unit.as_str(), u.green_by.as_deref()))
            .collect();
        assert_eq!(
            by,
            [
                ("a", Some("manifest")),
                ("b", Some("tree-pass")),
                ("c", None)
            ]
        );
    }
}

/// `jobs/tests`: how far job ID's tests are, as its runner last told.
pub async fn tests<H: Host>(f: &H, _: &Caller, p: TestsParams) -> Result<TestsAnswer, Error> {
    let q = crate::exec::queue(f)?;
    Ok(TestsAnswer {
        progress: q.tests_of(p.id.as_str()).await.map_err(owner_error)?,
    })
}

/// `jobs/tests/subscribe`: the caller's connection hears the named jobs' test progress (`jobs/tests` events).
pub async fn tests_subscribe<H: Host>(
    f: &H,
    c: &Caller,
    p: TestsSubscribe,
) -> Result<TestsSubscribed, Error> {
    let q = crate::exec::queue(f)?;
    let teller = f.teller();
    let conn = c.conn_id;
    let sink: crate::runners::queue::TestsSink = Box::new(move |e| {
        use crate::exec::feed::Delivery;
        let Ok(data) = serde_json::to_value(e) else {
            return Delivery::Sent;
        };
        teller.tell(conn, "jobs/tests", data, true)
    });
    let ids: Vec<String> = p.ids.iter().map(|i| i.as_str().to_string()).collect();
    q.tests_feed().subscribe(conn, &ids, sink);
    Ok(TestsSubscribed { subscribed: true })
}

/// `jobs/tests/unsubscribe`: the caller's connection no longer hears them.
pub async fn tests_unsubscribe<H: Host>(
    f: &H,
    c: &Caller,
    p: TestsSubscribe,
) -> Result<TestsUnsubscribed, Error> {
    let q = crate::exec::queue(f)?;
    let ids: Vec<String> = p.ids.iter().map(|i| i.as_str().to_string()).collect();
    Ok(TestsUnsubscribed {
        was: q.tests_feed().unsubscribe(c.conn_id, &ids),
    })
}

/// `jobs/history`.
pub async fn history<H: Host>(f: &H, _: &Caller, p: HistoryParams) -> Result<History, Error> {
    let q = crate::exec::queue(f)?;
    Ok(History {
        lines: q
            .history_by_name(p.job.as_str())
            .await
            .map_err(owner_error)?,
    })
}

/// The most days that `jobs/disk` reads, and as many without a word: the days with enough load may lie apart.
const DISK_DAYS: u32 = 30;

/// `jobs/disk`: what the recorded runs say of each machine's disk ([`forseti::disk_learn`]).
pub async fn disk<H: Host>(f: &H, _: &Caller, p: DiskLearnedParams) -> Result<DiskLearned, Error> {
    let days = p.days.unwrap_or(DISK_DAYS);
    if !(1..=DISK_DAYS).contains(&days) {
        return Err(error(
            ErrorCode::InvalidParams,
            format!("days: 1 to {DISK_DAYS}, not {days}"),
        ));
    }
    let days = u64::from(days);
    let now = crate::clock::wall_secs() as u64;
    let since = now.saturating_sub(days * 24 * 3600);
    let runs = crate::exec::queue(f)?
        .disk_runs(since)
        .await
        .map_err(owner_error)?;
    // the local day of each quarter of an hour (no local time starts a day inside one), as the report has no host to ask
    let quarters = since / QUARTER..=now / QUARTER;
    let day_of: Vec<i64> = quarters.map(|q| f.local_day(q * QUARTER)).collect();
    let lines = crate::clock::blocking(move |_| disk_report(&runs, now, days, &day_of))
        .await
        .map_err(|e| error(ErrorCode::Internal, e.to_string()))?;
    Ok(DiskLearned { lines })
}

/// A quarter of an hour, in seconds.
const QUARTER: u64 = 900;

/// What the settings T of now change for a machine in the rule for a full disk; the report names the built-in one.
fn own_disk_rule(t: &forseti::control::Targets) -> Vec<String> {
    let usual = forseti::control::Targets::default();
    let judged =
        "Its windows are judged by it, and not by the values that the lines on a full disk name.";
    let never = "It changes no window: with a user at the machine the rule does not look.";
    let kinds = [
        ("dedicated", &t.dedicated, &usual.dedicated, judged),
        ("away", &t.away, &usual.away, judged),
        ("present", &t.present, &usual.present, never),
    ];
    let of = |t: &forseti::control::StageTargets| t.disk_freeze.map(|d| (d.over, d.windows));
    let own = kinds.into_iter().filter(|k| of(k.1) != of(k.2));
    own.map(|(kind, now, _, effect)| {
        let rule = match of(now) {
            Some((over, windows)) => format!("{over} % or more for {windows} windows in a row"),
            None => "off".into(),
        };
        format!(
            "  ATTENTION: the settings of now give this machine its own `disk-freeze` for `{kind}`: {rule}. {effect} An older \
             window had the settings of its time."
        )
    })
    .collect()
}

/// The report of RUNS, the last DAYS days before NOW; DAY_OF: the local day of each quarter of an hour of that time.
fn disk_report(
    runs: &crate::runners::queue::DiskRuns,
    now: u64,
    days: u64,
    day_of: &[i64],
) -> Vec<String> {
    let rule = forseti::disk_learn::Rule::default();
    let first = now.saturating_sub(days * 24 * 3600) / QUARTER;
    let span = forseti::disk_learn::Span {
        now,
        days,
        day_of: &|secs| {
            let at = (secs / QUARTER).saturating_sub(first) as usize;
            day_of.get(at).or(day_of.last()).copied().unwrap_or(0)
        },
    };
    let mut lines: Vec<String> = runs
        .of
        .iter()
        .flat_map(|(machine, of)| {
            let acting = forseti::disk_learn::Acting {
                waited: runs.waited.get(machine).map_or(&[], Vec::as_slice),
                limit: runs.limits.get(machine).copied(),
            };
            let mut lines = forseti::disk_learn::report(machine, of, &span, &acting, &rule);
            lines.extend(
                runs.targets
                    .get(machine)
                    .into_iter()
                    .flat_map(own_disk_rule),
            );
            lines
        })
        .collect();
    // it is about the hub and not about one machine: no run is there to say it
    if runs.failed > 0 {
        lines.insert(
            0,
            format!(
                "{} writes of the recording failed since the hub started (its log has each): the facts of some runs are \
                 missing below.",
                runs.failed
            ),
        );
    }
    lines.truncate(256);
    lines
}

/// `jobs/peaks`: the memory peaks of one job, or of every job here (a session sees its own), biggest first.
pub async fn peaks<H: Host>(f: &H, c: &Caller, p: PeaksParams) -> Result<Peaks, Error> {
    let ids: Vec<String> = match &p.job {
        Some(j) => vec![j.as_str().to_string()],
        None => {
            let session = is_session(c).then(|| c.sid.clone());
            f.exec().job_ids(session).await?
        }
    };
    let (lines, info) = pick_peaks(f.exec().peaks_of(ids).await, &p)?;
    Ok(Peaks {
        lines,
        next: info.next,
        remaining: info.remaining,
    })
}

/// One page of LINES for P: only those over `over_mib`, biggest first (then by job, command and unit), after the
/// cursor, at most `limit` of them and a reply budget of bytes.
pub fn pick_peaks(
    mut lines: Vec<PeakLine>,
    p: &PeaksParams,
) -> Result<(Vec<PeakLine>, PageInfo), Error> {
    let scope = format!(
        "jobs/peaks|{}|{:?}",
        p.job.as_ref().map_or("", |j| j.as_str()),
        p.over_mib
    );
    let page = Page::resolve(
        p.limit,
        p.cursor.as_ref(),
        PEAKS_DEFAULT_LIMIT,
        PEAKS_MAX_LIMIT,
        &scope,
    )?;
    lines.retain(|l| p.over_mib.is_none_or(|o| l.peak_mib > o));
    let key = |l: &PeakLine| {
        (
            std::cmp::Reverse(l.peak_mib),
            l.job.clone(),
            l.comm.clone(),
            l.unit.clone(),
        )
    };
    lines.sort_by_key(key);
    // a line is named by its place in that order: its own key holds a unit name, which can be longer than a cursor holds
    page_offset(lines, &page, &scope)
}

/// `jobs/pin`: the user's pin on an artifact key (or a disk item) added or let go; with no id, the pins listed.
pub async fn pin<H: Host>(f: &H, c: &Caller, p: JobsPinParams) -> Result<Pins, Error> {
    let q = crate::exec::queue(f)?;
    let Some(id) = p.id else {
        return Ok(Pins {
            pins: q.pins().await.map_err(owner_error)?,
        });
    };
    user_only(c, "pin")?;
    let id = id.into_inner();
    let found = q
        .pin_artifact(&id, p.on)
        .await
        .map_err(|e| error(ErrorCode::InvalidParams, e.message().to_string()))?;
    if !found {
        // a disk item the guard keeps: on every machine that reported it
        let now = crate::clock::wall_secs() as u64;
        let holders: Vec<String> = q
            .disk_view(None, now)
            .await
            .map_err(owner_error)?
            .into_iter()
            .filter(|d| d.items.iter().any(|(i, _)| i.id == id))
            .map(|d| d.machine)
            .collect();
        if holders.is_empty() {
            return Err(error(
                ErrorCode::InvalidParams,
                format!("id: {id} is no artifact key and no item on any machine's disk"),
            ));
        }
        for m in holders {
            q.disk_pin(&m, &id, p.on)
                .await
                .map_err(|e| error(ErrorCode::InvalidParams, e.message().to_string()))?;
        }
    }
    Ok(Pins {
        pins: q.pins().await.map_err(owner_error)?,
    })
}

/// `jobs/artifacts`.
pub async fn artifacts<H: Host>(f: &H, _: &Caller, p: ArtifactsParams) -> Result<Artifacts, Error> {
    let q = crate::exec::queue(f)?;
    let lines = q
        .artifact_lines(p.kind.as_ref().map(|k| k.as_str()))
        .await
        .map_err(owner_error)?;
    let (artifacts, next) = latest_first(lines, p.offset);
    Ok(Artifacts { artifacts, next })
}

/// The most artifacts of one `jobs/artifacts` answer (the schema's cap).
const ARTIFACT_PAGE: usize = 256;

/// One page of LINES from OFFSET, the latest used first, and where the next begins.
fn latest_first(mut lines: Vec<ArtifactLine>, offset: u32) -> (Vec<ArtifactLine>, Option<u32>) {
    lines.sort_by(|a, b| b.last_use.cmp(&a.last_use).then_with(|| a.key.cmp(&b.key)));
    let from = usize::try_from(offset)
        .unwrap_or(usize::MAX)
        .min(lines.len());
    let to = from.saturating_add(ARTIFACT_PAGE).min(lines.len());
    let next = (to < lines.len()).then(|| u32::try_from(to).unwrap_or(u32::MAX));
    (lines.drain(from..to).collect(), next)
}

/// `jobs/green`: whether the tree has a pass record for every unit of the project's gate. A tree is asked by its keys, and
/// a unit's key needs the units of each stage: the runner lists them when a stage runs, and the hub keeps the list of
/// the stage's last run with that tree's key ([`crate::exec::check::green`]). A tree no run listed has no answer, and
/// `jobs green` exits 2 (never assumed green).
pub async fn green<H: Host>(
    f: &H,
    call: &H::Call,
    c: &Caller,
    p: runstav::methods::runners::GreenParams,
) -> Result<runstav::methods::runners::GreenAnswer, Error> {
    if p.worktree.is_some() == p.commit.is_some() {
        return Err(error(
            ErrorCode::InvalidParams,
            "give a worktree or a commit, one of the two",
        ));
    }
    crate::exec::queue(f)?;
    crate::exec::check::green(f, call, c, p).await
}

/// `jobs/output`: the files a stage returned in the job whose pass answers it at a tree's key ([`crate::exec::check::output`]).
pub async fn output<H: Host>(
    f: &H,
    _: &Caller,
    p: runstav::methods::runners::OutputParams,
) -> Result<runstav::methods::runners::OutputAnswer, Error> {
    crate::exec::queue(f)?;
    crate::exec::check::output(f, p).await
}

/// `jobs/records-prune`: the pass records unused for 14 days go now.
pub async fn records_prune<H: Host>(
    f: &H,
    c: &Caller,
    _: Empty,
) -> Result<runstav::methods::runners::RecordsPruned, Error> {
    user_only(c, "records prune")?;
    let q = crate::exec::queue(f)?;
    let now = crate::clock::wall_secs() as u64;
    Ok(runstav::methods::runners::RecordsPruned {
        pruned: u32::try_from(q.prune_records(now).await.map_err(owner_error)?).unwrap_or(u32::MAX),
    })
}

/// `jobs/records-forget`: the passes and recorded manifests of the stages of one name go. No job of that name is an
/// error, so a wrong name is never an answer of zero.
pub async fn records_forget<H: Host>(
    f: &H,
    c: &Caller,
    p: runstav::methods::runners::RecordsForgetParams,
) -> Result<runstav::methods::runners::RecordsForgotten, Error> {
    use runstav::methods::runners::{ForgottenProject, RecordsForgotten};
    user_only(c, "records forget")?;
    let q = crate::exec::queue(f)?;
    let name = p.stage.as_str().to_string();
    let rows = q
        .forget_records(name.clone(), p.project.map(|p| p.as_str().to_string()))
        .await
        .map_err(owner_error)?;
    if rows.is_empty() {
        return Err(error(
            ErrorCode::InvalidParams,
            format!("no stage named `{name}` has a job here: nothing was forgotten"),
        ));
    }
    Ok(RecordsForgotten {
        projects: rows
            .into_iter()
            .map(|r| ForgottenProject {
                project: r.project,
                passes: r.passes,
                manifests: r.manifests,
            })
            .collect(),
    })
}

/// `runners/graph`: the resource graph now or at a past time, or the subgraph around a node.
pub async fn graph<H: Host>(
    f: &H,
    _: &Caller,
    p: runstav::methods::runners::GraphParams,
) -> Result<runstav::methods::runners::GraphAnswer, Error> {
    use crate::runners::graph as g;
    let q = crate::exec::queue(f)?;
    let whole = q.graph_at(p.at).await.map_err(owner_error)?;
    let shown = match &p.around {
        None => whole,
        Some(a) => {
            let name = a.as_str();
            let centre = whole
                .nodes
                .keys()
                .find(|n| n.as_str() == name || n.rsplit_once(':').is_some_and(|(_, x)| x == name))
                .cloned()
                .ok_or_else(|| {
                    error(
                        ErrorCode::InvalidParams,
                        format!("no node {name} in the graph"),
                    )
                })?;
            whole.around(&centre, p.depth.unwrap_or(2))
        }
    };
    Ok(runstav::methods::runners::GraphAnswer {
        nodes: shown
            .nodes
            .iter()
            .map(|(id, k)| runstav::methods::runners::GraphNode {
                id: id.clone(),
                kind: k.name().to_string(),
            })
            .collect(),
        edges: shown
            .edges
            .iter()
            .map(|e: &g::Edge| runstav::methods::runners::GraphEdge {
                from: e.from.clone(),
                to: e.to.clone(),
                rel: e.rel.name().to_string(),
                note: e.note.clone(),
            })
            .collect(),
    })
}

/// `runners/why`: a job's wait chain to its root.
pub async fn runner_why<H: Host>(
    f: &H,
    _: &Caller,
    p: runstav::methods::runners::RunnerWhyParams,
) -> Result<runstav::methods::runners::RunnerWhy, Error> {
    let q = crate::exec::queue(f)?;
    Ok(runstav::methods::runners::RunnerWhy {
        lines: crate::runners::graph::why(
            &q.graph_at(p.at).await.map_err(owner_error)?,
            p.job.as_str(),
        ),
    })
}

/// `runners/uses`: who holds or uses an item.
pub async fn runner_uses<H: Host>(
    f: &H,
    _: &Caller,
    p: runstav::methods::runners::RunnerUsesParams,
) -> Result<runstav::methods::runners::RunnerUses, Error> {
    let q = crate::exec::queue(f)?;
    Ok(runstav::methods::runners::RunnerUses {
        holders: crate::runners::graph::uses(
            &q.graph_at(None).await.map_err(owner_error)?,
            p.item.as_str(),
        ),
    })
}

/// Whether P sets a switch (a call with none only reads them, and any connection may).
fn switch_sets(p: &runstav::methods::runners::SwitchParams) -> bool {
    p.battery_ok.is_some() || p.heavy_for_min.is_some() || p.jobs.is_some()
}

/// `runners/switch`: this machine's switches. A set is the user's connection's, or an agent's session the matrix's
/// `runner.switch` lets through (never, by default); a call that sets none only reads.
pub async fn switch<H: Host>(
    f: &H,
    call: &H::Call,
    _: &Caller,
    p: runstav::methods::runners::SwitchParams,
) -> Result<runstav::methods::runners::Switches, Error> {
    let mut by = String::new();
    if switch_sets(&p) {
        by = super::controls::gate_control(f, call, norn::matrix::Action::RunnerSwitch).await?;
        tracing::warn!("runners: this machine's switches set by {by}");
    }
    if p.heavy_for_min.is_some_and(|m| m > 24 * 60) {
        return Err(error(
            ErrorCode::InvalidParams,
            "heavy_for_min: the laptop-only mode lasts at most a day (1440 minutes)",
        ));
    }
    let now = crate::clock::wall_secs() as u64;
    // the switches are this machine's runner record's: the registry keeps them, then gives the queue its copy
    super::methods::switch_local(f, p, &by, now).await
}

/// `jobs/retire`: the queue lets go of what the retired worktrees held.
pub async fn retire<H: Host>(f: &H, c: &Caller, p: RetireParams) -> Result<Retired, Error> {
    user_only(c, "retire")?;
    let q = crate::exec::queue(f)?;
    let paths: Vec<String> = p
        .paths
        .into_inner()
        .into_iter()
        .map(|a| a.as_str().to_string())
        .collect();
    Ok(Retired {
        released: q.retire(&paths).await.map_err(owner_error)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use runstav::registry::Class;

    fn caller(sid: Option<&str>, class: Class) -> Caller {
        Caller {
            class,
            sid: sid.map(String::from),
            job: None,
            conn_id: 1,
        }
    }

    /// [D] pure: each switch, the jobs switch among them, is a set that the matrix's `runner.switch` judges; a call that
    /// sets none only reads and is not judged
    #[test]
    fn the_jobs_switch_is_a_set_and_a_read_is_not() {
        use runstav::methods::runners::SwitchParams;
        let jobs_off = SwitchParams {
            jobs: Some(false),
            ..SwitchParams::default()
        };
        assert!(switch_sets(&jobs_off), "the jobs switch is a set");
        assert!(!switch_sets(&SwitchParams::default()), "a read sets none");
    }

    /// [D] pure
    #[test]
    fn role_gate_from_an_agent_is_refused() {
        let agent = caller(Some("s-1"), Class::Agent);
        let e = authorize_role(&agent, CheckRole::Gate).unwrap_err();
        assert_eq!(e.code, ErrorCode::NotAllowed);
        assert!(e.message.contains("gate"), "{}", e.message);
        // an agent's own check is an author's
        assert!(authorize_role(&agent, CheckRole::Author).is_ok());
        // the user's connection may mark a gate
        assert!(authorize_role(&caller(None, Class::User), CheckRole::Gate).is_ok());
    }

    /// [D] pure: urgent is asked by the request or by one stage's word (the matrix's `job.urgent` judges the asker); gate and
    /// lower are not urgent.
    #[test]
    fn urgent_is_asked_by_the_flag_or_a_stage_word() {
        let params = |v: serde_json::Value| -> CheckParams { serde_json::from_value(v).unwrap() };
        let by_flag = params(serde_json::json!({"worktree": "/w", "priority": "urgent"}));
        let by_word =
            params(serde_json::json!({"worktree": "/w", "stages": ["fmt", "nextest@urgent"]}));
        let gate = params(
            serde_json::json!({"worktree": "/w", "stages": ["fmt@gate"], "priority": "gate"}),
        );
        assert!(urgent_asked(&by_flag));
        assert!(urgent_asked(&by_word));
        assert!(!urgent_asked(&gate));
    }

    /// [D] pure
    #[test]
    fn pin_from_an_agent_is_refused() {
        let agent = caller(Some("s-1"), Class::Agent);
        let e = user_only(&agent, "pin").unwrap_err();
        assert_eq!(e.code, ErrorCode::NotAllowed);
        assert!(e.message.contains("pin"), "{}", e.message);
        assert!(user_only(&caller(None, Class::User), "pin").is_ok());
        // a session's token on the user's class is still a session
        assert!(user_only(&caller(Some("s-2"), Class::User), "pin").is_err());
    }

    /// [D] (Task 32) `jobs peaks --over 3G` lists only the units strictly above the bar, biggest first, and `--top`
    /// keeps the first few of them.
    #[test]
    fn jobs_peaks_over_lists_only_units_above_the_bar() {
        let l = |job: &str, unit: &str, mib: u64| PeakLine {
            job: job.into(),
            comm: "rustc".into(),
            unit: unit.into(),
            peak_mib: mib,
        };
        let all = vec![
            l("a", "small", 900),
            l("b", "big", 5000),
            l("a", "bar", 3072),
            l("b", "mid", 3500),
        ];
        let over_only = PeaksParams {
            over_mib: Some(3072),
            ..PeaksParams::default()
        };
        let (picked, info) = pick_peaks(all.clone(), &over_only).unwrap();
        let over: Vec<&str> = picked.iter().map(|p| p.unit.as_str()).collect();
        assert_eq!(over, ["big", "mid"]);
        assert_eq!(info, PageInfo::default());
        let three = PeaksParams {
            limit: Some(3),
            ..PeaksParams::default()
        };
        let (top, info) = pick_peaks(all, &three).unwrap();
        let top: Vec<u64> = top.iter().map(|p| p.peak_mib).collect();
        assert_eq!(top, [5000, 3500, 3072]);
        assert_eq!(info.remaining, Some(1), "the page leaves one out");
        assert!(info.next.is_some());
    }

    /// [D] (gate 2026-12-15: `jobs peaks` of the installed hub ended "EOF while parsing a string at column 1048576": the
    /// answer for every job was longer than the client's line, 1 MiB, and the client cut it) the answer is one page, never
    /// longer than a client reads: with no `limit` it holds `PEAKS_DEFAULT_LIMIT` lines and a `next`; a `limit` over
    /// `PEAKS_MAX_LIMIT` is cut to it, and a page stops at the byte budget; following `next` gives every line once.
    #[test]
    fn jobs_peaks_is_one_page_that_fits_a_client_line() {
        let l = |n: u64| PeakLine {
            job: format!("x{n}"),
            comm: "rustc".into(),
            unit: "u".repeat(512),
            peak_mib: n,
        };
        let all: Vec<PeakLine> = (0..5000).map(l).collect();
        let (page, info) = pick_peaks(all.clone(), &PeaksParams::default()).unwrap();
        assert_eq!(page.len(), PEAKS_DEFAULT_LIMIT as usize);
        assert_eq!(info.remaining, Some(5000 - u64::from(PEAKS_DEFAULT_LIMIT)));
        assert_eq!(page[0].peak_mib, 4999, "the biggest first");
        let big = PeaksParams {
            limit: Some(PEAKS_MAX_LIMIT + 1),
            ..PeaksParams::default()
        };
        let (most, info) = pick_peaks(all.clone(), &big).unwrap();
        assert!(most.len() <= PEAKS_MAX_LIMIT as usize);
        let answer = Peaks {
            lines: most,
            next: info.next,
            remaining: info.remaining,
        };
        let text = serde_json::to_string(&answer).unwrap();
        assert!(
            text.len() < runstav::line::REPLY_BUDGET,
            "the biggest page is {} bytes",
            text.len()
        );
        let mut seen = 0;
        let mut p = PeaksParams::default();
        loop {
            let (lines, info) = pick_peaks(all.clone(), &p).unwrap();
            seen += lines.len();
            match info.next {
                Some(c) => p.cursor = Some(c),
                None => break,
            }
        }
        assert_eq!(seen, 5000, "every line once");
    }

    /// A cursor from other params is refused at `cursor`.
    #[test]
    fn jobs_peaks_refuses_a_cursor_of_other_params() {
        let l = |n: u64| PeakLine {
            job: format!("x{n}"),
            comm: "c".into(),
            unit: "u".into(),
            peak_mib: n,
        };
        let all: Vec<PeakLine> = (0..10).map(l).collect();
        let first = PeaksParams {
            limit: Some(3),
            ..PeaksParams::default()
        };
        let (_, info) = pick_peaks(all.clone(), &first).unwrap();
        let other = PeaksParams {
            cursor: info.next,
            over_mib: Some(1),
            ..PeaksParams::default()
        };
        let e = pick_peaks(all, &other).unwrap_err();
        assert_eq!(
            (e.code, e.path.as_deref()),
            (ErrorCode::InvalidParams, Some("cursor"))
        );
    }

    /// Disk job JOB from minute FROM to minute TO since the epoch, with the facts of each minute.
    fn disk_run(job: String, from: u64, to: u64) -> forseti::disk_learn::Run {
        let minute = |m: u64| forseti::disk_learn::Minute {
            at: m * 60,
            ms: 60_000,
            read_mib: 100,
            machine_mib: 100,
            ..Default::default()
        };
        forseti::disk_learn::Run {
            job,
            priority: 3,
            started: from * 60,
            ended: Some(to * 60),
            disk_job: true,
            io_mib: Some((2000, 0)),
            minutes: Some((from + 1..=to).map(minute).collect()),
            ..Default::default()
        }
    }

    /// [D] The report says when a machine has its own rule for a full disk, and nothing where the rule is the built-in one.
    #[test]
    fn the_disk_report_names_a_machines_own_rule_for_a_full_disk() {
        let mut own = forseti::control::Targets::default();
        own.away.disk_freeze.as_mut().unwrap().over = 85.0;
        own.dedicated.disk_freeze = None;
        own.present.disk_freeze = Some(Default::default());
        let runs = || vec![disk_run("a".into(), 0, 5)];
        let runs = crate::runners::queue::DiskRuns {
            of: [("r1".to_string(), runs()), ("r2".to_string(), runs())].into(),
            failed: 0,
            targets: [
                ("r1".to_string(), Default::default()),
                ("r2".to_string(), own),
            ]
            .into(),
            waited: Default::default(),
            limits: Default::default(),
        };
        let lines = disk_report(&runs, 600, 0, &[0]);
        let second = lines.iter().position(|l| l.starts_with("r2")).unwrap();
        let text = lines[second..].join("\n");
        for line in [
            "the settings of now give this machine its own `disk-freeze` for `away`: 85 % or more for 15 windows",
            "for `dedicated`: off. Its windows are judged by it",
            "for `present`: 70 % or more for 15 windows in a row. It changes no window",
        ] {
            assert!(text.contains(line), "{line}: {text}");
        }
        let first = lines[..second].join("\n");
        assert!(!first.contains("ATTENTION"), "{first}");
    }

    /// [D] The report finds the local day of each start in the days of the quarters: five starts split by a local midnight
    /// are no day with enough load, five after it are one. Failed writes are its first line.
    #[test]
    fn the_disk_report_counts_by_the_local_day() {
        let now = 40 * 24 * 3600 + 777;
        let first = (now - 30 * 24 * 3600) / QUARTER;
        // the local midnight is 05:45 of the clock on day 20
        let midnight = (20 * 24 * 60 + 345) * 60 / QUARTER;
        let day_of: Vec<i64> = (first..=now / QUARTER)
            .map(|q| i64::from(q >= midnight))
            .collect();
        let report = |from: u64, failed: u64| {
            let end = midnight * 15 + 60;
            let long = (0..3).map(|i| disk_run(format!("h{i}"), midnight * 15 - 60, end));
            let short = (from..from + 5).map(|m| disk_run(format!("s{m}"), m, end));
            let runs: Vec<_> = long.chain(short).collect();
            let of = std::collections::BTreeMap::from([("r1".to_string(), runs)]);
            let targets = Default::default();
            let runs = crate::runners::queue::DiskRuns {
                of,
                failed,
                targets,
                waited: Default::default(),
                limits: Default::default(),
            };
            disk_report(&runs, now, 30, &day_of)
        };
        let split = report(midnight * 15 - 2, 0).join("\n");
        assert!(split.contains("0 of 7 days"), "{split}");
        let whole = report(midnight * 15, 2);
        assert!(whole[0].starts_with("2 writes of the recording failed"));
        assert!(whole.join("\n").contains("1 of 7 days"), "{whole:?}");
    }
}
