//! The hub's Work-space facts (agent system part 2; docs/develop/work-space.md).  Most are in `starf::work` and
//! `stjorn` (docs/develop/hub.md, "Crates of the hub"), re-exported here under their old paths; what reads the edit
//! history stays here:
//!
//! - [`changes`]: what the agents changed, grouped by task, then file, then hunk (the Changes place's model).
//! - [`edits`]: a session's edits read from the edit history (`agents/edited-files`, `agents/hunks`, `agents/file-at`).
//! - [`target`]: `work/target/set`, the target date of a spec or a plan.
//! - [`comments`]: paragraph comments (in `starf`; its tests that read a session's turn core stay here).
//! - `feeds` (tests only): the work tracker fed through a real front: the flake register as the evidence watcher and
//!   the groups gate feed it (`stjorn::flakes`), and the edit hook's reports (`records/edited`).
//!
//! The Work map, the trail, Timeline, Board, Flow and Schedule row builders (`map.rs`, `trail.rs`, `schedule.rs` and the
//! folders beside them) are switched off: see `REPLACED.md` in this folder.

pub use starf::work::{
    asks, conclusions, detail, edit_lines, machines, presence, shell_read, specs, subagents,
    task_effects, trace,
};
pub use stjorn::bases;
pub use stjorn::budget_detail;
pub mod changes;
pub mod comments;
pub mod edits;
#[cfg(test)]
mod feeds_tests;
pub mod target;
