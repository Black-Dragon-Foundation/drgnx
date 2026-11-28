//! A card's lifecycle (the `card` table). `card_set` changes a card's title and data only; its state moves here.
//! A settle and its follow-up (a settings card's `Allowed` grant, a close card's `done`) are one transition, in one
//! tx.

use urdr::graph::Tx;

use super::{Exit, Reason, Refused};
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

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Open,
    Settled { choice: String },
    Withdrawn { why: WithdrawWhy },
}

impl State {
    pub fn word(&self) -> &'static str {
        match self {
            State::Open => "open",
            State::Settled { .. } => "settled",
            State::Withdrawn { .. } => "withdrawn",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The user's answer (an `ask`, `accept-level` or settings card: the user's class only).
    Settle {
        choice: String,
    },
    Withdraw {
        why: WithdrawWhy,
    },
}

impl Event {
    pub fn word(&self) -> &'static str {
        match self {
            Event::Settle { .. } => "settle",
            Event::Withdraw { .. } => "withdraw",
        }
    }
}

pub const EXITS: &[Exit] = &[
    Exit {
        from: "open",
        event: "settle",
        to: &["settled"],
    },
    Exit {
        from: "open",
        event: "withdraw",
        to: &["withdrawn"],
    },
];

/// Card ID after EVENT by CALLER, in TX: the one writer of a card's state, with its follow-up and event row.
pub fn transition(
    tx: &mut Tx<'_>,
    id: i64,
    event: Event,
    caller: &Caller,
) -> Result<State, Refused> {
    let _unbuilt = (tx, id, caller);
    Err(Refused::NoExit {
        kind: "card",
        from: "unbuilt",
        event: event.word(),
    })
}
