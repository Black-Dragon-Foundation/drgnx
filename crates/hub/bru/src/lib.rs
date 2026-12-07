//! bru (*bru*, a bridge): the git bridge of the streams.
//!
//! - Out: a stream's files as one git commit (`snapshot`), the `stream/<task>` mirror ref (`mirror`), and the push of that
//!   ref to the one remote the setting `streams.mirror-remote` names (`push_mirror`).
//! - In: files on disk and commits as events (`ingest_dir`, `ingest_commit`), diffed against the version the outside tool
//!   read, and the stream's files written back to disk (`materialise`).
//!
//! `bru` holds no state: the store's owner calls it. Docs: `docs/develop/git-bridge.md`.

mod bytes;
mod diff;
mod ingest;
mod materialise;
mod mirror;
mod snapshot;

pub use ingest::{Ingested, git_writer, ingest_commit, ingest_dir, outside_writer};
pub use materialise::{Written, materialise};
pub use mirror::{Pushed, mirror, push_mirror};
pub use snapshot::snapshot;
