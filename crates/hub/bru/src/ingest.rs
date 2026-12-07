//! Files and commits in, as events.

use std::path::{Path, PathBuf};

use skra::{StreamId, Version, WriterId};
use spor::Store;

/// What an ingest did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ingested {
    /// Events the stream took.
    pub events: u32,
    /// Files that changed (made, edited or removed).
    pub files: u32,
    /// Files that were text and are bytes now.
    pub became_bytes: Vec<PathBuf>,
}

/// The writer of an outside tool (`outside:<tool>`).
pub fn outside_writer(_st: &mut Store, _tool: &str) -> villa::Result<WriterId> {
    Err(villa::Error::internal("outside_writer is not written yet"))
}

/// The writer of a commit (`git:<commit id>`).
pub fn git_writer(_st: &mut Store, _commit: gix::ObjectId) -> villa::Result<WriterId> {
    Err(villa::Error::internal("git_writer is not written yet"))
}

/// The files `paths` under `root`, as `writer`'s edits against the text of stream `s` at `seen`.
pub fn ingest_dir(
    _st: &mut Store,
    _s: StreamId,
    _root: &Path,
    _paths: &[PathBuf],
    _writer: WriterId,
    _seen: &Version,
) -> villa::Result<Ingested> {
    // the stub uses its helpers so that they are not dead code until the real code does
    let edits = crate::diff::char_edits(&crate::bytes::chars_of_bytes(&[]), &[]);
    let n: usize = edits
        .iter()
        .map(|e| e.pos + e.del.len() + e.ins.len())
        .sum();
    std::hint::black_box(n);
    Err(villa::Error::internal("ingest_dir is not written yet"))
}

/// The files of commit `c` as the git writer's edits against the stream now.
pub fn ingest_commit(
    _st: &mut Store,
    _s: StreamId,
    _repo: &gix::Repository,
    _c: gix::ObjectId,
) -> villa::Result<Ingested> {
    Err(villa::Error::internal("ingest_commit is not written yet"))
}
