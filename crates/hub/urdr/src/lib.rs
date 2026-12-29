//! urdr: a small SQLite store.
//!
//! One thread owns the connection(s) and runs closures sent over a bounded channel, so SQLite never runs on an async
//! worker (`thread`). Read-only connections never checkpoint (`open`). A store has one schema chain (`schema`): a file
//! is made, kept, migrated forward after a backup, or made again with a new `meta.instance`; a source store that a
//! rebuild would empty is refused at hub start. The public API carries no application types.
//!
//! [`graph`] is the graph store of `work.db` schema 7 (docs/develop/store.md). The graph layer is generic: kinds, link
//! names and policy are the caller's.

mod cuts;
pub mod disk;
pub mod graph;
mod keeper;
mod lease;
#[cfg(test)]
mod log_tests;
mod migrate;
mod open;
pub mod outbox;
mod owned;
pub mod pressure;
pub mod readers;
mod reopen;
pub mod req;
mod running;
pub mod schema;
mod serve;
pub mod sql;
pub mod state;
mod sync;
mod thread;
pub mod version;
#[cfg(feature = "test-hooks")]
pub mod wait;
mod wal;
pub mod writes;
#[cfg(test)]
mod writes_tests;

use std::fmt;

pub use lease::{Lease, holder as lease_holder, take as take_lease, wait_free as wait_lease_free};
pub use migrate::new_instance;
pub use open::{
    Mode, StoreSpec, open_probe, open_readonly, open_scratch, open_store, open_store_within,
    query_json, run_script, seed, seed_into, set_meta,
};
#[cfg(any(test, feature = "test-support"))]
pub use open::{open_fixture, open_memory};
pub use owned::{Cut, Owned, ReadLane, open_owned};
pub use reopen::Reopen;
pub use rusqlite::types::{FromSql, Value};
pub use rusqlite::{Connection, Row, Transaction, params_from_iter};
/// A store thread's stop, asked without the runtime (the hub's forced end): [`saman::owner::Stopper`].
pub use saman::owner::Stopper;
pub use schema::Schema;
pub use state::StoreState;
pub use thread::{Handle, Lane, QUEUE, READERS, Store, Version};
pub use writes::{OnAcks, OnFail, OpenOutcome, OpenRule, Seq, Writes};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    Sqlite(rusqlite::Error),
    Io(std::io::Error),
    /// The linked SQLite is older than the caller requires.
    SqliteTooOld {
        have: i32,
        need: i32,
    },
    /// A write was asked of a read-only store.
    ReadOnly,
    /// The store thread is gone (shut down, or a request was dropped unanswered).
    Closed,
    /// The closure panicked on the store thread.
    Panicked,
    /// `Mode::Offline` or [`seed_into`]: the file does not exist.
    Missing,
    /// [`seed`]: a file stands at the path already (PATH); nothing was written.
    Exists(String),
    /// `Mode::Offline`: `meta.schema` is no number, or one above the schema's target; nothing was written.
    Schema {
        found: u32,
    },
    /// A write closure asked for a rollback with an error of its own, which the caller keeps.
    Aborted,
    /// The schema manager refused the store: it does not serve, nothing was written (`schema::Opened::Refused`).
    Refused(String),
    /// The open waited WAITED for the file of STORE, which another connection (in this or another process) held. Nothing
    /// was written. Not tried again: the hub lock lets one hub run, and the locks of an ended process are gone, so a
    /// start that meets it has a real fault to report.
    Busy {
        store: String,
        waited: std::time::Duration,
    },
    /// A writer in another process holds the file's lease (`<file>.writer`; HOLDER: its PID as the lock file names it,
    /// empty when it names none): a second writer does not open. Nothing was written. (A holder in this process is
    /// waited for, never refused.)
    Leased {
        file: String,
        holder: String,
    },
    /// The write's group was not committed (TEXT: why; BUSY: the database was busy or locked): nothing of it was
    /// written, and a retry may succeed.
    Group {
        text: String,
        busy: bool,
    },
    /// The store ended after a group failed (`OnFail::EndStore`): what failed. Nothing of that group was written; the
    /// owner opens the store again.
    Ended(String),
    /// Another file, or none, stood at the store's path when the write's group began: it was not written. The store
    /// opened the new file; a retry writes there.
    Replaced,
    /// The store's queue is full: a write that never waits (a post, a handed-over write) was refused.
    Full,
    /// The owner's opening rule says the file is not ready (its text): nothing was written; the next group runs the rule
    /// again.
    NotReady(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Sqlite(e) => write!(f, "sqlite: {e}"),
            Error::Io(e) => write!(f, "io: {e}"),
            Error::SqliteTooOld { have, need } => {
                write!(f, "SQLite {have} is older than the required {need}")
            }
            Error::ReadOnly => write!(f, "the store is read-only"),
            Error::Closed => write!(f, "the store is closed"),
            Error::Panicked => write!(f, "a store closure panicked"),
            Error::Missing => write!(f, "the database file does not exist"),
            Error::Exists(path) => write!(f, "{path} exists already: a seed makes only a new file"),
            Error::Schema { found } => {
                write!(f, "the database is schema {found}, not the expected one")
            }
            Error::Aborted => write!(f, "the write was rolled back"),
            Error::Refused(why) => write!(f, "the store is refused: {why}"),
            Error::Busy { store, waited } => write!(
                f,
                "{store} is held by another connection: the open waited {} ms for it",
                waited.as_millis()
            ),
            Error::Leased { file, holder } if holder.is_empty() => write!(
                f,
                "{file} has a writer in another process: a second one does not open"
            ),
            Error::Leased { file, holder } => write!(
                f,
                "{file} has a writer in process {holder}: a second one does not open"
            ),
            Error::Group { text, .. } => {
                write!(f, "the write was not committed ({text}); retry")
            }
            Error::Ended(what) => write!(f, "the store ended: {what}"),
            Error::Replaced => write!(
                f,
                "another file stood at the store's path: the write was not written; retry"
            ),
            Error::Full => write!(f, "the store's queue is full"),
            Error::NotReady(text) => f.write_str(text),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Sqlite(e) => Some(e),
            Error::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::Sqlite(e)
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<eitri::FsError> for Error {
    fn from(e: eitri::FsError) -> Self {
        match e {
            eitri::FsError::Io(e) => Error::Io(e),
            other => Error::Io(std::io::Error::other(other.to_string())),
        }
    }
}

/// SQLite's own error type, for callers that convert it (`From<SqliteError>`).
pub use rusqlite::Error as SqliteError;

/// Whether `e` is SQLite saying the database is busy or locked (another writer held it past the busy timeout).
pub fn is_busy(e: &Error) -> bool {
    matches!(e, Error::Busy { .. } | Error::Group { busy: true, .. })
        || matches!(
            e,
            Error::Sqlite(rusqlite::Error::SqliteFailure(f, _))
                if matches!(f.code, rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
        )
}

/// The bytes SQLite has given out and not got back, for all connections of this process: its own number. The bundled
/// SQLite keeps it (its default); a build that does not says 0.
pub fn memory_used() -> u64 {
    // SAFETY: it reads SQLite's own counter, under SQLite's own lock.
    let bytes = unsafe { rusqlite::ffi::sqlite3_memory_used() };
    u64::try_from(bytes).unwrap_or(0)
}

/// `sqlite3_libversion_number()` of the linked (bundled) SQLite, e.g. 3051003.
pub fn sqlite_version_number() -> i32 {
    rusqlite::version_number()
}

/// Whether SQLite version number N (`sqlite3_libversion_number()`) has the WAL-reset corruption fix: 3.51.3,
/// 3.50.7 and 3.44.6 carry it, as does every release after 3.51.
pub fn wal_reset_fixed(n: i32) -> bool {
    let (minor, patch) = (n / 1000 % 1000, n % 1000);
    n / 1_000_000 > 3
        || (n / 1_000_000 == 3
            && match minor {
                44 => patch >= 6,
                50 => patch >= 7,
                51 => patch >= 3,
                m => m > 51,
            })
}

/// Refuse when the linked SQLite is older than `min`.
pub fn check_floor(min: i32) -> Result<()> {
    let have = sqlite_version_number();
    if have < min {
        return Err(Error::SqliteTooOld { have, need: min });
    }
    Ok(())
}

/// One value of the `meta(key, value)` table, `None` when the key (or the table) is absent.
pub fn meta(conn: &Connection, key: &str) -> Result<Option<String>> {
    match conn.query_row("select value from meta where key = ?1", [key], |r| r.get(0)) {
        Ok(v) => Ok(Some(v)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(rusqlite::Error::SqliteFailure(_, Some(m))) if m.starts_with("no such table") => {
            Ok(None)
        }
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_wal_reset_fix_is_judged_by_release() {
        for (n, fixed) in [
            (3_051_002, false),
            (3_051_003, true),
            (3_050_006, false),
            (3_050_007, true),
            (3_044_005, false),
            (3_044_006, true),
            (3_045_000, false),
            (3_053_002, true),
        ] {
            assert_eq!(crate::wal_reset_fixed(n), fixed, "{n}");
        }
        assert!(crate::wal_reset_fixed(crate::sqlite_version_number()));
    }

    #[test]
    fn floor_check() {
        assert!(crate::check_floor(3051003).is_ok());
        assert!(crate::check_floor(99999999).is_err());
    }
}
