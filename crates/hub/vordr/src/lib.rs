//! vordr: the orchestration gates' pure core (`docs/develop/orchestration.md`).
//!
//! The hub's gates read only records it wrote itself; this crate holds the parts of them that need no I/O, so each
//! is tested on its own:
//!
//! - [`rows`]: a job's log read as rows (a name, a verdict and, for a failure, its class), for cargo test and
//!   ERT output alike.
//! - [`facts`]: what a job ran on (tree key, env stamp, platform, selector), which evidence must match.
//! - [`evidence`]: one fact a gate reads, bound to a task.
//! - [`jobs`]: a project's job pack (`.drgnx/jobs.toml`): stages, artifacts, toolchains, caches, pipelines and the
//!   gate, with `file:line` refusals.
//! - [`contract`]: the install contract: the install stage keeps to the previous release's pack schema.
//! - [`pack`]: a rule pack (the gates' rules and parameters) and the policy paths a tip can't change alone.
//! - [`redfirst`], [`gates`]: red first, trailers, the author check, waivers.
//! - [`notes`]: a merge's structured intent notes and what they must cover.
//! - [`batch`]: the merge queue's next batch.
//! - [`groups`]: the affected groups a batch runs, and when it may merge.
//! - [`reruns`]: a red batch's reruns at the line and at each tip alone, and whom they name.
//! - [`push`]: the push gate's full run, on the exact commit's tree with the current env stamp.
//!
//! No clock, no threads, no files: `serde`, `toml_edit` (the pack's text) and `forseti`'s pure types only.

pub mod batch;
pub mod closure;
mod compiles;
pub mod contract;
mod deps;
pub use deps::{PREPARE, is_resolving_fetch};
pub mod evidence;
pub mod facts;
pub mod gates;
pub mod groups;
pub mod jobs;
pub mod list;
pub mod notes;
pub mod pack;
pub mod package;
pub mod preset;
pub mod process;
pub mod push;
pub mod redfirst;
pub mod reruns;
pub mod rows;
#[cfg(test)]
mod shape_tests;
pub mod units;
mod used;
