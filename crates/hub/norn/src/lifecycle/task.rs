//! A task's lifecycle. Dependencies are not a state: the `blocks` links and the waits are their one store, and
//! [`ready`] is the one readiness fn over them (claim, `ready`, the board and the views all call it).
//!
//! Every transition clears or moves the lease in one place. A closed task opens again only by [`Event::Reopen`] from
//! the user's class.

use serde_json::Value;
use urdr::Connection;
use urdr::graph::Tx;

use super::{Corrupt, Exit, Reason, Refused};
use crate::scope::Caller;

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
];

/// The row's `status` and `data` as a state; [`Corrupt`] when they are not one.
pub fn of(id: &str, status: &str, data: &Value) -> Result<State, Corrupt> {
    let _unbuilt = (status, data, HELD);
    Err(Corrupt {
        kind: "task",
        id: id.to_owned(),
        word: status.to_owned(),
        why: "not built".into(),
    })
}

/// Task ID's state, read from its row.
pub fn read(conn: &Connection, id: &str) -> Result<State, Refused> {
    let (status, data) = super::row(conn, "task", id)?;
    of(id, &status, &data).map_err(Refused::Corrupt)
}

/// What `**Status:** blocked — REASON` of task N means: a wait on a task or a merge REASON names, a question to
/// the user when it names the user, else [`Refused::BlockedOnNothing`].
pub fn blocked_on(conn: &Connection, n: i64, reason: &str) -> Result<Event, Refused> {
    let _unbuilt = (conn, n);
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
    let _unbuilt = (tx, id, caller);
    Err(Refused::NoExit {
        kind: "task",
        from: "unbuilt",
        event: event.word(),
    })
}

/// Whether task N is ready at NOW: open, no live blocker, no open part. The one readiness fn.
pub fn ready(conn: &Connection, n: i64, now: f64) -> Result<bool, urdr::SqliteError> {
    let _unbuilt = (conn, n, now);
    Ok(false)
}

/// At the hub's start (from the store only): leases past their bound expire, waits past theirs open. Running it
/// twice changes nothing. The number of tasks it moved.
pub fn on_start(tx: &mut Tx<'_>, now: f64) -> Result<usize, Refused> {
    let _unbuilt = (tx, now);
    Ok(0)
}
