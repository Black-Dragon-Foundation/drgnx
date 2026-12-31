//! A task's lifecycle. Dependencies are not a state: the `blocks` links and the waits are their one store, and
//! [`ready`] is the one readiness fn over them (claim, `ready`, the board and the views all call it).
//!
//! Every transition clears or moves the lease in one place. A closed task opens again only by [`Event::Reopen`] from
//! the user's class.

//!
//! The lifecycle is the tracker's tasks' and the adopted mirrors' pieces': a job's task (`data.job`) is the job
//! runner's, and a piece of a file that was only imported is read-only until the file is adopted.

use serde_json::{Value, json};
use urdr::Connection;
use urdr::graph::entity::{self, Changes, Ent, FieldChange, Home, Lease, Update};
use urdr::graph::schema::SENTINEL;
use urdr::graph::{Class, Tx};

use super::{Corrupt, Exit, Reason, Refused};
use crate::scope::Caller;
use crate::tracker::{LEASE_SECS, notices};

/// How long the wait a plan's `**Status:** blocked — <a task or a merge>` sets holds before the task opens again,
/// with a notice (a week).
pub const WAIT_SECS: f64 = 7.0 * 24.0 * 3600.0;

/// The keys of a task's `data.state` (each state uses some; the others are null).
const KEYS: &[&str] = &["by", "card", "on", "until", "why"];

/// What a waiting task waits on.
#[derive(Clone, Debug, PartialEq)]
pub enum WaitOn {
    /// Task TASK reaching a closed state (or the status STATUS).
    Status { task: String, status: String },
    /// Merge MERGE landing.
    Landed { merge: String },
    /// Job JOB ending.
    Job { job: String },
    /// Agent AGENT answering.
    Agent { agent: String },
}

impl WaitOn {
    /// As `data.state.on` stores it (an array, so a merge-patch replaces it whole).
    fn to_json(&self) -> Value {
        match self {
            WaitOn::Status { task, status } => json!(["status", task, status]),
            WaitOn::Landed { merge } => json!(["landed", merge]),
            WaitOn::Job { job } => json!(["job", job]),
            WaitOn::Agent { agent } => json!(["agent", agent]),
        }
    }

    fn of_json(v: &Value) -> Option<WaitOn> {
        let a = v.as_array()?;
        let s = |i: usize| a.get(i).and_then(Value::as_str).map(str::to_owned);
        Some(match a.first()?.as_str()? {
            "status" => WaitOn::Status {
                task: s(1)?,
                status: s(2)?,
            },
            "landed" => WaitOn::Landed { merge: s(1)? },
            "job" => WaitOn::Job { job: s(1)? },
            "agent" => WaitOn::Agent { agent: s(1)? },
            _ => return None,
        })
    }
}

/// A task's state.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Open,
    Claimed {
        holder: String,
        epoch: i64,
        until: f64,
    },
    Running {
        holder: String,
        epoch: i64,
        until: f64,
    },
    /// Done by an agent, waiting for the user's review.
    InReview {
        by: String,
    },
    /// Waits on the user's answer to CARD.
    NeedsInput {
        card: i64,
    },
    /// Waits on ON, at most until UNTIL (then `Open`, with a notice).
    Waiting {
        on: WaitOn,
        until: f64,
    },
    Done {
        by: String,
    },
    Accepted {
        by: String,
    },
    Dropped {
        why: Reason,
    },
    Parked {
        by: String,
    },
    Superseded {
        by: String,
    },
}

impl State {
    /// The state's word (the entity's `status`).
    pub fn word(&self) -> &'static str {
        match self {
            State::Open => "open",
            State::Claimed { .. } => "claimed",
            State::Running { .. } => "running",
            State::InReview { .. } => "in-review",
            State::NeedsInput { .. } => "needs-input",
            State::Waiting { .. } => "waiting",
            State::Done { .. } => "done",
            State::Accepted { .. } => "accepted",
            State::Dropped { .. } => "dropped",
            State::Parked { .. } => "parked",
            State::Superseded { .. } => "superseded",
        }
    }

    /// Whether the task is closed (its `blocks` and its parent's wait end).
    pub fn closed(&self) -> bool {
        CLOSED.contains(&self.word())
    }

    /// The holder's lease, in a held state.
    fn held(&self) -> Option<(&str, i64, f64)> {
        match self {
            State::Claimed {
                holder,
                epoch,
                until,
            }
            | State::Running {
                holder,
                epoch,
                until,
            } => Some((holder, *epoch, *until)),
            _ => None,
        }
    }

    /// The fields `data.state` stores (a held state's are the lease columns).
    fn fields(&self) -> Value {
        match self {
            State::Open | State::Claimed { .. } | State::Running { .. } => json!({}),
            State::InReview { by }
            | State::Done { by }
            | State::Accepted { by }
            | State::Parked { by }
            | State::Superseded { by } => json!({ "by": by }),
            State::NeedsInput { card } => json!({ "card": card }),
            State::Waiting { on, until } => json!({ "on": on.to_json(), "until": until }),
            State::Dropped { why } => json!({ "why": why.as_str() }),
        }
    }
}

/// The closed states.
pub const CLOSED: &[&str] = &["done", "accepted", "dropped", "parked", "superseded"];

/// The holder's lease states.
const HELD: &[&str] = &["claimed", "running"];

/// Something that happens to a task.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// A ready task, or one whose lease ran out, becomes the caller's.
    Claim,
    /// The holder's lease runs on.
    Heartbeat,
    /// The holder starts work.
    Start,
    /// The holder gives it back.
    Release { note: Reason },
    /// The holder gives it to TO (an agent, the user, nobody).
    Handoff { to: Option<String>, note: Reason },
    /// Anyone in the project ends the lease and gives it to TO; never from a closed state.
    Reassign { to: Option<String>, note: Reason },
    /// The holder is done: an agent's task goes in review (or a close card when only the user closes); the user's is
    /// done.
    Complete,
    /// It is ready for the user's review (an agent's `in-review` without completing a lease).
    Review,
    /// The user (or a grant) closes it.
    Close { as_: Close },
    /// It needs the user's answer to CARD.
    Ask { card: i64 },
    /// CARD was settled or withdrawn.
    Answered { card: i64 },
    /// It waits on ON until UNTIL.
    Wait { on: WaitOn, until: f64 },
    /// What it waited on came (a landed merge, a closed task, an ended job).
    WaitCleared,
    /// `**Status:** blocked — REASON` from a plan view: becomes `Wait` when REASON names a task or a merge, `Ask` when
    /// it names the user, else [`Refused::BlockedOnNothing`] ([`blocked_on`]).
    Blocked { reason: String },
    /// It was split into PARTS and replaced by them (`split replace`).
    Split { parts: Vec<String> },
    /// The user opens a closed task again.
    Reopen,
    /// The hub's timer: a lease or a wait ran past its bound.
    Expire,
    /// Stop: dropped, from any open state.
    Stop { why: Reason },
    /// The task is born ([`born`]): the exit from none.  Never an event of a row that exists.
    Create,
    /// The file a piece of an imported file comes from says its status now ([`of_file`]): the file's own event, the
    /// one writer of such a piece's state (an unadopted file is read-only to everyone else).
    File { to: State },
}

/// Who a task is born to ([`born`]).
#[derive(Clone, Debug, PartialEq)]
pub enum BirthFrom {
    /// The tracker's create, a split's part, a plan's new task: born `open`, under the tracker's rules.
    Tracker,
    /// A piece of a record file (the importer, a mirror's apply): its state is what the file says ([`of_file`]).
    File {
        /// The file.
        file: String,
        /// The file's status word for the task (none: open).
        status: Option<String>,
        /// The status line's reason, when it has one.
        reason: Option<String>,
    },
    /// A job's task (`data.job`): the job runner's, in the job's own state word STATUS (`ready` or `pending`), which
    /// the job's lifecycle moves.
    Job { status: String },
}

/// A task to be born ([`born`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Birth {
    /// Its id (the caller makes it: `tracker::new_id`, a record piece's id).
    pub id: String,
    pub home: Home,
    pub title: Option<String>,
    pub body: Option<String>,
    pub priority: Option<i64>,
    /// Its `data` (a JSON object; `state` is the birth's).
    pub data: Value,
    /// The entity it is a part of (`parent_of` from it), when it has one.
    pub parent: Option<Ent>,
    /// `entity.source` (a record piece's source).
    pub source: Option<String>,
    pub from: BirthFrom,
}

/// How [`Event::Close`] closes a task.
#[derive(Clone, Debug, PartialEq)]
pub enum Close {
    Done,
    Accepted,
    Dropped(Reason),
    Parked,
    Superseded { by: String },
}

impl Event {
    /// The event's word (the exit table's).
    pub fn word(&self) -> &'static str {
        match self {
            Event::Claim => "claim",
            Event::Heartbeat => "heartbeat",
            Event::Start => "start",
            Event::Release { .. } => "release",
            Event::Handoff { .. } => "handoff",
            Event::Reassign { .. } => "reassign",
            Event::Complete => "complete",
            Event::Review => "review",
            Event::Close { .. } => "close",
            Event::Ask { .. } => "ask",
            Event::Answered { .. } => "answered",
            Event::Wait { .. } => "wait",
            Event::WaitCleared => "wait-cleared",
            Event::Blocked { .. } => "blocked",
            Event::Split { .. } => "split",
            Event::Reopen => "reopen",
            Event::Expire => "expire",
            Event::Stop { .. } => "stop",
            Event::Create => "create",
            Event::File { .. } => "file",
        }
    }
}

const ALL_CLOSE: &[&str] = &["done", "accepted", "dropped", "parked", "superseded"];
const BLOCKED_TO: &[&str] = &["waiting", "needs-input"];

/// The exits: (from, event) → the states it may lead to. A pair not in the table is [`Refused::NoExit`].
pub const EXITS: &[Exit] = &[
    Exit {
        from: "open",
        event: "claim",
        to: &["claimed"],
    },
    Exit {
        from: "open",
        event: "reassign",
        to: &["open"],
    },
    Exit {
        from: "open",
        event: "close",
        to: ALL_CLOSE,
    },
    Exit {
        from: "open",
        event: "ask",
        to: &["needs-input"],
    },
    Exit {
        from: "open",
        event: "wait",
        to: &["waiting"],
    },
    Exit {
        from: "open",
        event: "blocked",
        to: BLOCKED_TO,
    },
    Exit {
        from: "open",
        event: "split",
        to: &["superseded"],
    },
    Exit {
        from: "open",
        event: "stop",
        to: &["dropped"],
    },
    Exit {
        from: "open",
        event: "review",
        to: &["in-review"],
    },
    // a claim of a held task whose lease ran out
    Exit {
        from: "claimed",
        event: "claim",
        to: &["claimed"],
    },
    Exit {
        from: "running",
        event: "claim",
        to: &["claimed"],
    },
    Exit {
        from: "claimed",
        event: "review",
        to: &["in-review"],
    },
    Exit {
        from: "running",
        event: "review",
        to: &["in-review"],
    },
    Exit {
        from: "waiting",
        event: "review",
        to: &["in-review"],
    },
    Exit {
        from: "needs-input",
        event: "review",
        to: &["in-review"],
    },
    Exit {
        from: "claimed",
        event: "heartbeat",
        to: &["claimed"],
    },
    Exit {
        from: "claimed",
        event: "start",
        to: &["running"],
    },
    Exit {
        from: "claimed",
        event: "release",
        to: &["open"],
    },
    Exit {
        from: "claimed",
        event: "handoff",
        to: &["open"],
    },
    Exit {
        from: "claimed",
        event: "reassign",
        to: &["open"],
    },
    Exit {
        from: "claimed",
        event: "complete",
        to: &["in-review", "done", "needs-input"],
    },
    Exit {
        from: "claimed",
        event: "close",
        to: ALL_CLOSE,
    },
    Exit {
        from: "claimed",
        event: "ask",
        to: &["needs-input"],
    },
    Exit {
        from: "claimed",
        event: "wait",
        to: &["waiting"],
    },
    Exit {
        from: "claimed",
        event: "blocked",
        to: BLOCKED_TO,
    },
    Exit {
        from: "claimed",
        event: "split",
        to: &["superseded"],
    },
    Exit {
        from: "claimed",
        event: "expire",
        to: &["open"],
    },
    Exit {
        from: "claimed",
        event: "stop",
        to: &["dropped"],
    },
    Exit {
        from: "running",
        event: "heartbeat",
        to: &["running"],
    },
    Exit {
        from: "running",
        event: "release",
        to: &["open"],
    },
    Exit {
        from: "running",
        event: "handoff",
        to: &["open"],
    },
    Exit {
        from: "running",
        event: "reassign",
        to: &["open"],
    },
    Exit {
        from: "running",
        event: "complete",
        to: &["in-review", "done", "needs-input"],
    },
    Exit {
        from: "running",
        event: "close",
        to: ALL_CLOSE,
    },
    Exit {
        from: "running",
        event: "ask",
        to: &["needs-input"],
    },
    Exit {
        from: "running",
        event: "wait",
        to: &["waiting"],
    },
    Exit {
        from: "running",
        event: "blocked",
        to: BLOCKED_TO,
    },
    Exit {
        from: "running",
        event: "split",
        to: &["superseded"],
    },
    Exit {
        from: "running",
        event: "expire",
        to: &["open"],
    },
    Exit {
        from: "running",
        event: "stop",
        to: &["dropped"],
    },
    Exit {
        from: "in-review",
        event: "close",
        to: ALL_CLOSE,
    },
    Exit {
        from: "in-review",
        event: "reassign",
        to: &["open"],
    },
    Exit {
        from: "in-review",
        event: "stop",
        to: &["dropped"],
    },
    Exit {
        from: "needs-input",
        event: "answered",
        to: &["open"],
    },
    Exit {
        from: "needs-input",
        event: "reassign",
        to: &["open"],
    },
    Exit {
        from: "needs-input",
        event: "close",
        to: ALL_CLOSE,
    },
    Exit {
        from: "needs-input",
        event: "stop",
        to: &["dropped"],
    },
    Exit {
        from: "waiting",
        event: "wait-cleared",
        to: &["open"],
    },
    Exit {
        from: "waiting",
        event: "expire",
        to: &["open"],
    },
    Exit {
        from: "waiting",
        event: "wait",
        to: &["waiting"],
    },
    Exit {
        from: "waiting",
        event: "blocked",
        to: BLOCKED_TO,
    },
    Exit {
        from: "waiting",
        event: "reassign",
        to: &["open"],
    },
    Exit {
        from: "waiting",
        event: "close",
        to: ALL_CLOSE,
    },
    Exit {
        from: "waiting",
        event: "stop",
        to: &["dropped"],
    },
    Exit {
        from: "done",
        event: "reopen",
        to: &["open"],
    },
    Exit {
        from: "accepted",
        event: "reopen",
        to: &["open"],
    },
    Exit {
        from: "dropped",
        event: "reopen",
        to: &["open"],
    },
    Exit {
        from: "parked",
        event: "reopen",
        to: &["open"],
    },
    Exit {
        from: "superseded",
        event: "reopen",
        to: &["open"],
    },
    // a birth ([`born`]): the exit from none, always to open (any other state is the next event)
    Exit {
        from: "none",
        event: "create",
        to: &["open"],
    },
    // the file's own event ([`file_status`]): a piece of a record file is in the state its file says, from any state
    // but a held one (a file holds no lease)
    Exit {
        from: "open",
        event: "file",
        to: FILE_TO,
    },
    Exit {
        from: "claimed",
        event: "file",
        to: FILE_TO,
    },
    Exit {
        from: "running",
        event: "file",
        to: FILE_TO,
    },
    Exit {
        from: "in-review",
        event: "file",
        to: FILE_TO,
    },
    Exit {
        from: "needs-input",
        event: "file",
        to: FILE_TO,
    },
    Exit {
        from: "waiting",
        event: "file",
        to: FILE_TO,
    },
    Exit {
        from: "done",
        event: "file",
        to: FILE_TO,
    },
    Exit {
        from: "accepted",
        event: "file",
        to: FILE_TO,
    },
    Exit {
        from: "dropped",
        event: "file",
        to: FILE_TO,
    },
    Exit {
        from: "parked",
        event: "file",
        to: FILE_TO,
    },
    Exit {
        from: "superseded",
        event: "file",
        to: FILE_TO,
    },
];

/// The states a file's own event leads to: every state but the held ones (a lease is an agent's, never a file's).
const FILE_TO: &[&str] = &[
    "open",
    "in-review",
    "needs-input",
    "waiting",
    "done",
    "accepted",
    "dropped",
    "parked",
    "superseded",
];

/// The file's words that say a task waits (on a task, a merge, the user or nothing named).
pub const WAIT_WORDS: &[&str] = &["waiting", "blocked", "needs-input"];

/// The row's `status` and `data` as a state; [`Corrupt`] when they are not one.
/// A held state's holder, epoch and bound come from `data.state` here; [`of_ent`] reads them from the lease columns.
/// A field a state only reports (who closed it) reads as empty when it is missing; a word the lifecycle does not know,
/// or a wait that names nothing, is corrupt.
pub fn of(id: &str, status: &str, data: &Value) -> Result<State, Corrupt> {
    let st = &data["state"];
    let text = |k: &str| st[k].as_str().unwrap_or("").to_owned();
    let corrupt = |why: String| Corrupt {
        kind: "task",
        id: id.to_owned(),
        word: status.to_owned(),
        why,
    };
    Ok(match status {
        "open" => State::Open,
        "claimed" | "running" => {
            let (holder, epoch, until) = (
                text("holder"),
                st["epoch"].as_i64().unwrap_or(0),
                st["until"].as_f64().unwrap_or(0.0),
            );
            if status == "claimed" {
                State::Claimed {
                    holder,
                    epoch,
                    until,
                }
            } else {
                State::Running {
                    holder,
                    epoch,
                    until,
                }
            }
        }
        "in-review" => State::InReview { by: text("by") },
        "needs-input" => State::NeedsInput {
            card: st["card"].as_i64().unwrap_or(0),
        },
        "waiting" => State::Waiting {
            on: WaitOn::of_json(&st["on"])
                .ok_or_else(|| corrupt("a wait names what it waits on".into()))?,
            until: st["until"]
                .as_f64()
                .ok_or_else(|| corrupt("a wait has a bound".into()))?,
        },
        "done" => State::Done { by: text("by") },
        "accepted" => State::Accepted { by: text("by") },
        "parked" => State::Parked { by: text("by") },
        "superseded" => State::Superseded { by: text("by") },
        "dropped" => State::Dropped {
            why: Reason::new(&text("why")).unwrap_or_else(|_| Reason("dropped".into())),
        },
        w => return Err(corrupt(format!("{w:?} is not a state of a task"))),
    })
}

/// E's state: [`of`], with a held state's lease from the lease columns.
pub fn of_ent(e: &Ent) -> Result<State, Corrupt> {
    let status = e.status.as_deref().unwrap_or("");
    if HELD.contains(&status) {
        let mut data = e.data.clone();
        if !data.is_object() {
            data = json!({});
        }
        data["state"] = json!({
            "holder": e.lease.holder.as_deref().unwrap_or(""),
            "epoch": e.lease.epoch,
            "until": e.lease.until.unwrap_or(0.0),
        });
        return of(&e.id, status, &data);
    }
    of(&e.id, status, &e.data)
}

/// Task ID's state, read from its row.
pub fn read(conn: &Connection, id: &str) -> Result<State, Refused> {
    of_ent(&super::live(conn, "task", id)?).map_err(Refused::Corrupt)
}

/// What `**Status:** blocked — REASON` of task N means: a wait on a task or a merge REASON names, a question to
/// the user when it names the user, else [`Refused::BlockedOnNothing`].
///
/// A task names itself by its id (`task:…`) and a merge by its id (`merge:…`); the user by the word `user` (or
/// `you`). The wait's bound is [`WAIT_SECS`] from now. An `Ask` answered here carries card 0: the transition makes
/// the question's card.
pub fn blocked_on(conn: &Connection, n: i64, reason: &str) -> Result<Event, Refused> {
    let until = stund::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
        + WAIT_SECS;
    for raw in reason.split_whitespace() {
        let tok = raw
            .trim_matches(|c: char| "()[]{},;\"'`*".contains(c))
            .trim_end_matches(['.', ':']);
        if !tok.contains(':') {
            continue;
        }
        let Some(e) = entity::by_id(conn, tok)?.filter(|e| e.retired_tx.is_none() && e.n != n)
        else {
            continue;
        };
        let on = match e.kind.as_str() {
            "task" => WaitOn::Status {
                task: e.id,
                status: "done".into(),
            },
            "merge" => WaitOn::Landed { merge: e.id },
            _ => continue,
        };
        return Ok(Event::Wait { on, until });
    }
    let names_the_user = reason
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .map(str::to_lowercase)
        .any(|w| matches!(w.as_str(), "user" | "user's" | "you"));
    if names_the_user {
        return Ok(Event::Ask { card: 0 });
    }
    Err(Refused::BlockedOnNothing {
        reason: reason.to_owned(),
    })
}

/// Task ID after EVENT by CALLER, in TX: the one writer of a task's state (its lease, its event row and notices in
/// the same tx).
pub fn transition(
    tx: &mut Tx<'_>,
    id: &str,
    event: Event,
    caller: &Caller,
) -> Result<State, Refused> {
    let e = super::live(tx.sql(), "task", id)?;
    let now = tx.at();
    let word = event.word();
    match write(tx, &e, event, caller, Changes::default(), None, now)? {
        Wrote::Done { state, ver } => {
            after(tx, caller, &e, &state, word, ver)?;
            Ok(state)
        }
        Wrote::Conflict { .. } => Err(Refused::Store(urdr::graph::WriteError::Refused(format!(
            "{id} changed meanwhile"
        )))),
    }
}

/// Refused when E has a part that is not closed: it names them.
fn parts_closed(tx: &Tx<'_>, e: &Ent) -> Result<(), Refused> {
    let mut stmt = tx
        .sql()
        .prepare(
            "select c.id from link l join entity c on c.n = l.dst where l.src = ?1 and l.kind = 'parent_of' \
             and l.tx_to = ?2 and c.retired_tx is null \
             and coalesce(c.status, '') not in ('done', 'dropped', 'accepted', 'parked', 'superseded') order by c.n",
        )
        .map_err(urdr::graph::WriteError::from)?;
    let open = stmt
        .query_map((e.n, urdr::graph::schema::SENTINEL), |r| r.get(0))
        .and_then(Iterator::collect::<Result<Vec<String>, _>>)
        .map_err(urdr::graph::WriteError::from)?;
    if open.is_empty() {
        return Ok(());
    }
    Err(Refused::Store(urdr::graph::WriteError::Refused(format!(
        "{} has open parts: {}; finish, drop or move them first",
        e.id,
        open.join(", ")
    ))))
}

/// What [`write`] answers: the new state and the task's version, or (with an expected version that is stale) the
/// conflict, nothing written.
#[derive(Debug)]
pub(crate) enum Wrote {
    Done {
        state: State,
        ver: i64,
    },
    Conflict {
        ver: i64,
        changed_since: Vec<FieldChange>,
    },
}

/// The refusal for a piece of a record file that was imported (`data.records.file`) but not adopted
/// (`data.records.mirror`): read-only to every tracker op until its file is adopted (the user, 2026-11-28).
pub(crate) fn imported_not_adopted(e: &Ent) -> Option<Refused> {
    let file = e.data.pointer("/records/file").and_then(Value::as_str)?;
    (e.data.pointer("/records/mirror") != Some(&json!(true))).then(|| Refused::ImportedNotAdopted {
        file: file.to_owned(),
    })
}

/// Who may write E at all: a tracker task or an adopted mirror's piece; a job's task is the job runner's, a piece of a
/// file only imported is read-only until the file is adopted.
pub(crate) fn writable(e: &Ent) -> Result<(), Refused> {
    if let Some(r) = imported_not_adopted(e) {
        return Err(r);
    }
    if e.kind != "task" || crate::tracker::job_of(e).is_some() {
        return Err(Refused::BadTarget {
            what: "tracker task",
            id: e.id.clone(),
        });
    }
    Ok(())
}

/// The task BIRTH born by CALLER, in TX: [`born`] with its event row and notices ([`after`]), as [`transition`] is
/// [`write`] with them.  The doors that write no event of their own (plans/write, the importer) call this; the
/// tracker's ops call [`born`] (the op writes its one event).
pub fn create(tx: &mut Tx<'_>, birth: Birth, caller: &Caller) -> Result<(Ent, State), Refused> {
    let file = match &birth.from {
        BirthFrom::File { status, reason, .. } => Some((
            status.clone().unwrap_or_else(|| "open".into()),
            reason.clone(),
        )),
        BirthFrom::Tracker | BirthFrom::Job { .. } => None,
    };
    let (e, state) = born(tx, birth, caller)?;
    after(tx, caller, &e, &state, "create", e.ver)?;
    if let Some((word, reason)) = file
        && let Some(state) = file_status(tx, &e, &word, reason.as_deref(), caller)?
    {
        let e = super::live(tx.sql(), "task", &e.id)?;
        return Ok((e, state));
    }
    Ok((e, state))
}

/// The task BIRTH born by CALLER at NOW, in TX: the exit from none (`create`), the one place a task's row is made.
/// It is born open, its `data.state` written as every transition writes it; a file's word is the next event
/// ([`create`], [`file_status`]).  Its `parent_of` link is the link writer's (`tracker::ops::link_birth`, which refuses
/// a parent of a file only imported); a closed parent gains no part ([`Refused::ParentClosed`]).  No event row: the
/// tracker's op writes its own, [`create`] adds one for the other doors.
pub fn born(tx: &mut Tx<'_>, birth: Birth, caller: &Caller) -> Result<(Ent, State), Refused> {
    super::exit(EXITS, "task", "none", "create")?;
    let mut data = match birth.data {
        Value::Object(m) => Value::Object(m),
        _ => json!({}),
    };
    let origin = match &birth.from {
        BirthFrom::Tracker => {
            // a tracker birth into a record file's structure needs the file adopted; a job's task is the job's
            if let Some(file) = data.pointer("/records/file").and_then(Value::as_str)
                && data.pointer("/records/mirror") != Some(&json!(true))
            {
                return Err(Refused::ImportedNotAdopted {
                    file: file.to_owned(),
                });
            }
            if data.get("job").is_some() {
                return Err(Refused::BadTarget {
                    what: "tracker task (a job's tasks are the job's)",
                    id: birth.id,
                });
            }
            entity::Origin::Recorded
        }
        BirthFrom::File { file, .. } => {
            if data.pointer("/records/file").is_none() {
                data["records"]["file"] = json!(file);
            }
            entity::Origin::Imported
        }
        BirthFrom::Job { .. } => entity::Origin::Recorded,
    };
    if let Some(p) = &birth.parent
        && p.kind == "task"
        && of_ent(p).map_err(Refused::Corrupt)?.closed()
    {
        return Err(Refused::ParentClosed {
            parent: p.id.clone(),
        });
    }
    let state = State::Open;
    // a job's task keeps the job's word and no `data.state`; every other birth is open, its state written
    let status = match &birth.from {
        BirthFrom::Job { status } => status.clone(),
        _ => {
            data["state"] = super::state_patch(KEYS, state.fields());
            state.word().into()
        }
    };
    let e = entity::create(
        tx,
        entity::EntityNew {
            id: birth.id,
            kind: "task".into(),
            home: birth.home,
            title: birth.title,
            status: Some(status),
            body: birth.body,
            priority: birth.priority,
            assignee: None,
            data,
            origin,
            source: birth.source,
        },
    )?;
    if let Some(p) = &birth.parent {
        crate::tracker::ops::link_birth(tx, caller, p, &e)?;
    }
    Ok((e, state))
}

/// What a file's status WORD (with the line's REASON) of a piece of FILE is as a state, and the `data.records` keys
/// that keep a word no state holds without the hub moving it (a wait, a question): the hub runs no bound or timer on
/// a file it does not own.  A held word (`running`, `claimed`) is open: a lease is an agent's.
pub fn of_file(word: &str, reason: Option<&str>, file: &str) -> (State, Value) {
    let by = file.to_owned();
    let state = match word {
        "in-review" => State::InReview { by },
        "done" => State::Done { by },
        "accepted" => State::Accepted { by },
        "parked" => State::Parked { by },
        "superseded" => State::Superseded { by },
        "dropped" => State::Dropped {
            why: Reason("the file says dropped".into()),
        },
        w if WAIT_WORDS.contains(&w) => {
            return (
                State::Open,
                json!({"status_word": w, "status_reason": reason}),
            );
        }
        _ => State::Open,
    };
    (state, json!({}))
}

/// The `data.records` keys of a word no state holds, cleared.
fn no_kept_word() -> Value {
    json!({"status_word": null, "status_reason": null})
}

/// What the file of the piece E says now, WORD with the line's REASON, through the piece's one writer: the file's
/// event ([`Event::File`]) with its event row, in TX by CALLER.  While the file is only imported the word maps by
/// [`of_file`]; once adopted the hub owns the task, so a wait on a task or a merge is a wait with its bound and a
/// question to the user is one ([`file_wait`]).  None when E is in that state already (nothing written).
pub fn file_status(
    tx: &mut Tx<'_>,
    e: &Ent,
    word: &str,
    reason: Option<&str>,
    caller: &Caller,
) -> Result<Option<State>, Refused> {
    let file = file_of(e)?;
    let now = tx.at();
    let from = of_ent(e).map_err(Refused::Corrupt)?;
    let adopted = e.data.pointer("/records/mirror") == Some(&json!(true));
    let kept_now = |k: &str| e.data["records"].get(k).cloned().unwrap_or(Value::Null);
    let (to, kept) = if adopted && from.word() == word {
        // the hub's own state, rendered into the file: nothing new
        (from.clone(), no_kept_word())
    } else if adopted && WAIT_WORDS.contains(&word) {
        match file_wait(tx, e, &from, reason.unwrap_or(""), now)? {
            Some(s) => (s, no_kept_word()),
            None => (
                State::Open,
                json!({"status_word": word, "status_reason": reason}),
            ),
        }
    } else {
        let (s, k) = of_file(word, reason, &file);
        (s, if k == json!({}) { no_kept_word() } else { k })
    };
    let same_kept = kept
        .as_object()
        .is_some_and(|m| m.iter().all(|(k, v)| &kept_now(k) == v));
    let same_state = match (&from, &to) {
        (State::Waiting { on: a, .. }, State::Waiting { on: b, .. }) => a == b,
        _ => from.word() == to.word(),
    };
    if same_state && same_kept {
        return Ok(None);
    }
    let extra = Changes {
        data_patch: Some(json!({ "records": kept })),
        ..Changes::default()
    };
    match write(tx, e, Event::File { to }, caller, extra, None, now)? {
        Wrote::Done { state, ver } => {
            after(tx, caller, e, &state, "file", ver)?;
            Ok(Some(state))
        }
        Wrote::Conflict { .. } => Err(Refused::Store(urdr::graph::WriteError::Refused(format!(
            "{} changed meanwhile",
            e.id
        )))),
    }
}

/// The record file the piece E is of (`data.records.file`).
fn file_of(e: &Ent) -> Result<String, Refused> {
    e.data
        .pointer("/records/file")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| Refused::BadTarget {
            what: "piece of a record file",
            id: e.id.clone(),
        })
}

/// What a wait the adopted file of E says (REASON, the line's) is, from FROM at NOW: a wait on the task or merge it
/// names, bounded by [`WAIT_SECS`]; the user's question (its card made here, unless E asks one already); none when it
/// names nothing (E stays open, the word kept for the views).
fn file_wait(
    tx: &mut Tx<'_>,
    e: &Ent,
    from: &State,
    reason: &str,
    now: f64,
) -> Result<Option<State>, Refused> {
    match blocked_on(tx.sql(), e.n, reason) {
        Ok(Event::Wait { on, .. }) => Ok(Some(State::Waiting {
            on,
            until: now + WAIT_SECS,
        })),
        Ok(Event::Ask { .. }) => Ok(Some(match from {
            State::NeedsInput { card } => State::NeedsInput { card: *card },
            _ => State::NeedsInput {
                card: ask_card(tx, e, reason)?,
            },
        })),
        Ok(_) | Err(Refused::BlockedOnNothing { .. }) => Ok(None),
        Err(r) => Err(r),
    }
}

/// The adoption of E's file, in TX (by the tx's writer): a status word the file kept while only imported
/// ([`of_file`]) becomes a real state now, through the file's event ([`file_status`]): the state it moved to, none
/// when E kept no word (nothing written).  E is read after its `records.mirror` mark was set.
pub fn adopted(tx: &mut Tx<'_>, e: &Ent) -> Result<Option<State>, Refused> {
    let Some(word) = e
        .data
        .pointer("/records/status_word")
        .and_then(Value::as_str)
        .map(str::to_owned)
    else {
        return Ok(None);
    };
    let reason = e
        .data
        .pointer("/records/status_reason")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let caller = super::caller_of(tx);
    file_status(tx, e, &word, reason.as_deref(), &caller)
}

/// E after EVENT by CALLER at NOW, in TX, with the fields of EXTRA (title, body, priority, a data patch: never the
/// status, the lease or the assignee, which are the event's) in the same write, at version EXPECT when given. The one
/// place a task's status, lease and `data.state` are written; [`transition`] adds the event row and the notices, the
/// tracker's ops their own.
pub(crate) fn write(
    tx: &mut Tx<'_>,
    e: &Ent,
    event: Event,
    caller: &Caller,
    mut extra: Changes,
    expect: Option<i64>,
    now: f64,
) -> Result<Wrote, Refused> {
    // a piece's file is the one writer of its state while the file is only imported; every other event is refused
    // there ([`writable`])
    if matches!(event, Event::File { .. }) {
        file_of(e)?;
        if e.kind != "task" || crate::tracker::job_of(e).is_some() {
            return Err(Refused::BadTarget {
                what: "task of a record file",
                id: e.id.clone(),
            });
        }
    } else {
        writable(e)?;
    }
    let mut from = of_ent(e).map_err(Refused::Corrupt)?;
    let mut lease_end: Option<Value> = None;
    // a claim of a held task whose lease ran out takes it over
    if matches!(event, Event::Claim)
        && let Some((holder, epoch, until)) = from.held()
        && until <= now
    {
        lease_end = Some(json!({
            "epoch": epoch, "how": "reclaimed", "by": caller.actor, "tx": tx.id(), "note": null, "from": holder,
        }));
        super::exit(EXITS, "task", from.word(), "claim")?;
        from = State::Open;
    }
    let mut event = event;
    if let Event::Blocked { reason } = &event {
        super::exit(EXITS, "task", from.word(), "blocked")?;
        event = match blocked_on(tx.sql(), e.n, reason)? {
            Event::Ask { .. } => Event::Ask {
                card: ask_card(tx, e, reason)?,
            },
            other => other,
        };
    }
    let targets = super::exit(EXITS, "task", from.word(), event.word())?;
    // a parent with open parts is not closed by an agent, by no door
    if matches!(caller.class, Class::Agent | Class::Ext)
        && matches!(
            event,
            Event::Complete | Event::Close { .. } | Event::Split { .. } | Event::Stop { .. }
        )
    {
        parts_closed(tx, e)?;
    }
    let actor = caller.actor.clone();
    let mut lease: Option<Lease> = None;
    let mut assignee: Option<Option<String>> = None;
    let cleared = |bump: i64| Lease {
        holder: None,
        epoch: e.lease.epoch + bump,
        until: None,
    };
    let release = |l: &mut Option<Lease>| {
        if e.lease.holder.is_some() || e.lease.until.is_some() {
            *l = Some(cleared(0));
        }
    };
    let to = match event {
        Event::Claim => {
            if !ready(tx.sql(), e.n, now)? {
                return Err(Refused::NotReady { id: e.id.clone() });
            }
            let epoch = e.lease.epoch + 1;
            let until = now + LEASE_SECS;
            lease = Some(Lease {
                holder: Some(actor.clone()),
                epoch,
                until: Some(until),
            });
            assignee = Some(Some(actor.clone()));
            State::Claimed {
                holder: actor,
                epoch,
                until,
            }
        }
        Event::Heartbeat => {
            let (holder, epoch, _) = owner(&from, caller, now)?;
            let until = now + LEASE_SECS;
            lease = Some(Lease {
                holder: Some(holder.clone()),
                epoch,
                until: Some(until),
            });
            match from {
                State::Running { .. } => State::Running {
                    holder,
                    epoch,
                    until,
                },
                _ => State::Claimed {
                    holder,
                    epoch,
                    until,
                },
            }
        }
        Event::Start => {
            let (holder, epoch, until) = owner(&from, caller, now)?;
            State::Running {
                holder,
                epoch,
                until,
            }
        }
        Event::Release { .. } => {
            owner(&from, caller, now)?;
            lease = Some(cleared(0));
            State::Open
        }
        Event::Handoff { to, .. } => {
            owner(&from, caller, now)?;
            lease = Some(cleared(0));
            assignee = Some(to);
            State::Open
        }
        Event::Reassign { to, .. } => {
            lease = Some(cleared(1));
            assignee = Some(to);
            State::Open
        }
        Event::Complete => {
            owner(&from, caller, now)?;
            lease = Some(cleared(0));
            if caller.class == Class::User {
                State::Done { by: actor }
            } else {
                State::InReview { by: actor }
            }
        }
        Event::Review => {
            release(&mut lease);
            State::InReview { by: actor }
        }
        Event::Close { as_ } => {
            release(&mut lease);
            match as_ {
                Close::Done => State::Done { by: actor },
                Close::Accepted => State::Accepted { by: actor },
                Close::Dropped(why) => State::Dropped { why },
                Close::Parked => {
                    if caller.class != Class::User {
                        return Err(Refused::UserOnly { event: "park" });
                    }
                    State::Parked { by: actor }
                }
                Close::Superseded { by } => {
                    if entity::by_id(tx.sql(), &by)?
                        .is_none_or(|b| b.kind != "task" || b.retired_tx.is_some())
                    {
                        return Err(Refused::BadTarget {
                            what: "task",
                            id: by,
                        });
                    }
                    State::Superseded { by }
                }
            }
        }
        Event::Ask { card } => {
            let open: bool = tx.sql().query_row(
                "select exists (select 1 from card where id = ?1 and state = 'open')",
                [card],
                |r| r.get(0),
            )?;
            if !open {
                return Err(Refused::BadTarget {
                    what: "open card",
                    id: card.to_string(),
                });
            }
            release(&mut lease);
            State::NeedsInput { card }
        }
        Event::Answered { card } => match from {
            State::NeedsInput { card: c } if c == card || c == 0 => State::Open,
            _ => {
                return Err(Refused::BadTarget {
                    what: "card it waits on",
                    id: card.to_string(),
                });
            }
        },
        Event::Wait { on, until } => {
            let (what, target) = match &on {
                WaitOn::Status { task, .. } => ("task", Some(task)),
                WaitOn::Landed { merge } => ("merge", Some(merge)),
                WaitOn::Job { job } | WaitOn::Agent { agent: job } => {
                    if job.trim().is_empty() {
                        return Err(Refused::NoReason);
                    }
                    ("", None)
                }
            };
            if let Some(t) = target
                && entity::by_id(tx.sql(), t)?
                    .is_none_or(|x| x.kind != what || x.retired_tx.is_some() || x.n == e.n)
            {
                return Err(Refused::BadTarget {
                    what,
                    id: t.clone(),
                });
            }
            release(&mut lease);
            State::Waiting { on, until }
        }
        Event::WaitCleared => State::Open,
        Event::Split { parts } => {
            let Some(first) = parts.first() else {
                return Err(Refused::BadTarget {
                    what: "part",
                    id: String::new(),
                });
            };
            release(&mut lease);
            State::Superseded { by: first.clone() }
        }
        Event::Reopen => {
            if caller.class != Class::User {
                return Err(Refused::UserOnly { event: "reopen" });
            }
            State::Open
        }
        Event::Expire => {
            let bound = match &from {
                State::Waiting { until, .. } => *until,
                other => other.held().map_or(f64::INFINITY, |(_, _, u)| u),
            };
            if bound > now {
                return Err(Refused::NotYet { until: bound });
            }
            release(&mut lease);
            State::Open
        }
        Event::Stop { why } => {
            release(&mut lease);
            State::Dropped { why }
        }
        Event::File { to } => {
            release(&mut lease);
            to
        }
        Event::Create => {
            return Err(Refused::NoExit {
                kind: "task",
                from: from.word(),
                event: "create",
            });
        }
        Event::Blocked { .. } => unreachable!("resolved above"),
    };
    if !targets.contains(&to.word()) {
        return Err(Refused::NoExit {
            kind: "task",
            from: from.word(),
            event: "this",
        });
    }
    let mut patch = match extra.data_patch.take() {
        Some(Value::Object(m)) => m,
        _ => serde_json::Map::new(),
    };
    patch.insert("state".into(), super::state_patch(KEYS, to.fields()));
    if let Some(end) = lease_end {
        patch.entry("lease_end").or_insert(end);
    }
    let changes = Changes {
        status: Some(Some(to.word().to_owned())),
        lease,
        assignee,
        data_patch: Some(Value::Object(patch)),
        ..extra
    };
    Ok(match entity::update(tx, e.n, expect, changes)? {
        Update::Done { ver } => Wrote::Done { state: to, ver },
        Update::Conflict { ver, changed_since } => Wrote::Conflict { ver, changed_since },
    })
}

/// FROM's lease when CALLER holds it and it has not run out at NOW; else [`Refused::NotOwner`].
fn owner(from: &State, caller: &Caller, now: f64) -> Result<(String, i64, f64), Refused> {
    match from.held() {
        Some((holder, epoch, until)) if holder == caller.actor && until > now => {
            Ok((holder.to_owned(), epoch, until))
        }
        Some((holder, _, until)) if until > now => Err(Refused::NotOwner {
            owner: holder.to_owned(),
        }),
        _ => Err(Refused::NotOwner {
            owner: "its holder (the lease ran out)".into(),
        }),
    }
}

/// The question to the user a `blocked — REASON` that names the user asks: an `ask` card about E.
fn ask_card(tx: &mut Tx<'_>, e: &Ent, reason: &str) -> Result<i64, Refused> {
    let title = format!("{}: {reason}", e.title.as_deref().unwrap_or(&e.id));
    crate::write::cards::card_create(
        tx,
        crate::write::cards::NewCard {
            task: Some(e.id.clone()),
            kind: Some("ask".into()),
            title: Some(runstav::text::one_line(&title, 200, false)),
            ..Default::default()
        },
        tx.at(),
    )
    .map_err(|err| Refused::Store(urdr::graph::WriteError::Refused(err.to_string())))
}

/// What a written move tells: its `task` event, the agents it affects ([`notices::changed`]) and the tasks its new
/// state frees ([`notices::on_status_changed`]). BEFORE is the row before the move, VER the version after it.
pub(crate) fn after(
    tx: &mut Tx<'_>,
    caller: &Caller,
    before: &Ent,
    to: &State,
    word: &str,
    ver: i64,
) -> Result<(), Refused> {
    let title = before.title.clone().unwrap_or_default();
    crate::tracker::task_event(
        tx,
        caller,
        &format!("{word} {}: {title}", before.id),
        &before.id,
        &json!({"op": word, "id": before.id, "ver": ver, "state": to.word()}),
    )?;
    notices::changed(tx, caller, before, &["status"], None, None)?;
    let old = before.status.clone().unwrap_or_default();
    notices::on_status_changed(tx, caller, before.n, &old, to.word())?;
    Ok(())
}

/// The tasks whose state waits on ON (a task's status, a merge's landing), as ids.
pub(crate) fn waiting_on(
    conn: &Connection,
    kind: &str,
    id: &str,
) -> Result<Vec<String>, urdr::SqliteError> {
    let mut st = conn.prepare(
        "select id from entity where kind = 'task' and retired_tx is null and status = 'waiting' \
         and json_extract(data, '$.state.on[0]') = ?1 and json_extract(data, '$.state.on[1]') = ?2 order by n",
    )?;
    st.query_map((kind, id), |r| r.get(0))?.collect()
}

/// The `n` of the ready tasks (the readiness condition [`ready_sql`], restricted by WITHIN, a clause on `e` such as
/// ` and e.project is not null`) holding every label of LABELS_JSON (a JSON array), by priority then age, at most LIMIT,
/// at time NOW.
pub(crate) fn ready_ns(
    conn: &urdr::Connection,
    within: &str,
    now: f64,
    labels_json: &str,
    limit: u32,
) -> Result<Vec<i64>, urdr::SqliteError> {
    let sql = format!(
        "select e.n from entity e where e.kind = 'task' and e.retired_tx is null \
         and (e.origin = 'recorded' or json_extract(e.data, '$.records.mirror') = 1) \
         and json_extract(e.data, '$.job') is null{within} and {} \
         and not exists (select 1 from json_each(?2) w \
                         where w.value not in (select value from json_each(e.data, '$.labels'))) \
         order by coalesce(e.priority, 1000000), e.n limit ?3",
        ready_sql()
    );
    let mut stmt = conn.prepare(&sql)?;
    stmt.query_map((now, labels_json, i64::from(limit)), |r| r.get(0))?
        .collect()
}

/// The wait of every task waiting on TASK clears when TASK reaches STATUS: the status it waits for, or one that closes.
pub(crate) fn status_reached(
    tx: &mut Tx<'_>,
    by: &Caller,
    task: i64,
    status: &str,
) -> Result<(), Refused> {
    let Some(t) = entity::by_n(tx.sql(), task)? else {
        return Ok(());
    };
    for w in waiting_on(tx.sql(), "status", &t.id)? {
        let wanted = match read(tx.sql(), &w) {
            Ok(State::Waiting {
                on: WaitOn::Status { status: s, .. },
                ..
            }) => s,
            _ => continue,
        };
        if status == wanted || CLOSED.contains(&status) {
            transition(tx, &w, Event::WaitCleared, by)?;
        }
    }
    Ok(())
}

/// The readiness condition on the entity `e` at the time `?1`: open (or held with its lease run out), no live
/// blocker and no open part. A `blocks` link holds until its blocker closes; a wait point (the link's `data.wait`)
/// until the blocker reaches its `status` (or closes), or, for `landed`, until a merge that carries the blocker
/// landed (its status alone never clears it).
pub(crate) fn ready_sql() -> String {
    let holds = holds_sql();
    format!(
        "(e.status = 'open' or (e.status in ('claimed', 'running') and e.lease_until <= ?1)) \
         and (e.lease_holder is null or e.lease_until is null or e.lease_until <= ?1) \
         and not exists (select 1 from link l join entity b on b.n = l.src where l.dst = e.n and {holds}) \
         and not exists (select 1 from link l join entity c on c.n = l.dst \
                         where l.src = e.n and l.kind = 'parent_of' and l.tx_to = {SENTINEL} \
                         and c.retired_tx is null and coalesce(c.status, '') not in ('done', 'dropped', 'accepted', 'parked', 'superseded'))"
    )
}

/// Whether the link `l` from the entity `b` still holds back what it points at: a live `blocks` whose wait point is not
/// reached.
pub(crate) fn holds_sql() -> String {
    format!(
        "l.kind = 'blocks' and l.tx_to = {SENTINEL} and b.retired_tx is null \
         and case coalesce(json_extract(l.data, '$.wait'), '') \
           when 'landed' then not exists (select 1 from entity m where m.kind = 'merge' \
             and m.retired_tx is null and m.status = 'landed' \
             and exists (select 1 from json_each(m.data, '$.tasks') t where t.value = b.id)) \
           when 'status' then coalesce(b.status, '') not in ('done', 'dropped', 'accepted', 'parked', 'superseded') \
             and coalesce(b.status, '') <> coalesce(json_extract(l.data, '$.status'), '') \
           else coalesce(b.status, '') not in ('done', 'dropped', 'accepted', 'parked', 'superseded') end"
    )
}

/// What a `claim` takes, as a clause on the entity `e` at the time `?1`: a ready task that the tracker itself writes,
/// so no task of a job and none that comes from a file.
pub(crate) fn claim_sql() -> String {
    format!(
        "e.kind = 'task' and e.retired_tx is null and json_extract(e.data, '$.job') is null \
         and e.origin <> 'parsed' and e.id not like 'task:/%' and json_type(e.data, '$.records') is null and {}",
        ready_sql()
    )
}

/// Whether task N is ready at NOW: open (or held with its lease run out), no live blocker, no open part. The one
/// readiness fn: claim, `ready`, the board and the views call it.
pub fn ready(conn: &Connection, n: i64, now: f64) -> Result<bool, urdr::SqliteError> {
    conn.query_row(
        &format!(
            "select exists (select 1 from entity e where e.n = ?2 and {})",
            ready_sql()
        ),
        (now, n),
        |r| r.get(0),
    )
}

/// At the hub's start (from the store only): leases past their bound expire, waits past theirs open (with a notice).
/// A row that cannot be read is reported and left. Running it twice changes nothing. The number of tasks it moved.
pub fn on_start(tx: &mut Tx<'_>, now: f64) -> Result<usize, Refused> {
    let ids: Vec<String> = {
        let mut st = tx.sql().prepare(
            "select id from entity where kind = 'task' and retired_tx is null \
             and json_extract(data, '$.job') is null and status in ('claimed', 'running', 'waiting') order by n",
        )?;
        st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?
    };
    let caller = super::caller_of(tx);
    let mut moved = 0;
    for id in ids {
        let e = super::live(tx.sql(), "task", &id)?;
        let state = match of_ent(&e) {
            Ok(s) => s,
            Err(c) => {
                tracing::warn!("{}", Refused::Corrupt(c));
                continue;
            }
        };
        let bound = match &state {
            State::Waiting { until, .. } => *until,
            other => match other.held() {
                Some((_, _, until)) => until,
                None => continue,
            },
        };
        if bound > now || writable(&e).is_err() {
            continue;
        }
        if let Wrote::Done { state, ver } = write(
            tx,
            &e,
            Event::Expire,
            &caller,
            Changes::default(),
            None,
            now,
        )? {
            after(tx, &caller, &e, &state, "expire", ver)?;
            moved += 1;
        }
    }
    Ok(moved)
}
