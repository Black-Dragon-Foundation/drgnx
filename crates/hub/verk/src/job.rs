//! Task 8's writing tools: messages, decisions, tasks.
//!
//! Each write is one transaction: the store's answer as the tool's text (a held write says so first, with
//! the changes), the agent's held count noted in the same transaction, then the hub told.  Answers that are plists
//! in the Lisp (`(:ok t …)`, `(:taken A)`, `(:error M)`) are JSON objects, keys in the Lisp's order; an empty list
//! is `null`.

use mimir::BoxFuture;
use mimir::Fail;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::guard::{CoordTool, guarded, text_cut};
use super::{Coord, Ctx, Identity, Who};
use norn::matrix::Action;
use norn::read::decisions::{Decision, decisions_since};
use norn::read::tasks::tasks;
use norn::store::{CoordError, WTx};
use norn::write::decisions::{Decide, DecideResult, annotate, decide, link_about};
use norn::write::messages::{Send as SendMessage, SendResult, send};
use norn::write::meta::note_held;
use norn::write::tasks::{ClaimResult, claim, set_status};

/// This file's tools.
pub fn tools() -> Vec<Box<dyn mimir::Tool<Ctx>>> {
    vec![
        guarded(SendMessageTool),
        guarded(RecordDecision),
        guarded(ClaimTask),
        guarded(UpdateTask),
        guarded(CompleteTask),
        guarded(Escalate),
    ]
}

/// A store error as the tool's error text.
pub(super) fn err(e: CoordError) -> Fail {
    crate::fail::of_coord(e)
}

/// An answer as JSON text (`drgnx-mcp--json`).
pub(super) fn json_text<T: Serialize>(v: &T) -> String {
    serde_json::to_string(v).expect("an answer is JSON")
}

/// A decision as the Lisp's `drgnx-coord--decision-plist` gives it (keys in its order).
#[derive(Serialize)]
pub(super) struct DecisionOut {
    n: i64,
    kind: Option<String>,
    subject: Option<String>,
    task: Option<String>,
    paths: Option<String>,
    reason: Option<String>,
    author: Option<String>,
    status: Option<String>,
    job: Option<String>,
    replaces: Option<i64>,
    at: Option<f64>,
    ver: Option<i64>,
}

impl From<&Decision> for DecisionOut {
    fn from(d: &Decision) -> Self {
        DecisionOut {
            n: d.n,
            kind: d.kind.clone(),
            subject: d.subject.clone(),
            task: d.task.clone(),
            paths: d.paths.clone(),
            reason: d.reason.clone(),
            author: d.author.clone(),
            status: d.status.clone(),
            job: d.job.clone(),
            replaces: d.replaces,
            at: d.at,
            ver: d.ver,
        }
    }
}

/// A list of decisions as the Lisp's `--jsonable` writes it: an empty list is `null`.
pub(super) fn decisions_out(ds: &[Decision]) -> Option<Vec<DecisionOut>> {
    (!ds.is_empty()).then(|| ds.iter().map(DecisionOut::from).collect())
}

#[derive(Serialize)]
struct HeldBody {
    version: u64,
    changes: Option<Vec<DecisionOut>>,
}

/// The answer of a held write (`drgnx-coord-mcp--answer`): nothing was written; the changes since the version the
/// agent read.  An empty `changes` is `null`, as the Lisp's `--jsonable` has it (it cannot occur: every version bump
/// inserts a decision).
async fn held_text(coord: &Coord, version: u64, changes: &[Decision]) -> Result<String, Fail> {
    let kept = super::kept::of_answer(coord).await?;
    let id = |d: &Decision| format!("decision:{}", d.n);
    kept.judge(changes.iter().map(id).collect())
        .await
        .map_err(err)?;
    let shown: Vec<Decision> = changes
        .iter()
        .filter(|d| !kept.keeps(&id(d)))
        .cloned()
        .collect();
    Ok(format!(
        "HELD: the decision log moved on — read these changes, then retry with seen_version {version}.\n{}",
        json_text(&HeldBody {
            version,
            changes: decisions_out(&shown),
        })
    ))
}

// ---- send_message ----

#[derive(Deserialize, JsonSchema)]
struct SendArgs {
    /// The recipient
    to: String,
    /// The message
    text: String,
    /// The decision-log version you last read (work decisions)
    seen_version: u64,
}

#[derive(Serialize)]
struct SendOk {
    ok: bool,
    id: i64,
    state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    cut: Option<usize>,
}

struct SendMessageTool;

impl CoordTool for SendMessageTool {
    type Args = SendArgs;
    const NAME: &'static str = "send_message";
    const DESCRIPTION: &'static str =
        "Send a message to another agent (or \"user\"); it is queued and never interrupts them";

    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        args: SendArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(send_message(coord, who, args))
    }
}

/// The identity a message to TO is stored under (`drgnx-coord-mcp--resolve-recipient`): "user", an agent of this
/// job's tasks, or the id of the hub session TO names (by id or name).  The hub is asked only when the cheap checks
/// fail.
async fn resolve_recipient(coord: &Coord, who: &Identity, to: &str) -> Result<String, Fail> {
    if to == "user" {
        return Ok(to.to_owned());
    }
    if let Some(job) = who.job() {
        let job = job.to_owned();
        let list = coord
            .db()
            .read(move |c| tasks(c, &job))
            .await
            .map_err(err)?;
        if list.iter().any(|t| t.row.agent.as_deref() == Some(to)) {
            return Ok(to.to_owned());
        }
    }
    let sessions = coord.hub().sessions().await;
    if let Some(list) = &sessions
        && let Some(s) = list
            .iter()
            .find(|s| s.id == to || s.name.as_deref() == Some(to))
    {
        return Ok(s.id.clone());
    }
    Err(Fail::not_found(format!(
        "No agent \"{to}\" (work op=agents names them; \"user\" is the user){}",
        if sessions.is_some() {
            ""
        } else {
            " - no hub answered, so only the job's task agents are known"
        }
    )))
}

/// `send_message`: an outside agent's messages count as its reports (the same limit); the recipient is resolved;
/// the store holds the write when the log moved on.
async fn send_message(coord: &Coord, who: &Identity, args: SendArgs) -> Result<String, Fail> {
    if who.outside_kind().is_some()
        && let Some(held) = coord.held_report(who.me()?, who.job()).await
    {
        return Ok(held);
    }
    let (text, cut) = text_cut(Some(args.text.as_str()), "text")?;
    let to = resolve_recipient(coord, who, &args.to).await?;
    let me = who.me()?.to_owned();
    let message = SendMessage {
        job: who.job().map(str::to_owned),
        sender: Some(me.clone()),
        recipient: to,
        text,
        seen: Some(args.seen_version),
        answers: None,
        question: false,
    };
    send_text(coord, who, message, (cut > 0).then_some(cut)).await
}

/// The write of a message and its answer text; CUT is how many characters the text lost.
async fn send_text(
    coord: &Coord,
    who: &Identity,
    message: SendMessage,
    cut: Option<usize>,
) -> Result<String, Fail> {
    let (me, now) = (who.me()?.to_owned(), coord.now());
    let (sent, changes) = coord
        .db()
        .write(who.tx_meta("mcp:send_message"), move |tx| {
            let sent = send(tx, message, now)?;
            let (held, changes) = match &sent {
                SendResult::Held { version, seen } => {
                    (Some(*version), decisions_since(tx.sql(), *seen, None)?)
                }
                SendResult::Ok { .. } => (None, Vec::new()),
            };
            note_held(tx, &me, held)?;
            Ok((sent, changes))
        })
        .await
        .map_err(err)?;
    coord.hub().notify();
    Ok(match sent {
        SendResult::Ok { id, state } => json_text(&SendOk {
            ok: true,
            id,
            state,
            cut,
        }),
        SendResult::Held { version, .. } => held_text(coord, version, &changes).await?,
    })
}

// ---- record_decision ----

/// Serialized only for the digest of a bound outside agent's change (`grants::Change`).
#[derive(Deserialize, Serialize, JsonSchema)]
struct RecordDecisionArgs {
    /// build, wait, wont-build or replaces
    kind: String,
    /// What it is about
    subject: String,
    /// The task it concerns
    task: Option<String>,
    /// Files or paths it covers
    paths: Option<String>,
    /// Why
    reason: String,
    /// The decision it replaces
    replaces: Option<i64>,
    /// Log version from work decisions
    seen_version: u64,
    /// Entity ids it is about
    about: Option<Vec<String>>,
    /// Ignored
    #[allow(dead_code)]
    step: Option<i64>,
    /// Where it came from: from-brief, own or needs-user
    origin: Option<String>,
    /// What it rests on (at most 12)
    sources: Option<Vec<norn::write::work::Source>>,
}

#[derive(Serialize)]
struct DecideOk {
    ok: bool,
    n: i64,
    status: String,
    version: u64,
}

struct RecordDecision;

impl CoordTool for RecordDecision {
    type Args = RecordDecisionArgs;
    const NAME: &'static str = "record_decision";
    const DESCRIPTION: &'static str = "Record a decision: current inside your own task, else proposed (the reviewer and the user decide)";

    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        args: RecordDecisionArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(record_decision(coord, who, args))
    }
}

/// `record_decision`: an agent's decision is current inside its own claimed task, else proposed.
async fn record_decision(
    coord: &Coord,
    who: &Identity,
    args: RecordDecisionArgs,
) -> Result<String, Fail> {
    // a bound outside agent records proposed decisions with their sources, under the matrix (MP-3); an unbound one
    // is told how to be bound
    let role = who.outside_role();
    let bound = role.is_some();
    if !bound {
        crate::not_outside(who, "record_decision")?;
    }
    let me = who.me()?.to_owned();
    if let Some(o) = args.origin.as_deref()
        && !matches!(o, "from-brief" | "own" | "needs-user")
    {
        return Err(Fail::args(format!(
            "origin is from-brief, own or needs-user, not {o:?}"
        )));
    }
    // the user's decisions are the manager's to record (work tracking §5.8), with the user's words as a source
    if args.origin.as_deref() == Some("needs-user") {
        if who.outside_role() != Some(norn::matrix::Role::Manager) {
            return Err(Fail::refused(
                "only the manager records the user's decisions (needs-user): record yours from-brief, or ask the manager",
            ));
        }
        if !args
            .sources
            .iter()
            .flatten()
            .any(|s| matches!(s, norn::write::work::Source::Said { .. }))
        {
            return Err(Fail::args(
                "a needs-user decision quotes the user's words among its sources ({\"said\": \"…\"})",
            ));
        }
    }
    if bound {
        match args.origin.as_deref() {
            Some("from-brief" | "needs-user") => {}
            _ => {
                return Err(Fail::args(
                    "an outside agent's decision names its origin: from-brief or needs-user (the user decides it)",
                ));
            }
        }
        if args.sources.as_ref().is_none_or(Vec::is_empty) {
            return Err(Fail::args(
                "an outside agent's decision names its sources (the files or records it rests on)",
            ));
        }
        // a job's task is drgnx's: a decision in one would be current, and an outside agent's is always proposed
        if let Some(t) = &args.task {
            crate::not_outside(who, &format!("task {t}"))?;
        }
    }
    if let Some(s) = &args.sources {
        norn::write::work::check_sources(s).map_err(|e| Fail::args(e.to_string()))?;
    }
    if let Some(role) = role {
        // it replaces only a decision it recorded itself (another's is the user's or its author's to replace), so
        // what it writes is its own record
        if let Some(n) = args.replaces {
            let author: Option<String> = coord
                .db()
                .read(move |c| {
                    Ok(
                        c.query_row("select author from decision where n = ?1", [n], |r| {
                            r.get(0)
                        })
                        .ok(),
                    )
                })
                .await
                .map_err(err)?;
            if author.as_deref() != Some(me.as_str()) {
                return Err(Fail::refused(format!(
                    "an outside agent replaces only its own decisions: #{n} is not yours (record a new one)"
                )));
            }
        }
        let record = args
            .replaces
            .map_or_else(|| "a new decision".to_owned(), |n| format!("decision #{n}"));
        let change = norn::grants::Change::of("record_decision", &record, &args);
        coord
            .hub()
            .gate(&me, role, norn::matrix::Action::GraphChange, true, change)
            .await?;
    }
    let sources = args.sources.clone().filter(|s| !s.is_empty());
    // the step is the hub's stamp (the MCP call's own timeline step), never the agent's claim: `args.step` is ignored
    let origin = args.origin.clone();
    let sid = match who {
        Identity::Session { sid, .. } => Some(sid.clone()),
        _ => None,
    };
    let d = Decide {
        kind: args.kind,
        subject: args.subject,
        task: args.task,
        paths: args.paths,
        reason: Some(args.reason),
        author: me.clone(),
        seen: Some(args.seen_version),
        replaces: args.replaces,
        job: who.job().map(str::to_owned),
    };
    let now = coord.now();
    let about = args.about.unwrap_or_default();
    // with `about`, the decision belongs to the caller's project and each target must be in its scope
    let caller = if about.is_empty() {
        None
    } else {
        Some(super::tracker::caller_of(coord, who, true).await?)
    };
    let meta = match &caller {
        Some(c) => c.tx_meta("mcp:record_decision"),
        None => who.tx_meta("mcp:record_decision"),
    };
    let result = coord
        .db()
        .write(meta, move |tx| {
            let r = decide(tx, d, now)?;
            let held = match &r {
                DecideResult::Held(h) => Some(h.version),
                _ => None,
            };
            note_held(tx, &me, held)?;
            if let (DecideResult::Ok { n, .. }, true) =
                (&r, origin.is_some() || sid.is_some() || sources.is_some())
            {
                annotate(
                    tx,
                    *n,
                    origin.as_deref(),
                    sid.as_deref(),
                    sources.as_deref(),
                )?;
            }
            if let (DecideResult::Ok { n, .. }, Some(caller)) = (&r, &caller) {
                link_about(tx, *n, caller, &about)?;
            }
            Ok(r)
        })
        .await
        .map_err(err)?;
    coord.hub().notify();
    Ok(match result {
        DecideResult::Ok { n, status, version } => json_text(&DecideOk {
            ok: true,
            n,
            status,
            version,
        }),
        DecideResult::Held(h) => held_text(coord, h.version, &h.changes).await?,
        DecideResult::Error(m) => return Err(Fail::refused(m)),
    })
}

// ---- claim_task, update_task, complete_task ----

/// A claim's or status change's answer (`drgnx-coord-claim`, `drgnx-coord-set-status`).
async fn claim_text(coord: &Coord, r: &ClaimResult) -> Result<String, Fail> {
    Ok(match r {
        ClaimResult::Ok => json!({"ok": true}).to_string(),
        ClaimResult::Held(h) => held_text(coord, h.version, &h.changes).await?,
        ClaimResult::Taken(a) => json!({"taken": a}).to_string(),
        ClaimResult::NotReady(deps) => json!({"not-ready": deps}).to_string(),
        ClaimResult::Error(m) => return Err(Fail::refused(m.clone())),
    })
}

/// A task write by ME: F's answer, the held count noted, the hub told.
async fn task_write(
    coord: &Coord,
    who: &Identity,
    tool: &str,
    f: impl FnOnce(&mut WTx<'_>, f64) -> Result<ClaimResult, CoordError> + Send + 'static,
) -> Result<String, Fail> {
    let (me, now) = (who.me()?.to_owned(), coord.now());
    let result = coord
        .db()
        .write(who.tx_meta(tool), move |tx| {
            let r = f(tx, now)?;
            let held = match &r {
                ClaimResult::Held(h) => Some(h.version),
                _ => None,
            };
            note_held(tx, &me, held)?;
            Ok(r)
        })
        .await
        .map_err(err)?;
    coord.hub().notify();
    claim_text(coord, &result).await
}

/// The ops `job_claim`, `job_update` and `job_complete` move a job's task (`JOB#N`): for any other TASK, the refusal that
/// names TRACKER, the op of a tracker task to call. It comes before the matrix, so that no card is made for a call that
/// cannot do anything.
fn job_task(task: &str, tracker: &str) -> Result<(), Fail> {
    if task.contains('#') {
        return Ok(());
    }
    Err(Fail::args(format!(
        "{task} is not a job's task (JOB#N), which this op is for: for a task of the tracker call `work` op={tracker}"
    )))
}

#[derive(Deserialize, JsonSchema)]
struct ClaimArgs {
    /// The task's id
    task: String,
    /// The decision-log version you last read (work decisions)
    seen_version: u64,
}

struct ClaimTask;

impl CoordTool for ClaimTask {
    type Args = ClaimArgs;
    const NAME: &'static str = "claim_task";
    const DESCRIPTION: &'static str = "Claim a ready task (a lease, kept while you work on it)";

    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        args: ClaimArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(claim_task(coord, who, args))
    }
}

/// A bound outside agent claims and moves tasks under the matrix: ACTION (`graph.change` for a claim or a status
/// change, `task.done` for done) on TASK, which it did not make, so an Allow reads as an Ask (a card, never a prompt).
/// A drgnx session passes; an unbound outside agent is told how to be bound.
async fn outside_task_gate(
    coord: &Coord,
    who: &Identity,
    tool: &str,
    action: Action,
    task: &str,
    what: &str,
) -> Result<(), Fail> {
    match who {
        Identity::Outside {
            id,
            role: Some(role),
            ..
        } => {
            let change = norn::grants::Change::of(tool, task, &(task, what));
            coord.hub().gate(id, *role, action, false, change).await
        }
        other => crate::not_outside(other, tool),
    }
}

async fn claim_task(coord: &Coord, who: &Identity, args: ClaimArgs) -> Result<String, Fail> {
    job_task(&args.task, "task_claim")?;
    outside_task_gate(
        coord,
        who,
        "claim_task",
        Action::GraphChange,
        &args.task,
        "claim",
    )
    .await?;
    let me = who.me()?.to_owned();
    // a task whose paths another claimed or dispatched task of its wave owns is not claimed: that agent finishes first
    let named = args.task.clone();
    let clash = coord
        .db()
        .read(move |c| {
            Ok(norn::write::process::claim_overlap(c, &named)
                .ok()
                .flatten())
        })
        .await
        .map_err(err)?;
    if let Some((with, path)) = clash {
        // the other task's id and the shared path are record words: judged before the refusal says them
        let records =
            [&args.task, &with].map(|t| format!("task:{}", t.trim_start_matches("task:")));
        let kept = super::kept::of_answer(coord).await?;
        kept.judge(records.to_vec()).await.map_err(err)?;
        let [mine, theirs] = records.each_ref().map(|r| kept.keeps(r));
        if mine || theirs {
            return Err(Fail::conflict(format!(
                "{} overlaps another task (both own a file that your deny list keeps from agents): take another task \
                 or wait",
                args.task
            )));
        }
        return Err(Fail::conflict(format!(
            "{} overlaps {with} (both own {path}): it is held by another agent; take another task or wait for it",
            args.task
        )));
    }
    let (task, seen, agent) = (args.task, args.seen_version, me.clone());
    task_write(coord, who, "mcp:claim_task", move |tx, now| {
        claim(tx, &task, &agent, Some(seen), now)
    })
    .await
}

#[derive(Deserialize, JsonSchema)]
struct UpdateArgs {
    /// The task's id
    task: String,
    /// The new status
    status: String,
    /// The decision-log version you last read (work decisions)
    seen_version: u64,
}

struct UpdateTask;

impl CoordTool for UpdateTask {
    type Args = UpdateArgs;
    const NAME: &'static str = "update_task";
    const DESCRIPTION: &'static str = "Set your task's status: running, needs-input, in-review or failed (in a job: running, needs-input or in-review)";

    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        args: UpdateArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(update_task(coord, who, args))
    }
}

/// `update_task`: in a job a task is done when its review passed and it is merged, never by its agent's word;
/// outside one an agent may also fail it, and `complete_task` finishes it.
async fn update_task(coord: &Coord, who: &Identity, args: UpdateArgs) -> Result<String, Fail> {
    job_task(&args.task, "task_update")?;
    outside_task_gate(
        coord,
        who,
        "update_task",
        Action::GraphChange,
        &args.task,
        &args.status,
    )
    .await?;
    let job = who.job().is_some();
    let allowed = matches!(
        args.status.as_str(),
        "running" | "needs-input" | "in-review"
    ) || (!job && args.status == "failed");
    if !allowed {
        let says = if job {
            "In a job, a task's status is running, needs-input or in-review (work op=job_complete); review and merge make it done"
        } else {
            "A task's status is running, needs-input, in-review or failed (work op=job_complete finishes it)"
        };
        return Err(Fail::args(says));
    }
    set_task_status(coord, who, args.task, args.status, args.seen_version).await
}

async fn set_task_status(
    coord: &Coord,
    who: &Identity,
    task: String,
    status: String,
    seen: u64,
) -> Result<String, Fail> {
    let me = who.me()?.to_owned();
    let agent = me.clone();
    task_write(coord, who, "mcp:update_task", move |tx, now| {
        set_status(tx, &task, &agent, &status, Some(seen), now)
    })
    .await
}

struct CompleteTask;

impl CoordTool for CompleteTask {
    type Args = ClaimArgs;
    const NAME: &'static str = "complete_task";
    const DESCRIPTION: &'static str =
        "Your task is done (in a job: it goes to review, then is merged)";

    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        args: ClaimArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            job_task(&args.task, "task_complete")?;
            outside_task_gate(
                coord,
                who,
                "complete_task",
                Action::TaskDone,
                &args.task,
                "done",
            )
            .await?;
            let status = if who.job().is_some() {
                "in-review"
            } else {
                "done"
            };
            set_task_status(coord, who, args.task, status.into(), args.seen_version).await
        })
    }
}

// ---- escalate ----

#[derive(Deserialize, JsonSchema)]
struct EscalateArgs {
    /// What it is about
    subject: String,
    /// What needs deciding
    text: String,
    /// The decision-log version you last read (work decisions)
    seen_version: u64,
}

struct Escalate;

impl CoordTool for Escalate {
    type Args = EscalateArgs;
    const NAME: &'static str = "escalate";
    const DESCRIPTION: &'static str = "Ask the user to decide something (a clash, a question): queued for them (the job window shows it); go on with what does not depend on it";

    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        args: EscalateArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(escalate(coord, who, args))
    }
}

/// `escalate`: a question to the user (its text starts `[escalation]`, which makes the store's event a question).
async fn escalate(coord: &Coord, who: &Identity, args: EscalateArgs) -> Result<String, Fail> {
    if who.outside_kind().is_some() {
        return Err(Fail::refused(
            "escalate is for drgnx's own job agents: ask the user with work op=ask",
        ));
    }
    let me = who.me()?.to_owned();
    let (subject, _) = text_cut(Some(args.subject.as_str()), "subject")?;
    let (text, _) = text_cut(Some(args.text.as_str()), "text")?;
    let message = SendMessage {
        job: who.job().map(str::to_owned),
        sender: Some(me.clone()),
        recipient: "user".into(),
        text: format!("[escalation] {subject}: {text}"),
        seen: Some(args.seen_version),
        answers: None,
        question: false,
    };
    let sent = send_text(coord, who, message, None).await;
    // a clash the agent is in may open a huddle (the hub decides)
    if sent.is_ok()
        && let Identity::Session { sid, .. } = who
    {
        coord.hub().escalated(sid);
    }
    sent
}
