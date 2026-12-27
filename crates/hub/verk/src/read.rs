//! Task 8's reading tools: inbox, ack, decisions, task and work status (`work_status` is
//! `drgnx-work--status-rows`, `core/drgnx-work.el`, run read-only).

use mimir::BoxFuture;
use mimir::Fail;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::guard::{CoordTool, guarded};
use super::job::{DecisionOut, decisions_out, err, json_text};
use super::tracker::Look;
use super::{Coord, Ctx, Identity, Who};
use norn::kept::KeptOut;
use norn::read::decisions::{decisions_since, seen, version};
use norn::read::messages::{Message, inbox, message};
use norn::read::tasks::{opt, tasks};
use norn::scope::Caller;
use norn::store::{CoordError, Tx};
use norn::write::cards::{NewCard, card_create};
use norn::write::messages::mark;
use norn::write::meta::set_seen;
use std::sync::Arc;
use urdr::graph::entity;
use urdr::graph::walk::Seen;

/// This file's tools.
pub fn tools() -> Vec<Box<dyn mimir::Tool<Ctx>>> {
    vec![
        guarded(ReadInbox),
        guarded(Ack),
        guarded(ReadDecisions),
        guarded(TaskStatus),
        guarded(WorkStatus),
    ]
}

#[derive(Deserialize, JsonSchema)]
struct NoArgs {}

/// A list as the Lisp's `--jsonable` writes it: an empty list is `null`.
fn list_text<T: Serialize>(rows: Vec<T>) -> String {
    json_text(&(!rows.is_empty()).then_some(rows))
}

// ---- read_inbox ----

/// A message row as the Lisp's `drgnx-coord--message-plist` gives it (keys in its order).
#[derive(Serialize)]
struct MessageOut {
    id: i64,
    job: Option<String>,
    sender: Option<String>,
    recipient: Option<String>,
    text: Option<String>,
    state: String,
    reason: Option<String>,
    at: Option<f64>,
    delivered: Option<f64>,
    read: Option<f64>,
    acted: Option<f64>,
}

impl From<Message> for MessageOut {
    fn from(m: Message) -> Self {
        MessageOut {
            id: m.id,
            job: m.job,
            sender: m.sender,
            recipient: m.recipient,
            text: m.text,
            state: m.state,
            reason: m.reason,
            at: m.at,
            delivered: m.delivered,
            read: m.read,
            acted: m.acted,
        }
    }
}

struct ReadInbox;

impl CoordTool for ReadInbox {
    type Args = NoArgs;
    const NAME: &'static str = "read_inbox";
    const DESCRIPTION: &'static str = "Messages to you not read yet (they become read)";

    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        _: NoArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(read_inbox(coord, who))
    }
}

/// The caller's queued and delivered messages, which become read; the rows are as they were read. Only a message that
/// the answer shows is marked: a held notice stays, and under a list that moved every message stays.
async fn read_inbox(coord: &Coord, who: &Identity) -> Result<String, Fail> {
    let me = who.me()?.to_owned();
    let sid = me.clone();
    let now = coord.now();
    let rows = coord
        .db()
        .read(move |c| Ok(inbox(c, &me, &["queued", "delivered"])?))
        .await
        .map_err(err)?;
    let ids: Vec<i64> = rows.iter().map(|m| m.id).collect();
    let about = coord
        .db()
        .read(move |c| {
            let mut out = Vec::new();
            for id in ids {
                if let Some(record) = norn::write::notices::about(c, id)? {
                    out.push((id, record));
                }
            }
            Ok(out)
        })
        .await
        .map_err(err)?;
    let kept = super::kept::of_answer(coord).await?;
    kept.judge(about.iter().map(|(_, record)| record.clone()).collect())
        .await
        .map_err(err)?;
    let held: Vec<i64> = about
        .iter()
        .filter(|(_, record)| kept.keeps(record))
        .map(|(id, _)| *id)
        .collect();
    super::kept::stands().await?;
    let rows: Vec<Message> = rows.into_iter().filter(|m| !held.contains(&m.id)).collect();
    let shown: Vec<i64> = rows.iter().map(|m| m.id).collect();
    if !shown.is_empty() {
        coord
            .db()
            .write(who.tx_meta("mcp:read_inbox"), move |tx| {
                for id in &shown {
                    mark(tx, *id, "read", now)?;
                }
                Ok(())
            })
            .await
            .map_err(err)?;
    }
    let mut out: Vec<MessageOut> = rows.into_iter().map(MessageOut::from).collect();
    // an outside manager's wake: what changed since its last look, from the hub, once (made now, no timer)
    if let Some(text) = coord.hub().inbox_digest(&sid).await {
        out.push(MessageOut {
            id: 0,
            job: None,
            sender: Some("hub".into()),
            recipient: Some(sid),
            text: Some(format!("[graph changes since your last look]\n{text}")),
            state: "read".into(),
            reason: None,
            at: Some(now),
            delivered: None,
            read: Some(now),
            acted: None,
        });
    }
    Ok(list_text(out))
}

// ---- ack ----

#[derive(Deserialize, JsonSchema)]
struct AckArgs {
    /// The message's id
    id: i64,
}

struct Ack;

impl CoordTool for Ack {
    type Args = AckArgs;
    const NAME: &'static str = "ack";
    const DESCRIPTION: &'static str = "Say you acted on a message";

    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        args: AckArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(ack(coord, who, args))
    }
}

/// `ack`: the message must be the caller's; nothing changed means no news for the hub.
async fn ack(coord: &Coord, who: &Identity, args: AckArgs) -> Result<String, Fail> {
    let id = args.id;
    let found = coord
        .db()
        .read(move |c| message(c, id))
        .await
        .map_err(err)?;
    let no_message = || Fail::not_found(format!("No message {id} for you"));
    let Some(m) = found else {
        return Err(no_message());
    };
    if m.recipient.as_deref() != Some(who.me()?) {
        return Err(no_message());
    }
    let now = coord.now();
    let moved = coord
        .db()
        .write(who.tx_meta("mcp:ack"), move |tx| mark(tx, id, "acted", now))
        .await
        .map_err(err)?;
    if moved {
        coord.hub().notify();
    }
    Ok("acted".into())
}

// ---- read_decisions ----

#[derive(Deserialize, JsonSchema)]
struct ReadDecisionsArgs {
    /// The last version you read (0 for all)
    since: Option<i64>,
}

#[derive(Serialize)]
struct DecisionsOut {
    version: u64,
    decisions: Option<Vec<DecisionOut>>,
}

struct ReadDecisions;

impl CoordTool for ReadDecisions {
    type Args = ReadDecisionsArgs;
    const NAME: &'static str = "read_decisions";
    const DESCRIPTION: &'static str =
        "The decision log since a version (0: all), and the current version";

    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        args: ReadDecisionsArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(read_decisions(coord, who, args))
    }
}

/// `read_decisions`: the caller's `seen` is set to the current version, only when it changed (the hub stops telling
/// it).
async fn read_decisions(
    coord: &Coord,
    who: &Identity,
    args: ReadDecisionsArgs,
) -> Result<String, Fail> {
    let me = who.id().map(str::to_owned);
    let since = args.since.unwrap_or(0).max(0) as u64;
    let (v, last, found) = {
        let me = me.clone();
        coord
            .db()
            .read(move |c| {
                let v = version(c)?;
                let last = match &me {
                    Some(me) => Some(seen(c, me)?),
                    None => None,
                };
                Ok((v, last, decisions_since(c, since, None)?))
            })
            .await
            .map_err(err)?
    };
    let kept = super::kept::of_answer(coord).await?;
    kept.judge(found.iter().map(|d| format!("decision:{}", d.n)).collect())
        .await
        .map_err(err)?;
    let held = |n: i64| kept.keeps(&format!("decision:{n}"));
    // a decision of the caller's own job that it has not seen and is not shown: the user gets a word
    let own = match who {
        Identity::Session { job, .. } => job.as_deref(),
        _ => None,
    };
    let unshown: Vec<i64> = found
        .iter()
        .filter(|d| held(d.n) && own.is_some() && d.job.as_deref() == own)
        .filter(|d| d.ver.zip(last).is_some_and(|(ver, last)| ver as u64 > last))
        .map(|d| d.n)
        .collect();
    let found: Vec<_> = found.iter().filter(|d| !held(d.n)).cloned().collect();
    super::kept::stands().await?;
    if let (Some(me), Some(last)) = (me, last)
        && last != v
    {
        // the version is seen, the held ones too: the gate is for what an agent can read, and a decision that it may
        // not read holds up none of its calls
        let now = coord.now();
        let job = own.map(str::to_owned);
        let told = !unshown.is_empty();
        coord
            .db()
            .write(who.tx_meta("mcp:read_decisions"), move |tx| {
                set_seen(tx, &me, v)?;
                if unshown.is_empty() {
                    return Ok(());
                }
                let title = format!(
                    "session {me} was not shown {} decision(s) of its job: your deny list keeps something in them from \
                     agents, or it cannot be asked",
                    unshown.len()
                );
                let card = NewCard {
                    job,
                    task: None,
                    kind: Some("agent".into()),
                    title: Some(title),
                    data: Some(serde_json::json!({"session": me, "decisions": unshown})),
                };
                card_create(tx, card, now)?;
                Ok(())
            })
            .await
            .map_err(err)?;
        if told {
            coord.hub().notify();
        }
    }
    Ok(json_text(&DecisionsOut {
        version: v,
        decisions: decisions_out(&found),
    }))
}

// ---- task_status ----

#[derive(Deserialize, JsonSchema)]
struct TaskStatusArgs {
    /// The job (default: yours)
    job: Option<String>,
}

/// A job's task as the Lisp's `drgnx-coord--task-plist` gives it (keys in its order).
#[derive(Serialize)]
struct TaskOut {
    id: String,
    n: i64,
    title: Option<String>,
    role: Option<String>,
    status: Option<String>,
    agent: Option<String>,
    lease_until: Option<f64>,
    deps: Option<Vec<String>>,
}

struct TaskStatus;

impl CoordTool for TaskStatus {
    type Args = TaskStatusArgs;
    const NAME: &'static str = "task_status";
    const DESCRIPTION: &'static str = "The job's tasks: status, agent, dependencies";

    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        args: TaskStatusArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(task_status(coord, who, args))
    }
}

/// `task_status`: the named job's tasks, else the caller's job's (an outside caller has none: `null`).
async fn task_status(coord: &Coord, who: &Identity, args: TaskStatusArgs) -> Result<String, Fail> {
    let Some(job) = args.job.or_else(|| who.job().map(str::to_owned)) else {
        return Ok("null".into());
    };
    let list = coord
        .db()
        .read(move |c| tasks(c, &job))
        .await
        .map_err(err)?;
    let kept = super::kept::of_answer(coord).await?;
    let id_of = |id: &str| format!("task:{}", id.trim_start_matches("task:"));
    kept.judge(list.iter().map(|t| id_of(&t.row.id)).collect())
        .await
        .map_err(err)?;
    Ok(list_text(
        list.into_iter()
            .filter(|t| !kept.keeps(&id_of(&t.row.id)))
            .map(|t| TaskOut {
                id: t.row.id,
                n: t.row.n,
                title: t.row.title,
                role: t.row.role,
                status: t.row.status,
                agent: t.row.agent,
                lease_until: t.row.lease_until,
                deps: (!t.deps.is_empty()).then_some(t.deps),
            })
            .collect(),
    ))
}

// ---- work_status ----

/// One node of the work tracker's graph, with what the counts read (`drgnx-work--row-node`).
struct Node {
    id: String,
    kind: Option<String>,
    title: Option<String>,
    path: Option<String>,
    status: Option<String>,
    parent: Option<String>,
}

/// The select of a node row, as literal text, so a statement is `concat!`ed at compile time.
macro_rules! node_select {
    () => {
        "select id, kind, title, path, status, parent from node"
    };
}

/// The row closure for `node_select!` (a macro: `urdr` does not export SQLite's row type).
macro_rules! node_row {
    () => {
        |r| {
            Ok(Node {
                id: r.get(0)?,
                kind: r.get(1)?,
                title: r.get(2)?,
                path: r.get(3)?,
                status: r.get(4)?,
                parent: r.get(5)?,
            })
        }
    };
}

/// Node ID, or `None` (`drgnx-work-node`).
fn node(tx: &Tx, id: &str) -> Result<Option<Node>, CoordError> {
    opt(tx.query_row(concat!(node_select!(), " where id = ?1"), [id], node_row!()))
}

/// The tree children of ID (`drgnx-work-children`): the nodes whose parent it is, then those with a `derives` or
/// `implements` edge into it.  The Lisp sorts the second part; the counts do not depend on the order.
fn children(tx: &Tx, id: &str) -> Result<Vec<Node>, CoordError> {
    let mut out: Vec<Node> = {
        let mut st = tx.prepare(concat!(
            node_select!(),
            " where parent = ?1 order by ord, line, title"
        ))?;
        let rows = st.query_map([id], node_row!())?;
        rows.collect::<Result<_, _>>()?
    };
    for kind in ["derives", "implements"] {
        let srcs: Vec<String> = {
            let mut st =
                tx.prepare("select src from edge where dst = ?1 and kind = ?2 order by src")?;
            let rows = st.query_map((id, kind), |r| r.get(0))?;
            rows.collect::<Result<_, _>>()?
        };
        for src in srcs {
            out.extend(node(tx, &src)?);
        }
    }
    Ok(out)
}

/// `(DONE . ALL)` of NODES whose status is done.
fn done_of<'a>(nodes: impl Iterator<Item = &'a Node>, done: impl Fn(&Node) -> bool) -> Pair {
    nodes.fold((0, 0), |(d, n), x| (d + usize::from(done(x)), n + 1))
}

/// `(DONE, ALL)`, which the row writes as `[done, all]`.
type Pair = (usize, usize);

/// A plan's compact row: what a list of plans needs, nothing a read of the plan adds.
#[derive(Serialize)]
struct WorkRow {
    id: String,
    title: Option<String>,
    /// The plan's view file.
    path: Option<String>,
    /// The plan's own status (from its tasks').
    status: Option<String>,
    counts: Counts,
    steps: Pair,
    /// Its tasks' estimates, in days (left out when no task has one).
    #[serde(skip_serializing_if = "Option::is_none")]
    estimate_days: Option<f64>,
    /// The days its tasks took so far: lanes working on them and their runs (left out when none).
    #[serde(skip_serializing_if = "is_zero")]
    actual_days: f64,
    /// The days its open tasks' estimates come to, calibrated by its done ones (left out with no estimate).
    #[serde(skip_serializing_if = "Option::is_none")]
    forecast_days: Option<f64>,
    /// The longest chain of its open tasks through `blocks` by forecast, first blocker first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    critical_path: Vec<String>,
}

fn is_zero(v: &f64) -> bool {
    *v == 0.0
}

/// A plan's tasks by status.  `done` counts every closed task (done, accepted, dropped, superseded: nothing left to
/// do); `waiting` also those that need input and the parked ones; `all` is every task.
#[derive(Serialize, Default, Debug, PartialEq, Eq)]
struct Counts {
    done: usize,
    in_review: usize,
    blocked: usize,
    waiting: usize,
    running: usize,
    open: usize,
    all: usize,
}

impl Counts {
    fn of<'a>(statuses: impl Iterator<Item = Option<&'a str>>) -> Counts {
        let mut c = Counts::default();
        for s in statuses {
            c.all += 1;
            match s.unwrap_or("open") {
                "done" | "accepted" | "dropped" | "superseded" => c.done += 1,
                "in-review" => c.in_review += 1,
                "blocked" => c.blocked += 1,
                "waiting" | "needs-input" | "parked" => c.waiting += 1,
                "running" => c.running += 1,
                _ => c.open += 1,
            }
        }
        c
    }
}

/// `drgnx-work-counts` of PLAN: its tasks by status, and its steps as `[done, all]`.
fn counts(tx: &Tx, plan: &str) -> Result<(Counts, Pair), CoordError> {
    let kids = children(tx, plan)?;
    let is = |n: &Node, kind: &str| n.kind.as_deref() == Some(kind);
    let is_done = |n: &Node| n.status.as_deref() == Some("done");
    let task_nodes: Vec<&Node> = kids.iter().filter(|n| is(n, "task")).collect();
    let mut task_kids = Vec::new();
    for t in &task_nodes {
        task_kids.extend(children(tx, &t.id)?);
    }
    let done_tasks: Vec<&str> = task_nodes
        .iter()
        .filter(|n| is_done(n))
        .map(|n| n.id.as_str())
        .collect();
    // a step is done when ticked, or when its task is complete
    let steps = done_of(task_kids.iter().filter(|n| is(n, "step")), |n| {
        is_done(n) || n.parent.as_deref().is_some_and(|p| done_tasks.contains(&p))
    });
    Ok((
        Counts::of(task_nodes.iter().map(|n| n.status.as_deref())),
        steps,
    ))
}

/// The most plans a page of `work_status` holds.
const WORK_PAGE_MAX: u32 = 50;
const WORK_PAGE: u32 = 20;

#[derive(Deserialize, JsonSchema)]
struct WorkStatusArgs {
    /// A plan status (`open`, `done`...) or `all`; default every plan not done
    status: Option<String>,
    /// At most this many plans (1 to 50, default 20)
    limit: Option<u32>,
    /// The `next_cursor` of the page before
    cursor: Option<String>,
    /// Only plans whose path starts with this
    path_prefix: Option<String>,
}

/// A page of plans, sorted by path, and the cursor of the next one (`drgnx-work--status-rows`, filtered).
fn status_rows(
    tx: &Tx,
    caller: &Caller,
    a: &WorkStatusArgs,
    offset: usize,
    limit: usize,
    now: f64,
    kept: &Arc<KeptOut>,
) -> Result<(Vec<WorkRow>, Option<String>), CoordError> {
    let plans: Vec<Node> = {
        // `node` is a view (no rowid): plans with the same path (or none) keep id order
        let mut st = tx.prepare(concat!(node_select!(), " where kind = 'plan' order by id"))?;
        let rows = st.query_map([], node_row!())?;
        rows.collect::<Result<_, _>>()?
    };
    // the caller's projects only, as the other tracker tools read
    let look = Look::new(tx, caller, now, kept)?;
    let mut seen = Vec::with_capacity(plans.len());
    for p in plans {
        if let Some(e) = entity::by_id(tx, &p.id)?
            && look.seen(&e) == Seen::Full
        {
            seen.push(p);
        }
    }
    let mut plans = seen;
    plans.retain(|p| match a.status.as_deref() {
        None => p.status.as_deref() != Some("done"),
        Some("all") => true,
        Some(s) => p.status.as_deref() == Some(s),
    });
    if let Some(prefix) = &a.path_prefix {
        plans.retain(|p| {
            p.path
                .as_deref()
                .is_some_and(|x| x.starts_with(prefix.as_str()))
        });
    }
    // `string<` reads a missing path as the symbol `nil`; the sort is stable
    plans.sort_by(|a, b| {
        a.path
            .as_deref()
            .unwrap_or("nil")
            .cmp(b.path.as_deref().unwrap_or("nil"))
    });
    let more = plans.len() > offset + limit;
    let mut rows = Vec::new();
    for p in plans.into_iter().skip(offset).take(limit) {
        let (counts, steps) = counts(tx, &p.id)?;
        let tasks: Vec<(String, Option<String>)> = children(tx, &p.id)?
            .into_iter()
            .filter(|n| n.kind.as_deref() == Some("task"))
            .map(|n| (n.id, n.status))
            .collect();
        let a = norn::read::actuals::of_plan(tx, &tasks, now)?;
        rows.push(WorkRow {
            id: p.id,
            title: p.title,
            path: p.path,
            status: p.status,
            counts,
            steps,
            estimate_days: a.estimate_days,
            actual_days: a.actual_days,
            forecast_days: a.forecast_days,
            critical_path: a.critical_path,
        });
    }
    Ok((rows, more.then(|| format!("o:{}", offset + limit))))
}

struct WorkStatus;

impl CoordTool for WorkStatus {
    type Args = WorkStatusArgs;
    const NAME: &'static str = "work_status";
    const DESCRIPTION: &'static str = "The work tracker's plans, paged: id, title, path, status, counts (tasks by status) and steps as [done, all]; default the plans not done (status: a word or all; limit, cursor, path_prefix)";

    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        args: WorkStatusArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            let limit = args.limit.unwrap_or(WORK_PAGE);
            if !(1..=WORK_PAGE_MAX).contains(&limit) {
                return Err(Fail::args(format!(
                    "limit takes 1 to {WORK_PAGE_MAX}, not {limit}"
                )));
            }
            let offset = super::tracker::offset_of(&args.cursor)?;
            let now = coord.now();
            let caller = super::tracker::caller_of(coord, who, false).await?;
            let kept = super::kept::of_answer(coord).await?;
            let (rows, next) = kept
                .read(coord.db(), move |tx, kept| {
                    status_rows(tx, &caller, &args, offset, limit as usize, now, kept)
                })
                .await
                .map_err(err)?;
            let mut out = serde_json::json!({ "plans": rows });
            if let Some(n) = next {
                out["next_cursor"] = serde_json::json!(n);
            }
            Ok(json_text(&out))
        })
    }
}
