//! A review finding's state (work tracking §5.13, "The loop as records"): one state type, one writer ([`transition`]).
//! A finding is a record of kind `review_finding`: its severity, `file:line`, the verdict `confirmed | plausible |
//! rejected` with its evidence, and where it stands. It starts `open` and ends `fixed` (with the round and the green
//! run that fixed it), `ruled` (the controller's ruling decided it) or `rejected` (the reviewer's verdict did not hold).
//!
//! Store: the entity row, `status` the state's word and `data.state` its fields (`round`, `run`, `ruling`); `data` also
//! holds `task`, `severity`, `at`, `verdict`, `evidence` and `text`. A finding is linked `finding_of` to its task.
//!
//! Restart story: every state is at rest. The three ends are final; an open finding waits on the implementer's next
//! fix round or on the controller, with no bound. A restart reads the rows and changes nothing ([`on_start`]).

use serde_json::{Value, json};
use urdr::graph::Tx;
use urdr::graph::entity::{self, Changes, Ent, EntityNew, Home, Origin};

use super::{Corrupt, Exit, Refused};
use crate::scope::Caller;

pub const KIND: &str = "review_finding";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Critical,
    Important,
    Minor,
}

impl Severity {
    pub fn word(self) -> &'static str {
        match self {
            Severity::Critical => "critical",
            Severity::Important => "important",
            Severity::Minor => "minor",
        }
    }

    pub fn parse(word: &str) -> Option<Severity> {
        [Severity::Critical, Severity::Important, Severity::Minor]
            .into_iter()
            .find(|s| s.word() == word)
    }
}

/// What the reviewer's evidence made of the finding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Confirmed,
    Plausible,
    Rejected,
}

impl Verdict {
    pub fn word(self) -> &'static str {
        match self {
            Verdict::Confirmed => "confirmed",
            Verdict::Plausible => "plausible",
            Verdict::Rejected => "rejected",
        }
    }

    pub fn parse(word: &str) -> Option<Verdict> {
        [Verdict::Confirmed, Verdict::Plausible, Verdict::Rejected]
            .into_iter()
            .find(|v| v.word() == word)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Open,
    Fixed { round: u8, run: String },
    Ruled { ruling: String },
    Rejected,
}

impl State {
    pub fn word(&self) -> &'static str {
        match self {
            State::Open => "open",
            State::Fixed { .. } => "fixed",
            State::Ruled { .. } => "ruled",
            State::Rejected => "rejected",
        }
    }

    pub fn is_open(&self) -> bool {
        matches!(self, State::Open)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A fix round's commits fixed it, shown by a green run.
    Fix { round: u8, run: String },
    /// The controller's ruling decided it (the ruling's id).
    Rule(String),
    /// The reviewer's verdict did not hold.
    Reject,
}

impl Event {
    pub fn word(&self) -> &'static str {
        match self {
            Event::Fix { .. } => "fix",
            Event::Rule(_) => "rule",
            Event::Reject => "reject",
        }
    }
}

pub const EXITS: &[Exit] = &[];

/// A new finding of TASK.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct New {
    pub task: String,
    pub severity: Severity,
    /// `file:line`.
    pub at: String,
    pub verdict: Verdict,
    pub evidence: String,
    pub text: String,
}

const KEYS: &[&str] = &["round", "run", "ruling"];

fn fields(s: &State) -> Value {
    match s {
        State::Open | State::Rejected => json!({}),
        State::Fixed { round, run } => json!({"round": round, "run": run}),
        State::Ruled { ruling } => json!({"ruling": ruling}),
    }
}

/// The row's `status` and `data` as a state; [`Corrupt`] when they are not one.
pub fn of(id: &str, status: &str, data: &Value) -> Result<State, Corrupt> {
    let corrupt = |why: &str| Corrupt {
        kind: KIND,
        id: id.to_owned(),
        word: status.to_owned(),
        why: why.to_owned(),
    };
    let st = &data["state"];
    Ok(match status {
        "open" => State::Open,
        "fixed" => State::Fixed {
            round: st["round"]
                .as_u64()
                .and_then(|r| u8::try_from(r).ok())
                .ok_or_else(|| corrupt("no `round`"))?,
            run: st["run"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| corrupt("no `run`"))?,
        },
        "ruled" => State::Ruled {
            ruling: st["ruling"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| corrupt("no `ruling`"))?,
        },
        "rejected" => State::Rejected,
        other => return Err(corrupt(&format!("{other:?} is not a finding state"))),
    })
}

fn live(conn: &urdr::Connection, id: &str) -> Result<Ent, Refused> {
    entity::by_id(conn, id)?
        .filter(|e| e.kind == KIND && e.retired_tx.is_none())
        .ok_or_else(|| Refused::Missing {
            kind: KIND,
            id: id.to_owned(),
        })
}

/// The state of the finding ID, read from its row.
pub fn read(conn: &urdr::Connection, id: &str) -> Result<State, Refused> {
    let e = live(conn, id)?;
    of(&e.id, e.status.as_deref().unwrap_or(""), &e.data).map_err(Refused::Corrupt)
}

/// The open findings of TASK, oldest first.
pub fn open_for(conn: &urdr::Connection, task: &str) -> Result<Vec<String>, Refused> {
    let mut st = conn.prepare(
        "select id from entity where kind = 'review_finding' and retired_tx is null and status = 'open' \
         and json_extract(data, '$.task') = ?1 order by n",
    )?;
    Ok(st
        .query_map([task], |r| r.get(0))?
        .collect::<Result<_, _>>()?)
}

/// The open findings of TASK that start a fix round: its critical and important ones, oldest first. A minor finding
/// stays open as a note (the user, 2026-12-07: "Minors stay notes") for the final review or the user.
pub fn blocking_for(conn: &urdr::Connection, task: &str) -> Result<Vec<String>, Refused> {
    let mut st = conn.prepare(
        "select id from entity where kind = 'review_finding' and retired_tx is null and status = 'open' \
         and json_extract(data, '$.task') = ?1 and json_extract(data, '$.severity') != 'minor' order by n",
    )?;
    Ok(st
        .query_map([task], |r| r.get(0))?
        .collect::<Result<_, _>>()?)
}

/// The open findings of TASK as an implementer's brief lists them, oldest first: id, severity, place, verdict,
/// evidence and text.
pub fn open_rows(conn: &urdr::Connection, task: &str) -> Result<Vec<Value>, Refused> {
    let mut st = conn.prepare(
        "select id, data, body from entity where kind = 'review_finding' and retired_tx is null \
         and status = 'open' and json_extract(data, '$.task') = ?1 order by n",
    )?;
    let rows: Vec<(String, String, Option<String>)> = st
        .query_map([task], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    Ok(rows
        .into_iter()
        .map(|(id, data, body)| {
            let d: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
            json!({
                "id": id, "severity": d["severity"], "at": d["at"], "verdict": d["verdict"],
                "evidence": d["evidence"], "text": body,
            })
        })
        .collect())
}

/// A finding made open, of TASK: its id. The same finding (task, place and text) twice is one record.
pub fn add(tx: &mut Tx<'_>, new: New, _caller: &Caller) -> Result<String, Refused> {
    use sha1::{Digest, Sha1};
    let sum = Sha1::digest(format!("{}\0{}\0{}", new.task, new.at, new.text));
    let hex: String = sum.iter().take(6).map(|b| format!("{b:02x}")).collect();
    let id = format!("review_finding:{hex}");
    let task = entity::by_id(tx.sql(), &new.task)?
        .filter(|e| e.kind == "task" && e.retired_tx.is_none())
        .ok_or_else(|| Refused::Missing {
            kind: "task",
            id: new.task.clone(),
        })?;
    if entity::by_id(tx.sql(), &id)?.is_some() {
        return Ok(id);
    }
    let f = entity::create(
        tx,
        EntityNew {
            id: id.clone(),
            kind: KIND.into(),
            home: Home::like(&task),
            title: Some(runstav::text::one_line(&new.text, 200, false)),
            status: Some(State::Open.word().into()),
            body: Some(new.text.clone()),
            priority: None,
            assignee: None,
            data: json!({
                "task": new.task, "severity": new.severity.word(), "at": new.at,
                "verdict": new.verdict.word(), "evidence": new.evidence,
                "state": super::state_patch(KEYS, fields(&State::Open)),
            }),
            origin: Origin::Recorded,
            source: None,
        },
    )?;
    crate::recorded::link(tx, f.n, "finding_of", task.n, Origin::Recorded, None)?;
    Ok(id)
}

/// Finding ID after EVENT by CALLER at NOW, in TX: the one writer of its state.
pub fn transition(
    tx: &mut Tx<'_>,
    id: &str,
    event: Event,
    caller: &Caller,
    _now: f64,
) -> Result<State, Refused> {
    let e = live(tx.sql(), id)?;
    let cur = of(&e.id, e.status.as_deref().unwrap_or(""), &e.data).map_err(Refused::Corrupt)?;
    if !cur.is_open() {
        return Err(Refused::NoExit {
            kind: KIND,
            from: cur.word(),
            event: event.word(),
        });
    }
    let to = match event {
        Event::Fix { round, run } => {
            if caller.class != urdr::graph::Class::System {
                return Err(Refused::NotOwner {
                    owner: "the hub (a fix is shown by its own green run)".into(),
                });
            }
            State::Fixed { round, run }
        }
        Event::Rule(ruling) => State::Ruled { ruling },
        Event::Reject => State::Rejected,
    };
    entity::update(
        tx,
        e.n,
        None,
        Changes {
            status: Some(Some(to.word().to_owned())),
            data_patch: Some(json!({"state": super::state_patch(KEYS, fields(&to))})),
            ..Changes::default()
        },
    )?;
    Ok(to)
}

/// At the hub's start (read only): nothing is timed, so nothing moves.
pub fn on_start(_tx: &mut Tx<'_>, _now: f64) -> Result<usize, Refused> {
    Ok(0)
}

#[cfg(test)]
mod tests;
