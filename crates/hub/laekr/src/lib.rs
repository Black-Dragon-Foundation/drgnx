//! Laekr, the hub's edit history (`docs/develop/hub.md`, "Crates of the hub"): the streams service, the undo of
//! agents' work and the git actions.  It is above `einherjar`, since an undo stops, prompts and rewinds sessions; no
//! crate below names it.
//!
//! - [`streams`]: the streams service: the log of each writer's events, the views and hunks, the merges;
//! - [`undo`]: revert, fork, take and redo of an agent's work;
//! - [`review`]: the review of an agent's changes and the undo of them, over the operation list;
//! - [`git_actions`]: the hub's git commands and views;
//! - [`overlay`]: a session's changes that are not on disk, their `check` and their `commit`;
//! - [`ranges`], [`project`]: the line ranges and the project rules of an edit;
//! - [`snapshot`]: the snapshot of a step;
//! - [`host`]: what these services ask of the hub.

// the hub's paths the moved files use
use eykt::clock;
use stofn::proc;

pub mod git_actions;
pub mod host;
pub mod ops;
pub mod overlay;
pub mod project;
pub mod ranges;
pub mod review;
pub mod snapshot;
pub mod streams;
pub mod undo;
