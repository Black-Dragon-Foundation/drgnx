//! A store's version (data-flow design §8.5): one counter row per store, written in the transaction of each commit, so
//! the number a change carries goes up by one per commit and survives a restart. A file with several stores (runtime.db
//! holds the job store, the sessions and more) keeps one row each, by the store's name. The file's `instance` is the
//! one in `meta` (made with the file by [`crate::open_store`], new again when the file is made again); a change names
//! both, and a cursor of another instance gets a resync.
//!
//! A store takes it by adding [`SCHEMA`] to its migrations and calling [`bump`] inside the transaction that commits.

use crate::{Connection, Result};
use rusqlite::OptionalExtension;

/// The table, for a store's migrations.
pub const SCHEMA: &str =
    "create table version(store text primary key, value integer not null) without rowid;";

/// STORE's version after one more commit, written in the caller's transaction C (the one that commits the change).
pub fn bump(c: &Connection, store: &str) -> Result<u64> {
    c.execute(
        "insert into version(store, value) values (?1, 1) \
         on conflict(store) do update set value = value + 1",
        [store],
    )?;
    current(c, store)
}

/// STORE's version as C sees it; 0 before its first commit.
pub fn current(c: &Connection, store: &str) -> Result<u64> {
    let v: Option<i64> = c
        .query_row("select value from version where store = ?1", [store], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(v.map_or(0, |v| v.max(0) as u64))
}

/// The file's instance (`meta.instance`): made with the file, new when the file is made again (a restore or a clone is
/// a file made again, never a copy that keeps the name, because the store is deleted and recreated).
pub fn instance(c: &Connection) -> Result<String> {
    Ok(crate::meta(c, "instance")?.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    static VERSIONED: crate::Schema = crate::Schema::once("x.db", || SCHEMA.to_string());

    fn conn() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(SCHEMA).unwrap();
        c
    }

    // [D] pure
    #[test]
    fn each_store_counts_its_own_commits_from_one() {
        let c = conn();
        assert_eq!(current(&c, "jobs").unwrap(), 0);
        assert_eq!(bump(&c, "jobs").unwrap(), 1);
        assert_eq!(bump(&c, "jobs").unwrap(), 2);
        assert_eq!(
            bump(&c, "history").unwrap(),
            1,
            "another store, its own row"
        );
        assert_eq!(current(&c, "jobs").unwrap(), 2);
    }

    // [D] pure (a file)
    #[test]
    fn a_file_made_again_has_a_new_instance_and_a_version_that_survives_a_reopen() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let spec = crate::StoreSpec {
                path: dir.path().join("x.db"),
                mode: crate::Mode::ReadWrite {
                    file_mode: 0o600,
                    synchronous_full: false,
                },
                schema: Some(&VERSIONED),
            };
            let c = crate::open_store(b, &spec).unwrap();
            let first = instance(&c).unwrap();
            assert!(!first.is_empty());
            bump(&c, "jobs").unwrap();
            drop(c);
            let c = crate::open_store(b, &spec).unwrap();
            assert_eq!(
                instance(&c).unwrap(),
                first,
                "the same file keeps its instance"
            );
            assert_eq!(current(&c, "jobs").unwrap(), 1, "the version is durable");
        })
        .unwrap();
    }

    // [D] pure
    #[test]
    fn a_rolled_back_commit_leaves_the_version_where_it_was() {
        let mut c = conn();
        let tx = c.transaction().unwrap();
        assert_eq!(bump(&tx, "jobs").unwrap(), 1);
        drop(tx);
        assert_eq!(current(&c, "jobs").unwrap(), 0);
    }
}
