//! Artifacts across machines (docs/develop/hub.md, "Runners: artifacts"; artifact placement spec §5): one artifact is
//! `(project, key, variant)`, a row of `artifact` in `runtime.db`; one copy of it on one machine is a row of
//! `artifact_copy`, whose state is a [`CopyState`]. The hub owns each copy's lifecycle (wanted, building, copying,
//! present, evicting, stopping, gone); the runner owns the bytes and its disk items, and tells facts as frames, each of
//! which becomes one [`Event`].
//!
//! - [`state`]: the state type, its events and effects, and [`transition`], the one rule that changes a copy (pure).
//! - [`store`]: the tables' one writer, [`store::apply`]: it runs [`transition`] and keeps the row in one transaction.

pub mod copy;
pub mod state;
pub mod store;

pub use forseti::artifact::Variant;
pub use state::{
    Built, CopyFailure, CopyState, Effect, Event, GoneWhy, RestartStep, on_restart, transition,
};
pub use store::{ArtifactRow, CopyId};

/// A job's id in the job store.
pub type JobId = String;

#[cfg(test)]
mod model_tests;
