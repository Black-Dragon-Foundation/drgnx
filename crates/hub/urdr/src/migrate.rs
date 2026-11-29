//! Migrations as data: `(version, sql)` batches applied in order under `BEGIN IMMEDIATE`, the version in `meta.schema`.

use crate::{Result, meta};
use rusqlite::Connection;

/// `meta.schema` as a number; 0 for a file without one.
pub(crate) fn schema(conn: &Connection) -> Result<u32> {
    Ok(meta(conn, "schema")?
        .and_then(|s| s.parse().ok())
        .unwrap_or(0))
}

/// A name for this incarnation of the file, made with it: a store made again after a reset is told from the one it
/// replaced, so a subscriber resyncs (data-flow design §8.5, `Resync{instance_changed}`).
pub fn new_instance() -> String {
    let nanos = stund::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{nanos:x}-{:x}", std::process::id())
}

/// The schema onto a file of none (`open_store` has deleted a file of any other schema first: no migrations before
/// launch), and the file's `instance`.
pub(crate) fn run(conn: &Connection, migrations: &[(u32, &str)]) -> Result<()> {
    conn.execute_batch("BEGIN IMMEDIATE")?;
    let applied = (|| -> Result<()> {
        conn.execute_batch(
            "create table if not exists meta(key text primary key, value text not null)",
        )?;
        let found = schema(conn)?;
        for (version, sql) in migrations.iter().filter(|m| m.0 > found) {
            conn.execute_batch(sql)?;
            conn.execute(
                "insert or replace into meta(key, value) values ('schema', ?1)",
                [version.to_string()],
            )?;
        }
        if meta(conn, "instance")?.is_none() {
            conn.execute(
                "insert into meta(key, value) values ('instance', ?1)",
                [new_instance()],
            )?;
        }
        Ok(())
    })();
    match applied {
        Ok(()) => Ok(conn.execute_batch("COMMIT")?),
        Err(e) => {
            crate::thread::rollback(conn);
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{Mode, StoreSpec, meta, open_readonly, open_store};
    use std::os::unix::fs::PermissionsExt;

    const M: &[(u32, &str)] = &[(1, "create table a(x);"), (2, "create table b(y);")];

    fn spec(path: &std::path::Path, migrations: &'static [(u32, &'static str)]) -> StoreSpec {
        StoreSpec {
            path: path.to_path_buf(),
            mode: Mode::ReadWrite {
                file_mode: 0o600,
                synchronous_full: true,
            },
            migrations,
        }
    }

    #[test]
    fn a_new_file_is_0600_wal_and_migrated() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("runtime.db");
        let conn = open_store(&spec(&file, M)).unwrap();
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let mode: String = conn
            .pragma_query_value(None, "journal_mode", |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        assert_eq!(meta(&conn, "schema").unwrap().as_deref(), Some("2"));
        conn.execute("insert into b values (1)", []).unwrap();
        // Opening again migrates nothing and keeps the data.
        drop(conn);
        let again = open_store(&spec(&file, M)).unwrap();
        assert_eq!(meta(&again, "schema").unwrap().as_deref(), Some("2"));
        let n: i64 = again
            .query_row("select count(*) from b", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
    }

    /// No migrations before launch: a file of another schema, older or newer, is deleted and made again, with a new
    /// `instance` and a `reset` note saying what it was; the read-only open of it is still the caller's to judge.
    #[test]
    fn a_file_of_another_schema_is_deleted_and_made_again_with_a_new_instance() {
        for found in ["1", "9"] {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("runtime.db");
            let first = open_store(&spec(&file, M)).unwrap();
            let instance = meta(&first, "instance").unwrap().expect("an instance");
            first.execute("insert into b values (1)", []).unwrap();
            first
                .execute("update meta set value = ?1 where key = 'schema'", [found])
                .unwrap();
            drop(first);
            assert_eq!(
                meta(&open_readonly(&file).unwrap(), "schema")
                    .unwrap()
                    .as_deref(),
                Some(found)
            );
            let again = open_store(&spec(&file, M)).unwrap();
            let n: i64 = again
                .query_row("select count(*) from b", [], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 0, "schema {found}: the old rows are gone");
            assert_eq!(meta(&again, "schema").unwrap().as_deref(), Some("2"));
            assert_ne!(
                meta(&again, "instance").unwrap().expect("an instance"),
                instance,
                "schema {found}: a new instance"
            );
            let note = meta(&again, "reset").unwrap().unwrap_or_default();
            assert!(note.contains(found), "{note}");
        }
    }

    #[test]
    fn a_file_of_the_same_schema_is_kept_with_its_instance() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("runtime.db");
        let first = open_store(&spec(&file, M)).unwrap();
        let instance = meta(&first, "instance").unwrap();
        drop(first);
        let again = open_store(&spec(&file, M)).unwrap();
        assert_eq!(meta(&again, "instance").unwrap(), instance);
        assert_eq!(meta(&again, "reset").unwrap(), None);
    }
}
