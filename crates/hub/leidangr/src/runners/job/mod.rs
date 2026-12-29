//! The job store (docs/develop/hub.md, "Runners: the job store"): one table, `job` in `jobs.db`, is a job's only
//! truth, its process here included ([`Proc`]). [`phase`] is its state with the reason as data, [`transition`] the one
//! rule that changes it, [`store`] the one writer that keeps each change in one transaction, [`render`] its words,
//! [`adopt`] the kernel's word on a job's process when the hub starts again.

pub mod adopt;
pub mod blobs;
pub mod check;
pub mod checks_list;
pub(crate) mod columns;
pub mod due;
pub mod gone;
pub use gone::EndedFacts;
pub(crate) mod listed;
pub use gone::job_record_bytes;
pub use listed::artifact_list_bytes;
pub mod load;
pub mod owed;
pub mod passes;
pub mod phase;
pub mod phase_rows;
pub mod publish;
pub mod reason;
pub mod recorded;
pub mod render;
pub mod retention;
pub mod rows;
pub mod store;
pub mod tables;
pub(crate) mod testrows;
pub mod transition;
pub(crate) mod unit_files;
pub use unit_files::job_queue_bytes;
pub mod writer;

pub use passes::{Evidence, Reused, RowCounts, StageRef, UnitResult};
pub use phase::{
    By, CacheStats, Class, End, Failure, Found, Held, How, Job, Kind, Lost, Phase, Proc, RED_ENDS,
    RedEnd, Refusal, Requeue, Room, Site, Stop, Why, tail_of,
};
pub use publish::{Cmd, Outcome, STORE};
pub use reason::{cache_hits, end_reason};
pub use store::{
    Behind, CLOSE_BOUND, Ended, Forgotten, Later, Store, ViewSlot, Views, WRITER_ACK_BOUND,
    answered,
};
pub use transition::{
    Ctx, Effect, Event, EvictRun, OomRun, Reported, STOP_WAIT_S, Verdicts, WAIT_LIMIT_S,
    freeze_rerun, infra_retry, passed, transition,
};
pub use writer::RowOp;

#[cfg(test)]
mod frozen_tests;
#[cfg(test)]
mod kill_tests;
#[cfg(test)]
mod lost_rows_tests;
#[cfg(test)]
mod memory_rows;
#[cfg(test)]
mod pause_tests;
#[cfg(test)]
mod props;
#[cfg(test)]
mod restart_tests;
#[cfg(test)]
mod shape_tests;
#[cfg(test)]
pub(crate) mod testkit;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod unread_tests;
