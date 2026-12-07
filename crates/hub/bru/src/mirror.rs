//! The `stream/<task>` mirror ref, and its push.

use skra::StreamId;
use spor::Store;

/// What a push did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pushed {
    /// No remote is named: the mirror stays in this repository.
    LocalOnly,
    /// The mirror ref went to this remote.
    Pushed { remote: String },
}

/// Updates `refs/heads/stream/<task_slug>` to a snapshot of stream `s` and no other ref.
pub fn mirror(
    _repo: &gix::Repository,
    _st: &mut Store,
    _s: StreamId,
    _task_slug: &str,
) -> villa::Result<gix::ObjectId> {
    Err(villa::Error::internal("mirror is not written yet"))
}

/// Pushes the mirror ref to `remote` (the setting `streams.mirror-remote`), after the repository's leak check.
pub fn push_mirror(
    _repo: &gix::Repository,
    _task_slug: &str,
    _remote: Option<&str>,
) -> villa::Result<Pushed> {
    Err(villa::Error::internal("push_mirror is not written yet"))
}
