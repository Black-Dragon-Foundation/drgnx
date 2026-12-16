//! Compaction of a store file after a migration: `VACUUM`, which cannot run in a transaction (so not as a step) and needs
//! the file to itself. The update calls it while the hub is stopped; the hub's own open never does.

use crate::{Connection, Error, Result};
use std::path::Path;

/// The size of the main file before and after (bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Compacted {
    pub before: u64,
    pub after: u64,
}

/// `VACUUM` the file at PATH, only when this is the one connection to it: the connection takes the file's lock
/// (exclusive locking mode) first, and another connection, open or in the middle of a write, makes this
/// `Error::Refused` with the file untouched.
pub fn compact(b: &saman::Blocking, path: &Path) -> Result<Compacted> {
    let before = size_of(b, path);
    let refused = |e: rusqlite::Error| {
        Error::Refused(format!(
            "{}: another connection holds the store: {e}",
            path.display()
        ))
    };
    {
        let conn = Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::ZERO)?;
        // exclusive locking mode, then a first read: the file's lock is ours until the connection closes
        conn.pragma_update(None, "locking_mode", "EXCLUSIVE")?;
        conn.execute_batch("begin exclusive; commit;")
            .map_err(refused)?;
        conn.execute_batch("vacuum;")?;
        crate::sync::checkpoint(&conn, crate::sync::Kind::Truncate)?;
    }
    Ok(Compacted {
        before,
        after: size_of(b, path),
    })
}

fn size_of(b: &saman::Blocking, path: &Path) -> u64 {
    eitri::fs::metadata(b, path).map(|m| m.len()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn big_file(dir: &Path) -> std::path::PathBuf {
        let path = dir.join("c.db");
        let c = Connection::open(&path).unwrap();
        c.pragma_update(None, "journal_mode", "WAL").unwrap();
        c.execute_batch("create table t(id integer primary key, body text not null)")
            .unwrap();
        let tx = c.unchecked_transaction().unwrap();
        for i in 0..3000 {
            tx.execute(
                "insert into t(body) values (?1)",
                [format!("{i}{}", "x".repeat(2000))],
            )
            .unwrap();
        }
        tx.commit().unwrap();
        c.execute("delete from t where id % 10 <> 0", []).unwrap();
        c.execute_batch("pragma wal_checkpoint(TRUNCATE)").unwrap();
        path
    }

    fn rows(path: &Path) -> Vec<(i64, String)> {
        let c = Connection::open(path).unwrap();
        let mut st = c.prepare("select id, body from t order by id").unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    }

    /// [D] pure (a file): a file with many deleted rows is smaller after `compact`, and its rows are unchanged.
    #[test]
    fn compact_shrinks_a_file_and_keeps_its_rows() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let path = big_file(dir.path());
            let before = rows(&path);
            let big = size_of(b, &path);
            let done = compact(b, &path).unwrap();
            assert_eq!(done.before, big);
            assert!(done.after < big / 2, "{} of {big}", done.after);
            assert_eq!(size_of(b, &path), done.after);
            assert_eq!(rows(&path), before);
        })
        .unwrap();
    }

    /// [D] pure (a file): `compact` refuses while another connection holds the store, and leaves the file as it was.
    #[test]
    fn compact_refuses_while_another_connection_holds_the_store() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let path = big_file(dir.path());
            let before = rows(&path);
            let big = size_of(b, &path);
            let other = Connection::open(&path).unwrap();
            other
                .query_row("select count(*) from t", [], |r| r.get::<_, i64>(0))
                .unwrap();
            let held = compact(b, &path);
            assert!(matches!(held, Err(Error::Refused(_))), "{held:?}");
            assert_eq!(size_of(b, &path), big);
            drop(other);
            assert_eq!(rows(&path), before);
        })
        .unwrap();
    }
}
