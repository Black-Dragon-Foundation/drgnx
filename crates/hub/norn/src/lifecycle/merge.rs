//! A merge's lifecycle. A merge is keyed by its [`Pair`] and a generation: queuing a pair that landed or was refused
//! starts a new generation, and the old one stays as it ended. Landing and refusing send the one notice to every
//! task waiting on it.

use serde_json::Value;
use urdr::graph::Tx;

use super::{Corrupt, Exit, Reason, Refused};
use crate::scope::Caller;

/// What a merge is of: a branch of one repository into a target.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Pair {
    /// The repository's id (its common git dir's), so two repositories never share a merge.
    pub repo: String,
    pub branch: String,
    pub target: String,
}

/// Why a merge left the queue without landing.
#[derive(Clone, Debug, PartialEq)]
pub enum RefuseWhy {
    /// Someone refused it, with a reason.
    Manual(Reason),
    BranchGone,
    /// Its target is not a watched integration branch, so it could never land.
    TargetNotWatched,
    /// A newer generation of the same key replaced it.
    Superseded,
    /// Its gate run was red.
    GateRed {
        run: String,
    },
    /// It stayed gating or ready past `work.merge-timeout`.
    Timeout,
}

/// A merge's state.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Queued {
        head: String,
    },
    Gating {
        head: String,
        run: String,
        since: f64,
    },
    Ready {
        head: String,
        run: String,
        since: f64,
    },
    Landed {
        sha: String,
        at: f64,
    },
    Refused {
        why: RefuseWhy,
    },
}

impl State {
    pub fn word(&self) -> &'static str {
        match self {
            State::Queued { .. } => "queued",
            State::Gating { .. } => "gating",
            State::Ready { .. } => "ready",
            State::Landed { .. } => "landed",
            State::Refused { .. } => "refused",
        }
    }

    /// Whether it is still in the queue.
    pub fn open(&self) -> bool {
        !matches!(self, State::Landed { .. } | State::Refused { .. })
    }
}

/// Something that happens to a merge.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The branch moved to HEAD: a gating or ready merge goes back to queued.
    HeadMoved {
        head: String,
    },
    /// Its gate RUN started on the current head.
    Gate {
        run: String,
    },
    /// RUN was green on the current head.
    Green {
        run: String,
    },
    /// It landed in its target at SHA (the ref watcher's).
    Land {
        sha: String,
        at: f64,
    },
    Refuse {
        why: RefuseWhy,
    },
    /// The hub's timer: gating or ready past its bound.
    Expire,
}

impl Event {
    pub fn word(&self) -> &'static str {
        match self {
            Event::HeadMoved { .. } => "head-moved",
            Event::Gate { .. } => "gate",
            Event::Green { .. } => "green",
            Event::Land { .. } => "land",
            Event::Refuse { .. } => "refuse",
            Event::Expire => "expire",
        }
    }
}

pub const EXITS: &[Exit] = &[
    Exit {
        from: "queued",
        event: "head-moved",
        to: &["queued"],
    },
    Exit {
        from: "queued",
        event: "gate",
        to: &["gating"],
    },
    Exit {
        from: "queued",
        event: "land",
        to: &["landed"],
    },
    Exit {
        from: "queued",
        event: "refuse",
        to: &["refused"],
    },
    Exit {
        from: "gating",
        event: "head-moved",
        to: &["queued"],
    },
    Exit {
        from: "gating",
        event: "green",
        to: &["ready"],
    },
    Exit {
        from: "gating",
        event: "land",
        to: &["landed"],
    },
    Exit {
        from: "gating",
        event: "refuse",
        to: &["refused"],
    },
    Exit {
        from: "gating",
        event: "expire",
        to: &["refused"],
    },
    Exit {
        from: "ready",
        event: "head-moved",
        to: &["queued"],
    },
    Exit {
        from: "ready",
        event: "land",
        to: &["landed"],
    },
    Exit {
        from: "ready",
        event: "refuse",
        to: &["refused"],
    },
    Exit {
        from: "ready",
        event: "expire",
        to: &["refused"],
    },
];

/// The merge's id: PAIR's generation GENERATION.
pub fn merge_id(pair: &Pair, generation: u32) -> String {
    let _unbuilt = (pair, generation);
    String::new()
}

pub fn of(id: &str, status: &str, data: &Value) -> Result<State, Corrupt> {
    let _unbuilt = data;
    Err(Corrupt {
        kind: "merge",
        id: id.to_owned(),
        word: status.to_owned(),
        why: "not built".into(),
    })
}

/// Merge ID's state, read from its row.
pub fn read(conn: &urdr::Connection, id: &str) -> Result<State, Refused> {
    let (status, data) = super::row(conn, "merge", id)?;
    of(id, &status, &data).map_err(Refused::Corrupt)
}

/// Queue PAIR at HEAD: a new merge, a new generation when PAIR's latest landed or was refused; refused while one is
/// open, and `Refused{TargetNotWatched}` at once when its target is not one of WATCHED (the integration branches).
/// Its id.
pub fn queue(
    tx: &mut Tx<'_>,
    pair: &Pair,
    head: &str,
    tasks: &[String],
    watched: &[String],
    caller: &Caller,
) -> Result<String, Refused> {
    let _unbuilt = (tx, pair, head, tasks, watched, caller);
    Ok(String::new())
}

/// Merge ID after EVENT by CALLER, in TX: the one writer of a merge's state.
pub fn transition(
    tx: &mut Tx<'_>,
    id: &str,
    event: Event,
    caller: &Caller,
) -> Result<State, Refused> {
    let _unbuilt = (tx, id, caller);
    Err(Refused::NoExit {
        kind: "merge",
        from: "unbuilt",
        event: event.word(),
    })
}

/// At the hub's start: a gating merge whose run is gone goes back to queued; a gating or ready one older than BOUND
/// seconds (`work.merge-timeout`) is refused (`Timeout`).
pub fn on_start(tx: &mut Tx<'_>, now: f64, bound: f64) -> Result<usize, Refused> {
    let _unbuilt = (tx, now, bound);
    Ok(0)
}
