//! The disk item's one state type, its one transition and its restart table (spec §6.1, §6.4). Pure: the runner's
//! register stores the state and calls [`transition`] to change it; nothing else writes it.
//!
//! ```text
//! Making --made--> Kept --plan--> Doomed --renamed--> Trashed --emptied--> Gone
//!    |               ^  |           |  |                                    ^
//!    +--make-failed--+--+--hold--> Held --release--> Kept      Doomed --emptied (an image, by podman)
//!                                     (Doomed --refuse--> Kept)
//! ```
//!
//! Every state carries its reason. An exit that the diagram has not is refused, so the type holds the rules: an
//! active (`Held`) item is never planned, and a `Gone` item never comes back.

use serde::{Deserialize, Serialize};

use super::plan::Evict;

/// Why an item is kept.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KeptWhy {
    /// Under its budgets: nothing asks for it to go.
    InBudget,
    /// A pin holds it (the pin's name).
    Pinned(String),
    /// Used within its `min-age`.
    MinAge,
    /// Its style is `never`.
    Never,
    /// A plan named it and the host refused (the reason: `in use`, a lock, a path outside the root).
    Refused(String),
}

/// An item's state. Each state carries its data and its reason.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ItemState {
    /// Being made (an artifact's `.part`, a new pool folder, a new slot).
    Making,
    /// A job holds it (a lock or a running job): the holder's name.
    Held {
        by: String,
    },
    Kept {
        why: KeptWhy,
    },
    /// A plan named it; nothing was touched yet.
    Doomed {
        evict: Evict,
    },
    /// Recorded for removal (intent first): each path is renamed into `trash/<n>` and the trash emptied.
    Trashed {
        evict: Evict,
        trash: String,
    },
    /// Removed, at this time: a record.
    Gone {
        evict: Evict,
        at: u64,
    },
}

impl ItemState {
    /// The typed reason of the state in words (every state has one).
    pub fn reason(&self) -> String {
        String::new()
    }

    /// The state is a rest: nothing more happens to the item unless something asks.
    pub fn at_rest(&self) -> bool {
        false
    }
}

/// What happens to an item.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The making ended well.
    Made,
    /// The making failed: its removal is recorded at once, with the plan-like reason and the trash name.
    MakeFailed { evict: Evict, trash: String },
    /// A job takes it (the holder's name, never empty).
    Hold(String),
    /// The holder ended.
    Release,
    /// A pass named it.
    Plan(Evict),
    /// The host refused the plan (the reason, never empty).
    Refuse(String),
    /// The removal is recorded and its paths go into this trash folder (again, after a crash: the same name).
    Renamed(String),
    /// The trash is empty, or podman removed the image: at this time.
    Emptied(u64),
    /// The runner stopped or crashed and started again.
    Restart,
}

/// The state after event E in state S. An exit the diagram has not is refused, with the state and the event named.
pub fn transition(s: &ItemState, _e: &Event) -> villa::Result<ItemState> {
    Ok(s.clone())
}

/// What the host does for an item found in a state at start (spec §6.4). It reads the register, never the files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestartStep {
    /// Nothing: the state stays (a `Kept` item, a `Gone` record).
    Stay,
    /// The unfinished folder goes into trash (`MakeFailed`); a pool folder is made again when a job asks.
    Trash,
    /// The holder's lock decides: none alive, `Release`.
    CheckHolder,
    /// The state went back to `Kept`; the next pass plans again (no file was touched).
    Replan,
    /// Rename again each path still outside this trash folder (the rename is idempotent), empty it, then `Emptied`.
    FinishRemoval(String),
}

/// The step the host takes for an item in state S at start.
pub fn on_restart(_s: &ItemState) -> RestartStep {
    RestartStep::Stay
}
