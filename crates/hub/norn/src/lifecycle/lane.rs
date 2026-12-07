//! A lane's lifecycle: an agent's line of work in a worktree. Only its owner moves it (the hub's ref watcher too, for
//! `WorktreeGone` and `Merged`); the refresh skips closed lanes.

//!
//! Store: the `lane` entity, `status` the state's word and `data.state` its fields (`task`, `on`, `why`).

use serde_json::{Value, json};
use urdr::graph::Tx;
use urdr::graph::entity::{self, Changes};

use super::{Corrupt, Exit, Reason, Refused};
use crate::scope::Caller;

/// The `lane` entity ID, in the state word STATUS, made in TX: the one place a lane is created (its states move by
/// [`transition`]).
pub(crate) fn create(
    tx: &mut Tx<'_>,
    id: String,
    project: Option<i64>,
    title: String,
    status: &str,
    data: Value,
) -> Result<entity::Ent, urdr::graph::WriteError> {
    entity::create(
        tx,
        entity::EntityNew {
            id,
            kind: "lane".into(),
            project,
            title: Some(title),
            status: Some(status.into()),
            body: None,
            priority: None,
            assignee: None,
            data,
            origin: entity::Origin::Recorded,
            source: None,
        },
    )
}

/// Why a lane closed.
#[derive(Clone, Debug, PartialEq)]
pub enum CloseWhy {
    Merged,
    Abandoned(Reason),
    WorktreeGone,
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// Working (on TASK, when it names one).
    Working {
        task: Option<String>,
    },
    Waiting {
        on: Reason,
    },
    Paused {
        why: Reason,
    },
    Idle,
    Closed {
        why: CloseWhy,
    },
}

impl State {
    pub fn word(&self) -> &'static str {
        match self {
            State::Working { .. } => "working",
            State::Waiting { .. } => "waiting",
            State::Paused { .. } => "paused",
            State::Idle => "idle",
            State::Closed { .. } => "closed",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Work { task: Option<String> },
    Wait { on: Reason },
    Pause { why: Reason },
    Resume,
    Idle,
    Close { why: CloseWhy },
}

impl Event {
    pub fn word(&self) -> &'static str {
        match self {
            Event::Work { .. } => "work",
            Event::Wait { .. } => "wait",
            Event::Pause { .. } => "pause",
            Event::Resume => "resume",
            Event::Idle => "idle",
            Event::Close { .. } => "close",
        }
    }
}

const OPEN_MOVES: &[&str] = &["working", "waiting", "paused", "idle"];

pub const EXITS: &[Exit] = &[
    Exit {
        from: "idle",
        event: "work",
        to: &["working"],
    },
    Exit {
        from: "idle",
        event: "wait",
        to: &["waiting"],
    },
    Exit {
        from: "idle",
        event: "pause",
        to: &["paused"],
    },
    Exit {
        from: "idle",
        event: "close",
        to: &["closed"],
    },
    Exit {
        from: "working",
        event: "work",
        to: &["working"],
    },
    Exit {
        from: "working",
        event: "wait",
        to: &["waiting"],
    },
    Exit {
        from: "working",
        event: "pause",
        to: &["paused"],
    },
    Exit {
        from: "working",
        event: "idle",
        to: &["idle"],
    },
    Exit {
        from: "working",
        event: "close",
        to: &["closed"],
    },
    Exit {
        from: "waiting",
        event: "work",
        to: &["working"],
    },
    Exit {
        from: "waiting",
        event: "resume",
        to: OPEN_MOVES,
    },
    Exit {
        from: "waiting",
        event: "idle",
        to: &["idle"],
    },
    Exit {
        from: "waiting",
        event: "pause",
        to: &["paused"],
    },
    Exit {
        from: "waiting",
        event: "close",
        to: &["closed"],
    },
    Exit {
        from: "paused",
        event: "resume",
        to: OPEN_MOVES,
    },
    Exit {
        from: "paused",
        event: "work",
        to: &["working"],
    },
    Exit {
        from: "paused",
        event: "close",
        to: &["closed"],
    },
];

/// The keys of a lane's `data.state`.
const KEYS: &[&str] = &["task", "on", "why"];

impl CloseWhy {
    fn to_json(&self) -> Value {
        match self {
            CloseWhy::Merged => json!(["merged"]),
            CloseWhy::Abandoned(r) => json!(["abandoned", r.as_str()]),
            CloseWhy::WorktreeGone => json!(["worktree-gone"]),
        }
    }

    fn of_json(v: &Value) -> Option<CloseWhy> {
        let a = v.as_array()?;
        Some(match a.first()?.as_str()? {
            "merged" => CloseWhy::Merged,
            "abandoned" => CloseWhy::Abandoned(Reason::new(a.get(1)?.as_str()?).ok()?),
            "worktree-gone" => CloseWhy::WorktreeGone,
            _ => return None,
        })
    }

    /// The reason as a view shows it.
    pub fn text(&self) -> String {
        match self {
            CloseWhy::Merged => "merged".into(),
            CloseWhy::Abandoned(r) => r.as_str().to_owned(),
            CloseWhy::WorktreeGone => "its worktree is gone".into(),
        }
    }
}

impl State {
    /// The task it works on, while working.
    pub fn task(&self) -> Option<&str> {
        match self {
            State::Working { task } => task.as_deref(),
            _ => None,
        }
    }

    fn fields(&self) -> Value {
        match self {
            State::Working { task } => json!({ "task": task }),
            State::Waiting { on } => json!({ "on": on.as_str() }),
            State::Paused { why } => json!({ "why": why.as_str() }),
            State::Idle => json!({}),
            State::Closed { why } => json!({ "why": why.to_json() }),
        }
    }
}

/// The row's `status` and `data` as a state; [`Corrupt`] when they are not one.
pub fn of(id: &str, status: &str, data: &Value) -> Result<State, Corrupt> {
    let corrupt = |why: &str| Corrupt {
        kind: "lane",
        id: id.to_owned(),
        word: status.to_owned(),
        why: why.to_owned(),
    };
    let st = &data["state"];
    let reason = |k: &str| {
        st[k]
            .as_str()
            .and_then(|t| Reason::new(t).ok())
            .ok_or_else(|| corrupt(&format!("no `{k}`")))
    };
    Ok(match status {
        "working" => State::Working {
            task: st["task"].as_str().map(str::to_owned),
        },
        "waiting" => State::Waiting { on: reason("on")? },
        "paused" => State::Paused {
            why: reason("why")?,
        },
        "idle" => State::Idle,
        "closed" => State::Closed {
            why: CloseWhy::of_json(&st["why"]).ok_or_else(|| corrupt("no `why`"))?,
        },
        _ => return Err(corrupt("not a lane's state")),
    })
}

/// Lane ID's state, read from its row.
pub fn read(conn: &urdr::Connection, id: &str) -> Result<State, Refused> {
    let (status, data) = super::row(conn, "lane", id)?;
    of(id, &status, &data).map_err(Refused::Corrupt)
}

/// Whether CALLER may move a lane of AGENT: its agent, the user, or the hub; a lane with no agent is the user's.
pub(crate) fn owner(agent: Option<&str>, caller: &Caller) -> Result<(), Refused> {
    if super::user_or_hub(caller) || agent == Some(caller.actor.as_str()) {
        return Ok(());
    }
    Err(Refused::NotOwner {
        owner: agent.unwrap_or("user").to_owned(),
    })
}

/// The state a lane starts in (a new lane's first event, from no state).
pub(crate) fn first(event: Event) -> Result<State, Refused> {
    Ok(match event {
        Event::Work { task } => State::Working { task },
        Event::Wait { on } => State::Waiting { on },
        Event::Pause { why } => State::Paused { why },
        Event::Idle | Event::Resume => State::Idle,
        Event::Close { .. } => {
            return Err(Refused::NoExit {
                kind: "lane",
                from: "new",
                event: "close",
            });
        }
    })
}

/// The `data` patch that stores STATE.
pub(crate) fn patch(state: &State) -> Value {
    json!({ "state": super::state_patch(KEYS, state.fields()) })
}

/// Lane ID after EVENT by CALLER (its owner, the user, or the hub), in TX: the one writer of a lane's state.
pub fn transition(
    tx: &mut Tx<'_>,
    id: &str,
    event: Event,
    caller: &Caller,
) -> Result<State, Refused> {
    let e = super::live(tx.sql(), "lane", id)?;
    owner(e.data["agent"].as_str(), caller)?;
    let from = of(id, e.status.as_deref().unwrap_or(""), &e.data).map_err(Refused::Corrupt)?;
    super::exit(EXITS, "lane", from.word(), event.word())?;
    let to = match event {
        Event::Resume => State::Working { task: None },
        Event::Close { why } => State::Closed { why },
        other => first(other)?,
    };
    if to == from {
        return Ok(to);
    }
    entity::update(
        tx,
        e.n,
        None,
        Changes {
            status: Some(Some(to.word().into())),
            data_patch: Some(patch(&to)),
            ..Changes::default()
        },
    )?;
    Ok(to)
}
