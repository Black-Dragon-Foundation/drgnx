//! A stream's files as a git commit.

use skra::StreamId;
use spor::Store;

/// A commit whose tree is the files of stream `s`, byte for byte, with `parent` as its parent. No ref is touched.
pub fn snapshot(
    _repo: &gix::Repository,
    _st: &mut Store,
    _s: StreamId,
    _parent: Option<gix::ObjectId>,
    _msg: &str,
) -> villa::Result<gix::ObjectId> {
    Err(villa::Error::internal("snapshot is not written yet"))
}
