//! The tracker (Task 13; storage §6.3, answers 2 and 4, calls 5, 6, 16, 17): agents create and change tasks in their
//! project — optimistic versions, fenced leases, splits, links without cycles, labels by add and remove, user-made
//! tasks behind the user's grant — and the agents affected get notices (docs/develop/coordination.md, "The
//! tracker").
//!
//! A tracker task is an entity of kind `task`, origin `recorded`, id `task:<prefix>-<10 base36>`, in its project, with
//! `data {labels?, acceptance?, tracker_tools?, lease_end?}` and no `data.job` (a job's task is `task:JOB#N`, the job
//! runner's: call 5). Every op is one tx (the caller's) and one `event` of kind `task`; [`op`] runs it, [`ops`] holds
//! one function per op, [`notices`] says who is told.

pub mod notices;
pub mod ops;
pub mod tree;

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use urdr::Connection;
use urdr::graph::entity::{self, Ent, FieldChange, Origin};
use urdr::graph::schema::SENTINEL;
use urdr::graph::walk::{Scope, Seen};
use urdr::graph::{Class, Tx, WriteError};

use crate::project::base36;
use crate::scope::{self, Caller, Reach, StoreScope};

/// A link op's kind (a `norn::kinds::LINKS` name).
pub type LinkName = String;

/// How long a claim holds without a heartbeat (as the job runner's lease, `drgnx-coord-lease-minutes`).
pub const LEASE_SECS: f64 = 15.0 * 60.0;
/// The longest body, acceptance or note, in characters: a longer one is refused, never cut.
pub const TEXT_MAX: usize = 32_000;
/// The longest reason of a change of state, in characters. The note that it comes from has the whole text.
pub const REASON_MAX: usize = 8000;
/// The longest title, in characters (one line).
pub const TITLE_MAX: usize = 200;
/// The longest label, in characters (one line).
pub const LABEL_MAX: usize = 64;
/// The statuses an `Update` may set: `claimed` comes from `Claim`, and `ready` is computed, never stored.
pub const STATUSES: &[&str] = &[
    "open",
    "running",
    "waiting",
    "needs-input",
    "in-review",
    "blocked",
    "done",
    "dropped",
    "accepted",
    "parked",
    "superseded",
];
/// Whether a live `supersedes` link ends at task N: another task replaced it (`superseded` needs one).
pub fn replaced_by_link(c: &Connection, n: i64) -> Result<bool, WriteError> {
    Ok(c.query_row(
        &format!("select count(*) from link where kind = 'supersedes' and dst = ?1 and tx_to = {SENTINEL}"),
        [n],
        |r| r.get::<_, i64>(0),
    )? > 0)
}
/// The statuses that close a task: its `blocks` and its parent's wait end.  `accepted` is finished like `done` (a spike
/// whose result was accepted); `parked` and `superseded` are closed, not open.
pub const CLOSED: &[&str] = &["done", "dropped", "accepted", "parked", "superseded"];

/// A column of the board (agent system part 1, Calls made 17).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Column {
    Queued,
    Running,
    Waiting,
    NeedsYou,
    Review,
    Done,
}

/// The board column of a task with STATUS: `open`, `blocked` and the computed `ready` are queued, `claimed` and
/// `running` running, `waiting` (on a job, a machine or another agent) waiting, `needs-input` needs you,
/// `in-review` review, `done` and `dropped` done.  A status this list does not know is queued.
pub fn board_column(status: &str) -> Column {
    match status {
        "claimed" | "running" => Column::Running,
        "waiting" => Column::Waiting,
        "needs-input" => Column::NeedsYou,
        "in-review" => Column::Review,
        "done" | "dropped" | "accepted" | "parked" | "superseded" => Column::Done,
        _ => Column::Queued,
    }
}

/// What a wait point waits for (a `blocks` link's `data`: `{wait: "status", status}` or `{wait: "landed"}`; a
/// `blocks` link without it waits for its blocker to close).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wait {
    /// The blocker reaches this status (or closes).
    Status(String),
    /// A merge carrying the blocker lands (`write::merges`); its status alone never clears it.
    Landed,
}

impl Wait {
    /// The link's `data`.
    pub fn data(&self) -> serde_json::Value {
        match self {
            Wait::Status(s) => json!({"wait": "status", "status": s}),
            Wait::Landed => json!({"wait": "landed"}),
        }
    }
}

/// One tracker operation (`task_write`'s ops; `tasks/write`).
#[derive(Clone, Debug, PartialEq)]
pub enum TaskOp {
    Create {
        title: String,
        body: Option<String>,
        priority: Option<i64>,
        labels: Vec<String>,
        acceptance: Option<String>,
        parent: Option<String>,
    },
    Update {
        id: String,
        ver: i64,
        title: Option<String>,
        body: Option<String>,
        priority: Option<i64>,
        acceptance: Option<String>,
        status: Option<String>,
    },
    Claim {
        id: String,
    },
    Heartbeat {
        id: String,
        lease: i64,
    },
    Release {
        id: String,
        lease: i64,
        note: Option<String>,
    },
    Handoff {
        id: String,
        lease: i64,
        to: Option<String>,
        note: String,
    },
    Reassign {
        id: String,
        ver: i64,
        to: Option<String>,
        note: String,
    },
    Split {
        id: String,
        ver: i64,
        parts: Vec<String>,
        /// `children` (default) or `replace`.
        mode: Option<String>,
    },
    Complete {
        id: String,
        lease: i64,
        note: Option<String>,
    },
    Link {
        src: String,
        kind: LinkName,
        dst: String,
    },
    /// A wait point: SRC `blocks` DST until WAIT (in or across plans; `work op=task_link kind=blocks wait=…`).
    Wait {
        src: String,
        dst: String,
        wait: Wait,
    },
    Note {
        id: String,
        text: String,
    },
    Unlink {
        src: String,
        kind: LinkName,
        dst: String,
    },
    Label {
        id: String,
        add: Vec<String>,
        remove: Vec<String>,
    },
    /// OP (a `create` or an `update`) and the type WORD for its task (empty: none), in one write.
    Typed {
        op: Box<TaskOp>,
        word: String,
    },
    /// Put 1 to 500 tasks, each with all below it, under another parent or at the top.
    Move {
        moves: Vec<tree::MoveOne>,
    },
    /// User class only: fields of 1 to 500 tasks in one write, all or nothing.
    Set {
        items: Vec<tree::SetItem>,
    },
    /// User class only: set or clear `data.tracker_tools`.
    Tools {
        id: String,
        tracker: Option<bool>,
    },
}

impl TaskOp {
    /// The op's name (`task_write`'s `op`, the event's first word).
    pub fn name(&self) -> &'static str {
        match self {
            TaskOp::Create { .. } => "create",
            TaskOp::Update { .. } => "update",
            TaskOp::Claim { .. } => "claim",
            TaskOp::Heartbeat { .. } => "heartbeat",
            TaskOp::Release { .. } => "release",
            TaskOp::Handoff { .. } => "handoff",
            TaskOp::Reassign { .. } => "reassign",
            TaskOp::Split { .. } => "split",
            TaskOp::Complete { .. } => "complete",
            TaskOp::Link { .. } | TaskOp::Wait { .. } => "link",
            TaskOp::Unlink { .. } => "unlink",
            TaskOp::Label { .. } => "label",
            TaskOp::Typed { op, .. } => op.name(),
            TaskOp::Move { .. } => "move",
            TaskOp::Set { .. } => "set",
            TaskOp::Note { .. } => "note",
            TaskOp::Tools { .. } => "tools",
        }
    }

    /// The task the op may close (a `complete`, or an `update` to `done`): the one whose project's close rule the op
    /// takes ([`CloseRule`]); `None` for every other op, which takes none.
    pub fn closing(&self) -> Option<&str> {
        match self {
            TaskOp::Complete { id, .. } => Some(id),
            TaskOp::Update {
                id,
                status: Some(s),
                ..
            } if s == "done" => Some(id),
            TaskOp::Typed { op, .. } => op.closing(),
            _ => None,
        }
    }

    /// The existing entity the op is about (a link's source); `None` for `Create`.
    fn subject(&self) -> Option<&str> {
        match self {
            TaskOp::Create { .. } | TaskOp::Move { .. } | TaskOp::Set { .. } => None,
            TaskOp::Typed { op, .. } => op.subject(),
            TaskOp::Link { src, .. } | TaskOp::Unlink { src, .. } | TaskOp::Wait { src, .. } => {
                Some(src)
            }
            TaskOp::Update { id, .. }
            | TaskOp::Claim { id }
            | TaskOp::Heartbeat { id, .. }
            | TaskOp::Release { id, .. }
            | TaskOp::Handoff { id, .. }
            | TaskOp::Reassign { id, .. }
            | TaskOp::Split { id, .. }
            | TaskOp::Complete { id, .. }
            | TaskOp::Label { id, .. }
            | TaskOp::Note { id, .. }
            | TaskOp::Tools { id, .. } => Some(id),
        }
    }
}

/// How a lease was lost.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LostHow {
    Expired,
    Reassign,
    Reclaimed,
}

/// What an op answers (a refusal is `Err(WriteError::Refused)` with what to do next).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskAnswer {
    Done {
        id: String,
        title: String,
        ver: i64,
        lease: Option<i64>,
        /// The tasks a `Split` made, in the order of its parts.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        parts: Vec<String>,
    },
    Conflict {
        id: String,
        ver: i64,
        changed_since: Vec<FieldChange>,
        next: String,
    },
    LeaseLost {
        by: Option<String>,
        how: LostHow,
        tx: i64,
        note: Option<String>,
        next: String,
    },
    /// "Only I close my tasks": a close card instead of `done`.
    Proposed { card: i64 },
    /// A `move` is done: each task with the parent it had, and what grants reach more (after a move of the user's).
    Moved {
        moved: Vec<tree::Touched>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        gained: Vec<tree::Gain>,
    },
    /// A `set` is done.
    Set { set: Vec<tree::Touched> },
    /// A `set` found fields that changed since the caller read them: nothing written.
    SetConflict { conflicts: Vec<tree::Clash> },
}

/// The op's own work, without its event.
fn run(
    tx: &mut Tx<'_>,
    caller: &Caller,
    closes: &CloseRule,
    op: TaskOp,
) -> Result<TaskAnswer, WriteError> {
    Ok(match op {
        TaskOp::Create {
            title,
            body,
            priority,
            labels,
            acceptance,
            parent,
        } => ops::create(
            tx,
            caller,
            ops::NewTask {
                title,
                body,
                priority,
                labels,
                acceptance,
                parent,
            },
        )?,
        TaskOp::Update {
            id,
            ver,
            title,
            body,
            priority,
            acceptance,
            status,
        } => ops::update(
            tx,
            caller,
            closes,
            &id,
            ver,
            ops::Fields {
                title,
                body,
                priority,
                acceptance,
                status,
            },
        )?,
        TaskOp::Claim { id } => ops::claim(tx, caller, &id)?,
        TaskOp::Heartbeat { id, lease } => ops::heartbeat(tx, caller, &id, lease)?,
        TaskOp::Release { id, lease, note } => {
            ops::release(tx, caller, &id, lease, note.as_deref())?
        }
        TaskOp::Handoff {
            id,
            lease,
            to,
            note,
        } => ops::handoff(tx, caller, &id, lease, to, &note)?,
        TaskOp::Reassign { id, ver, to, note } => ops::reassign(tx, caller, &id, ver, to, &note)?,
        TaskOp::Split {
            id,
            ver,
            parts,
            mode,
        } => ops::split(tx, caller, &id, ver, &parts, mode.as_deref())?,
        TaskOp::Complete { id, lease, note } => {
            ops::complete(tx, caller, closes, &id, lease, note.as_deref())?
        }
        TaskOp::Link { src, kind, dst } => ops::link(tx, caller, &src, &kind, &dst)?,
        TaskOp::Wait { src, dst, wait } => ops::wait_link(tx, caller, &src, &dst, &wait)?,
        TaskOp::Unlink { src, kind, dst } => ops::unlink(tx, caller, &src, &kind, &dst)?,
        TaskOp::Label { id, add, remove } => ops::label(tx, caller, &id, &add, &remove)?,
        TaskOp::Note { id, text } => ops::note(tx, caller, &id, &text)?,
        TaskOp::Tools { id, tracker } => ops::tools(tx, caller, &id, tracker)?,
        TaskOp::Typed { op, word } => typed(tx, caller, closes, *op, &word)?,
        TaskOp::Move { moves } => tree::move_tasks(tx, caller, &moves)?,
        TaskOp::Set { items } => tree::set(tx, caller, closes, &items)?,
    })
}

/// OP, and the type WORD for its task.  The type is written before an update's own fields, so that a close card names
/// the version that stays.
fn typed(
    tx: &mut Tx<'_>,
    caller: &Caller,
    closes: &CloseRule,
    op: TaskOp,
    word: &str,
) -> Result<TaskAnswer, WriteError> {
    match op {
        TaskOp::Update {
            id,
            ver,
            title,
            body,
            priority,
            acceptance,
            status,
        } => {
            let typed = tree::set_type(tx, caller, &id, Some(ver), word)?;
            let fields = ops::Fields {
                title,
                body,
                priority,
                acceptance,
                status,
            };
            match typed {
                TaskAnswer::Done { ver, .. } if fields != ops::Fields::default() => {
                    ops::update(tx, caller, closes, &id, ver, fields)
                }
                other => Ok(other),
            }
        }
        op => match run(tx, caller, closes, op)? {
            TaskAnswer::Done { id, .. } => tree::set_type(tx, caller, &id, None, word),
            other => Ok(other),
        },
    }
}

/// Run OP for CALLER in TX: one tx and one `event`, plus the notices it raises. A conflict or a lost lease writes
/// nothing (no event; a request rolls it back with [`op_or_roll_back`]); a refusal is an error, so the caller's
/// request rolls back. The hub's `notify()` is the caller's, after `COMMIT`.
pub fn op(
    tx: &mut Tx<'_>,
    caller: &Caller,
    closes: &CloseRule,
    op: TaskOp,
) -> Result<TaskAnswer, WriteError> {
    let name = op.name();
    let subject = op.subject().map(str::to_owned);
    let answer = run(tx, caller, closes, op)?;
    // The ops answer from the entity as they read it; an `Update` may have changed the title since.
    let answer = match answer {
        TaskAnswer::Done {
            id,
            title,
            ver,
            lease,
            parts,
        } => TaskAnswer::Done {
            title: entity::by_id(tx.sql(), &id)?
                .and_then(|e| e.title)
                .unwrap_or(title),
            id,
            ver,
            lease,
            parts,
        },
        other => other,
    };
    match &answer {
        TaskAnswer::Done {
            id,
            title,
            ver,
            parts,
            ..
        } => {
            let mut data = json!({"op": name, "id": id, "ver": ver});
            if !parts.is_empty() {
                data["parts"] = json!(parts);
            }
            task_event(tx, caller, &format!("{name} {id}: {title}"), id, &data)?;
        }
        TaskAnswer::Proposed { card } => {
            let id = subject.unwrap_or_default();
            let title = entity::by_id(tx.sql(), &id)?
                .and_then(|e| e.title)
                .unwrap_or_default();
            let data = json!({"op": name, "id": id, "proposed": card});
            task_event(
                tx,
                caller,
                &format!("{name} {id}: {title} (close proposed)"),
                &id,
                &data,
            )?;
        }
        TaskAnswer::Moved { moved: touched, .. } | TaskAnswer::Set { set: touched } => {
            for one in touched {
                let title = entity::by_id(tx.sql(), &one.id)?
                    .and_then(|e| e.title)
                    .unwrap_or_default();
                let data = json!({"op": name, "id": one.id, "ver": one.ver});
                let summary = format!("{name} {}: {title}", one.id);
                task_event(tx, caller, &summary, &one.id, &data)?;
            }
        }
        TaskAnswer::Conflict { .. }
        | TaskAnswer::LeaseLost { .. }
        | TaskAnswer::SetConflict { .. } => {}
    }
    Ok(answer)
}

impl TaskAnswer {
    /// Whether the op wrote: a conflict or a lost lease wrote nothing.
    pub fn wrote(&self) -> bool {
        matches!(
            self,
            TaskAnswer::Done { .. }
                | TaskAnswer::Proposed { .. }
                | TaskAnswer::Moved { .. }
                | TaskAnswer::Set { .. }
        )
    }
}

/// [`op`] as a request's whole write closure: an answer that wrote nothing (a conflict, a lost lease) goes into KEPT
/// and the request fails, so its savepoint rolls back and no empty `tx` row commits. The caller answers with what
/// KEPT holds when the write failed.
pub fn op_or_roll_back(
    tx: &mut Tx<'_>,
    caller: &Caller,
    closes: &CloseRule,
    op: TaskOp,
    kept: &std::sync::Mutex<Option<TaskAnswer>>,
) -> Result<TaskAnswer, WriteError> {
    let answer = self::op(tx, caller, closes, op)?;
    if answer.wrote() {
        return Ok(answer);
    }
    *saman::lock(kept) = Some(answer);
    Err(refused("the op wrote nothing; rolled back"))
}

/// The user accepts a close card: task ID done at VER (the card's), with its event, as [`op`] would ([`ops::accept_close`]).
pub fn accept_close(
    tx: &mut Tx<'_>,
    caller: &Caller,
    id: &str,
    ver: i64,
) -> Result<TaskAnswer, WriteError> {
    let answer = ops::accept_close(tx, caller, id, ver)?;
    if let TaskAnswer::Done { id, title, ver, .. } = &answer {
        let data = json!({"op": "update", "id": id, "ver": ver, "accepted": true});
        task_event(
            tx,
            caller,
            &format!("close accepted {id}: {title}"),
            id,
            &data,
        )?;
    }
    Ok(answer)
}

/// The op's `event` (kind `task`; `event.task` is the entity id, so excise blanks it with the task), through the one
/// event writer.
pub(crate) fn task_event(
    tx: &mut Tx<'_>,
    caller: &Caller,
    summary: &str,
    id: &str,
    data: &Value,
) -> Result<(), WriteError> {
    use crate::store::CoordError;
    use crate::write::event::{self, Event, EventKind, SUMMARY_MAX};
    let e = Event {
        at: tx.at(),
        agent: Some(caller.actor.clone()),
        job: None,
        task: Some(id.to_string()),
        kind: EventKind::Task,
        summary: runstav::text::one_line(summary, SUMMARY_MAX, false),
        data: Some(data.clone()),
        turn: false,
    };
    event::event(tx, e).map_err(|e| match e {
        CoordError::Refused(t) => WriteError::Refused(t),
        CoordError::Missing(t) => WriteError::Missing(t),
        CoordError::Conflict(t) => WriteError::Refused(t),
        CoordError::Sql(t) => WriteError::Sql(t),
        other => WriteError::Sql(other.to_string()),
    })?;
    Ok(())
}

/// The ready tasks in SCOPE with all of LABELS (computed over `link_in`, never stored): open tracker tasks and tasks of
/// an adopted mirror (`data.records.mirror`: the records are the source, the file their mirror), or held ones whose
/// lease ran out, with no open `blocks` into them, no open `parent_of` child and no live lease
/// ([`crate::lifecycle::task::ready`]), by priority then age, at most LIMIT.
pub fn ready(
    conn: &Connection,
    scope: &StoreScope,
    labels: &[String],
    limit: u32,
) -> Result<Vec<Ent>, urdr::SqliteError> {
    let within = match scope.reach() {
        Reach::Everything => String::new(),
        Reach::AnyProject => " and e.project is not null".into(),
        Reach::Projects(ps) => format!(
            " and e.project in ({})",
            ps.iter().map(i64::to_string).collect::<Vec<_>>().join(", ")
        ),
    };
    let ns = crate::lifecycle::task::ready_ns(
        conn,
        &within,
        now_secs(),
        &json!(labels).to_string(),
        limit,
    )?;
    let mut out = Vec::with_capacity(ns.len());
    for n in ns {
        out.extend(entity::by_n(conn, n)?);
    }
    Ok(out)
}

/// Whether entity N is ready at NOW ([`crate::lifecycle::task::ready`], the one readiness fn).
pub(crate) fn is_ready(conn: &Connection, n: i64, now: f64) -> Result<bool, urdr::SqliteError> {
    crate::lifecycle::task::ready(conn, n, now)
}

fn now_secs() -> f64 {
    stund::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

// ---------------------------------------------------------------------------------------------------------- helpers

pub(crate) fn refused(text: impl Into<String>) -> WriteError {
    WriteError::Refused(text.into())
}

/// A row, or `None` for no row.
pub fn opt<T>(r: Result<T, urdr::SqliteError>) -> Result<Option<T>, urdr::SqliteError> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(urdr::SqliteError::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Whether E comes from a file the scan reads (call 6): read-only to agents and the user alike, since the next scan
/// would overwrite a change.
pub(crate) fn is_parsed(e: &Ent) -> bool {
    e.origin == Origin::Parsed
        || e.id.starts_with("task:/")
        // a task of an imported plan file: the file's view owns its status (plans/write changes both)
        || (e.kind == "task" && e.data.get("records").is_some())
        || matches!(
            e.kind.as_str(),
            "spec" | "plan" | "step" | "ruling" | "todo"
        )
}

/// The job of a job task (`task:JOB#N`, `data.job`), else `None`.
pub(crate) fn job_of(e: &Ent) -> Option<String> {
    if e.kind != "task" {
        return None;
    }
    match e.data.get("job") {
        Some(Value::String(j)) => Some(j.clone()),
        Some(Value::Null) | None => None,
        Some(other) => Some(other.to_string()),
    }
}

/// Whether E was made by the user (its creating tx's class is `user`; answer 4, call 17).
pub(crate) fn user_made(tx: &Tx<'_>, e: &Ent) -> Result<bool, WriteError> {
    let class: Option<String> =
        opt(tx
            .sql()
            .query_row("select class from tx where id = ?1", [e.created_tx], |r| {
                r.get(0)
            }))?;
    Ok(class.as_deref() == Some(Class::User.as_str()))
}

/// The actor of the tx that made E.
pub(crate) fn creator(tx: &Tx<'_>, e: &Ent) -> Result<Option<String>, WriteError> {
    Ok(opt(tx.sql().query_row(
        "select actor from tx where id = ?1",
        [e.created_tx],
        |r| r.get(0),
    ))?)
}

/// Where the hub's `work.only-user-closes` setting is asked: by a project's folder (none: the user's own value), and
/// never inside a write: the answer reads a file and the project table, so it comes before the write
/// (`verk::Coord::closes_for_task`).
pub type CloseSource = std::sync::Arc<
    dyn Fn(Option<std::path::PathBuf>) -> mimir::BoxFuture<'static, bool> + Send + Sync,
>;

/// Whether only the user closes the tasks of one project: the answer of the hub's `work.only-user-closes` setting,
/// read before the write that takes it (the writer thread waits for nothing inside its transaction).  Unset (the
/// default), the answer is yes: an unknown setting fails closed, so an agent's done is a proposal to the user, never a
/// close.
#[derive(Clone, Copy, Debug, Default)]
pub struct CloseRule(Option<bool>);

impl CloseRule {
    /// A rule with the answer ON.
    pub fn fixed(on: bool) -> CloseRule {
        CloseRule(Some(on))
    }

    /// Whether "only I close my tasks" is on.
    pub(crate) fn only_user_closes(&self) -> bool {
        self.0.unwrap_or(true)
    }
}

/// The folder of PROJECT (an entity `n`), where the project-local setting is: none for none, or a project with no path.
pub fn project_folder(
    conn: &Connection,
    project: Option<i64>,
) -> Result<Option<std::path::PathBuf>, urdr::SqliteError> {
    let Some(n) = project else {
        return Ok(None);
    };
    Ok(entity::by_n(conn, n)?.and_then(|p| {
        p.data
            .get("path")
            .and_then(Value::as_str)
            .map(std::path::PathBuf::from)
    }))
}

/// Whether E's lease is held and not run out at NOW.
pub(crate) fn live(e: &Ent, now: f64) -> bool {
    e.lease.holder.is_some() && e.lease.until.is_some_and(|u| u > now)
}

/// The entity ID as CALLER may see it (`what` names it in the refusal): missing, retired or out of scope is "no such
/// WHAT" (never "forbidden", so nothing leaks). The flag is false for a stub (an entity without a project, seen by
/// an agent).
pub fn visible(
    tx: &Tx<'_>,
    caller: &Caller,
    id: &str,
    what: &str,
) -> Result<(Ent, bool), WriteError> {
    let no = || WriteError::Missing(format!("no such {what}: {id}"));
    let Some(e) = entity::by_id(tx.sql(), id)?.filter(|e| e.retired_tx.is_none()) else {
        return Err(no());
    };
    if caller.may_write_into(e.project) {
        return Ok((e, true));
    }
    match scope::for_caller(tx.sql(), caller, tx.at())?.allows(e.project) {
        Seen::Hidden => Err(no()),
        Seen::Full => Ok((e, true)),
        Seen::Stub => Ok((e, false)),
    }
}

/// The refusal for a parsed entity (call 6): FULL names its file.
pub(crate) fn from_a_file(e: &Ent, full: bool) -> WriteError {
    let file = if full {
        e.data
            .get("path")
            .and_then(Value::as_str)
            .or_else(|| e.data.pointer("/records/file").and_then(Value::as_str))
            .map(str::to_owned)
            .or_else(|| e.source.clone())
            .unwrap_or_else(|| e.id.clone())
    } else {
        "a file the scan reads".into()
    };
    refused(format!(
        "this comes from {file}; add a note or a task that relates to it"
    ))
}

/// The refusal for a job's task (call 5).
pub(crate) fn of_a_job(job: &str) -> WriteError {
    refused(format!(
        "this task belongs to job {job}: call `work` op=job_claim (not task_claim), job_update (not task_update) or job_complete \
         (not task_complete)"
    ))
}

/// The task ID that CALLER may change: a tracker task (a job's task too when JOBS) in CALLER's project, or in another
/// project when a `task-write` grant covers it for every one of OPS ([`crate::grants::may_write_task`]).
pub(crate) fn writable_task(
    tx: &Tx<'_>,
    caller: &Caller,
    id: &str,
    jobs: bool,
    ops: &[&str],
) -> Result<Ent, WriteError> {
    writable_task_with(tx, caller, &CloseRule::default(), id, jobs, ops)
}

/// [`writable_task`] for OPS that may name `status.done`, whose grants are inert while CLOSES says only the user closes.
pub(crate) fn writable_task_with(
    tx: &Tx<'_>,
    caller: &Caller,
    closes: &CloseRule,
    id: &str,
    jobs: bool,
    ops: &[&str],
) -> Result<Ent, WriteError> {
    let granted = |e: &Ent| -> Result<bool, WriteError> {
        Ok(!ops.is_empty()
            && e.kind == "task"
            && crate::grants::may_write_task(tx.sql(), caller, closes, e.n, ops, tx.at())?)
    };
    let (e, full) = match visible(tx, caller, id, "task") {
        Ok(seen) => seen,
        Err(err) => match entity::by_id(tx.sql(), id)?.filter(|e| e.retired_tx.is_none()) {
            Some(e) if granted(&e)? => (e, true),
            _ => return Err(err),
        },
    };
    if let Some(r) = crate::lifecycle::task::imported_not_adopted(&e) {
        return Err(r.into());
    }
    if is_parsed(&e) {
        let of_a_plan = e.data.pointer("/records/mirror") == Some(&Value::Bool(true));
        if full
            && e.kind == "task"
            && of_a_plan
            && e.data.get("number").is_some()
            && ops.iter().any(|o| o.starts_with("status."))
        {
            return Err(refused(format!(
                "this task is of the plan {}: set its status with `drgnx plan status PLAN TASK STATUS` (or `work` \
                 op=plan_write)",
                e.data
                    .pointer("/records/file")
                    .and_then(Value::as_str)
                    .unwrap_or(&e.id)
            )));
        }
        return Err(from_a_file(&e, full));
    }
    if !jobs && let Some(job) = job_of(&e) {
        return Err(of_a_job(&job));
    }
    if e.kind != "task" {
        return Err(refused(format!("{id} is a {}, not a task", e.kind)));
    }
    if !caller.may_write_into(e.project) && !granted(&e)? {
        return Err(refused(format!(
            "{id} is in another project: a read grant opens reading only; add a task in your project that relates to it, or ask the user for a write grant"
        )));
    }
    Ok(e)
}

/// The random digits of a new id: enough that two hubs that never met give no equal id. An older id has five digits
/// and stays as it is; nothing reads the length.
const SUFFIX_DIGITS: usize = 10;

/// A new id `KIND:<prefix>-<10 base36>`: the prefix is the first two letters of PROJECT's first alias (`xx` without
/// one), the suffix random; an id already taken is drawn again.
pub fn new_id(tx: &Tx<'_>, kind: &str, project: Option<i64>) -> Result<String, WriteError> {
    let slug: Option<String> = match project {
        Some(p) => opt(tx.sql().query_row(
            "select slug from project_alias where project = ?1 order by tx, slug limit 1",
            [p],
            |r| r.get(0),
        ))?,
        None => None,
    };
    let mut prefix: String = slug
        .unwrap_or_default()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .take(2)
        .collect();
    while prefix.len() < 2 {
        prefix.push('x');
    }
    let state = RandomState::new();
    let nanos = stund::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    for attempt in 0..32u32 {
        let mut h = state.build_hasher();
        h.write_i64(tx.id());
        h.write_u32(attempt);
        h.write_u128(nanos);
        let id = format!("{kind}:{prefix}-{}", base36(h.finish(), SUFFIX_DIGITS));
        if entity::by_id(tx.sql(), &id)?.is_none() {
            return Ok(id);
        }
    }
    Err(refused("no free id was found; try again"))
}

/// Refuse FIELD's TEXT when it looks like a secret (with the rule's name).
pub(crate) fn no_secret(field: &str, text: &str) -> Result<(), WriteError> {
    match runstav::secrets::looks_like_secret(text) {
        Some(rule) => Err(refused(format!(
            "the {field} looks like a secret ({rule}); do not store credentials"
        ))),
        None => Ok(()),
    }
}

/// A title: no secret, one line of at most [`TITLE_MAX`], not empty.
pub(crate) fn clean_title(text: &str) -> Result<String, WriteError> {
    no_secret("title", text)?;
    let t = runstav::text::one_line(text, TITLE_MAX, false)
        .trim()
        .to_owned();
    if t.is_empty() {
        return Err(refused("a task needs a title"));
    }
    Ok(t)
}

/// A body, acceptance or note, whole: no secret, no control character, at most [`TEXT_MAX`]. A longer one is refused with
/// both numbers, because a reader of a text that was cut does not know that something is missing.
pub(crate) fn clean_text(field: &str, text: &str) -> Result<String, WriteError> {
    no_secret(field, text)?;
    let clean = runstav::text::cut(text, usize::MAX).0;
    let size = clean.chars().count();
    if size > TEXT_MAX {
        return Err(refused(format!(
            "the {field} has {size} characters, the limit is {TEXT_MAX}: nothing was written. Make it shorter, or write \
             it in parts"
        )));
    }
    Ok(clean)
}

/// Labels: no secret, each one line of at most [`LABEL_MAX`], empty ones dropped, each once.
pub(crate) fn clean_labels(labels: &[String]) -> Result<Vec<String>, WriteError> {
    let mut out: Vec<String> = Vec::new();
    for l in labels {
        no_secret("label", l)?;
        let l = runstav::text::one_line(l, LABEL_MAX, false)
            .trim()
            .to_owned();
        if !l.is_empty() && !out.contains(&l) {
            out.push(l);
        }
    }
    Ok(out)
}

/// E's labels (`data.labels`).
pub fn labels_of(e: &Ent) -> Vec<String> {
    e.data
        .get("labels")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
pub(crate) mod tests;
