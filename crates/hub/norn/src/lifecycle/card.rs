//! A card's lifecycle (the `card` table). `card_set` changes a card's title and data only; its state moves here.
//! A settle whose follow-up runs in the same tx (a close card's `done`) settles `Done` at once. One whose follow-up
//! cannot (a settings card's change, `verk::settings::propose`, async over the tools) settles `Pending`, and
//! the follow-up's result is its own event, [`Event::FollowUp`]: `Done`, or `Failed` with its reason, which waits on
//! the user (settle again, or withdraw).

//!
//! Store: the `card` row, its `state` column the state's word, `choice` and `settled_at` the settle's, and
//! `data.state` the typed fields (`follow_up`, `why`). `card_set` keeps `data.state` as it is.

use serde_json::{Value, json};
use urdr::graph::{Tx, WriteError};

use super::{Corrupt, Exit, Reason, Refused};
use crate::scope::Caller;

/// Why a card was withdrawn.
#[derive(Clone, Debug, PartialEq)]
pub enum WithdrawWhy {
    /// Its asker took it back.
    ByAsker,
    /// The hub started and the session that asked is gone.
    AskerGone,
    /// What it asked about ended (its task closed, its change was made).
    Moot(Reason),
}

/// Where a settled card's follow-up stands.
#[derive(Clone, Debug, PartialEq)]
pub enum FollowUp {
    /// It runs outside the settle's tx; its result comes as [`Event::FollowUp`].
    Pending,
    Done,
    /// It failed: the card waits on the user (settle again, or withdraw), with WHY shown.
    Failed {
        why: Reason,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Open,
    Settled { choice: String, follow_up: FollowUp },
    Withdrawn { why: WithdrawWhy },
}

impl State {
    /// The state's word (the `card.state` column).
    pub fn word(&self) -> &'static str {
        match self {
            State::Open => "open",
            State::Settled { .. } => "settled",
            State::Withdrawn { .. } => "withdrawn",
        }
    }

    /// The state's word in [`EXITS`]: a settled card's follow-up counts.
    pub fn exit_word(&self) -> &'static str {
        match self {
            State::Settled {
                follow_up: FollowUp::Pending,
                ..
            } => "settled:pending",
            State::Settled {
                follow_up: FollowUp::Done,
                ..
            } => "settled:done",
            State::Settled {
                follow_up: FollowUp::Failed { .. },
                ..
            } => "settled:failed",
            other => other.word(),
        }
    }
}

/// A follow-up's result.
#[derive(Clone, Debug, PartialEq)]
pub enum FollowUpResult {
    Done,
    Failed(Reason),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The answer (a [`USER_SETTLES`] kind: the user's class only); PENDING when its follow-up runs after the settle's
    /// tx (its result comes as [`Event::FollowUp`]).
    Settle {
        choice: String,
        pending: bool,
    },
    /// The settled card's follow-up ended (the hub's).
    FollowUp(FollowUpResult),
    Withdraw {
        why: WithdrawWhy,
    },
}

impl Event {
    pub fn word(&self) -> &'static str {
        match self {
            Event::Settle { .. } => "settle",
            Event::FollowUp(_) => "follow-up",
            Event::Withdraw { .. } => "withdraw",
        }
    }
}

pub const EXITS: &[Exit] = &[
    Exit {
        from: "open",
        event: "settle",
        to: &["settled:pending", "settled:done"],
    },
    Exit {
        from: "open",
        event: "withdraw",
        to: &["withdrawn"],
    },
    Exit {
        from: "settled:pending",
        event: "follow-up",
        to: &["settled:done", "settled:failed"],
    },
    Exit {
        from: "settled:failed",
        event: "settle",
        to: &["settled:pending", "settled:done"],
    },
    Exit {
        from: "settled:failed",
        event: "withdraw",
        to: &["withdrawn"],
    },
];

/// Whether CARD waits on the user: open, or its follow-up failed.
pub fn waits_on_the_user(state: &State) -> bool {
    matches!(
        state,
        State::Open
            | State::Settled {
                follow_up: FollowUp::Failed { .. },
                ..
            }
    )
}

/// The kinds of card only the user settles: an agent's ask of the user, an acceptance level, a proposed close (its
/// accept closes the task as the user) and an access or settings request (its allow makes a grant).
pub const USER_SETTLES: &[&str] = &["ask", "accept-level", "close", "access"];

impl WithdrawWhy {
    fn to_json(&self) -> Value {
        match self {
            WithdrawWhy::ByAsker => json!(["by-asker"]),
            WithdrawWhy::AskerGone => json!(["asker-gone"]),
            WithdrawWhy::Moot(r) => json!(["moot", r.as_str()]),
        }
    }

    fn of_json(v: &Value) -> Option<WithdrawWhy> {
        let a = v.as_array()?;
        Some(match a.first()?.as_str()? {
            "by-asker" => WithdrawWhy::ByAsker,
            "asker-gone" => WithdrawWhy::AskerGone,
            "moot" => WithdrawWhy::Moot(Reason::new(a.get(1)?.as_str()?).ok()?),
            _ => return None,
        })
    }

    /// The reason as a view shows it.
    pub fn text(&self) -> String {
        match self {
            WithdrawWhy::ByAsker => "its asker took it back".into(),
            WithdrawWhy::AskerGone => "the session that asked is gone".into(),
            WithdrawWhy::Moot(r) => r.as_str().to_owned(),
        }
    }
}

impl State {
    /// `data.state` of this state: a settled card's `follow_up` (and a failed one's `why`), a withdrawn one's `why`.
    fn fields(&self) -> Value {
        match self {
            State::Open => json!({ "follow_up": null, "why": null }),
            State::Settled { follow_up, .. } => match follow_up {
                FollowUp::Pending => json!({ "follow_up": "pending", "why": null }),
                FollowUp::Done => json!({ "follow_up": "done", "why": null }),
                FollowUp::Failed { why } => json!({ "follow_up": "failed", "why": why.as_str() }),
            },
            State::Withdrawn { why } => json!({ "follow_up": null, "why": why.to_json() }),
        }
    }
}

/// The card row's `state` word, `choice` and `data` as a state; [`Corrupt`] when they are not one. A settled card
/// with no `data.state.follow_up` (settled before follow-ups were kept, or its data excised) is `Done`.
pub fn of(id: i64, word: &str, choice: Option<&str>, data: &Value) -> Result<State, Corrupt> {
    let corrupt = |why: &str| Corrupt {
        kind: "card",
        id: id.to_string(),
        word: word.to_owned(),
        why: why.to_owned(),
    };
    let st = &data["state"];
    Ok(match word {
        "open" => State::Open,
        "settled" => State::Settled {
            choice: choice.ok_or_else(|| corrupt("no `choice`"))?.to_owned(),
            follow_up: match st["follow_up"].as_str() {
                None | Some("done") => FollowUp::Done,
                Some("pending") => FollowUp::Pending,
                Some("failed") => FollowUp::Failed {
                    why: st["why"]
                        .as_str()
                        .and_then(|t| Reason::new(t).ok())
                        .ok_or_else(|| corrupt("a failed follow-up with no `why`"))?,
                },
                Some(_) => return Err(corrupt("not a follow-up")),
            },
        },
        "withdrawn" => State::Withdrawn {
            why: WithdrawWhy::of_json(&st["why"]).ok_or_else(|| corrupt("no `why`"))?,
        },
        _ => return Err(corrupt("not a card's state")),
    })
}

/// A card row as the writer reads it.
struct Row {
    word: String,
    choice: Option<String>,
    data: Value,
    kind: Option<String>,
    asker: Option<String>,
}

fn row(conn: &urdr::Connection, id: i64) -> Result<Row, Refused> {
    let r = conn.query_row(
        "select state, choice, data, kind from card where id = ?1",
        [id],
        |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        },
    );
    let (word, choice, data, kind) = match r {
        Ok(x) => x,
        Err(urdr::SqliteError::QueryReturnedNoRows) => {
            return Err(Refused::Missing {
                kind: "card",
                id: id.to_string(),
            });
        }
        Err(e) => return Err(e.into()),
    };
    let data: Value = data
        .and_then(|d| serde_json::from_str(&d).ok())
        .unwrap_or(Value::Null);
    let asker = data["asked_by"].as_str().map(str::to_owned);
    Ok(Row {
        word: word.unwrap_or_default(),
        choice,
        data,
        kind,
        asker,
    })
}

/// Card ID's state, read from its row.
pub fn read(conn: &urdr::Connection, id: i64) -> Result<State, Refused> {
    let r = row(conn, id)?;
    of(id, &r.word, r.choice.as_deref(), &r.data).map_err(Refused::Corrupt)
}

/// Whether CALLER may send EVENT to a card of KIND asked by ASKER: a settle of a [`USER_SETTLES`] kind is the
/// user's alone (the hub's own tx included: the user's answer comes through the user's connection); a follow-up's
/// result the user's or the hub's (it runs for the settle); an `accept-level` card is withdrawn by the user, the hub
/// or the agent that asked.
fn may(
    event: &Event,
    kind: Option<&str>,
    asker: Option<&str>,
    caller: &Caller,
) -> Result<(), Refused> {
    use urdr::graph::Class;
    match event {
        Event::Settle { .. }
            if kind.is_some_and(|k| USER_SETTLES.contains(&k)) && caller.class != Class::User =>
        {
            Err(Refused::UserOnly { event: "settle" })
        }
        Event::FollowUp(_) if !super::user_or_hub(caller) => {
            Err(Refused::UserOnly { event: "follow-up" })
        }
        Event::Withdraw { .. }
            if kind == Some("accept-level")
                && !super::user_or_hub(caller)
                && asker != Some(caller.actor.as_str()) =>
        {
            Err(Refused::NotOwner {
                owner: asker.unwrap_or("user").to_owned(),
            })
        }
        _ => Ok(()),
    }
}

/// Card ID after EVENT by CALLER, in TX: the one writer of a card's state, with its follow-up and event row.
/// `Settle { pending: true }` settles with its follow-up still to run ([`FollowUp::Pending`]); otherwise it is done.
pub fn transition(
    tx: &mut Tx<'_>,
    id: i64,
    event: Event,
    caller: &Caller,
) -> Result<State, Refused> {
    let now = tx.at();
    write(tx, id, event, caller, now)
}

/// [`transition`] at NOW (the card's event time).
pub(crate) fn write(
    tx: &mut Tx<'_>,
    id: i64,
    event: Event,
    caller: &Caller,
    now: f64,
) -> Result<State, Refused> {
    let r = row(tx.sql(), id)?;
    may(&event, r.kind.as_deref(), r.asker.as_deref(), caller)?;
    let from = of(id, &r.word, r.choice.as_deref(), &r.data).map_err(Refused::Corrupt)?;
    super::exit(EXITS, "card", from.exit_word(), event.word())?;
    let settle = matches!(event, Event::Settle { .. });
    let to = match event {
        Event::Settle { choice, pending } => State::Settled {
            choice,
            follow_up: if pending {
                FollowUp::Pending
            } else {
                FollowUp::Done
            },
        },
        Event::FollowUp(res) => {
            let State::Settled { choice, .. } = from.clone() else {
                unreachable!("only a settled card has a follow-up exit")
            };
            State::Settled {
                choice,
                follow_up: match res {
                    FollowUpResult::Done => FollowUp::Done,
                    FollowUpResult::Failed(why) => FollowUp::Failed { why },
                },
            }
        }
        Event::Withdraw { why } => State::Withdrawn { why },
    };
    let by = tx.id();
    let patch = super::state_patch(&["follow_up", "why"], to.fields()).to_string();
    let data = "json_set(coalesce(case when json_valid(data) and json_type(data) = 'object' then data end, '{}'), \
                '$.state', json(?2))";
    match &to {
        State::Settled { choice, .. } if settle => {
            tx.sql().execute(
                &format!(
                    "update card set state = 'settled', settled_at = ?3, choice = ?4, data = {data}, tx = ?5 \
                     where id = ?1"
                ),
                (id, &patch, now, choice, by),
            )?;
        }
        _ => {
            tx.sql().execute(
                &format!("update card set state = ?3, data = {data}, tx = ?4 where id = ?1"),
                (id, &patch, to.word(), by),
            )?;
        }
    }
    event_row(tx, id, settle, &to, now)?;
    Ok(to)
}

/// The event row of card ID's move to TO (SETTLED_NOW: by a settle): an `ask` card's settle answers its question;
/// every other move is a `card` event.
fn event_row(
    tx: &mut Tx<'_>,
    id: i64,
    settled_now: bool,
    to: &State,
    now: f64,
) -> Result<(), Refused> {
    use crate::write::event::{Event as Ev, EventKind, event};
    // job, task, kind, title, ref
    type Info = (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<i64>,
    );
    let (job, task, kind, title, reference): Info = tx.sql().query_row(
        "select job, task, kind, title, ref from card where id = ?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )?;
    let nil = |s: &Option<String>| s.clone().unwrap_or_else(|| "nil".into());
    // the title of a matrix card holds the command: the line of the work log names the card only
    let title_s = if kind.as_deref() == Some("matrix") {
        format!("card {id}")
    } else {
        nil(&title)
    };
    let kind_s = nil(&kind);
    let (agent, ek, summary, data) = match to {
        State::Settled { choice, .. } if settled_now => {
            let summary = format!("{kind_s}: {title_s} -> {choice}");
            match reference.filter(|_| kind.as_deref() == Some("ask")) {
                Some(q) => (
                    Some("user".to_owned()),
                    EventKind::Answer,
                    summary,
                    json!({"question": q}),
                ),
                None => (
                    None,
                    EventKind::Card,
                    summary,
                    json!({"card": id, "state": "settled", "choice": choice}),
                ),
            }
        }
        State::Settled { follow_up, .. } => {
            let (word, why) = match follow_up {
                FollowUp::Failed { why } => ("failed", Some(why.as_str().to_owned())),
                FollowUp::Done => ("done", None),
                FollowUp::Pending => ("pending", None),
            };
            (
                None,
                EventKind::Card,
                format!("{kind_s}: {title_s} -> follow-up {word}"),
                json!({"card": id, "state": "settled", "follow_up": word, "why": why}),
            )
        }
        State::Withdrawn { why } => (
            None,
            EventKind::Card,
            format!("{kind_s}: {title_s} -> withdrawn"),
            json!({"card": id, "state": "withdrawn", "why": why.text()}),
        ),
        State::Open => return Ok(()),
    };
    event(
        tx,
        Ev {
            at: now,
            agent,
            job,
            task,
            kind: ek,
            summary,
            data: Some(data),
            turn: false,
        },
    )
    .map_err(|e| Refused::Store(WriteError::Refused(e.to_string())))?;
    Ok(())
}

// ---- the card table's other writes: every statement that writes `card` is in this module (one writer) ----

/// A new open card, written in the transaction TX: its id. `data` is the JSON text.
pub(crate) fn insert_open(
    tx: &Tx<'_>,
    (job, task, kind, title): (
        &Option<String>,
        &Option<String>,
        &Option<String>,
        &Option<String>,
    ),
    data: Option<String>,
    now: f64,
) -> Result<i64, urdr::SqliteError> {
    tx.sql().execute(
        "insert into card (job, task, kind, title, data, state, at, tx) values (?1, ?2, ?3, ?4, ?5, 'open', ?6, ?7)",
        (job, task, kind, title, data, now, tx.id()),
    )?;
    Ok(tx.sql().last_insert_rowid())
}

/// Card ID's `ref` (the event of its question) set to EVENT.
pub(crate) fn set_ref(tx: &Tx<'_>, id: i64, event: i64) -> Result<(), urdr::SqliteError> {
    tx.sql()
        .execute("update card set ref = ?1 where id = ?2", (event, id))?;
    Ok(())
}

/// Card ID's title set, stamped with this tx.
pub(crate) fn set_title(tx: &Tx<'_>, id: i64, title: &str) -> Result<(), urdr::SqliteError> {
    tx.sql().execute(
        "update card set title = ?1, tx = ?3 where id = ?2",
        (title, id, tx.id()),
    )?;
    Ok(())
}

/// Card ID's data set to the JSON text DATA, keeping the stored `data.state`, stamped with this tx.
pub(crate) fn set_data_keeping_state(
    tx: &Tx<'_>,
    id: i64,
    data: &str,
) -> Result<(), urdr::SqliteError> {
    tx.sql().execute(
        "update card set data = case when json_extract(data, '$.state') is null then ?1 \
         else json_set(?1, '$.state', json_extract(data, '$.state')) end, tx = ?3 where id = ?2",
        (data, id, tx.id()),
    )?;
    Ok(())
}

/// Card ID's answer marked as one that a rule of the project gave, not the user.
pub(crate) fn mark_by_rule(tx: &Tx<'_>, id: i64) -> Result<(), urdr::SqliteError> {
    tx.sql().execute(
        "update card set data = json_set(data, '$.by_rule', json('true')), tx = ?2 \
         where id = ?1 and json_valid(data)",
        (id, tx.id()),
    )?;
    Ok(())
}

/// The matrix cards that are no longer open and that WHICH picks (with its value ARG as `?3`) lose their command, their
/// paths, their folder and their title; the answer and its time stay. How many rows changed.
fn empty_matrix(tx: &Tx<'_>, which: &str, arg: urdr::Value) -> Result<usize, urdr::SqliteError> {
    tx.sql().execute(
        &format!(
            "update card set title = null, tx = ?1, data = case when json_valid(data) then \
             json_remove(data, '$.facts.command', '$.facts.paths', '$.place.folder') else data end \
             where kind = 'matrix' and state <> ?2 and title is not null and {which}"
        ),
        (tx.id(), "open", arg),
    )
}

/// The answers older than BEFORE (seconds) keep no command ([`empty_matrix`]).
pub(crate) fn empty_answers_before(tx: &Tx<'_>, before: f64) -> Result<usize, urdr::SqliteError> {
    empty_matrix(
        tx,
        "coalesce(settled_at, at, 0) < ?3",
        urdr::Value::Real(before),
    )
}

/// The answers of SESSION, a conversation that is deleted, keep no command ([`empty_matrix`]).
pub(crate) fn empty_answers_of(tx: &Tx<'_>, session: &str) -> Result<usize, urdr::SqliteError> {
    empty_matrix(
        tx,
        "json_valid(data) and json_extract(data, '$.session') = ?3",
        urdr::Value::Text(session.to_owned()),
    )
}

/// The answers of PROJECT (its `n`) keep no command ([`empty_matrix`]).
pub(crate) fn empty_answers_of_project(
    tx: &Tx<'_>,
    project: i64,
) -> Result<usize, urdr::SqliteError> {
    empty_matrix(
        tx,
        "json_valid(data) and json_extract(data, '$.place.project') = ?3",
        urdr::Value::Integer(project),
    )
}

/// Card ID's stored data marked `refused` (after its settle, so the data's `state` gets the mark too).
pub fn mark_refused(tx: &Tx<'_>, id: i64) -> Result<(), urdr::SqliteError> {
    tx.sql().execute(
        "update card set data = json_set(data, '$.refused', json('true')) where id = ?1",
        [id],
    )?;
    Ok(())
}

/// Card ID's data replaced by the JSON text DATA.
pub(crate) fn set_data(tx: &Tx<'_>, id: i64, data: &str) -> Result<(), urdr::SqliteError> {
    tx.sql()
        .execute("update card set data = ?1 where id = ?2", (data, id))?;
    Ok(())
}

/// An open `close` card about entity ENTITY brought up to date, or made: its id.
pub(crate) fn upsert_close(
    tx: &Tx<'_>,
    entity: i64,
    title: &str,
    data: &str,
    now: f64,
) -> Result<i64, urdr::SqliteError> {
    let open: Option<i64> = tx
        .sql()
        .query_row(
            "select id from card where kind = 'close' and entity = ?1 and state = 'open' order by id desc limit 1",
            [entity],
            |r| r.get(0),
        )
        .map(Some)
        .or_else(|e| match e {
            urdr::SqliteError::QueryReturnedNoRows => Ok(None),
            e => Err(e),
        })?;
    let stamp = tx.id();
    match open {
        Some(id) => {
            tx.sql().execute(
                "update card set title = ?1, data = ?2, at = ?3, tx = ?4 where id = ?5",
                (title, data, now, stamp, id),
            )?;
            Ok(id)
        }
        None => {
            tx.sql().execute(
                "insert into card (kind, title, data, state, at, tx, entity) values ('close', ?1, ?2, 'open', ?3, ?4, ?5)",
                (title, data, now, stamp, entity),
            )?;
            Ok(tx.sql().last_insert_rowid())
        }
    }
}

/// The cards an excise reached by tx, entity or task id (the three keys): title and data replaced by the marker and
/// MARK. How many rows changed.
pub(crate) fn blank(
    tx: &Tx<'_>,
    marker: &str,
    mark: &str,
    txs: &[i64],
    entities: &[i64],
    task_ids: &[String],
) -> Result<u64, urdr::SqliteError> {
    const SET: &str = "title = case when title is null then null else ?1 end, \
                       data = case when data is null then null else ?2 end";
    const CHANGED: &str = "(title is not ?1 or (data is not null and data <> ?2))";
    let mut n = 0;
    for t in txs {
        n += tx.sql().execute(
            &format!("update card set {SET} where tx = ?3 and {CHANGED}"),
            (marker, mark, t),
        )?;
    }
    for e in entities {
        n += tx.sql().execute(
            &format!("update card set {SET} where entity = ?3 and {CHANGED}"),
            (marker, mark, e),
        )?;
    }
    for id in task_ids {
        n += tx.sql().execute(
            &format!("update card set {SET} where json_extract(data, '$.task') = ?3 and {CHANGED}"),
            (marker, mark, id),
        )?;
    }
    Ok(n as u64)
}
