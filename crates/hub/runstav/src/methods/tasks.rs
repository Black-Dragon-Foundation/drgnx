//! The tracker for the editor (Urdr Task 15b; storage §6.1, §6.6): what the agents' `task_read` and `task_write` do,
//! as the user (class `user`: the tracker's user rules apply, and `tools` is the user's only).  Every method here is
//! the front's own.
//!
//! - `tasks/ready`: the ready tasks, by priority then age.
//! - `tasks/find`: tasks by words (full text), status, assignee and labels, 50 at a time.
//! - `tasks/outline`: the tree of a project's specs, plans and tasks with their sums, whole or for names of the bus.
//! - `tasks/write`: one tracker operation (`op` and its fields).

use super::method;
use crate::registry::Method;
use crate::types::{AbsPath, Bounded, Capped, Cursor, Status, Text};
use crate::wire::{Error, ErrorCode};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// An entity's id (a tracker task's `task:xx-abcde`, a job's `task:JOB#N`, a parsed one's path form).
pub type EntityId = Bounded<String, 4352>;
/// A label: one line of at most 64.
pub type Label = Bounded<String, 64>;
/// A project: its id (`project:…`) or one of its aliases.
pub type ProjectName = Bounded<String, 256>;
/// Who a task goes to: an agent's actor (`agent:SID`, `ext:…`) or `user`.
pub type Assignee = Bounded<String, 256>;

/// The most tasks one answer lists.
pub const PAGE: u32 = 50;

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ReadyParams {
    /// Only tasks with every one of these labels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Bounded<Vec<Label>, 16>>,
    /// 1 to 50 (default 50).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// Only this project's tasks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectName>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct FindParams {
    /// Words, ranked by full text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<Text>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<Status>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<Assignee>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Bounded<Vec<Label>, 16>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectName>,
    /// Only tasks of this type (large and small letters are equal).
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub word: Option<Label>,
    /// How many tasks at most: 1 to [`FIND_MAX_LIMIT`]; [`PAGE`] when not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `next` of the page before; the same filters must come with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
}

/// The most tasks `limit` of `tasks/find` may ask for (a page also stops at the reply budget).
pub const FIND_MAX_LIMIT: u32 = 200;

/// A page of tasks: each `{id, title, status, priority, assignee, labels, project, ver, lease}`.  At most
/// [`FIND_MAX_LIMIT`]: `tasks/find` pages at its `limit`, and `tasks/ready` at its (at most [`PAGE`]).
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskList {
    #[serde(default)]
    pub tasks: Capped<Value, 200>,
    /// The `cursor` of the next page of `tasks/find`; missing at the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
    /// How many tasks follow this page of `tasks/find`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<u64>,
}

/// The most rows one answer of `tasks/outline` holds (a page also stops at the reply budget).
pub const OUTLINE_PAGE: u32 = 2000;
/// The most names of the bus that `ids` of `tasks/outline` takes.
pub const OUTLINE_IDS: usize = 256;

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OutlineParams {
    pub project: ProjectName,
    /// Only the rows that a change of these names touches: the names as the bus gives them (`task:`, `plan:`,
    /// `spec:`, `merge:`, `row:link:N`; another kind gives nothing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ids: Option<Bounded<Vec<EntityId>, 256>>,
    /// Done tasks are in the outline when they were done at this time or later (seconds; default: 7 days ago).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_since: Option<f64>,
    /// Every task, closed ones too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub all: Option<bool>,
    /// The `next` of the page before; the same params must come with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum OutlineKind {
    Spec,
    Plan,
    Task,
}

/// Who holds a task: a live lease's holder, else the assignee.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Holder {
    /// `user`, `agent` or `outside-agent`; a reader draws a kind it does not know with its name.
    pub kind: String,
    pub id: String,
    pub name: String,
}

/// The tasks below a row that have no part themselves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BelowSum {
    pub done: u64,
    /// Without the dropped, superseded and parked ones.
    pub all: u64,
    /// The parked ones.
    pub aside: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StepSum {
    pub done: u64,
    pub all: u64,
}

/// A spec, a plan or a task of the outline: no text and no acceptance.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OutlineRow {
    pub id: String,
    pub kind: OutlineKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    pub title: String,
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub word: Option<String>,
    pub state: String,
    /// Whether a `claim` takes it now.
    pub can_claim: bool,
    /// How many direct parts it has.
    pub parts: u64,
    /// The blockers that still hold it back.
    #[serde(default)]
    pub waits_for: Capped<String, 64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i64>,
    #[serde(default)]
    pub labels: Capped<String, 32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder: Option<Holder>,
    pub ver: i64,
    pub below: BelowSum,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<StepSum>,
    /// It comes from a file, so the tracker does not change it.
    pub from_file: bool,
}

/// A type of the project and how many tasks have it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TypeCount {
    #[serde(rename = "type")]
    pub word: String,
    pub tasks: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OutlineAnswer {
    /// The version of the store that was read.
    pub version: u64,
    #[serde(default)]
    pub rows: Capped<OutlineRow, 2000>,
    /// With `ids`: what was touched and is not in the outline (any more).
    #[serde(default)]
    pub gone: Capped<String, 2000>,
    /// The project's types, the most used first; none when `ids` touched nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub types: Option<Capped<TypeCount, 200>>,
    /// The `cursor` of the next page; missing at the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
    /// `ids` touched more than one answer holds: read the outline whole.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub whole: bool,
}

/// A tracker operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Op {
    Create,
    Update,
    Claim,
    Heartbeat,
    Release,
    Handoff,
    Reassign,
    Split,
    Complete,
    Link,
    Unlink,
    Label,
    Tools,
    /// A note about the task (`note` is its text).
    Note,
    /// Put tasks, each with all below it, under another parent or at the top (`moves`).
    Move,
    /// Fields of several tasks in one act, all or nothing (`items`).
    Set,
}

/// The most tasks one `move` or `set` takes.
pub const MANY_MAX: usize = 500;

/// One task of a `move`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MoveParam {
    pub id: EntityId,
    /// The new parent; none: to the top.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<EntityId>,
    /// The parent that the caller saw (empty: at the top); another one now refuses the move.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<Bounded<String, 4352>>,
}

/// One task of a `set`: the fields that are given are written.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetParam {
    pub id: EntityId,
    /// The version that the caller read: a field is a conflict only when it changed since.
    pub ver: i64,
    /// Empty: no type.
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub word: Option<Label>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub add: Option<Bounded<Vec<Label>, 32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remove: Option<Bounded<Vec<Label>, 32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<Text>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Text>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptance: Option<Text>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<Status>,
}

/// How a split goes: the parts as children (default), or in the task's place.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SplitMode {
    Children,
    Replace,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct WriteParams {
    pub op: Op,
    /// A request key (1 to 64 of A-Za-z0-9._-). A write that is sent again with the key of one that was applied
    /// gets that one's answer and changes nothing: for a caller that did not get the answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub req: Option<Bounded<String, 64>>,
    /// The task (every op but create, link and unlink).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<EntityId>,
    /// The version the change is based on (update, reassign, split).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ver: Option<i64>,
    /// The lease epoch a claim answered (heartbeat, release, handoff, complete).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<Text>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Text>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Bounded<Vec<Label>, 32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptance: Option<Text>,
    /// Create, update: the task's type, a short word (empty: none).
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub word: Option<Label>,
    /// Move: 1 to 500 tasks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moves: Option<Bounded<Vec<MoveParam>, 500>>,
    /// Set: 1 to 500 tasks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<Bounded<Vec<SetParam>, 500>>,
    /// Create: the new task's parent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<EntityId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<Status>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<Text>,
    /// Handoff, reassign: who next (none: back to open).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<Assignee>,
    /// Split: the parts' titles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parts: Option<Bounded<Vec<Text>, 20>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<SplitMode>,
    /// Link, unlink: the link's ends and kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub src: Option<EntityId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<Bounded<String, 32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dst: Option<EntityId>,
    /// Label: the labels added and removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub add: Option<Bounded<Vec<Label>, 32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remove: Option<Bounded<Vec<Label>, 32>>,
    /// Tools: the tracker tools on or off for sessions working on this task (absent: the profile decides).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracker: Option<bool>,
    /// Create: the project (its id or alias), or the folder whose project it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectName>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<AbsPath>,
}

/// `tasks/write`'s answer: `{id, title, ver, lease?, parts?, tx}` when done, `{moved: {moved, gained?}, tx}` for a
/// move, `{set: {set}, tx}` for a set, else one of `{conflict: {id, ver, changed_since, next}}`, `{set_conflict:
/// {conflicts}}`, `{lease_lost: {by, how, tx, note, next}}` or `{proposed: {card}, tx}`.
pub type WriteAnswer = Value;

fn invalid(path: &str, message: String) -> Error {
    Error::new(ErrorCode::InvalidParams, message).with_path(path)
}

fn check_ready(p: &ReadyParams) -> Result<(), Error> {
    match p.limit {
        Some(n) if n == 0 || n > PAGE => Err(invalid("limit", format!("1 to {PAGE}"))),
        _ => Ok(()),
    }
}

/// The fields each op needs.
fn check_write(p: &WriteParams) -> Result<(), Error> {
    let need = |ok: bool, path: &str| -> Result<(), Error> {
        if ok {
            Ok(())
        } else {
            Err(invalid(
                path,
                format!("{:?} needs {path}", p.op).to_lowercase(),
            ))
        }
    };
    let plain = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    if let Some(req) = &p.req
        && (req.as_str().is_empty() || !req.as_str().chars().all(plain))
    {
        return Err(invalid("req", "1 to 64 of A-Za-z0-9._-".to_owned()));
    }
    match p.op {
        Op::Create => need(p.title.is_some(), "title"),
        Op::Update | Op::Reassign | Op::Split => {
            need(p.id.is_some(), "id")?;
            need(p.ver.is_some(), "ver")?;
            match p.op {
                Op::Reassign => need(p.note.is_some(), "note"),
                Op::Split => need(p.parts.as_ref().is_some_and(|v| !v.is_empty()), "parts"),
                _ => Ok(()),
            }
        }
        Op::Heartbeat | Op::Release | Op::Handoff | Op::Complete => {
            need(p.id.is_some(), "id")?;
            need(p.lease.is_some(), "lease")?;
            if p.op == Op::Handoff {
                need(p.note.is_some(), "note")?;
            }
            Ok(())
        }
        Op::Claim | Op::Label | Op::Tools => need(p.id.is_some(), "id"),
        Op::Note => {
            need(p.id.is_some(), "id")?;
            need(p.note.is_some(), "note")
        }
        Op::Move => need(p.moves.as_ref().is_some_and(|v| !v.is_empty()), "moves"),
        Op::Set => need(p.items.as_ref().is_some_and(|v| !v.is_empty()), "items"),
        Op::Link | Op::Unlink => {
            need(p.src.is_some(), "src")?;
            need(p.kind.is_some(), "kind")?;
            need(p.dst.is_some(), "dst")
        }
    }
}

/// What the user approves of a task: its spec or its plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ApproveGate {
    Spec,
    Plan,
}

/// `tasks/approve`: the user approves TASK's spec or plan. The hub records the gate (`spec_approved` or
/// `plan_approved`), and the task moves on from each stage that only gates decide.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApproveParams {
    pub task: EntityId,
    pub gate: ApproveGate,
}

/// `tasks/approve`'s answer: the stage the task rests in after it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApproveAnswer {
    pub stage: String,
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "tasks/approve", TasksApprove(ApproveParams) -> ApproveAnswer,
            size: Small,
            classes: [User], writes: true, program: Never,
            doc: "the user approves a task's spec or plan: the gate is recorded and the task moves on from each stage that only gates decide (brainstorm, spec, plan); the answer is the stage it rests in",
        ),
        method!(
            "tasks/ready", TasksReady(ReadyParams) -> TaskList,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the ready tracker tasks (open, nothing open blocks them, no live lease), by priority then age",
            check: check_ready,
        ),
        method!(
            "tasks/find", TasksFind(FindParams) -> TaskList,
            size: Paged { default: PAGE, max: FIND_MAX_LIMIT },
            classes: [User], writes: false, program: Free,
            doc: "tasks by words (full text), status, assignee, labels, type and project, 50 a page (limit, cursor; next and remaining in the answer)",
        ),
        method!(
            "tasks/outline", TasksOutline(OutlineParams) -> OutlineAnswer,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the tree of a project's specs, plans and tasks with their sums: open tasks, their parents and what was done in the last 7 days (all: every task), or with ids only what a change of those names touched; pages of 2000 rows",
        ),
        method!(
            "tasks/write", TasksWrite(WriteParams) -> WriteAnswer,
            size: Small,
            classes: [User], writes: true, program: AsAgent,
            doc: "one tracker operation as the user (create, update, claim, heartbeat, release, handoff, reassign, split, complete, link, unlink, label, tools, note, move, set): done, a conflict with what changed, a lost lease, or a close proposal",
            check: check_write,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use crate::registry::find;
    use serde_json::json;

    #[test]
    fn each_op_names_what_it_needs() {
        let w = find("tasks/write").unwrap();
        let path = |v| (w.decode)(&v).err().map(|e| e.path.unwrap_or_default());
        assert_eq!(path(json!({"op": "create"})).as_deref(), Some("title"));
        assert_eq!(path(json!({"op": "create", "title": "t"})), None);
        assert_eq!(
            path(json!({"op": "update", "id": "task:xx-1"})).as_deref(),
            Some("ver")
        );
        assert_eq!(
            path(json!({"op": "complete", "id": "task:xx-1"})).as_deref(),
            Some("lease")
        );
        assert_eq!(
            path(json!({"op": "link", "src": "a", "kind": "blocks"})).as_deref(),
            Some("dst")
        );
        assert_eq!(
            path(json!({"op": "split", "id": "t", "ver": 1, "parts": []})).as_deref(),
            Some("parts")
        );
        assert!(path(json!({"op": "nope"})).is_some());
        let r = find("tasks/ready").unwrap();
        assert!((r.decode)(&json!({"limit": 51})).is_err());
        assert!((r.decode)(&json!({"limit": 5, "labels": ["a"]})).is_ok());
    }
}
