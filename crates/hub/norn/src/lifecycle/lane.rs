//! A lane's lifecycle: an agent's line of work in a worktree. Only its owner moves it (the hub's ref watcher too, for
//! `WorktreeGone` and `Merged`); the refresh skips closed lanes.

use serde_json::Value;
use urdr::graph::Tx;

use super::{Corrupt, Exit, Reason, Refused};
use crate::scope::Caller;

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

pub fn of(id: &str, status: &str, data: &Value) -> Result<State, Corrupt> {
    let _unbuilt = data;
    Err(Corrupt {
        kind: "lane",
        id: id.to_owned(),
        word: status.to_owned(),
        why: "not built".into(),
    })
}

/// Lane ID's state, read from its row.
pub fn read(conn: &urdr::Connection, id: &str) -> Result<State, Refused> {
    let (status, data) = super::row(conn, "lane", id)?;
    of(id, &status, &data).map_err(Refused::Corrupt)
}

/// Lane ID after EVENT by CALLER (its owner, or the hub), in TX: the one writer of a lane's state.
pub fn transition(
    tx: &mut Tx<'_>,
    id: &str,
    event: Event,
    caller: &Caller,
) -> Result<State, Refused> {
    let _unbuilt = (tx, id, caller);
    Err(Refused::NoExit {
        kind: "lane",
        from: "unbuilt",
        event: event.word(),
    })
}
