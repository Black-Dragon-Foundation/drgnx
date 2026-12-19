//! forseti: the scheduler core shared by the drgnx hub, its runners and jobq.
//!
//! Pure: no I/O, no clock and no threads. Time (`u64` seconds since the epoch) and machine state are parameters;
//! sizes are MiB. The shells (the hub's queue, `sleipnir`, jobq's daemons) read the machine, call these functions
//! and carry out what they return. `docs/develop/forseti.md` describes each rule and where its numbers come from.

pub mod admit;
pub mod alloc;
pub mod artifact;
pub mod attempt;
pub mod backfill;
pub mod bisect;
pub mod cachekey;
pub mod caches;
pub mod ceiling;
pub mod classify;
pub mod control;
pub mod cost;
pub mod dialect;
pub mod disk;
pub mod drain;
pub mod estimate;
pub mod evict;
pub mod fair;
pub mod filterset;
pub mod grant;
pub mod history;
pub mod io;
pub mod jobserver;
pub mod ladder;
pub mod learn;
pub mod model;
pub mod outputs;
pub mod passkey;
pub mod phase_row;
pub mod place;
pub mod priority;
pub mod recorded;
pub mod rerun;
pub mod reserve;
pub mod row;
pub mod safety;
pub mod share;
pub mod sim;
pub mod sizing;
pub mod split;
pub mod stage;
pub mod toolcheck;
pub mod trigger;
pub mod warm;
pub mod why;

#[cfg(test)]
mod grant_tests;
#[cfg(test)]
mod testkit;

pub use admit::{Budget, admit, admit_with_need, budget, head_protection};
pub use estimate::{Estimate, Rows};
pub use grant::{Basis, SizeCtx, SizeWhy, Sized, size, size_for};
// `history::Reuse` stays in its module: at the root `outputs::Reuse` is the name.
pub use artifact::{
    ArtifactBuild, ArtifactKey, Canon, ImageBuild, Keep, KeyInputs, SCHEDULING_ONLY, artifact_key,
    image_allowed, image_entry_ok, period_index, period_of, toolchain_identity,
};
pub use caches::{CacheSpec, Sharing, StatsSpec};
pub use dialect::{Dialect, DialectSpec};
pub use history::{Predicted, RowSizing};
pub use ladder::{Ladder, LadderIn, LadderJob, LadderWhy, Psi3, Signals, StepOut};
pub use outputs::{OutputDecl, OutputsMode, Point, PruneDecl, Reuse, TrimDecl};
pub use rerun::{OomEnd, OomGrant, Rerun};
pub use row::{Row, RowClass, RowVerdict};
pub use sizing::{RerunMode, SizingSettings, WarmReserve};
pub use trigger::{Signal, Triggers};
pub use warm::{WarmMode, predict};
// `backfill::Reservation` stays in its module: at the root it would shadow the two schedulers' `Reservation`.
pub use backfill::{Need, backfill_ok, budget_at, expected_end, reservation};
pub use classify::{ExitEvidence, classify};
pub use drain::{drain_abandon, drain_may_evict_p5, drain_may_start, drain_paused};
pub use evict::{may_evict, preempt_victims};
pub use fair::{Drr, FairOwner};
pub use history::{HistRow, expected, history_key, sibling_keys};
pub use learn::{Ewma, Learned, Warmth};
pub use model::*;
// `place::Send` stays in its module: at the root, a glob import would shadow the `Send` trait.
pub use place::{
    Accept, Candidate, CloudTerms, FinishEstimate, NeedSeen, NeedState, Pick, PlaceCtx,
    RunnerState, cloud_counts, filter, finish, finish_with, need_state, pick, pick_with, trust_ok,
    why_here,
};
pub use priority::{check_no_cycle, effective_priorities, ordered_priority, promote, queue_order};
pub use reserve::{count_others, ladder_actor, ladder_acts};
pub use safety::{
    Action, CALM_TICKS, CapOrder, CapWrite, Level, Resume, calm, cap_step, cap_target,
    static_ceiling,
};
