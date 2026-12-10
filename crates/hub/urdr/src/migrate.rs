//! The number a file carries and the name of its incarnation. The steps and the policy are `schema`'s.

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

#[cfg(test)]
mod tests {
    use crate::{Mode, Schema, StoreSpec, meta, open_store};
    use std::os::unix::fs::PermissionsExt;

    static S: Schema = Schema::once("runtime.db", || {
        "create table a(x); create table b(y);".into()
    });

    fn spec(path: &std::path::Path) -> StoreSpec {
        StoreSpec {
            path: path.to_path_buf(),
            mode: Mode::ReadWrite {
                file_mode: 0o600,
                synchronous_full: true,
            },
            schema: Some(&S),
        }
    }

    #[test]
    fn a_new_file_is_0600_wal_and_made() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("runtime.db");
            let conn = open_store(b, &spec(&file)).unwrap();
            assert_eq!(
                eitri::fs::metadata(b, &file).unwrap().permissions().mode() & 0o777,
                0o600
            );
            let mode: String = conn
                .pragma_query_value(None, "journal_mode", |r| r.get(0))
                .unwrap();
            assert_eq!(mode, "wal");
            assert_eq!(meta(&conn, "schema").unwrap().as_deref(), Some("1"));
            conn.execute("insert into b values (1)", []).unwrap();
            // Opening again migrates nothing and keeps the data.
            drop(conn);
            let again = open_store(b, &spec(&file)).unwrap();
            assert_eq!(meta(&again, "schema").unwrap().as_deref(), Some("1"));
            let n: i64 = again
                .query_row("select count(*) from b", [], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 1);
        })
        .unwrap();
    }

    #[test]
    fn a_file_of_the_same_schema_is_kept_with_its_instance() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("runtime.db");
            let first = open_store(b, &spec(&file)).unwrap();
            let instance = meta(&first, "instance").unwrap();
            drop(first);
            let again = open_store(b, &spec(&file)).unwrap();
            assert_eq!(meta(&again, "instance").unwrap(), instance);
            assert_eq!(meta(&again, "rebuilt").unwrap(), None);
        })
        .unwrap();
    }
}
