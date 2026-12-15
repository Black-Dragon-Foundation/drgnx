//! The owner on a system with no file events (not a v1 target): every watch is refused.

use super::Sub;

pub(super) struct Owner;

impl Owner {
    pub(super) fn start() -> villa::Result<Owner> {
        Err(villa::Error::unavailable(
            "File watches are not supported on this system.",
        ))
    }

    pub(super) fn add(&self, _sub: Sub) -> villa::Result<u64> {
        Err(villa::Error::unavailable(
            "File watches are not supported on this system.",
        ))
    }

    pub(super) fn sync(&self) {}

    pub(super) fn flush(&self) {}

    pub(super) fn remove(&self, _id: u64) {}
}
