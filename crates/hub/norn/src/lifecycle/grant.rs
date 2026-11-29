//! A grant's lifecycle. An expired grant is stored as `Expired` by the hub's timer, then retired; a settings card's
//! "Allow once" grant is `Spent` by the one change it covers.

//!
//! Store: the `grant` entity, `status` the state's word; `data.expires` the active grant's bound, `data.card` the card
//! a spent one covered, `data.state.by` who revoked it. Its writes are the user's or the hub's (the guard's rule).

use serde_json::{Value, json};
use urdr::graph::Tx;
use urdr::graph::entity::{self, Changes};

use super::{Corrupt, Exit, Refused};
use crate::scope::Caller;

/// The `grant` entity ID, active, made in TX: the one place a grant is created (its states move by [`transition`]).
pub(crate) fn create(
    tx: &mut Tx<'_>,
    id: String,
    title: String,
    data: Value,
) -> Result<entity::Ent, urdr::graph::WriteError> {
    entity::create(
        tx,
        entity::EntityNew {
            id,
            kind: "grant".into(),
            project: None,
            title: Some(title),
            status: Some("active".into()),
            body: None,
            priority: None,
            assignee: None,
            data,
            origin: entity::Origin::Recorded,
            source: None,
        },
    )
}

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

/// The row's `status` and `data` as a state; [`Corrupt`] when they are not one. `Active`'s bound is `data.expires`,
/// `Spent`'s card `data.card` (the card the grant was made for), `Revoked`'s author `data.state.by`.
pub fn of(id: &str, status: &str, data: &Value) -> Result<State, Corrupt> {
    let corrupt = |why: &str| Corrupt {
        kind: "grant",
        id: id.to_owned(),
        word: status.to_owned(),
        why: why.to_owned(),
    };
    Ok(match status {
        "active" => State::Active {
            until: match &data["expires"] {
                Value::Null => None,
                v => Some(v.as_f64().ok_or_else(|| corrupt("`expires` is no time"))?),
            },
        },
        "spent" => State::Spent {
            card: data["card"].as_i64().ok_or_else(|| corrupt("no `card`"))?,
        },
        "revoked" => State::Revoked {
            by: data["state"]["by"]
                .as_str()
                .ok_or_else(|| corrupt("no `by`"))?
                .to_owned(),
        },
        "expired" => State::Expired,
        _ => return Err(corrupt("not a grant's state")),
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
    let now = tx.at();
    write(tx, id, event, caller, now)
}

/// [`transition`] at NOW.
fn write(
    tx: &mut Tx<'_>,
    id: &str,
    event: Event,
    caller: &Caller,
    now: f64,
) -> Result<State, Refused> {
    // who may: the user revokes; the user or the hub spends and expires (never an agent)
    match &event {
        Event::Revoke if caller.class != urdr::graph::Class::User => {
            return Err(Refused::UserOnly { event: "revoke" });
        }
        Event::Spend { .. } | Event::Expire if !super::user_or_hub(caller) => {
            return Err(Refused::UserOnly {
                event: event.word(),
            });
        }
        _ => {}
    }
    let e = super::live(tx.sql(), "grant", id)?;
    let from = of(id, e.status.as_deref().unwrap_or(""), &e.data).map_err(Refused::Corrupt)?;
    super::exit(EXITS, "grant", from.word(), event.word())?;
    let (to, patch) = match (&from, event) {
        (_, Event::Spend { card }) => (State::Spent { card }, json!({ "card": card })),
        (_, Event::Revoke) => (
            State::Revoked {
                by: caller.actor.clone(),
            },
            json!({ "state": { "by": caller.actor } }),
        ),
        (State::Active { until }, Event::Expire) => {
            let until = until.unwrap_or(f64::INFINITY);
            if now < until {
                return Err(Refused::NotYet { until });
            }
            (State::Expired, json!({}))
        }
        (_, other) => {
            return Err(Refused::NoExit {
                kind: "grant",
                from: from.word(),
                event: other.word(),
            });
        }
    };
    entity::update(
        tx,
        e.n,
        None,
        Changes {
            status: Some(Some(to.word().into())),
            data_patch: Some(patch),
            ..Changes::default()
        },
    )?;
    // an expired grant is stored, then retired: nothing reads it as live again
    if to == State::Expired {
        entity::retire(tx, e.n)?;
    }
    crate::scope::grants_changed(tx.sql());
    Ok(to)
}

/// At the hub's start and on its timer (from the store only): active grants past `expires` expire and are retired.
/// Running it twice changes nothing. How many expired.
pub fn on_start(tx: &mut Tx<'_>, now: f64) -> Result<usize, Refused> {
    let ids: Vec<String> = {
        let mut st = tx.sql().prepare(
            "select id from entity where kind = 'grant' and retired_tx is null and status = 'active' \
             and json_extract(data, '$.expires') is not null and json_extract(data, '$.expires') <= ?1 order by n",
        )?;
        st.query_map([now], |r| r.get(0))?
            .collect::<Result<_, _>>()?
    };
    let caller = super::hub();
    let mut moved = 0;
    for id in ids {
        match write(tx, &id, Event::Expire, &caller, now) {
            Ok(_) => moved += 1,
            Err(Refused::Corrupt(c)) => tracing::warn!("{}", Refused::Corrupt(c)),
            Err(e) => return Err(e),
        }
    }
    Ok(moved)
}
