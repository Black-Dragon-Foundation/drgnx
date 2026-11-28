//! A card's lifecycle (the `card` table). `card_set` changes a card's title and data only; its state moves here.
//! A settle whose follow-up runs in the same tx (a close card's `done`) settles `Done` at once. One whose follow-up
//! cannot (a settings card's change, `norn::tools::settings::propose`, async over the tools) settles `Pending`, and
//! the follow-up's result is its own event, [`Event::FollowUp`]: `Done`, or `Failed` with its reason, which waits on
//! the user (settle again, or withdraw).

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

/// Where a settled card's follow-up stands.
#[derive(Clone, Debug, PartialEq)]
pub enum FollowUp {
    /// It runs outside the settle's tx; its result comes as [`Event::FollowUp`].
    Pending,
    Done,
    /// It failed: the card waits on the user (settle again, or withdraw), with WHY shown.
    Failed {
        why: Reason,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Open,
    Settled { choice: String, follow_up: FollowUp },
    Withdrawn { why: WithdrawWhy },
}

impl State {
    /// The state's word (the `card.state` column).
    pub fn word(&self) -> &'static str {
        match self {
            State::Open => "open",
            State::Settled { .. } => "settled",
            State::Withdrawn { .. } => "withdrawn",
        }
    }

    /// The state's word in [`EXITS`]: a settled card's follow-up counts.
    pub fn exit_word(&self) -> &'static str {
        match self {
            State::Settled {
                follow_up: FollowUp::Pending,
                ..
            } => "settled:pending",
            State::Settled {
                follow_up: FollowUp::Done,
                ..
            } => "settled:done",
            State::Settled {
                follow_up: FollowUp::Failed { .. },
                ..
            } => "settled:failed",
            other => other.word(),
        }
    }
}

/// A follow-up's result.
#[derive(Clone, Debug, PartialEq)]
pub enum FollowUpResult {
    Done,
    Failed(Reason),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The user's answer (an `ask`, `accept-level` or settings card: the user's class only).
    Settle {
        choice: String,
    },
    /// The settled card's follow-up ended (the hub's).
    FollowUp(FollowUpResult),
    Withdraw {
        why: WithdrawWhy,
    },
}

impl Event {
    pub fn word(&self) -> &'static str {
        match self {
            Event::Settle { .. } => "settle",
            Event::FollowUp(_) => "follow-up",
            Event::Withdraw { .. } => "withdraw",
        }
    }
}

pub const EXITS: &[Exit] = &[
    Exit {
        from: "open",
        event: "settle",
        to: &["settled:pending", "settled:done"],
    },
    Exit {
        from: "open",
        event: "withdraw",
        to: &["withdrawn"],
    },
    Exit {
        from: "settled:pending",
        event: "follow-up",
        to: &["settled:done", "settled:failed"],
    },
    Exit {
        from: "settled:failed",
        event: "settle",
        to: &["settled:pending", "settled:done"],
    },
    Exit {
        from: "settled:failed",
        event: "withdraw",
        to: &["withdrawn"],
    },
];

/// Whether CARD waits on the user: open, or its follow-up failed.
pub fn waits_on_the_user(state: &State) -> bool {
    matches!(
        state,
        State::Open
            | State::Settled {
                follow_up: FollowUp::Failed { .. },
                ..
            }
    )
}

/// Card ID's state, read from its row.
pub fn read(conn: &urdr::Connection, id: i64) -> Result<State, Refused> {
    let _unbuilt = conn;
    Err(Refused::Missing {
        kind: "card",
        id: id.to_string(),
    })
}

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
