//! Fylgja, what goes with every agent session and outlives it (`docs/develop/hub.md`, "Crates of the hub"):
//!
//! - [`past`]: other agent CLIs' past sessions, found, read read-only and indexed (the `agents/history/*` methods
//!   stay in the hub);
//! - [`identity`]: who an agent is on screen (its ordinal, handle and monogram); [`trust`]: the folders the user
//!   trusted;
//! - [`config`]: the user's mode and model switches inside the provider's lock; [`explain`]: the facts behind each
//!   chip of the agent panel;
//! - [`grants`]: a session's Always ledger; [`rules`]: the reader of a command, the commands that always ask and the
//!   rules of a project;
//! - [`queue`]: a session's prompt queue; [`transcript`]: its transcript and held queue on disk.
//!
//! None of it takes the hub's front; the hub reaches each under `agents::`.

// the hub's paths the moved files use
use eykt::clock;
use las as lock;

mod settings {
    pub use hattr::*;
}

pub mod config;
pub mod explain;
pub mod grants;
pub mod identity;
pub mod past;
pub mod queue;
pub mod rules;
pub mod transcript;
pub mod trust;
