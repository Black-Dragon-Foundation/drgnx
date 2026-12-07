//! The hub's Work-space facts (docs/develop/work-space.md); the hub reaches each under `work::`.  The pure parts take
//! no clock and do no I/O.
//!
//! - [`asks`]: the work a session does links to the user's message behind it (its current ask), in any turn.
//! - [`comments`]: paragraph comments: a thread on a paragraph of a record, steered to its writer, anchored by content.
//! - [`conclusions`]: the step each conclusion was recorded in, stamped by the hub, and the steps it rests on.
//! - [`detail`]: a step's detail by tool name.
//! - [`edit_lines`]: the lines an edit or a read names.
//! - [`machines`]: the machines the hub lists (`local`, and those jobq reports with `machines/report`).
//! - [`presence`]: who is in which file, at which line, now.
//! - [`shell_read`]: the files a shell command names, parsed from its text and kept inside the workspace.
//! - [`specs`]: a spec an agent writes becomes a `spec` entity at once.
//! - [`subagents`]: Claude Code's subagents, grouped under their parent by the `Task` call that started them.
//! - [`task_effects`]: what a spec, plan or code change would do to the tasks under way (`review/effects`).
//! - [`trace`]: the files a shell step's processes opened, from Gleipnir's tracer, labelled and kept within the trace
//!   budget.

pub mod asks;
pub mod brief;
pub mod comments;
pub mod conclusions;
pub mod detail;
pub mod edit_lines;
pub mod machines;
pub mod overlap;
pub mod presence;
pub mod shell_read;
pub mod specs;
pub mod subagents;
pub mod task_effects;
pub mod trace;
