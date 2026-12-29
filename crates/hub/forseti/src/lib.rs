//! forseti: the scheduler core shared by the drgnx hub and its runners.
//!
//! Pure: no I/O, no clock and no threads. Time (`u64` seconds since the epoch) and machine state are parameters;
//! sizes are MiB. The shells (the hub's queue, `sleipnir`) read the machine, call these functions
//! and carry out what they return. `docs/develop/forseti.md` describes each rule and where its numbers come from.

pub mod admit;
pub mod alloc;
pub mod artifact;
pub mod attempt;
pub mod bisect;
pub mod cachekey;
pub mod caches;
pub mod ceiling;
pub mod classify;
pub mod control;
pub mod cost;
pub mod dialect;
pub mod disk;
pub mod disk_learn;
pub mod drain;
pub mod estimate;
pub mod fair;
pub mod filterset;
pub mod grant;
pub mod history;
pub mod learn;
pub mod model;
pub mod needs;
pub mod outputs;
pub mod passkey;
pub mod phase_row;
pub mod place;
pub mod placeholder;
pub mod priority;
pub mod recorded;
pub mod rerun;
pub mod results;
pub mod room;
pub mod row;
pub mod safety;
pub mod share;
pub mod sim;
pub mod sizing;
pub mod split;
pub mod stage;
pub mod toolcheck;
pub mod unitkey;
pub mod warm;
pub mod why;

#[cfg(test)]
mod testkit;

pub use grant::Basis;
// the control-loops standard's shared types, for the runner crates that build on forseti (one backoff, the decision)
pub use styri;
// `history::Reuse` stays in its module: at the root `outputs::Reuse` is the name.
pub use artifact::{
    ANY_IMAGE, ArtifactBuild, ArtifactKey, Canon, ImageBuild, Keep, KeyInputs, SCHEDULING_ONLY,
    artifact_key, image_allowed, image_entry_ok, period_index, period_of, toolchain_identity,
};
pub use caches::{CacheSpec, Sharing, StatsSpec};
pub use classify::{ExitEvidence, classify};
pub use dialect::{Dialect, DialectSpec};
pub use drain::{drain_abandon, drain_may_evict_p5, drain_may_start, drain_paused};
pub use fair::{Drr, FairOwner};
pub use history::RowSizing;
pub use history::{HistRow, expected, history_key, named_start, near_size_keys, sibling_keys};
pub use learn::{Ewma, Learned, Warmth};
pub use model::*;
pub use outputs::{OutputDecl, OutputsMode, Point, PruneDecl, Reuse, TrimDecl};
pub use rerun::{OomEnd, OomGrant, Rerun};
pub use row::{Row, RowClass, RowVerdict};
pub use sizing::{RerunMode, SizingSettings};
pub use warm::WarmMode;
// `place::Send` stays in its module: at the root, a glob import would shadow the `Send` trait.
pub use place::{
    Accept, Candidate, CloudTerms, FinishEstimate, NeedSeen, NeedState, Pick, PlaceCtx,
    RunnerState, cloud_counts, filter, finish, finish_with, need_state, pick, pick_with, trust_ok,
    why_here,
};
pub use priority::{check_no_cycle, effective_priorities, ordered_priority, promote, queue_order};
pub use safety::Level;
