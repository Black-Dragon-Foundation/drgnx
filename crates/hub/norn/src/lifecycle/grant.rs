//! A grant's lifecycle. An expired grant is stored as `Expired` by the hub's timer, then retired; a settings card's
//! "Allow once" grant is `Spent` by the one change it covers.

use serde_json::Value;
use urdr::graph::Tx;

use super::{Corrupt, Exit, Refused};
use crate::scope::Caller;

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Active { until: Option<f64> },
    Spent { card: i64 },
    Revoked { by: String },
    Expired,
}

impl State {
    pub fn word(&self) -> &'static str {
        match self {
            State::Active { .. } => "active",
            State::Spent { .. } => "spent",
            State::Revoked { .. } => "revoked",
            State::Expired => "expired",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The one change of CARD it covered was made.
    Spend { card: i64 },
    /// The user revokes it.
    Revoke,
    /// The hub's timer: its `until` passed.
    Expire,
}

impl Event {
    pub fn word(&self) -> &'static str {
        match self {
            Event::Spend { .. } => "spend",
            Event::Revoke => "revoke",
            Event::Expire => "expire",
        }
    }
}

pub const EXITS: &[Exit] = &[
    Exit {
        from: "active",
        event: "spend",
        to: &["spent"],
    },
    Exit {
        from: "active",
        event: "revoke",
        to: &["revoked"],
    },
    Exit {
        from: "active",
        event: "expire",
        to: &["expired"],
    },
];

pub fn of(id: &str, status: &str, data: &Value) -> Result<State, Corrupt> {
    let _unbuilt = data;
    Err(Corrupt {
        kind: "grant",
        id: id.to_owned(),
        word: status.to_owned(),
        why: "not built".into(),
    })
}

/// Grant ID's state, read from its row (a retired grant too: an expired one is retired after it is stored).
pub fn read(conn: &urdr::Connection, id: &str) -> Result<State, Refused> {
    let e = urdr::graph::entity::by_id(conn, id)?
        .filter(|e| e.kind == "grant")
        .ok_or_else(|| Refused::Missing {
            kind: "grant",
            id: id.to_owned(),
        })?;
    of(id, e.status.as_deref().unwrap_or(""), &e.data).map_err(Refused::Corrupt)
}

/// Grant ID after EVENT by CALLER (`Revoke`: the user only), in TX: the one writer of a grant's state.
pub fn transition(
    tx: &mut Tx<'_>,
    id: &str,
    event: Event,
    caller: &Caller,
) -> Result<State, Refused> {
    let _unbuilt = (tx, id, caller);
    Err(Refused::NoExit {
        kind: "grant",
        from: "unbuilt",
        event: event.word(),
    })
}

/// At the hub's start: active grants past `until` expire and are retired.
pub fn on_start(tx: &mut Tx<'_>, now: f64) -> Result<usize, Refused> {
    let _unbuilt = (tx, now);
    Ok(0)
}
