//! The validity of a record that can go stale (work tracking §5.12, §5.15): a `memory`, a `source`, a `finding` or an
//! `entity`. One state type, one writer ([`transition`]); nothing is deleted. A forgotten record keeps its body and its
//! history, and says why it is not valid.
//!
//! Store: the entity row, `status` the state's word and `data.state` its fields (`proposed_by`, `why`, `valid_from`,
//! `confirmed_at`, `by`, `at`, `reason`, `anchor`). The `why` and `reason` fields are typed objects with a `kind` word.
//!
//! A `Stale` record is one whose anchored code changed since it was confirmed: recall still answers with it, and says so.
//!
//! Restart story: every state is at rest. A restart reads the rows and changes nothing ([`on_start`]). A `Candidate`
//! waits only on the user or an agent, with no bound; the manager's notice shows it.

use serde_json::{Value, json};
use urdr::graph::Tx;
use urdr::graph::entity::{self, Changes, Ent, EntityNew};

use super::{Corrupt, Exit, Reason, Refused};
use crate::scope::Caller;

/// The kinds that have a validity.
pub const KINDS: &[&str] = &["memory", "source", "finding", "entity"];

/// Why a record is only proposed.
#[derive(Clone, Debug, PartialEq)]
pub enum CandidateWhy {
    /// The user corrected the agent and the session flagged it.
    UserCorrection,
    /// A task needed this many fix rounds.
    FixRounds(u32),
    /// The weekly check joined these records.
    Derived { sources: Vec<String> },
    /// An adopted file that the hub could not trust yet.
    Adopted,
}

/// Why a record is not valid.
#[derive(Clone, Debug, PartialEq)]
pub enum InvalidWhy {
    Forgotten(Reason),
    /// The anchor (a path, a symbol, a flag, a crate) is gone.
    AnchorGone(String),
    /// A source it rests on was superseded.
    SourceSuperseded(String),
    /// A finding contradicts it.
    Contradicted(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Candidate {
        proposed_by: String,
        why: CandidateWhy,
    },
    Active {
        valid_from: f64,
        confirmed_at: Option<f64>,
    },
    /// Active, but ANCHOR changed at AT: it waits for a confirm or a forget.
    Stale {
        valid_from: f64,
        confirmed_at: Option<f64>,
        at: f64,
        anchor: String,
    },
    Superseded {
        by: String,
        at: f64,
    },
    Invalid {
        at: f64,
        reason: InvalidWhy,
    },
}

impl State {
    pub fn word(&self) -> &'static str {
        match self {
            State::Candidate { .. } => "candidate",
            State::Active { .. } => "active",
            State::Stale { .. } => "stale",
            State::Superseded { .. } => "superseded",
            State::Invalid { .. } => "invalid",
        }
    }

    /// Whether recall may answer with a record in this state.
    pub fn is_active(&self) -> bool {
        matches!(self, State::Active { .. } | State::Stale { .. })
    }

    /// Whether a list of the records with the status WORD holds this one: `active` is what recall may answer with.
    pub fn is(&self, word: &str) -> bool {
        self.word() == word || (word == "active" && self.is_active())
    }

    fn fields(&self) -> Value {
        match self {
            State::Candidate { proposed_by, why } => {
                json!({ "proposed_by": proposed_by, "why": why.to_json() })
            }
            State::Active {
                valid_from,
                confirmed_at,
            } => json!({ "valid_from": valid_from, "confirmed_at": confirmed_at }),
            State::Stale {
                valid_from,
                confirmed_at,
                at,
                anchor,
            } => json!({
                "valid_from": valid_from, "confirmed_at": confirmed_at, "at": at, "anchor": anchor,
            }),
            State::Superseded { by, at } => json!({ "by": by, "at": at }),
            State::Invalid { at, reason } => json!({ "at": at, "reason": reason.to_json() }),
        }
    }
}

impl CandidateWhy {
    fn to_json(&self) -> Value {
        match self {
            CandidateWhy::UserCorrection => json!({"kind": "user_correction"}),
            CandidateWhy::FixRounds(n) => json!({"kind": "fix_rounds", "n": n}),
            CandidateWhy::Derived { sources } => json!({"kind": "derived", "sources": sources}),
            CandidateWhy::Adopted => json!({"kind": "adopted"}),
        }
    }

    fn of(v: &Value) -> Option<CandidateWhy> {
        Some(match v["kind"].as_str()? {
            "user_correction" => CandidateWhy::UserCorrection,
            "fix_rounds" => CandidateWhy::FixRounds(u32::try_from(v["n"].as_u64()?).ok()?),
            "derived" => CandidateWhy::Derived {
                sources: v["sources"]
                    .as_array()?
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect(),
            },
            "adopted" => CandidateWhy::Adopted,
            _ => return None,
        })
    }
}

impl InvalidWhy {
    pub fn word(&self) -> &'static str {
        match self {
            InvalidWhy::Forgotten(_) => "forgotten",
            InvalidWhy::AnchorGone(_) => "anchor_gone",
            InvalidWhy::SourceSuperseded(_) => "source_superseded",
            InvalidWhy::Contradicted(_) => "contradicted",
        }
    }

    fn to_json(&self) -> Value {
        match self {
            InvalidWhy::Forgotten(r) => json!({"kind": "forgotten", "text": r.as_str()}),
            InvalidWhy::AnchorGone(a) => json!({"kind": "anchor_gone", "what": a}),
            InvalidWhy::SourceSuperseded(s) => json!({"kind": "source_superseded", "by": s}),
            InvalidWhy::Contradicted(s) => json!({"kind": "contradicted", "by": s}),
        }
    }

    fn of(v: &Value) -> Option<InvalidWhy> {
        let s = |k: &str| v[k].as_str().map(str::to_owned);
        Some(match v["kind"].as_str()? {
            "forgotten" => InvalidWhy::Forgotten(Reason::new(v["text"].as_str()?).ok()?),
            "anchor_gone" => InvalidWhy::AnchorGone(s("what")?),
            "source_superseded" => InvalidWhy::SourceSuperseded(s("by")?),
            "contradicted" => InvalidWhy::Contradicted(s("by")?),
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The proposal again (a second correction): a candidate stays one, with the new reason.
    Propose(CandidateWhy),
    /// An agent or the user confirms: a candidate becomes active, an active one gets `confirmed_at`.
    Confirm,
    /// A candidate is dropped, with a reason.
    Drop(Reason),
    /// A newer record replaces this one.
    Supersede(String),
    /// Forgotten, with a reason; works from every state.
    Forget(Reason),
    /// The weekly check found it invalid.
    Flag(InvalidWhy),
    /// The code at this anchor changed: an active record becomes stale. The first change is the one a stale one keeps.
    AnchorChanged(String),
}

impl Event {
    pub fn word(&self) -> &'static str {
        match self {
            Event::Propose(_) => "propose",
            Event::Confirm => "confirm",
            Event::Drop(_) => "drop",
            Event::Supersede(_) => "supersede",
            Event::Forget(_) => "forget",
            Event::Flag(_) => "flag",
            Event::AnchorChanged(_) => "anchor_changed",
        }
    }
}

pub const EXITS: &[Exit] = &[
    Exit {
        from: "candidate",
        event: "propose",
        to: &["candidate"],
    },
    Exit {
        from: "candidate",
        event: "confirm",
        to: &["active"],
    },
    Exit {
        from: "candidate",
        event: "drop",
        to: &["invalid"],
    },
    Exit {
        from: "candidate",
        event: "supersede",
        to: &["superseded"],
    },
    Exit {
        from: "candidate",
        event: "forget",
        to: &["invalid"],
    },
    Exit {
        from: "candidate",
        event: "flag",
        to: &["invalid"],
    },
    Exit {
        from: "active",
        event: "confirm",
        to: &["active"],
    },
    Exit {
        from: "active",
        event: "supersede",
        to: &["superseded"],
    },
    Exit {
        from: "active",
        event: "forget",
        to: &["invalid"],
    },
    Exit {
        from: "active",
        event: "flag",
        to: &["invalid"],
    },
    // a change of the anchor moves an active record only; on any other it changes nothing
    Exit {
        from: "candidate",
        event: "anchor_changed",
        to: &["candidate"],
    },
    Exit {
        from: "active",
        event: "anchor_changed",
        to: &["stale"],
    },
    Exit {
        from: "stale",
        event: "anchor_changed",
        to: &["stale"],
    },
    Exit {
        from: "superseded",
        event: "anchor_changed",
        to: &["superseded"],
    },
    Exit {
        from: "invalid",
        event: "anchor_changed",
        to: &["invalid"],
    },
    Exit {
        from: "stale",
        event: "confirm",
        to: &["active"],
    },
    Exit {
        from: "stale",
        event: "supersede",
        to: &["superseded"],
    },
    Exit {
        from: "stale",
        event: "forget",
        to: &["invalid"],
    },
    Exit {
        from: "stale",
        event: "flag",
        to: &["invalid"],
    },
    // a replaced record can still be forgotten; the flag changes nothing there
    Exit {
        from: "superseded",
        event: "forget",
        to: &["invalid"],
    },
    Exit {
        from: "superseded",
        event: "flag",
        to: &["superseded"],
    },
    // a forgotten record stays forgotten with its first reason; a later flag adds nothing
    Exit {
        from: "invalid",
        event: "forget",
        to: &["invalid"],
    },
    Exit {
        from: "invalid",
        event: "flag",
        to: &["invalid"],
    },
];

const KEYS: &[&str] = &[
    "proposed_by",
    "why",
    "valid_from",
    "confirmed_at",
    "by",
    "at",
    "reason",
    "anchor",
];

/// The row's `status` and `data` as a state; [`Corrupt`] when they are not one.
pub fn of(kind: &'static str, id: &str, status: &str, data: &Value) -> Result<State, Corrupt> {
    let corrupt = |why: String| Corrupt {
        kind,
        id: id.to_owned(),
        word: status.to_owned(),
        why,
    };
    let st = &data["state"];
    let f = |k: &str| st[k].as_f64().ok_or_else(|| corrupt(format!("no `{k}`")));
    let s = |k: &str| {
        st[k]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| corrupt(format!("no `{k}`")))
    };
    Ok(match status {
        "candidate" => State::Candidate {
            proposed_by: s("proposed_by")?,
            why: CandidateWhy::of(&st["why"]).ok_or_else(|| corrupt("no typed `why`".into()))?,
        },
        "active" => State::Active {
            valid_from: f("valid_from")?,
            confirmed_at: st["confirmed_at"].as_f64(),
        },
        "stale" => State::Stale {
            valid_from: f("valid_from")?,
            confirmed_at: st["confirmed_at"].as_f64(),
            at: f("at")?,
            anchor: s("anchor")?,
        },
        "superseded" => State::Superseded {
            by: s("by")?,
            at: f("at")?,
        },
        "invalid" => State::Invalid {
            at: f("at")?,
            reason: InvalidWhy::of(&st["reason"])
                .ok_or_else(|| corrupt("no typed `reason`".into()))?,
        },
        other => return Err(corrupt(format!("{other:?} is not a validity state"))),
    })
}

fn kind_of(e: &Ent) -> Result<&'static str, Refused> {
    KINDS
        .iter()
        .find(|k| **k == e.kind)
        .copied()
        .ok_or_else(|| Refused::BadTarget {
            what: "memory, source, finding or entity",
            id: e.id.clone(),
        })
}

/// The state of the live record ID, read from its row.
pub fn read(conn: &urdr::Connection, id: &str) -> Result<State, Refused> {
    let e = entity::by_id(conn, id)?
        .filter(|e| e.retired_tx.is_none())
        .ok_or_else(|| Refused::Missing {
            kind: "record",
            id: id.to_owned(),
        })?;
    of_row(&e)
}

/// The state of the row E.
pub fn of_row(e: &Ent) -> Result<State, Refused> {
    let kind = kind_of(e)?;
    of(kind, &e.id, e.status.as_deref().unwrap_or(""), &e.data).map_err(Refused::Corrupt)
}

/// A new record NEW born in STATE: the only way a record of these kinds is made, so its state is always typed.
/// `new.status` and `new.data.state` are set here.
pub fn create(tx: &mut Tx<'_>, mut new: EntityNew, state: State) -> Result<Ent, Refused> {
    if !KINDS.contains(&new.kind.as_str()) {
        return Err(Refused::BadTarget {
            what: "memory, source, finding or entity",
            id: new.id,
        });
    }
    new.status = Some(state.word().into());
    if let Value::Object(m) = &mut new.data {
        m.insert("state".into(), super::state_patch(KEYS, state.fields()));
    }
    Ok(entity::create(tx, new)?)
}

/// Record ID after EVENT by CALLER at NOW, in TX: the one writer of its state. A rule (a memory of authority `rule`)
/// is forgotten or replaced by the user or the hub only.
pub fn transition(
    tx: &mut Tx<'_>,
    id: &str,
    event: Event,
    caller: &Caller,
    now: f64,
) -> Result<State, Refused> {
    let e = entity::by_id(tx.sql(), id)?
        .filter(|e| e.retired_tx.is_none())
        .ok_or_else(|| Refused::Missing {
            kind: "record",
            id: id.to_owned(),
        })?;
    let from = of_row(&e)?;
    if matches!(
        event,
        Event::Forget(_) | Event::Supersede(_) | Event::Drop(_)
    ) && e.data["authority"].as_str() == Some("rule")
        && !super::user_or_hub(caller)
    {
        return Err(Refused::UserOnly {
            event: event.word(),
        });
    }
    // a candidate waits for the user: an agent does not confirm what it proposed
    if matches!((&from, &event), (State::Candidate { .. }, Event::Confirm))
        && !super::user_or_hub(caller)
    {
        return Err(Refused::UserOnly { event: "confirm" });
    }
    super::exit(EXITS, kind_of(&e)?, from.word(), event.word())?;
    let to = match (&from, event) {
        (State::Candidate { proposed_by, .. }, Event::Propose(why)) => State::Candidate {
            proposed_by: proposed_by.clone(),
            why,
        },
        (State::Candidate { .. }, Event::Confirm) => State::Active {
            valid_from: now,
            confirmed_at: Some(now),
        },
        (State::Active { valid_from, .. }, Event::Confirm) => State::Active {
            valid_from: *valid_from,
            confirmed_at: Some(now),
        },
        (
            State::Stale {
                valid_from,
                confirmed_at: _,
                ..
            },
            Event::Confirm,
        ) => State::Active {
            valid_from: *valid_from,
            confirmed_at: Some(now),
        },
        (
            State::Active {
                valid_from,
                confirmed_at,
            },
            Event::AnchorChanged(anchor),
        ) => State::Stale {
            valid_from: *valid_from,
            confirmed_at: *confirmed_at,
            at: now,
            anchor,
        },
        (_, Event::AnchorChanged(_)) => return Ok(from),
        (State::Candidate { .. }, Event::Drop(r)) => State::Invalid {
            at: now,
            reason: InvalidWhy::Forgotten(r),
        },
        (
            State::Candidate { .. } | State::Active { .. } | State::Stale { .. },
            Event::Supersede(by),
        ) => State::Superseded { by, at: now },
        // forgotten stays as it was: the first reason is the one that counts
        (State::Invalid { .. }, Event::Forget(_) | Event::Flag(_)) => return Ok(from),
        (State::Superseded { .. }, Event::Flag(_)) => return Ok(from),
        (_, Event::Forget(r)) => State::Invalid {
            at: now,
            reason: InvalidWhy::Forgotten(r),
        },
        (_, Event::Flag(why)) => State::Invalid {
            at: now,
            reason: why,
        },
        (_, other) => {
            return Err(Refused::NoExit {
                kind: kind_of(&e)?,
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
            data_patch: Some(json!({ "state": super::state_patch(KEYS, to.fields()) })),
            ..Changes::default()
        },
    )?;
    Ok(to)
}

/// At the hub's start (read only): nothing is timed, so nothing moves. A row whose state cannot be read is logged by
/// name. The count of rows that moved is always 0, and running it twice equals once.
pub fn on_start(tx: &mut Tx<'_>, _now: f64) -> Result<usize, Refused> {
    let rows: Vec<String> = {
        let mut st = tx.sql().prepare(
            "select id from entity where retired_tx is null \
             and kind in ('memory', 'source', 'finding', 'entity') order by n",
        )?;
        st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?
    };
    for id in rows {
        if let Err(Refused::Corrupt(c)) = read(tx.sql(), &id) {
            tracing::warn!("{}", Refused::Corrupt(c));
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests;
