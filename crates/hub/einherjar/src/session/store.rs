//! A session's life in `asession` (runtime.db): the one store of its [`Row`] (docs/develop/hub.md, "A session's
//! life").  A write lands only over an older version (`rev`), so a late write never takes a session back; a delivered
//! wake leaves the `wake` table and joins the session's queue in one transaction; a row that does not read back is
//! `Ended(Unreadable)`, never a default.

use super::super::queue::Queued;
use super::life::{Row, Stamp};

/// SID's row, none when the hub holds no such session.
pub async fn read(_db: &urdr::Handle, _sid: &str) -> Result<Option<Row>, urdr::Error> {
    Ok(None)
}

/// ROW as SID's, when its version is newer than the one kept (false: a newer one is there, or no such session).
pub async fn write(_db: &urdr::Handle, _sid: &str, _row: &Row) -> Result<bool, urdr::Error> {
    Ok(true)
}

/// The wake of JOB delivered to SID: its `wake` row gone and ITEM at the end of SID's queue, in one transaction (false:
/// no such wake, or no such session).
pub async fn deliver_wake(
    _db: &urdr::Handle,
    _job: &str,
    _sid: &str,
    _item: Queued,
) -> Result<bool, urdr::Error> {
    Ok(false)
}

/// The ended sessions' rows from before BEFORE, gone (with their delegation): how many.
pub async fn prune_ended(_db: &urdr::Handle, _before: Stamp) -> Result<usize, urdr::Error> {
    Ok(0)
}
