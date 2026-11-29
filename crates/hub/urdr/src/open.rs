//! Opening connections: read-only (never writes, never checkpoints) and read-write (created, WAL, migrated).

use crate::{Error, Result, migrate};
use rusqlite::{Connection, OpenFlags};
use std::path::{Path, PathBuf};
use std::time::Duration;

const BUSY: Duration = Duration::from_secs(5);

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
}

pub struct StoreSpec {
    pub path: PathBuf,
    pub mode: Mode,
    /// `(version, sql)` in ascending version order; each batch runs once, under `BEGIN IMMEDIATE`.
    pub migrations: &'static [(u32, &'static str)],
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
pub fn open_store(spec: &StoreSpec) -> Result<Connection> {
    let (file_mode, synchronous_full) = match spec.mode {
        Mode::ReadOnly => return open_readonly(&spec.path),
        Mode::ReadWriteExisting {
            expect_schema,
            synchronous_full,
        } => return open_existing(&spec.path, expect_schema, synchronous_full),
        Mode::ReadWrite {
            file_mode,
            synchronous_full,
        } => (file_mode, synchronous_full),
    };
    let known = spec.migrations.last().map_or(0, |m| m.0);
    // No migrations before launch: a file of another schema is deleted before it is opened (the one decision, here, for
    // every store), and made again below
    let reset = reset_on_mismatch(&spec.path, known)?;
    if !spec.path.exists() {
        // a taken name is fine: another opener made it first
        eitri::create_new(&spec.path, file_mode)?;
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(&spec.path, flags)?;
    conn.busy_timeout(BUSY)?;
    conn.pragma_update(None, "journal_mode", "wal")?;
    conn.pragma_update(
        None,
        "synchronous",
        if synchronous_full { "FULL" } else { "NORMAL" },
    )?;
    migrate::run(&conn, spec.migrations)?;
    if let Some(found) = reset {
        // what `ratatoskr doctor` names: the store was made again, and from which schema
        conn.execute(
            "insert or replace into meta(key, value) values ('reset', ?1)",
            [format!("schema {found} to {known}")],
        )?;
    }
    Ok(conn)
}

fn reset_on_mismatch(path: &Path, known: u32) -> Result<Option<u32>> {
    reset_unless_schema(path, known, "meta")
}

/// The file at PATH of a schema other than KNOWN, older or newer, is deleted with its `-wal` and `-shm` (never opened for
/// writing, never kept aside); the schema it had is returned. The schema is the `schema` row of the key-value table
/// VERSIONS (`meta`; `work.db` keeps it in `kv`). A missing file, an empty one and one of KNOWN are left. The one place
/// that decides a reset, for `open_store` and for the graph writer's file (`norn::schema::open_rule`).
pub fn reset_unless_schema(path: &Path, known: u32, versions: &str) -> Result<Option<u32>> {
    if !path.exists() {
        return Ok(None);
    }
    let conn = open_readonly(path)?;
    let found = match conn.query_row(
        &format!("select value from {versions} where key = 'schema'"),
        [],
        |r| r.get::<_, String>(0),
    ) {
        Ok(v) => v.trim().parse().unwrap_or(0),
        Err(rusqlite::Error::QueryReturnedNoRows) => 0,
        Err(rusqlite::Error::SqliteFailure(_, Some(m))) if m.starts_with("no such table") => 0,
        Err(e) => return Err(e.into()),
    };
    drop(conn);
    if found == 0 || found == known {
        return Ok(None);
    }
    for ext in ["", "-wal", "-shm"] {
        let mut name = path.as_os_str().to_owned();
        name.push(ext);
        match std::fs::remove_file(&name) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    tracing::warn!(
        path = %path.display(),
        found,
        known,
        "a database of another schema was deleted and is made again (no migrations before launch)"
    );
    Ok(Some(found))
}

/// An existing file, read-write, of exactly schema `expect`. Nothing is created, migrated or written: the schema is
/// read first, and a mismatch closes the connection untouched.
fn open_existing(path: &Path, expect: u32, synchronous_full: bool) -> Result<Connection> {
    // No SQLITE_OPEN_CREATE: a file that vanishes between the check and the open is `Missing` too.
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let missing = |e: rusqlite::Error| match e {
        rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::CannotOpen => {
            if path.exists() {
                Error::Sqlite(e)
            } else {
                Error::Missing
            }
        }
        e => Error::Sqlite(e),
    };
    if !path.exists() {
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
            migrations: &[],
        }
    }

    /// The step of a read-write open (`open_store`'s own order) that failed, and how: none when every step passed.
    fn open_steps(path: &Path, migrations: &[(u32, &str)]) -> Option<(&'static str, String)> {
        let code = |e: &rusqlite::Error| match e {
            rusqlite::Error::SqliteFailure(f, m) => {
                format!("{} {:?} {m:?}", f.extended_code, f.code)
            }
            e => e.to_string(),
        };
        let err = |step: &'static str, e: &rusqlite::Error| Some((step, code(e)));
        let ro = match open_readonly(path) {
            Ok(c) => c,
            Err(Error::Sqlite(e)) => return err("read-only open", &e),
            Err(e) => return Some(("read-only open", e.to_string())),
        };
        if let Err(e) = migrate::schema(&ro) {
            return Some(("read-only schema read", format!("{e:?}")));
        }
        drop(ro);
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let rw = match Connection::open_with_flags(path, flags) {
            Ok(c) => c,
            Err(e) => return err("read-write open", &e),
        };
        if let Err(e) = rw.busy_timeout(BUSY) {
            return err("busy timeout", &e);
        }
        if let Err(e) = rw.pragma_update(None, "journal_mode", "wal") {
            return err("journal_mode", &e);
        }
        if let Err(e) = rw.pragma_update(None, "synchronous", "FULL") {
            return err("synchronous", &e);
        }
        if let Err(e) = migrate::run(&rw, migrations) {
            return Some(("migrate", format!("{e:?}")));
        }
        None
    }

    /// A store opened while the last connection to it is still closing (a hub started while the old one ends: the old
    /// store thread is told to stop and not waited for). Every step of the open waits on the busy timeout; none fails
    /// with "database is locked" (the install proptest's reopen in mrg-h6).
    #[test]
    fn an_open_while_the_last_connection_closes_waits_for_it() {
        const M: &[(u32, &str)] = &[(1, "create table t(x);")];
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("r.db");
        let spec = || StoreSpec {
            path: file.clone(),
            mode: Mode::ReadWrite {
                file_mode: 0o600,
                synchronous_full: true,
            },
            migrations: M,
        };
        saman::block_on_current(async {
            for round in 0..200 {
                let (store, h) = crate::Store::spawn(spec()).unwrap();
                h.write(|c| Ok(c.execute("insert into t values (1)", [])?))
                    .await
                    .unwrap();
                drop(h);
                // stopped, not joined: its thread closes the connection (checkpoint, WAL removed) while we open
                drop(store);
                if let Some((step, e)) = open_steps(&file, M) {
                    panic!("round {round}: {step} failed: {e}");
                }
            }
        });
    }

    #[test]
    fn read_write_existing_never_creates_or_migrates() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("work.db");
        // Missing: refused, and nothing is created.
        assert!(matches!(
            open_store(&spec(file.clone(), 6)),
            Err(Error::Missing)
        ));
        assert!(!file.exists());
        // Schema 5: refused, bytes unchanged.
        {
            let c = Connection::open(&file).unwrap();
            c.execute_batch(
                "create table meta(key text primary key, value text);
                 insert into meta values ('schema', '5');",
            )
            .unwrap();
        }
        let before = std::fs::read(&file).unwrap();
        assert!(matches!(
            open_store(&spec(file.clone(), 6)),
            Err(Error::Schema { found: 5 })
        ));
        assert_eq!(std::fs::read(&file).unwrap(), before);
        // Schema 6: opens read-write, and the data is writable.
        Connection::open(&file)
            .unwrap()
            .execute("update meta set value = '6' where key = 'schema'", [])
            .unwrap();
        let conn = open_store(&spec(file, 6)).unwrap();
        conn.execute("insert into meta values ('x', 'y')", [])
            .unwrap();
    }
}
