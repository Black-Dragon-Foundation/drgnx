//! The servers of the hub (docs/develop/hub.md, "Language servers"): which run, in which state, and who owns each. A
//! server is one process for one worktree. [`state`] is the pure step, [`actor`] the one owner of a key, [`table`] the
//! owners.

pub mod actor;
pub mod memory;
pub mod spawn;
pub mod state;
pub mod table;

#[cfg(test)]
mod state_tests;
#[cfg(test)]
mod table_tests;
