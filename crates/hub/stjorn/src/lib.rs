//! Stjorn, the hub's control layer (`docs/develop/hub.md`, "Crates of the hub"): what runs plans and holds agents to
//! their limits, and what the work graph's records are:
//!
//! - [`runner`]: plan runs (`job/*`), their git, clashes, reviews, huddles and predictions;
//! - [`orch`]: orchestration: evidence and the gates on the plan runner;
//! - [`records`]: the records importer and their views; [`graph`]: the graph's stores and backups; [`store`];
//! - [`forecast`], [`budget`] and [`budget_detail`]: forecasts, budgets in named units, the subscriptions' pace;
//! - [`say`]: planning with the user; [`brief`]: briefs built from the graph; [`manager`]: the manager role;
//!   [`supervisor`]: stuck agents paused with a card;
//! - [`matrix_gate`]: the permissions matrix checked on every action; [`outside`]: outside agents bound to the hub;
//! - [`hook_points`], [`plugins`] and [`abilities`]: the hook points, the plugins and what a session may call;
//! - [`backup_timer`], [`bases`], [`checkout`], [`pins`]: the backups' timer, worktree bases, the checkout a file is
//!   in, the proxy's pinned names.
//!
//! The method handlers move with their modules and take a [`host::Host`]: the hub's parts at or below this crate and
//! the ports for what is above it (the sessions, the timeline, the edit history).  `ratatoskr::Front` implements it.

// the hub's paths the moved files use
use eykt::clock;
// the disk register only (`records::disk`), until `DiskSource` moves to `forseti::disk`; the jobs are `host::Jobs`
use leidangr::runners;
use stofn::{proc, shell_env};
use vitni::coord;
#[cfg(test)]
use vitni::runtime_db;

mod dispatch {
    pub use stofn::caller::Caller;
}
mod settings {
    pub use hattr::*;
    pub use kall::editors as agents;
}
mod agents {
    pub mod session {
        pub use crate::runner::{new_sid, scope_of};
        pub use stofn::errors::{internal, invalid_at as invalid, refuse};
    }
}

pub mod abilities;
pub mod backup_timer;
pub mod bases;
pub mod brief;
pub mod budget;
pub mod budget_detail;
pub mod checkout;
pub mod flakes;
pub mod forecast;
pub mod graph;
pub mod health;
pub mod hook_points;
pub mod host;
pub mod lanes;
pub mod manager;
pub mod matrix_gate;
pub mod memory;
pub mod merges;
pub mod orch;
pub mod outside;
pub mod pins;
pub mod plugins;
pub mod recall;
pub mod records;
pub mod refs;
pub mod runner;
pub mod say;
pub mod store;
pub mod supervisor;
pub mod why;
