//! When a server is ready. Each server says it in its own way, so the rule is data of the caller: this crate names no
//! server. A rule reads the server's notices one by one; no rule waits for a quiet time.

use crate::notices::Notice;
use serde_json::Value;
use std::collections::BTreeSet;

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
pub struct State {
    rule: Rule,
    /// The tokens of the open work-done progresses.
    open: BTreeSet<String>,
    /// The last word of a [`Rule::Notification`].
    word: Readiness,
}

impl State {
    /// The state right after the server answered `initialize`.
    pub fn new(rule: &Rule) -> State {
        State {
            rule: rule.clone(),
            open: BTreeSet::new(),
            word: Readiness::Loading,
        }
    }

    pub fn readiness(&self) -> Readiness {
        match &self.rule {
            Rule::Initialized => Readiness::Ready,
            Rule::Progress if self.open.is_empty() => Readiness::Ready,
            Rule::Progress => Readiness::Loading,
            Rule::Notification { .. } => self.word.clone(),
        }
    }

    /// The server said ready in a word of its own: a caller that waits for the start is done, whatever follows.
    pub(crate) fn said_ready(&self) -> bool {
        self.word == Readiness::Ready
    }
}

/// STATE after NOTICE.
pub fn step(state: &State, notice: &Notice) -> State {
    let mut next = state.clone();
    match &state.rule {
        Rule::Initialized => {}
        Rule::Progress => {
            if notice.method == "$/progress"
                && let Some(token) = notice.params.get("token")
            {
                match notice.params.pointer("/value/kind").and_then(Value::as_str) {
                    Some("begin") => {
                        next.open.insert(token.to_string());
                    }
                    Some("end") => {
                        next.open.remove(&token.to_string());
                    }
                    _ => {}
                }
            }
        }
        Rule::Notification {
            method,
            field,
            ready,
            failed,
        } => {
            if notice.method != *method {
                return next;
            }
            let bad = failed.as_ref().and_then(|(field, values)| {
                notice.params.get(field).filter(|v| values.contains(v))
            });
            if let Some(value) = bad {
                next.word = Readiness::Failed(value.clone());
            } else if let Some(value) = notice.params.get(field) {
                next.word = if ready.contains(value) {
                    Readiness::Ready
                } else {
                    Readiness::Loading
                };
            }
        }
    }
    next
}
