//! Opening connections: read-only (never writes, never checkpoints) and read-write (created, WAL, migrated).

use crate::schema::{self, Cfg, Schema};
use crate::{Error, Result, migrate};
use rusqlite::{Connection, OpenFlags};
use std::path::{Path, PathBuf};
use std::time::Duration;

const BUSY: Duration = Duration::from_secs(5);

/// How long [`open_store_within`] sleeps between two looks at a file another connection holds.
const BUSY_POLL: Duration = Duration::from_millis(50);

pub enum Mode {
    ReadOnly,
    ReadWrite {
        file_mode: u32,
        synchronous_full: bool,
    },
    /// An existing file, read-write: never created, never migrated, journal mode untouched. A missing file is
    /// `Error::Missing`; a `meta.schema` other than `expect_schema` is `Error::Schema`, with nothing written.
    ReadWriteExisting {
        expect_schema: u32,
        synchronous_full: bool,
    },
    /// An existing file, read-write, for a tool that runs while the hub does not (the update's CLI): never created,
    /// never migrated, journal mode untouched. The spec's schema is the file's kind: a file of an older build (any
    /// number from 1 up to the chain's target, below its base too: a restore puts such a file back) is kept as it is,
    /// and a file with no number, or of a newer build than the chain's target, is not opened. A missing file is
    /// `Error::Missing`; the others are `Error::Schema`, with nothing written.
    Offline {
        synchronous_full: bool,
    },
}

pub struct StoreSpec {
    pub path: PathBuf,
    pub mode: Mode,
    /// The file's schema chain (`schema::open` makes, keeps or migrates the file by it). `None` only for
    /// `Mode::ReadOnly` and `Mode::ReadWriteExisting`, which never write a schema.
    pub schema: Option<&'static Schema>,
}

/// Percent-encode what a SQLite URI filename treats specially.
fn uri_path(path: &Path) -> String {
    let mut out = String::from("file:");
    for c in path.to_string_lossy().chars() {
        match c {
            '%' | '?' | '#' => out.push_str(&format!("%{:02X}", c as u32)),
            _ => out.push(c),
        }
    }
    out.push_str("?mode=ro");
    out
}

/// A read-only connection (`file:PATH?mode=ro`). Closing it last never checkpoints the WAL.
pub fn open_readonly(path: &Path) -> Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(uri_path(path), flags)?;
    conn.busy_timeout(BUSY)?;
    Ok(conn)
}

/// A connection to the made file at PATH that only maintains it: the store's sync thread checkpoints the WAL on it, so
/// the disk's flush is that thread's wait and never the owner thread's. Nothing is created, migrated or written but by
/// the checkpoint.
pub(crate) fn open_maintenance(path: &Path) -> Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags)?;
    conn.busy_timeout(BUSY)?;
    Ok(conn)
}

/// A connection to the file at PATH (made already, empty) for a database written once and shipped, never opened as a
/// store: no rollback journal, no sync, no WAL, so the one file is the whole database (a vector pack). The caller makes
/// its schema; dropping the connection closes it.
pub fn open_scratch(path: &Path) -> Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags)?;
    conn.busy_timeout(BUSY)?;
    conn.query_row("pragma journal_mode = off", [], |_| Ok(()))?;
    conn.execute_batch("pragma synchronous = off")?;
    Ok(conn)
}

/// A connection to the file at PATH, made when it is missing, with SQLite's own journal: a test fixture's database,
/// seeded by [`run_script`] and read by a hub or by [`query_json`]. Never a store of the hub's.
pub fn open_fixture(path: &Path) -> Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags)?;
    conn.busy_timeout(BUSY)?;
    Ok(conn)
}

/// The statements of SQL run on CONN, in one batch (a fixture's schema and rows).
pub fn run_script(conn: &Connection, sql: &str) -> Result<()> {
    conn.execute_batch(sql)?;
    Ok(())
}

/// The value of `meta` key KEY on CONN is VALUE now (the key is made when it is not there): a store's own count, such as
/// the job store's owner epoch, kept beside its schema number.
pub fn set_meta(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "insert into meta(key, value) values (?1, ?2) on conflict(key) do update set value = excluded.value",
        [key, value],
    )?;
    Ok(())
}

/// SQL's rows as JSON: an array of arrays, each value an integer, a real, a string or null (a blob as null).
pub fn query_json(conn: &Connection, sql: &str) -> Result<serde_json::Value> {
    use rusqlite::types::ValueRef;
    use serde_json::{Value, json};
    let mut st = conn.prepare(sql)?;
    let n = st.column_count();
    let rows = st.query_map([], |r| {
        (0..n)
            .map(|i| {
                Ok(match r.get_ref(i)? {
                    ValueRef::Integer(x) => json!(x),
                    ValueRef::Real(x) => json!(x),
                    ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
                    ValueRef::Null | ValueRef::Blob(_) => Value::Null,
                })
            })
            .collect::<rusqlite::Result<Vec<Value>>>()
            .map(Value::Array)
    })?;
    Ok(Value::Array(rows.collect::<rusqlite::Result<_>>()?))
}

/// Open per `spec`: a read-only connection, or a read-write one (file created with `file_mode`, WAL, migrated).
pub fn open_store(b: &saman::Blocking, spec: &StoreSpec) -> Result<Connection> {
    open_store_within(b, spec, BUSY)
}

/// [`open_store`] that waits BUSY for a file another connection holds (the bound of the schema's own work: its make and
/// its steps). A wait that ran out is [`Error::Busy`], naming the store and the wait: nothing was written.
pub fn open_store_within(
    b: &saman::Blocking,
    spec: &StoreSpec,
    busy: Duration,
) -> Result<Connection> {
    let (file_mode, synchronous_full) = match spec.mode {
        Mode::ReadOnly => return open_readonly(&spec.path),
        Mode::ReadWriteExisting {
            expect_schema,
            synchronous_full,
        } => return open_existing(b, &spec.path, expect_schema, synchronous_full),
        // the stub of the batch's red: the code follows
        Mode::Offline { .. } => return Err(Error::Missing),
        Mode::ReadWrite {
            file_mode,
            synchronous_full,
        } => (file_mode, synchronous_full),
    };
    let Some(chain) = spec.schema else {
        return Err(Error::Io(std::io::Error::other(
            "a read-write store needs its schema",
        )));
    };
    let install = schema::install(&spec.path);
    // SQLite itself waits for nothing: a held file is seen at once, and the wait is this loop's, on `stund`'s clock (a
    // test moves a `stund::Manual` past the bound and sees the typed exit with no real wait)
    let cfg = Cfg {
        file_mode,
        synchronous_full,
        busy: Duration::ZERO,
    };
    let began = stund::now();
    let opened = loop {
        match schema::open_with(b, chain, &spec.path, &install, cfg) {
            Err(e) if crate::is_busy(&e) => {
                let waited = stund::now().saturating_sub(began);
                // a file another connection holds past the wait is the typed `Busy`, naming the store and the wait
                if waited >= busy {
                    return Err(Error::Busy {
                        store: chain.file.to_string(),
                        waited: busy,
                    });
                }
                stund::sleep_blocking(BUSY_POLL.min(busy - waited));
            }
            done => break done?,
        }
    };
    match opened {
        (Some(conn), _) => Ok(conn),
        (None, opened) => Err(Error::Refused(format!(
            "{} at {}: {opened:?}",
            chain.file,
            spec.path.display()
        ))),
    }
}

/// An existing file, read-write, of exactly schema `expect`. Nothing is created, migrated or written: the schema is
/// read first, and a mismatch closes the connection untouched.
fn open_existing(
    b: &saman::Blocking,
    path: &Path,
    expect: u32,
    synchronous_full: bool,
) -> Result<Connection> {
    // No SQLITE_OPEN_CREATE: a file that vanishes between the check and the open is `Missing` too.
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let missing = |e: rusqlite::Error| match e {
        rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::CannotOpen => {
            if eitri::fs::present(b, path) {
                Error::Sqlite(e)
            } else {
                Error::Missing
            }
        }
        e => Error::Sqlite(e),
    };
    if !eitri::fs::present(b, path) {
        return Err(Error::Missing);
    }
    let conn = Connection::open_with_flags(path, flags).map_err(missing)?;
    conn.busy_timeout(BUSY)?;
    let found = migrate::schema(&conn)?;
    if found != expect {
        return Err(Error::Schema { found });
    }
    conn.pragma_update(
        None,
        "synchronous",
        if synchronous_full { "FULL" } else { "NORMAL" },
    )?;
    Ok(conn)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(path: PathBuf, expect_schema: u32) -> StoreSpec {
        StoreSpec {
            path,
            mode: Mode::ReadWriteExisting {
                expect_schema,
                synchronous_full: false,
            },
            schema: None,
        }
    }

    static R: Schema = Schema::once("r.db", || "create table t(x);".into());

    /// `pragma synchronous` of CONN: 1 NORMAL, 2 FULL.
    fn sync_of(conn: &Connection) -> i64 {
        conn.query_row("pragma synchronous", [], |r| r.get(0))
            .unwrap()
    }

    /// `synchronous` is a setting of the connection, not of the file: a store that starts on a file already made (the
    /// usual start) runs at the level its owner asked for, as one that made or migrated the file does. A derived store's
    /// `NORMAL` is no fsync at each commit; a source store's `FULL` stays.
    #[test]
    fn a_kept_file_gets_the_owners_sync_level_at_every_open() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            for (name, full) in [("derived.db", false), ("source.db", true)] {
                let file = dir.path().join(name);
                let spec = || StoreSpec {
                    path: file.clone(),
                    mode: Mode::ReadWrite {
                        file_mode: 0o600,
                        synchronous_full: full,
                    },
                    schema: Some(&R),
                };
                let want = if full { 2 } else { 1 };
                let made = open_store(b, &spec()).unwrap();
                assert_eq!(sync_of(&made), want, "{name}: the file just made");
                drop(made);
                for round in 0..2 {
                    let kept = open_store(b, &spec()).unwrap();
                    assert_eq!(sync_of(&kept), want, "{name}: kept file, open {round}");
                }
            }
        })
        .unwrap();
    }

    /// A store opened right after the last connection to it closed (the close checkpoints and removes the WAL): the open
    /// never sees a lock. The order is the test's: `shutdown` returns when the store thread has closed its connection, so
    /// no step waits on SQLite's busy timeout (a fixed real-time wait, which a loaded machine overruns; the open of a
    /// file that is still closing is bounded by that timeout and is not tested by a race).
    #[test]
    fn an_open_after_the_last_connection_closed_never_sees_a_lock() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("r.db");
            let spec = || StoreSpec {
                path: file.clone(),
                mode: Mode::ReadWrite {
                    file_mode: 0o600,
                    synchronous_full: true,
                },
                schema: Some(&R),
            };
            for round in 0..200 {
                let (store, h) = crate::Store::spawn(b, spec()).unwrap();
                saman::block_on_current(
                    h.write(|c| Ok(c.execute("insert into t values (1)", [])?)),
                )
                .unwrap();
                drop(h);
                // stopped and joined: its thread closed the connection (checkpoint, WAL removed) before we open
                store.shutdown();
                if let Err(e) = open_store(b, &spec()) {
                    panic!("round {round}: the open failed: {e}");
                }
            }
        })
        .unwrap();
    }

    /// A file another connection holds past the open's wait is the typed `Busy` error that names the store and the wait,
    /// with nothing written: the wait is the test's (100 ms), never SQLite's default 5 s. The holder is a second
    /// connection with a write open, in this test's own thread, so no step waits on a clock but SQLite's own bound.
    #[test]
    fn a_held_file_past_the_wait_is_the_typed_busy_error() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("r.db");
            let holder = Connection::open(&file).unwrap();
            holder
                .execute_batch("pragma journal_mode=wal; begin immediate; create table held(x);")
                .unwrap();
            let spec = StoreSpec {
                path: file.clone(),
                mode: Mode::ReadWrite {
                    file_mode: 0o600,
                    synchronous_full: true,
                },
                schema: Some(&R),
            };
            let wait = Duration::from_millis(100);
            let err = open_store_within(b, &spec, wait).unwrap_err();
            assert!(
                matches!(&err, Error::Busy { store, waited } if store == "r.db" && *waited == wait),
                "{err:?}"
            );
            assert!(crate::is_busy(&err), "a busy open reads as busy");
            // the holder lets go: the same open now works
            holder.execute_batch("rollback").unwrap();
            drop(holder);
            assert!(open_store_within(b, &spec, wait).is_ok());
        })
        .unwrap();
    }

    /// The open's 5 s wait is `stund`'s: on a `Manual` clock the open of a held file ends with the typed `Busy` when the
    /// test moves the clock past the bound, with no real wait (a real wait would take 5 s: the test would time out).
    #[test]
    fn the_busy_wait_is_the_clocks_not_the_real_time() {
        saman::entry(|b2| {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("r.db");
            let holder = Connection::open(&file).unwrap();
            holder
                .execute_batch("pragma journal_mode=wal; begin immediate; create table held(x);")
                .unwrap();
            let spec = StoreSpec {
                path: file,
                mode: Mode::ReadWrite {
                    file_mode: 0o600,
                    synchronous_full: true,
                },
                schema: Some(&R),
            };
            let clock = stund::Manual::default();
            let opener = {
                let clock = clock.clone();
                saman::spawn_thread("busy-open", move |b| {
                    stund::set_thread_clock(Some(std::sync::Arc::new(clock)));
                    open_store(b, &spec).unwrap_err()
                })
                .unwrap()
            };
            // the opener found the file held and sleeps on the clock
            skuld::wait_until("the open waits on the clock", 10, || {
                (clock.sleepers() == 1).then_some(())
            });
            clock.advance(BUSY);
            let err = saman::join(b2, opener).unwrap();
            assert!(
                matches!(&err, Error::Busy { store, waited } if store == "r.db" && *waited == BUSY),
                "{err:?}"
            );
        })
        .unwrap();
    }

    /// A chain with two known numbers: 5 (its base) and 6 (its target, by one step).
    static TWO: Schema = Schema {
        file: "two.db",
        place: schema::Place::One(schema::Root::State, "two.db"),
        class: schema::Class::Live,
        number: schema::NumberIn::Meta,
        base: 5,
        create: || "create table t(x);".into(),
        steps: &[schema::Step {
            to: 6,
            up: schema::Up::Sql("create table u(x);"),
            foreign_keys_off: false,
        }],
        refill: schema::Refill::None,
    };

    fn offline(path: PathBuf) -> StoreSpec {
        StoreSpec {
            path,
            mode: Mode::Offline {
                synchronous_full: true,
            },
            schema: Some(&TWO),
        }
    }

    fn file_at(file: &Path, number: u32) {
        let c = Connection::open(file).unwrap();
        c.execute_batch(&format!(
            "create table meta(key text primary key, value text not null);
             insert into meta values ('schema', '{number}');"
        ))
        .unwrap();
    }

    /// The update's CLI writes into a file of the number it has, which may be an older build's (put back by `update
    /// --back`): a number up to the chain's target opens read-write and is never migrated (one below the chain's base
    /// too); a file of a newer build, a file with no number and a missing file are typed refusals with nothing created
    /// or written.
    #[test]
    fn offline_keeps_a_file_of_an_older_number_and_refuses_the_rest() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("two.db");
            assert!(matches!(
                open_store(b, &offline(file.clone())),
                Err(Error::Missing)
            ));
            assert!(!eitri::fs::present(b, &file), "never created");
            file_at(&file, 7);
            let before = eitri::fs::read(b, &file).unwrap();
            assert!(matches!(
                open_store(b, &offline(file.clone())),
                Err(Error::Schema { found: 7 })
            ));
            assert_eq!(eitri::fs::read(b, &file).unwrap(), before, "never written");
            Connection::open(&file)
                .unwrap()
                .execute("delete from meta where key = 'schema'", [])
                .unwrap();
            assert!(matches!(
                open_store(b, &offline(file.clone())),
                Err(Error::Schema { found: 0 })
            ));
            // below the chain's base (5): kept as it is, and writable (no step ran: there is no table `u`)
            Connection::open(&file)
                .unwrap()
                .execute("insert into meta values ('schema', '4')", [])
                .unwrap();
            let conn = open_store(b, &offline(file.clone())).unwrap();
            conn.execute("insert into meta values ('x', 'y')", [])
                .unwrap();
            let n: i64 = conn
                .query_row(
                    "select count(*) from sqlite_schema where name = 'u'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 0, "never migrated");
            let schema: String = conn
                .query_row("select value from meta where key = 'schema'", [], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(schema, "4");
        })
        .unwrap();
    }

    #[test]
    fn read_write_existing_never_creates_or_migrates() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("work.db");
            // Missing: refused, and nothing is created.
            assert!(matches!(
                open_store(b, &spec(file.clone(), 6)),
                Err(Error::Missing)
            ));
            assert!(!eitri::fs::present(b, &file));
            // Schema 5: refused, bytes unchanged.
            {
                let c = Connection::open(&file).unwrap();
                c.execute_batch(
                    "create table meta(key text primary key, value text);
                 insert into meta values ('schema', '5');",
                )
                .unwrap();
            }
            let before = eitri::fs::read(b, &file).unwrap();
            assert!(matches!(
                open_store(b, &spec(file.clone(), 6)),
                Err(Error::Schema { found: 5 })
            ));
            assert_eq!(eitri::fs::read(b, &file).unwrap(), before);
            // Schema 6: opens read-write, and the data is writable.
            Connection::open(&file)
                .unwrap()
                .execute("update meta set value = '6' where key = 'schema'", [])
                .unwrap();
            let conn = open_store(b, &spec(file, 6)).unwrap();
            conn.execute("insert into meta values ('x', 'y')", [])
                .unwrap();
        })
        .unwrap();
    }
}
