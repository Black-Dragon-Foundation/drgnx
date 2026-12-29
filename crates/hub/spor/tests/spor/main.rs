//! The store of streams: the schema, the registry, the log, the lifecycle, merges, undo, coarse merges and retention.
//!
//! One test binary, so the helpers in `common` are shared. test-pattern: files in a temporary folder and a real `straumr`
//! bus; no mocks.

mod coarse;
mod common;
mod ended;
mod forget;
mod lifecycle;
mod merge;
mod offline;
mod overlay;
mod owned;
mod reads;
mod requests;
mod retain;
mod revert;
mod schema;
mod settings;
mod store;
mod streams;
mod undo;
mod worktrees;
