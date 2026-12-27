//! When a server is ready. Each server says it in its own way, so the rule is data of the caller: this crate names no
//! server. A rule reads the server's notices one by one; no rule waits for a quiet time.

use crate::notices::Notice;
use serde_json::Value;

/// How a server says that it is ready.
#[derive(Clone, Debug, PartialEq)]
pub enum Rule {
    /// It says nothing: it is ready once it answered `initialize`.
    Initialized,
    /// It is ready while no work-done progress is open.
    Progress,
    /// It sends METHOD with FIELD in its parameters: a value of READY means ready, and another value takes that back.
    /// FAILED names a field of the same notification and the values that say the server cannot work.
    Notification {
        method: String,
        field: String,
        ready: Vec<Value>,
        failed: Option<(String, Vec<Value>)>,
    },
}

/// What the server's notices say so far.
#[derive(Clone, Debug, PartialEq)]
pub enum Readiness {
    Loading,
    Ready,
    /// The server said that it cannot work, with this value.
    Failed(Value),
}

/// A rule and what it read.
#[derive(Clone, Debug, PartialEq)]
pub struct State;

impl State {
    /// The state right after the server answered `initialize`.
    pub fn new(_rule: &Rule) -> State {
        State
    }

    pub fn readiness(&self) -> Readiness {
        Readiness::Loading
    }
}

/// STATE after NOTICE.
pub fn step(state: &State, _notice: &Notice) -> State {
    state.clone()
}
