//! The lifecycles of norn's entities: one state type per kind, its exits, and one `transition` per kind that is the
//! only writer of that state (`drgnx/AGENTS.md`, "State: one owner, one writer").
//!
//! - **Store:** the urdr `entity` row (`task`, `merge`, `lane`, `flake`, `grant`) or the `card` row. Its `status`
//!   column is the state's word and `data.state` its typed fields; nothing else holds the state.
//! - **One writer:** `<kind>::transition(tx, id, event, caller)`, in the caller's tx, with the event row and the
//!   notices in that same tx. The event is checked against the state's exits ([`Exit`]) and the caller's class.
//! - **Parsing:** `<kind>::of` answers [`Corrupt`] for a row it cannot read; there is no fallback state.
//! - **Bounds:** every open state has a stored bound (`until`, `since`) or waits only on the user; the hub's timer
//!   fires the bound as an event.

pub mod card;
pub mod finding;
pub mod flake;
pub mod grant;
pub mod lane;
pub mod merge;
pub mod stage;
pub mod task;
pub mod validity;

#[cfg(test)]
mod births_tests;
#[cfg(test)]
mod tests;

use std::fmt;

use urdr::graph::WriteError;

use crate::scope::Caller;

/// How often the hub fires the stored bounds ([`on_start`] again on its timer).
pub const TICK_SECS: u64 = 60;

/// At the hub's start and on its timer, read from the store only: every kind's bounds that passed by NOW fire (task
/// leases and waits, merges' gate bound, fixed flakes' proof bound, grants' expiry). Running it twice changes nothing.
/// How many moved. A card's pending follow-up is the settling door's to finish (its own start-up pass).
pub fn on_start(tx: &mut urdr::graph::Tx<'_>, now: f64) -> Result<usize, Refused> {
    Ok(task::on_start(tx, now)?
        + merge::on_start(tx, now, merge::TIMEOUT_SECS)?
        + flake::on_start(tx, now, flake::PROOF_SECS)?
        + grant::on_start(tx, now)?
        + validity::on_start(tx, now)?)
}

/// Whether [`on_start`] has anything to move at NOW (a read: a tick with nothing due writes nothing).
pub fn due(conn: &urdr::Connection, now: f64) -> Result<bool, urdr::SqliteError> {
    conn.query_row(
        "select exists(select 1 from entity where retired_tx is null and ( \
           (kind = 'task' and json_extract(data, '$.job') is null and status in ('claimed', 'running') \
            and lease_until is not null and lease_until <= ?1) \
           or (kind = 'task' and json_extract(data, '$.job') is null and status = 'waiting' \
            and json_extract(data, '$.state.until') <= ?1) \
           or (kind = 'merge' and status in ('gating', 'ready') and json_extract(data, '$.state.since') + ?2 <= ?1) \
           or (kind = 'flake' and status = 'fixed' and json_extract(data, '$.state.since') + ?3 <= ?1) \
           or (kind = 'grant' and status = 'active' and json_extract(data, '$.expires') <= ?1)))",
        (now, merge::TIMEOUT_SECS, flake::PROOF_SECS),
        |r| r.get(0),
    )
}

/// One row of a kind's exit table: from the state FROM, the event EVENT may lead to one of TO.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exit {
    pub from: &'static str,
    pub event: &'static str,
    pub to: &'static [&'static str],
}

/// The states of TABLE that event EVENT may lead to from FROM; empty when it has no exit there.
pub fn exits(table: &[Exit], from: &str, event: &str) -> &'static [&'static str] {
    table
        .iter()
        .find(|e| e.from == from && e.event == event)
        .map_or(&[], |e| e.to)
}

/// The live entity ID of KIND's `status` and `data`, for a kind's `read`.
pub(crate) fn row(
    conn: &urdr::Connection,
    kind: &'static str,
    id: &str,
) -> Result<(String, serde_json::Value), Refused> {
    let e = live(conn, kind, id)?;
    Ok((e.status.unwrap_or_default(), e.data))
}

/// The live entity ID of KIND.
pub(crate) fn live(
    conn: &urdr::Connection,
    kind: &'static str,
    id: &str,
) -> Result<urdr::graph::entity::Ent, Refused> {
    urdr::graph::entity::by_id(conn, id)?
        .filter(|e| e.kind == kind && e.retired_tx.is_none())
        .ok_or_else(|| Refused::Missing {
            kind,
            id: id.to_owned(),
        })
}

/// Event EVENT from FROM in TABLE (of KIND): the states it may lead to, or [`Refused::NoExit`].
pub(crate) fn exit(
    table: &[Exit],
    kind: &'static str,
    from: &'static str,
    event: &'static str,
) -> Result<&'static [&'static str], Refused> {
    let to = exits(table, from, event);
    if to.is_empty() {
        return Err(Refused::NoExit { kind, from, event });
    }
    Ok(to)
}

/// The writer of TX as a caller (the transitions a writer module makes for its own tx, the importer's births).
pub fn caller_of(tx: &urdr::graph::Tx<'_>) -> Caller {
    let m = tx.meta();
    Caller {
        class: m.class,
        actor: m.actor.clone(),
        session: m.session.clone(),
        profile: m.profile.clone(),
        job: m.job.clone(),
        project: m.project,
    }
}

/// The hub's own caller (its timer, its watchers, the stage moves that follow a gate).
pub fn hub() -> Caller {
    Caller {
        class: urdr::graph::Class::System,
        actor: "hub".into(),
        ..Caller::user()
    }
}

/// Whether CALLER is the user or the hub.
pub(crate) fn user_or_hub(caller: &Caller) -> bool {
    matches!(
        caller.class,
        urdr::graph::Class::User | urdr::graph::Class::System
    )
}

/// The `data.state` object of STATE's FIELDS: every key of KEYS, null when the state has no such field, so a
/// merge-patch (RFC 7396) of it leaves no field of the state before.
pub(crate) fn state_patch(keys: &[&str], fields: serde_json::Value) -> serde_json::Value {
    let mut m = serde_json::Map::new();
    for k in keys {
        m.insert(
            (*k).to_owned(),
            fields.get(*k).cloned().unwrap_or(serde_json::Value::Null),
        );
    }
    serde_json::Value::Object(m)
}

/// A reason: never empty, one paragraph at most ([`crate::tracker::REASON_MAX`] characters).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reason(String);

impl Reason {
    /// TEXT as a reason; refused when it is empty or too long.
    pub fn new(text: &str) -> Result<Reason, Refused> {
        let t = text.trim();
        if t.is_empty() || t.chars().count() > crate::tracker::REASON_MAX {
            return Err(Refused::NoReason);
        }
        Ok(Reason(t.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A row whose state cannot be read: reported by name, refused for writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Corrupt {
    pub kind: &'static str,
    pub id: String,
    /// The `status` word as stored.
    pub word: String,
    /// What is wrong with it.
    pub why: String,
}

/// Why a transition was refused: typed, so a view can say it.
#[derive(Clone, Debug, PartialEq)]
pub enum Refused {
    /// The state has no exit for the event.
    NoExit {
        kind: &'static str,
        from: &'static str,
        event: &'static str,
    },
    /// The event needs the user's class.
    UserOnly { event: &'static str },
    /// The event needs the owner (a task's holder, a lane's agent, a card's asker).
    NotOwner { owner: String },
    /// No such entity (or not in the caller's scope).
    Missing { kind: &'static str, id: String },
    /// A reason was needed and none (or an empty one) was given.
    NoReason,
    /// `**Status:** blocked — REASON` names no task, no merge and not the user, so it maps to no state.
    BlockedOnNothing { reason: String },
    /// The event names a task, merge, card or run that is not one (or not live).
    BadTarget { what: &'static str, id: String },
    /// The task is not ready (an open blocker, an open part, a live lease).
    NotReady { id: String },
    /// The bound the event fires on has not passed yet.
    NotYet { until: f64 },
    /// A piece of a record file that was imported but not adopted: read-only until its file is adopted.
    ImportedNotAdopted { file: String },
    /// A task would be born under PARENT, which is closed: reopening it is the user's event on it, first.
    ParentClosed { parent: String },
    /// The row cannot be read.
    Corrupt(Corrupt),
    /// A stage is left only when its gate is met: the gate that is not.
    Gate(stage::GateName),
    /// A process write the rules refuse (a dispatch, a claim).
    Process(stage::ProcessWhy),
    /// The store failed.
    Store(WriteError),
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refused::NoExit { kind, from, event } => {
                write!(f, "a {kind} that is {from} has no `{event}`")
            }
            Refused::UserOnly { event } => write!(f, "only the user may `{event}`"),
            Refused::NotOwner { owner } => write!(f, "only {owner} may change this"),
            Refused::Missing { kind, id } => write!(f, "no such {kind}: {id}"),
            Refused::NoReason => f.write_str("a reason is needed"),
            Refused::BlockedOnNothing { reason } => write!(
                f,
                "\"blocked — {reason}\" names no task, merge or the user: say what it waits on"
            ),
            Refused::BadTarget { what, id } => write!(f, "{id} is not a live {what}"),
            Refused::NotReady { id } => write!(f, "{id} is not ready"),
            Refused::NotYet { until } => write!(f, "its bound ({until}) has not passed"),
            Refused::ImportedNotAdopted { file } => write!(
                f,
                "this task is a piece of {file}, imported but not adopted: it is read-only until you adopt the file \
                 (`records adopt {file}`)"
            ),
            Refused::ParentClosed { parent } => write!(
                f,
                "{parent} is closed: a closed task gains no new part (the user reopens it first)"
            ),
            Refused::Corrupt(c) => write!(
                f,
                "{} {} cannot be read (status {:?}: {})",
                c.kind, c.id, c.word, c.why
            ),
            Refused::Gate(g) => write!(
                f,
                "the gate `{}` is not met: the hub records it from the harness's own runs, never from a report",
                g.word()
            ),
            Refused::Process(why) => f.write_str(&why.text()),
            Refused::Store(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Refused {}

impl From<WriteError> for Refused {
    fn from(e: WriteError) -> Self {
        Refused::Store(e)
    }
}

impl From<urdr::SqliteError> for Refused {
    fn from(e: urdr::SqliteError) -> Self {
        Refused::Store(WriteError::from(e))
    }
}

impl From<Refused> for crate::store::CoordError {
    fn from(r: Refused) -> Self {
        crate::store::CoordError::from(WriteError::from(r))
    }
}

impl From<Refused> for WriteError {
    fn from(r: Refused) -> Self {
        match r {
            Refused::Store(e) => e,
            other => WriteError::Refused(other.to_string()),
        }
    }
}
