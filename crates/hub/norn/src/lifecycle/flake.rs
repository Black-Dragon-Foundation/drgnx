//! A flake's lifecycle. A flake is proved fixed only by green runs whose tree contains the fix commit; a git error is
//! no verdict ([`Touch::Unknown`]), never an empty change list.

use serde_json::Value;
use urdr::graph::Tx;

use super::{Corrupt, Exit, Reason, Refused};
use crate::scope::Caller;

/// Whether a failing row's run touched the row's code: known from git, or unknown when git failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Touch {
    Touched,
    Untouched,
    /// Git failed (a removed worktree, a missing ref): no flake is opened from it.
    Unknown {
        why: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Open { runs: Vec<String> },
    Owned { who: String },
    Fixed { commit: String, since: f64 },
    Proved { commit: String, runs: Vec<String> },
    WontFix { why: Reason },
}

impl State {
    pub fn word(&self) -> &'static str {
        match self {
            State::Open { .. } => "open",
            State::Owned { .. } => "owned",
            State::Fixed { .. } => "fixed",
            State::Proved { .. } => "proved",
            State::WontFix { .. } => "wontfix",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// RUN failed the row and TOUCH says whether it touched the row's code.
    Failed {
        run: String,
        touch: Touch,
    },
    Own {
        who: String,
    },
    Fixed {
        commit: String,
    },
    /// RUN passed the row; HAS_FIX: its tree contains the fix commit (`None`: git could not say). PROOF_RUNS such
    /// runs prove it (`work.flake-proof-runs`).
    Passed {
        run: String,
        has_fix: Option<bool>,
        proof_runs: u32,
    },
    WontFix {
        why: Reason,
    },
    /// The hub's timer: fixed with no proving run past `work.flake-proof-days`.
    Expire,
}

impl Event {
    pub fn word(&self) -> &'static str {
        match self {
            Event::Failed { .. } => "failed",
            Event::Own { .. } => "own",
            Event::Fixed { .. } => "fixed",
            Event::Passed { .. } => "passed",
            Event::WontFix { .. } => "wontfix",
            Event::Expire => "expire",
        }
    }
}

pub const EXITS: &[Exit] = &[
    Exit {
        from: "open",
        event: "failed",
        to: &["open"],
    },
    Exit {
        from: "open",
        event: "own",
        to: &["owned"],
    },
    Exit {
        from: "open",
        event: "fixed",
        to: &["fixed"],
    },
    Exit {
        from: "open",
        event: "wontfix",
        to: &["wontfix"],
    },
    Exit {
        from: "owned",
        event: "failed",
        to: &["owned"],
    },
    Exit {
        from: "owned",
        event: "own",
        to: &["owned"],
    },
    Exit {
        from: "owned",
        event: "fixed",
        to: &["fixed"],
    },
    Exit {
        from: "owned",
        event: "wontfix",
        to: &["wontfix"],
    },
    Exit {
        from: "fixed",
        event: "failed",
        to: &["owned"],
    },
    Exit {
        from: "fixed",
        event: "passed",
        to: &["fixed", "proved"],
    },
    Exit {
        from: "fixed",
        event: "expire",
        to: &["owned"],
    },
    Exit {
        from: "fixed",
        event: "wontfix",
        to: &["wontfix"],
    },
    Exit {
        from: "proved",
        event: "failed",
        to: &["open"],
    },
    Exit {
        from: "wontfix",
        event: "failed",
        to: &["wontfix"],
    },
];

pub fn of(id: &str, status: &str, data: &Value) -> Result<State, Corrupt> {
    let _unbuilt = data;
    Err(Corrupt {
        kind: "flake",
        id: id.to_owned(),
        word: status.to_owned(),
        why: "not built".into(),
    })
}

/// The flake of TEST's state, read from its row (`None`: TEST has no flake).
pub fn read(conn: &urdr::Connection, test: &str) -> Result<Option<State>, Refused> {
    let id = crate::write::flakes::flake_id(test);
    match super::row(conn, "flake", &id) {
        Ok((status, data)) => of(&id, &status, &data).map(Some).map_err(Refused::Corrupt),
        Err(Refused::Missing { .. }) => Ok(None),
        Err(e) => Err(e),
    }
}

/// The flake of TEST after EVENT by CALLER, in TX (a first untouched failure opens it): the one writer of its state.
/// `None` when the event makes no flake (a touched or unknown failure of a test with none).
pub fn transition(
    tx: &mut Tx<'_>,
    test: &str,
    event: Event,
    caller: &Caller,
) -> Result<Option<State>, Refused> {
    let _unbuilt = (tx, test, caller);
    Err(Refused::NoExit {
        kind: "flake",
        from: "unbuilt",
        event: event.word(),
    })
}

/// At the hub's start: a fixed flake with no proving run within BOUND seconds (`work.flake-proof-days`) goes back to
/// its owner, unproved.
pub fn on_start(tx: &mut Tx<'_>, now: f64, bound: f64) -> Result<usize, Refused> {
    let _unbuilt = (tx, now, bound);
    Ok(0)
}
