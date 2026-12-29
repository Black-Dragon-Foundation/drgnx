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
#[cfg(any(test, feature = "test-hooks"))]
mod materialise;
mod mirror;
#[cfg(any(test, feature = "test-hooks"))]
mod snapshot;
mod top;

// tests of the whole bridge, which also call the four functions that no product code may call
#[cfg(test)]
extern crate self as bru;
#[cfg(test)]
mod bridge_tests;

use std::path::{Component, Path};

pub use ingest::{
    By, Ingested, git_writer, ingest_dir, ingest_files, outside_writer, take_disk_dir,
    take_disk_files,
};
pub use mirror::{Pushed, push_mirror};
// no product code can name these: the dev-dependencies of the crates whose tests call them turn the feature on
pub use top::Top;
#[cfg(any(test, feature = "test-hooks"))]
pub use {
    ingest::ingest_commit, materialise::Written, materialise::materialise, mirror::mirror,
    snapshot::snapshot,
};

/// An error of another crate as a `villa::Error` that names what failed.
pub(crate) fn io_err<E: std::error::Error + Send + Sync + 'static>(
    what: &'static str,
) -> impl FnOnce(E) -> villa::Error {
    move |e| villa::Error::io(what).with_source(e)
}

/// A path that names a file under a root: relative, with no `.`, `..` or empty part.
pub(crate) fn plain(path: &Path) -> villa::Result<()> {
    let ok = path.components().next().is_some()
        && path.components().all(|c| matches!(c, Component::Normal(_)));
    if ok {
        Ok(())
    } else {
        Err(villa::Error::invalid(format!(
            "{}: not a plain relative path",
            path.display()
        )))
    }
}
