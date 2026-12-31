//! The card writers (Task 5): create, settle, withdraw and set, each with its event in the
//! same transaction.  A card's state moves only through its lifecycle ([`crate::lifecycle::card`]).  The title is stored as given (the old Lisp did not shorten it);
//! the event summary is cut by the event writer.  Card `data` is checked by the tool layer against
//! `drgnx-records-card-data`; here it is stored as the JSON it is.

use super::event::{Event, EventKind, event};
use crate::lifecycle::{Refused, card};
use crate::store::{CoordError, WTx};
use serde_json::{Value, json};

/// A new card.
#[derive(Debug, Clone, Default)]
pub struct NewCard {
    pub job: Option<String>,
    pub task: Option<String>,
    pub kind: Option<String>,
    pub title: Option<String>,
    pub data: Option<Value>,
}

/// What `card_set` changes; `None` leaves a field alone. A card's state is never set: it moves by its lifecycle.
#[derive(Debug, Clone, Default)]
pub struct CardSet {
    pub title: Option<String>,
    pub data: Option<Value>,
}

/// A missing string is written as `nil` (the card text the editor client expects).
fn lisp(s: &Option<String>) -> &str {
    s.as_deref().unwrap_or("nil")
}

fn ev(
    now: f64,
    agent: Option<&str>,
    job: Option<String>,
    task: Option<String>,
    kind: EventKind,
    summary: String,
    data: Value,
) -> Event {
    Event {
        at: now,
        agent: agent.map(str::to_owned),
        job,
        task,
        kind,
        summary,
        data: Some(data),
        turn: false,
    }
}

/// `drgnx-coord-card-create`: a new open card; an `ask` card is a question to the user (its `ref` is that event).
/// An `accept-level` card is made only by [`accept_level_card`], which checks what it holds: refused here.
pub fn card_create(tx: &mut WTx<'_>, c: NewCard, now: f64) -> Result<i64, CoordError> {
    if c.kind.as_deref() == Some(ACCEPT_LEVEL) {
        return Err(CoordError::Refused(
            "an acceptance level card is made only by accept_level_card".into(),
        ));
    }
    insert_card(tx, c, now)
}

/// C as a new open card, with its event.
fn insert_card(tx: &mut WTx<'_>, c: NewCard, now: f64) -> Result<i64, CoordError> {
    let id = card::insert_open(
        tx,
        (&c.job, &c.task, &c.kind, &c.title),
        c.data.as_ref().map(Value::to_string),
        now,
    )?;
    // the title of a matrix card holds the command: the line of the work log names the card only
    let summary = if c.kind.as_deref() == Some("matrix") {
        format!("matrix: card {id}")
    } else {
        format!("{}: {}", lisp(&c.kind), lisp(&c.title))
    };
    if c.kind.as_deref() == Some("ask") {
        let q = event(
            tx,
            ev(
                now,
                None,
                c.job,
                c.task,
                EventKind::Question,
                summary,
                json!({"card": id}),
            ),
        )?;
        card::set_ref(tx, id, q)?;
    } else {
        event(
            tx,
            ev(
                now,
                None,
                c.job,
                c.task,
                EventKind::Card,
                summary,
                json!({"card": id, "state": "open"}),
            ),
        )?;
    }
    Ok(id)
}

/// Card ID's move by EVENT ([`card::write`], the one writer of a card's state): false when the card has no exit for
/// it (nothing happens twice); a refusal of the caller is an error, whatever the state.
fn moved(tx: &mut WTx<'_>, id: i64, event: card::Event, now: f64) -> Result<bool, CoordError> {
    let caller = crate::lifecycle::caller_of(tx);
    match card::write(tx, id, event, &caller, now) {
        Ok(_) => Ok(true),
        Err(Refused::NoExit { .. } | Refused::Missing { .. }) => Ok(false),
        Err(r) => Err(CoordError::Refused(r.to_string())),
    }
}

/// `drgnx-coord-card-settle`: settle open card `id` with `choice`, its follow-up done (a card whose follow-up failed
/// is settled again); false when it was not open (nothing happens twice). A [`card::USER_SETTLES`] kind is settled
/// only in the user's tx (refused otherwise, whatever its state).
pub fn card_settle(tx: &mut WTx<'_>, id: i64, choice: &str, now: f64) -> Result<bool, CoordError> {
    settle_as(tx, id, choice, false, now)
}

/// The settled card ID was answered by a rule of the project: its answer does not count as the user's.
pub fn card_by_rule(tx: &mut WTx<'_>, id: i64) -> Result<(), CoordError> {
    Ok(card::mark_by_rule(tx, id)?)
}

/// The conversation SESSION is deleted: its matrix cards keep no command.
pub fn card_empty_session(tx: &mut WTx<'_>, session: &str) -> Result<(), CoordError> {
    card::empty_answers_of(tx, session)?;
    Ok(())
}

/// The user forgets the answers of PROJECT (its `n`): its matrix cards keep no command. How many rows lost it.
pub fn card_forget_answers(tx: &mut WTx<'_>, project: i64) -> Result<usize, CoordError> {
    Ok(card::empty_answers_of_project(tx, project)?)
}

/// [`card_settle`] whose follow-up runs after this tx (a settings card's allowed change): it settles `pending`, and
/// [`card_follow_up`] records the result.
pub fn card_settle_pending(
    tx: &mut WTx<'_>,
    id: i64,
    choice: &str,
    now: f64,
) -> Result<bool, CoordError> {
    settle_as(tx, id, choice, true, now)
}

fn settle_as(
    tx: &mut WTx<'_>,
    id: i64,
    choice: &str,
    pending: bool,
    now: f64,
) -> Result<bool, CoordError> {
    moved(
        tx,
        id,
        card::Event::Settle {
            choice: choice.to_owned(),
            pending,
        },
        now,
    )
}

/// Settled card ID's follow-up ended: done, or failed with its reason (the card then waits on the user: settle it
/// again, or withdraw it). False when no follow-up was pending.
pub fn card_follow_up(
    tx: &mut WTx<'_>,
    id: i64,
    result: card::FollowUpResult,
    now: f64,
) -> Result<bool, CoordError> {
    moved(tx, id, card::Event::FollowUp(result), now)
}

/// Open card `id` is withdrawn by its asker: the question it asked has nobody waiting on the answer any more (a
/// permission request answered cancelled).  [`card_withdraw_for`] with [`card::WithdrawWhy::ByAsker`].
pub fn card_withdraw(tx: &mut WTx<'_>, id: i64, now: f64) -> Result<bool, CoordError> {
    card_withdraw_for(tx, id, card::WithdrawWhy::ByAsker, now)
}

/// Open card `id` is withdrawn for WHY: it leaves the open cards, with a `card` event; false when it was not open (a
/// card the user settled first stays settled).  An `accept-level` card is withdrawn only by the user, the hub or the
/// agent that asked.
pub fn card_withdraw_for(
    tx: &mut WTx<'_>,
    id: i64,
    why: card::WithdrawWhy,
    now: f64,
) -> Result<bool, CoordError> {
    moved(tx, id, card::Event::Withdraw { why }, now)
}

/// Whether [`withdraw_orphaned_matrix_cards`] has anything to withdraw (a read: a start with nothing left over writes
/// nothing).
pub fn has_orphaned_matrix_cards(conn: &urdr::Connection) -> Result<bool, CoordError> {
    Ok(conn.query_row(
        "select exists(select 1 from card where kind = 'matrix' and state = 'open' \
         and json_extract(data, '$.session') is not null)",
        [],
        |r| r.get::<_, bool>(0),
    )?)
}

/// The hub starts: every open `matrix` card a session's request waits on (`data.session` set) is withdrawn.  The hub
/// that asked is gone with its sessions' agents, so nobody waits on the answer; a resumed session that asks again gets
/// a new card.  A matrix card with no session (a job's spending limit) stays.  How many.
pub fn withdraw_orphaned_matrix_cards(tx: &mut WTx<'_>, now: f64) -> Result<usize, CoordError> {
    let ids: Vec<i64> = {
        let mut st = tx.sql().prepare(
            "select id from card where kind = 'matrix' and state = 'open' \
             and json_extract(data, '$.session') is not null order by id",
        )?;
        st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?
    };
    let mut n = 0;
    for id in ids {
        if card_withdraw_for(tx, id, card::WithdrawWhy::AskerGone, now)? {
            n += 1;
        }
    }
    Ok(n)
}

/// `drgnx-coord-card-set`: change card `id`'s title and/or data; never its state, which moves only through
/// [`card::transition`] (the stored `data.state` stays as it is whatever DATA holds).  An `accept-level` card changes
/// only in the user's tx.
pub fn card_set(tx: &mut WTx<'_>, id: i64, set: CardSet, _now: f64) -> Result<(), CoordError> {
    only_the_user_answers(tx, id)?;
    if let Some(title) = &set.title {
        card::set_title(tx, id, title)?;
    }
    if let Some(data) = &set.data {
        let mut data = data.clone();
        if let Some(o) = data.as_object_mut() {
            o.remove("state");
        }
        card::set_data_keeping_state(tx, id, &data.to_string())?;
    }
    Ok(())
}

/// The kind of an acceptance-level card.
pub const ACCEPT_LEVEL: &str = "accept-level";

/// The acceptance levels (editing-model spec §4.3): off, auto when green, full auto.
pub const ACCEPT_LEVELS: [&str; 3] = ["off", "auto-when-green", "full-auto"];

/// Whether ID is an id as the hub writes them (`PREFIX…`, at most 200 of `A-Za-z0-9._:#/-`), never free text.
fn plain_id(id: &str, prefixes: &[&str]) -> bool {
    id.len() <= 200
        && prefixes
            .iter()
            .any(|p| id.strip_prefix(p).is_some_and(|rest| !rest.is_empty()))
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._:#/-".contains(c))
}

/// An agent's ask that the user set TASK's acceptance level to LEVEL: an open `accept-level` card (the same open
/// question is that card). Only the user changes a level (the matrix row `accept-level.change` is Never for every
/// agent), and only the user's tx settles the card ([`card_settle`], [`card_set`]); the card itself changes nothing
/// (the consumer applies an allowed level). Refused: a level that is none of [`ACCEPT_LEVELS`], a task or an asker
/// that is not a plain id, an asker other than the tx's own actor when an agent or an outside agent writes it, and a
/// user's tx (the user sets a level, and asks no one), and an ask past [`OPEN_ASKS`] open ones of that agent. The hub's
/// own tx may name any agent as the asker (it relays the agent it serves). The card holds the ids and the level only,
/// never agent text; [`card_create`] refuses the kind, so every such card was made here.
pub fn accept_level_card(
    tx: &mut WTx<'_>,
    task: &str,
    asked_by: &str,
    level: &str,
    now: f64,
) -> Result<i64, CoordError> {
    use urdr::graph::Class;
    let refused = |why: &str| Err(CoordError::Refused(format!("acceptance level card: {why}")));
    if !ACCEPT_LEVELS.contains(&level) {
        return refused("the level is off, auto-when-green or full-auto");
    }
    if !plain_id(task, &["task:"]) {
        return refused("it names no task");
    }
    if !plain_id(asked_by, &["agent:", "ext:"]) {
        return refused("only an agent asks");
    }
    let meta = tx.meta();
    match meta.class {
        Class::Agent | Class::Ext if meta.actor != asked_by => {
            return refused("an agent asks in its own name only");
        }
        Class::User => return refused("the user sets a level and asks no one"),
        Class::Agent | Class::Ext | Class::System => {}
    }
    let data = json!({"asked_by": asked_by, "level": level, "task": task});
    let open: Option<i64> = tx
        .sql()
        .query_row(
            "select id from card where kind = ?1 and state = 'open' and data = ?2 order by id limit 1",
            (ACCEPT_LEVEL, data.to_string()),
            |r| r.get(0),
        )
        .map(Some)
        .or_else(|e| match e {
            urdr::SqliteError::QueryReturnedNoRows => Ok(None),
            e => Err(e),
        })?;
    if let Some(id) = open {
        return Ok(id);
    }
    let asking: i64 = tx.sql().query_row(
        "select count(*) from card where kind = ?1 and state = 'open' and json_extract(data, '$.asked_by') = ?2",
        (ACCEPT_LEVEL, asked_by),
        |r| r.get(0),
    )?;
    if asking >= OPEN_ASKS {
        return refused("this agent has as many open asks as it may; the user answers them first");
    }
    insert_card(
        tx,
        NewCard {
            job: None,
            task: Some(task.to_string()),
            kind: Some(ACCEPT_LEVEL.into()),
            title: Some(format!(
                "{asked_by} asks to set {task}'s acceptance to {level}"
            )),
            data: Some(data),
        },
        now,
    )
}

/// How many open `accept-level` cards one agent may have: an ask past them is refused (no card, no event).
pub const OPEN_ASKS: i64 = 8;

/// Card ID's kind and its data's `asked_by` (none: no such card).
fn kind_and_asker(tx: &WTx<'_>, id: i64) -> Result<(Option<String>, Option<String>), CoordError> {
    tx.sql()
        .query_row(
            "select kind, json_extract(data, '$.asked_by') from card where id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .or_else(|e| match e {
            urdr::SqliteError::QueryReturnedNoRows => Ok((None, None)),
            e => Err(e),
        })
        .map_err(CoordError::from)
}

/// Refused unless TX is the user's when card ID is an `accept-level` card: only the user answers one or changes it.
fn only_the_user_answers(tx: &WTx<'_>, id: i64) -> Result<(), CoordError> {
    if tx.meta().class == urdr::graph::Class::User {
        return Ok(());
    }
    let (kind, _) = kind_and_asker(tx, id)?;
    if kind.as_deref() == Some(ACCEPT_LEVEL) {
        return Err(CoordError::Refused(
            "an acceptance level card is the user's to answer".into(),
        ));
    }
    Ok(())
}

/// A `matrix` card (Task 12): the hub asks the user whether one action may go ahead.  Everything in it is derived by
/// the hub (the action, who, the facts it computed), never an agent's text.
#[derive(Debug, Clone)]
pub struct MatrixAsk {
    /// The card's title, built by the hub from the facts.
    pub title: String,
    /// The hub's record of the question: action id, who, session, project, plan, amount, facts.
    pub data: Value,
    pub job: Option<String>,
}

/// A new open `matrix` card for ASK; the same question already open is that card (one card per question).
pub fn matrix_card(tx: &mut WTx<'_>, ask: MatrixAsk, now: f64) -> Result<i64, CoordError> {
    let data = ask.data.to_string();
    let open: Option<i64> = tx
        .sql()
        .query_row(
            "select id from card where kind = 'matrix' and state = 'open' and data = ?1 order by id limit 1",
            [&data],
            |r| r.get(0),
        )
        .ok();
    if let Some(id) = open {
        return Ok(id);
    }
    card_create(
        tx,
        NewCard {
            job: ask.job,
            task: None,
            kind: Some("matrix".into()),
            title: Some(ask.title),
            data: Some(ask.data),
        },
        now,
    )
}

/// The newest settled `matrix` card asking exactly ASK's question that the user did not allow within its window, at
/// NOW: its id.  The question is the card's data less `once_window` and its lifecycle's `state`; a no lasts that card's `once_window` seconds
/// (default [`DEFAULT_DECLINE_WINDOW`]) from its settle, as a yes does, and the same call then asks again.
pub fn matrix_card_declined(
    tx: &mut WTx<'_>,
    ask: &MatrixAsk,
    now: f64,
) -> Result<Option<i64>, CoordError> {
    let question = |d: &Value| {
        let mut d = d.clone();
        if let Some(o) = d.as_object_mut() {
            o.remove("once_window");
            // the card's lifecycle fields (`card::write`), not its question
            o.remove("state");
        }
        d
    };
    let want = question(&ask.data);
    let mut st = tx.sql().prepare(
        "select id, data, settled_at from card where kind = 'matrix' and state = 'settled' \
         and coalesce(choice, '') <> 'allow' and (data like '%\"change\"%' or data like '%\"question\"%') order by id desc",
    )?;
    let rows = st.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, Option<f64>>(2)?,
        ))
    })?;
    for row in rows {
        let (id, data, at) = row?;
        let d: Value = data
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(Value::Null);
        let window = d["once_window"].as_f64().unwrap_or(DEFAULT_DECLINE_WINDOW);
        let live = at.is_some_and(|at| at + window > now);
        if live && question(&d) == want {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

/// How long a no lasts when its card names no window (the once window's default, seconds).
pub const DEFAULT_DECLINE_WINDOW: f64 = 600.0;

/// Whether matrix card ID, settled `allow`, has already let its change through (`data.spent`).
pub fn matrix_card_spent(conn: &urdr::Connection, id: i64) -> Result<bool, CoordError> {
    Ok(matrix_card_get(conn, id)?.is_none_or(|c| c.data.get("spent").is_some()))
}

/// Mark matrix card ID spent: the change its yes covered went through once (`data.spent` is the tx).  False when it
/// was spent already or is no settled matrix card.
pub fn matrix_card_spend(tx: &mut WTx<'_>, id: i64) -> Result<bool, CoordError> {
    let Some(c) = matrix_card_get(tx.sql(), id)? else {
        return Ok(false);
    };
    if c.state != "settled" || c.data.get("spent").is_some() {
        return Ok(false);
    }
    let mut data = c.data;
    data["spent"] = json!(tx.id());
    card::set_data(tx, id, &data.to_string())?;
    Ok(true)
}

/// Use the user's newest live yes on the card of exactly this question: a settled card of ACTION and SESSION with the
/// hash QUESTION, allowed by the user since SINCE and not used. It is used once, by the start START.
pub fn matrix_yes_spend(
    tx: &mut WTx<'_>,
    action: &str,
    session: Option<&str>,
    question: &str,
    since: f64,
    start: &str,
) -> Result<bool, CoordError> {
    let found: Option<i64> = tx
        .sql()
        .query_row(
            "select id from card where kind = 'matrix' and state = 'settled' and choice = 'allow' \
             and settled_at >= ?1 and json_valid(data) and json_extract(data, '$.action') = ?2 \
             and json_extract(data, '$.session') is ?3 and json_extract(data, '$.question') = ?4 \
             and json_extract(data, '$.spent') is null and json_extract(data, '$.by_rule') is null \
             order by id desc limit 1",
            (since, action, session, question),
            |r| r.get(0),
        )
        .ok();
    let Some(id) = found else {
        return Ok(false);
    };
    let Some(c) = matrix_card_get(tx.sql(), id)? else {
        return Ok(false);
    };
    let mut data = c.data;
    data["spent"] = json!(tx.id());
    data["spent_by"] = json!(start);
    card::set_data(tx, id, &data.to_string())?;
    Ok(true)
}

/// The start START is refused by another card: the yeses that it used count again.
pub fn matrix_yes_given_back(tx: &mut WTx<'_>, start: &str) -> Result<(), CoordError> {
    let ids: Vec<i64> = {
        let mut st = tx.sql().prepare(
            "select id from card where kind = 'matrix' and state = 'settled' and json_valid(data) \
             and json_extract(data, '$.spent_by') = ?1",
        )?;
        let rows = st.query_map([start], |r| r.get(0))?;
        rows.collect::<Result<_, _>>()?
    };
    for id in ids {
        let Some(c) = matrix_card_get(tx.sql(), id)? else {
            continue;
        };
        let mut data = c.data;
        if let Some(o) = data.as_object_mut() {
            o.remove("spent");
            o.remove("spent_by");
        }
        card::set_data(tx, id, &data.to_string())?;
    }
    Ok(())
}

/// A `matrix` card as stored: its state, the user's choice (`allow` or `deny`) and the hub's record.
#[derive(Debug, Clone, PartialEq)]
pub struct MatrixCard {
    pub state: String,
    pub choice: Option<String>,
    pub data: Value,
}

/// Card ID when it is a `matrix` card.
pub fn matrix_card_get(conn: &urdr::Connection, id: i64) -> Result<Option<MatrixCard>, CoordError> {
    let row = conn.query_row(
        "select state, choice, data from card where id = ?1 and kind = 'matrix'",
        [id],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        },
    );
    match row {
        Ok((state, choice, data)) => Ok(Some(MatrixCard {
            state,
            choice,
            data: data
                .and_then(|d| serde_json::from_str(&d).ok())
                .unwrap_or(Value::Null),
        })),
        Err(urdr::SqliteError::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Blank the title and data of the cards an excise reached: those written (or last updated) by an excised tx, those
/// about an excised entity (`card.entity`, an entity `n`) and those whose `data.task` is an excised task's id.  The
/// title becomes the marker, `data` (when there was any) MARK.  How many.
pub(crate) fn blank_cards(
    tx: &mut WTx<'_>,
    ex: &urdr::graph::excise::Excised,
    ids: &[String],
    mark: &str,
) -> Result<u64, CoordError> {
    Ok(card::blank(
        tx,
        &ex.marker,
        mark,
        &ex.txs,
        &ex.entities,
        ids,
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::{db7, tx_of};

    fn card(kind: &str) -> NewCard {
        NewCard {
            job: Some("j".into()),
            kind: Some(kind.into()),
            title: Some("t".into()),
            ..NewCard::default()
        }
    }

    fn kinds(c: &urdr::Connection) -> Vec<String> {
        let mut st = c.prepare("select kind from event order by id").unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    #[test]
    fn an_ask_card_is_a_question_and_settling_answers_it_once() {
        let mut c = db7();
        // the user answers an ask (`norn::lifecycle::card::USER_SETTLES`): the user's tx
        let mut tx = tx_as(&mut c, "user", urdr::graph::Class::User);
        let id = card_create(&mut tx, card("ask"), 1.0).unwrap();
        let reference: i64 = tx
            .sql()
            .query_row("select ref from card where id = ?1", [id], |r| r.get(0))
            .unwrap();
        assert_eq!(reference, 1);
        assert!(card_settle(&mut tx, id, "yes", 2.0).unwrap());
        assert!(!card_settle(&mut tx, id, "no", 3.0).unwrap());
        assert_eq!(kinds(tx.sql()), ["question", "answer"]);
    }

    /// [Wave 3 review] A declined change stays declined when only the once window changed, and a yes is never a
    /// decline; another change is another question.
    #[test]
    fn a_declined_question_ignores_the_once_window() {
        let mut c = db7();
        let mut tx = tx_of(&mut c);
        let ask = |change: &str, once: u64| MatrixAsk {
            title: "t".into(),
            data: json!({"action": "graph.change", "session": "ext:claude:1-abc",
                         "change": {"method": "plans/write", "record": "plan:x", "digest": change},
                         "once_window": once}),
            job: None,
        };
        let no = matrix_card(&mut tx, ask("a", 600), 1.0).unwrap();
        assert!(card_settle(&mut tx, no, "deny", 2.0).unwrap());
        let yes = matrix_card(&mut tx, ask("b", 600), 3.0).unwrap();
        assert!(card_settle(&mut tx, yes, "allow", 4.0).unwrap());
        assert_eq!(
            matrix_card_declined(&mut tx, &ask("a", 900), 10.0).unwrap(),
            Some(no)
        );
        assert_eq!(
            matrix_card_declined(&mut tx, &ask("b", 600), 10.0).unwrap(),
            None
        );
        assert_eq!(
            matrix_card_declined(&mut tx, &ask("c", 600), 10.0).unwrap(),
            None
        );
        // a no lasts its card's window (600 s from its settle at 2.0)
        assert_eq!(
            matrix_card_declined(&mut tx, &ask("a", 600), 603.0).unwrap(),
            None
        );
    }

    /// Pure (D): withdrawing takes an open card out of the open ones once, with its event; a settled card stays.
    #[test]
    fn a_withdrawn_card_leaves_the_open_ones_and_a_settled_one_stays() {
        let mut c = db7();
        let mut tx = tx_of(&mut c);
        let state = |tx: &mut WTx<'_>, id: i64| -> String {
            tx.sql()
                .query_row("select state from card where id = ?1", [id], |r| r.get(0))
                .unwrap()
        };
        let open = card_create(&mut tx, card("matrix"), 1.0).unwrap();
        assert!(card_withdraw(&mut tx, open, 2.0).unwrap());
        assert_eq!(state(&mut tx, open), "withdrawn");
        assert!(!card_withdraw(&mut tx, open, 3.0).unwrap(), "once");
        let settled = card_create(&mut tx, card("matrix"), 4.0).unwrap();
        assert!(card_settle(&mut tx, settled, "allow", 5.0).unwrap());
        assert!(!card_withdraw(&mut tx, settled, 6.0).unwrap());
        assert_eq!(state(&mut tx, settled), "settled");
        assert_eq!(kinds(tx.sql()), ["card", "card", "card", "card"]);
    }

    /// Pure (D): at a hub's start the open matrix cards of sessions' requests go (nobody waits any more); a matrix
    /// card with no session, an ask card and a settled card stay.
    #[test]
    fn a_hub_start_withdraws_the_session_matrix_cards_only() {
        let mut c = db7();
        let mut tx = tx_of(&mut c);
        let matrix = |tx: &mut WTx<'_>, data: Value| {
            card_create(
                tx,
                NewCard {
                    kind: Some("matrix".into()),
                    title: Some("t".into()),
                    data: Some(data),
                    ..NewCard::default()
                },
                1.0,
            )
            .unwrap()
        };
        let asked = matrix(&mut tx, json!({"action": "code.edit", "session": "s-1"}));
        let limit = matrix(&mut tx, json!({"action": "spend", "session": null}));
        let settled = matrix(&mut tx, json!({"action": "code.edit", "session": "s-2"}));
        assert!(card_settle(&mut tx, settled, "allow", 2.0).unwrap());
        let question = card_create(&mut tx, card("ask"), 3.0).unwrap();
        assert_eq!(withdraw_orphaned_matrix_cards(&mut tx, 4.0).unwrap(), 1);
        let state = |tx: &mut WTx<'_>, id: i64| -> String {
            tx.sql()
                .query_row("select state from card where id = ?1", [id], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(state(&mut tx, asked), "withdrawn");
        assert_eq!(state(&mut tx, limit), "open");
        assert_eq!(state(&mut tx, settled), "settled");
        assert_eq!(state(&mut tx, question), "open");
        assert_eq!(withdraw_orphaned_matrix_cards(&mut tx, 5.0).unwrap(), 0);
    }

    /// A transaction on C written by ACTOR in CLASS (the class comes from the connection, never from an argument).
    fn tx_as<'c>(c: &'c mut urdr::Connection, actor: &str, class: urdr::graph::Class) -> WTx<'c> {
        let mut guard = urdr::graph::guard::Guard::default();
        crate::grants::register(&mut guard);
        WTx::for_test(
            c,
            urdr::graph::TxMeta::new(actor, class, "test"),
            std::sync::Arc::new(guard),
        )
    }

    fn card_row(c: &urdr::Connection, id: i64) -> (String, Option<String>, String, Option<String>) {
        c.query_row(
            "select kind, task, state, choice from card where id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap()
    }

    /// [Task 19] An agent asks for an acceptance level through a card; only the user's tx settles it (an agent, an
    /// outside agent and the hub itself are refused; a change through `card_set`: the next test), and the card holds only
    /// the ids and the level, which must be one of the three. An agent asks only in its own name.
    #[test]
    fn an_accept_level_card_is_settled_only_by_the_user() {
        use urdr::graph::Class;
        let mut c = db7();
        let mut tx = tx_as(&mut c, "agent:s-1", Class::Agent);
        let id =
            accept_level_card(&mut tx, "task:t-1", "agent:s-1", "auto-when-green", 1.0).unwrap();
        // in another's name, or a level that is none of the three: refused, no card
        for (asked_by, level) in [
            ("agent:s-2", "full-auto"),
            ("user", "off"),
            ("agent:s-1", "always"),
        ] {
            let r = accept_level_card(&mut tx, "task:t-1", asked_by, level, 1.0);
            assert!(
                matches!(r, Err(CoordError::Refused(_))),
                "{asked_by} {level}: {r:?}"
            );
        }
        let r = accept_level_card(&mut tx, "", "agent:s-1", "off", 1.0);
        assert!(matches!(r, Err(CoordError::Refused(_))), "no task: {r:?}");
        let n: i64 = tx
            .sql()
            .query_row("select count(*) from card", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1, "one card");
        tx.commit_for_test().unwrap();
        assert_eq!(
            card_row(&c, id),
            (
                "accept-level".into(),
                Some("task:t-1".into()),
                "open".into(),
                None
            )
        );
        let data: String = c
            .query_row("select data from card where id = ?1", [id], |r| r.get(0))
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&data).unwrap(),
            json!({"asked_by": "agent:s-1", "level": "auto-when-green", "task": "task:t-1"})
        );
        for (actor, class) in [
            ("agent:s-1", Class::Agent),
            ("ext:claude:1-abc", Class::Ext),
            ("hub", Class::System),
        ] {
            let mut tx = tx_as(&mut c, actor, class);
            let r = card_settle(&mut tx, id, "allow", 2.0);
            assert!(matches!(r, Err(CoordError::Refused(_))), "{actor}: {r:?}");
            drop(tx);
            assert_eq!(card_row(&c, id).2, "open", "{actor}");
        }
        let mut tx = tx_as(&mut c, "user", Class::User);
        assert!(card_settle(&mut tx, id, "allow", 3.0).unwrap());
        tx.commit_for_test().unwrap();
        assert_eq!(card_row(&c, id).2, "settled");
        assert_eq!(card_row(&c, id).3.as_deref(), Some("allow"));
    }

    /// [Task 19] No tx but the user's changes an acceptance level card: not its data (the level) or its title; another
    /// kind of card stays as before. Its state moves only by settling (the test above).
    #[test]
    fn only_the_user_changes_an_accept_level_card() {
        use urdr::graph::Class;
        let mut c = db7();
        let mut tx = tx_as(&mut c, "agent:s-1", Class::Agent);
        let id = accept_level_card(&mut tx, "task:t-1", "agent:s-1", "off", 1.0).unwrap();
        let other = card_create(&mut tx, card("rate"), 1.0).unwrap();
        tx.commit_for_test().unwrap();
        let changes = || {
            [
                CardSet {
                    data: Some(
                        json!({"asked_by": "agent:s-1", "level": "full-auto", "task": "task:t-1"}),
                    ),
                    ..CardSet::default()
                },
                CardSet {
                    title: Some("t".into()),
                    ..CardSet::default()
                },
            ]
        };
        for (actor, class) in [
            ("agent:s-1", Class::Agent),
            ("ext:claude:1-abc", Class::Ext),
            ("hub", Class::System),
        ] {
            let mut tx = tx_as(&mut c, actor, class);
            for set in changes() {
                let r = card_set(&mut tx, id, set.clone(), 2.0);
                assert!(
                    matches!(r, Err(CoordError::Refused(_))),
                    "{actor} {set:?}: {r:?}"
                );
            }
            card_set(&mut tx, other, changes()[1].clone(), 2.0).unwrap();
            drop(tx);
            assert_eq!(card_row(&c, id).2, "open", "{actor}");
        }
        let mut tx = tx_as(&mut c, "user", Class::User);
        card_set(&mut tx, id, changes()[0].clone(), 3.0).unwrap();
        tx.commit_for_test().unwrap();
        let level: String = c
            .query_row(
                "select json_extract(data, '$.level') from card where id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(level, "full-auto");
    }

    /// [Task 19, review] An acceptance level card is made only through `accept_level_card`: `card_create` refuses the
    /// kind from any tx.
    #[test]
    fn card_create_refuses_an_accept_level_card() {
        use urdr::graph::Class;
        let mut c = db7();
        for class in [Class::System, Class::User, Class::Agent] {
            let mut tx = tx_as(&mut c, "agent:s-1", class);
            let r = card_create(&mut tx, card(ACCEPT_LEVEL), 1.0);
            assert!(matches!(r, Err(CoordError::Refused(_))), "{class:?}: {r:?}");
        }
    }

    /// [Task 19, review] One agent has at most `OPEN_ASKS` open asks; the same open question stays that card.
    #[test]
    fn an_agent_has_at_most_open_asks_accept_level_cards() {
        use urdr::graph::Class;
        let mut c = db7();
        let mut tx = tx_as(&mut c, "agent:s-1", Class::Agent);
        let ids: Vec<i64> = (0..OPEN_ASKS)
            .map(|n| {
                accept_level_card(&mut tx, &format!("task:t-{n}"), "agent:s-1", "off", 1.0).unwrap()
            })
            .collect();
        let r = accept_level_card(&mut tx, "task:t-more", "agent:s-1", "off", 1.0);
        assert!(
            matches!(r, Err(CoordError::Refused(_))),
            "past the cap: {r:?}"
        );
        assert_eq!(
            accept_level_card(&mut tx, "task:t-0", "agent:s-1", "off", 1.0).unwrap(),
            ids[0]
        );
        tx.commit_for_test().unwrap();
        // another agent has its own asks
        let mut tx = tx_as(&mut c, "agent:s-2", Class::Agent);
        accept_level_card(&mut tx, "task:t-0", "agent:s-2", "off", 1.0).unwrap();
    }

    /// [Task 19, review] Another agent or an outside agent cannot withdraw an ask; the asker and the hub can.
    #[test]
    fn an_accept_level_ask_is_withdrawn_only_by_its_asker_or_the_hub() {
        use urdr::graph::Class;
        let mut c = db7();
        let mut tx = tx_as(&mut c, "agent:s-1", Class::Agent);
        let ids: Vec<i64> = (0..2)
            .map(|n| {
                accept_level_card(&mut tx, &format!("task:t-{n}"), "agent:s-1", "off", 1.0).unwrap()
            })
            .collect();
        tx.commit_for_test().unwrap();
        let mut tx = tx_as(&mut c, "agent:s-2", Class::Agent);
        let r = card_withdraw(&mut tx, ids[0], 2.0);
        assert!(
            matches!(r, Err(CoordError::Refused(_))),
            "another agent: {r:?}"
        );
        drop(tx);
        let mut tx = tx_as(&mut c, "ext:claude:1-abc", Class::Ext);
        let r = card_withdraw(&mut tx, ids[0], 2.0);
        assert!(
            matches!(r, Err(CoordError::Refused(_))),
            "an outside agent: {r:?}"
        );
        drop(tx);
        assert_eq!(card_row(&c, ids[0]).2, "open");
        let mut tx = tx_as(&mut c, "agent:s-1", Class::Agent);
        assert!(card_withdraw(&mut tx, ids[0], 3.0).unwrap(), "the asker");
        // a slot is free again
        accept_level_card(&mut tx, "task:t-more", "agent:s-1", "off", 3.0).unwrap();
        tx.commit_for_test().unwrap();
        let mut tx = tx_as(&mut c, "hub", Class::System);
        assert!(card_withdraw(&mut tx, ids[1], 4.0).unwrap(), "the hub");
    }

    /// C13: `card_set` is no second writer of a card's state: it changes title and data, keeps `data.state`, and writes
    /// no event.
    #[test]
    fn card_set_never_moves_the_state() {
        let mut c = db7();
        let mut tx = tx_of(&mut c);
        let id = card_create(&mut tx, card("rate"), 1.0).unwrap();
        assert!(card_settle_pending(&mut tx, id, "yes", 2.0).unwrap());
        let set = CardSet {
            title: Some("u".into()),
            data: Some(json!({"x": 1, "state": {"follow_up": "done"}})),
        };
        card_set(&mut tx, id, set, 3.0).unwrap();
        assert_eq!(kinds(tx.sql()), ["card", "card"]);
        assert_eq!(
            card::read(tx.sql(), id).unwrap(),
            card::State::Settled {
                choice: "yes".into(),
                follow_up: card::FollowUp::Pending
            }
        );
    }

    /// A pending follow-up that fails waits on the user: settled again it is done; one with no follow-up pending
    /// takes none.
    #[test]
    fn a_failed_follow_up_is_settled_again() {
        let mut c = db7();
        let mut tx = tx_of(&mut c);
        let id = card_create(&mut tx, card("rate"), 1.0).unwrap();
        assert!(card_settle_pending(&mut tx, id, "yes", 2.0).unwrap());
        let why = crate::lifecycle::Reason::new("the editor is closed").unwrap();
        assert!(
            card_follow_up(&mut tx, id, card::FollowUpResult::Failed(why.clone()), 3.0).unwrap()
        );
        let st = card::read(tx.sql(), id).unwrap();
        assert!(card::waits_on_the_user(&st), "{st:?}");
        assert!(!card_follow_up(&mut tx, id, card::FollowUpResult::Done, 4.0).unwrap());
        assert!(card_settle(&mut tx, id, "yes", 5.0).unwrap());
        assert!(!card::waits_on_the_user(&card::read(tx.sql(), id).unwrap()));
        assert!(
            !card_settle(&mut tx, id, "no", 6.0).unwrap(),
            "once done, never twice"
        );
    }
}
