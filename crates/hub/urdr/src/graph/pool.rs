//! The read pool: a facade over a read lane ([`crate::Reopen`]): every closure runs on one of the lane's reader
//! threads, on its `mode=ro` connection (never checkpoints), never held across an await by callers. The lane is the one
//! owner of the threads, the connections and the re-open of a replaced file.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::Connection;

use super::backup::Copies;
use crate::Reopen;
use crate::disk::Disks;

/// A read lane of one database file, as closures; cheap to clone.
#[derive(Clone)]
pub struct ReadPool {
    lane: Arc<Reopen>,
    /// The backup copies running on this pool's connections, and whether the hub is stopping them.
    copies: Arc<Copies>,
}

impl ReadPool {
    /// A lane of SIZE reader threads (at least one) over PATH, opened when first used (a test's, a tool's own).
    pub fn open(path: impl Into<PathBuf>, size: usize) -> ReadPool {
        ReadPool::on(Arc::new(Reopen::new(path, size.max(1), Disks::default())))
    }

    /// A pool over the read lane LANE (every closure runs on one of its reader threads).
    pub fn on(lane: Arc<Reopen>) -> ReadPool {
        ReadPool {
            lane,
            copies: Arc::default(),
        }
    }

    /// The backup copies running on this pool (the hub stopping interrupts them).
    pub fn copies(&self) -> &Arc<Copies> {
        &self.copies
    }

    /// The reads in flight now (`status.store.readers`).
    pub fn in_use(&self) -> usize {
        self.lane.in_use()
    }

    /// Run F on a reader thread of the lane with its connection, off the async workers. `Err` when the file cannot be
    /// opened (`Error::Missing` when there is none). A connection F leaves inside a transaction (holding a snapshot that
    /// would block checkpoints) is closed and replaced. F gets the reader thread's own token.
    pub async fn with<R, F>(&self, f: F) -> crate::Result<R>
    where
        R: Send + 'static,
        F: FnOnce(&saman::Blocking, &mut Connection) -> R + Send + 'static,
    {
        self.lane.handle().await?.read_with(f).await
    }

    /// The database file.
    pub fn path(&self) -> &Path {
        self.lane.path()
    }

    /// The lane under the pool (the owner of its threads and of the re-open of a replaced file).
    pub fn lane(&self) -> &Arc<Reopen> {
        &self.lane
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::limits::Limit;

    fn fixture() -> (tempfile::TempDir, ReadPool) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("work.db");
        let w = Connection::open(&file).unwrap();
        w.pragma_update(None, "journal_mode", "wal").unwrap();
        w.execute_batch("create table t(x); insert into t values (1);")
            .unwrap();
        drop(w);
        let pool = ReadPool::open(file, 1);
        (dir, pool)
    }

    #[test]
    fn connections_are_read_only() {
        saman::block_on_current(async {
            let (_dir, pool) = fixture();
            let n: i64 = pool
                .with(|_b, c| c.query_row("select x from t", [], |r| r.get(0)).unwrap())
                .await
                .unwrap();
            assert_eq!(n, 1);
            for sql in [
                "insert into t values (2)",
                "update t set x = 3",
                "delete from t",
                "create table u(y)",
            ] {
                let r = pool.with(move |_b, c| c.execute(sql, [])).await.unwrap();
                assert!(r.is_err(), "{sql} wrote through a pool connection");
            }
            let n: i64 = pool
                .with(|_b, c| {
                    c.query_row("select count(*) from t", [], |r| r.get(0))
                        .unwrap()
                })
                .await
                .unwrap();
            assert_eq!(n, 1);
        })
    }

    #[test]
    fn with_returns_the_connection() {
        saman::block_on_current(async {
            let (_dir, pool) = fixture();
            // A mark on the connection (a lowered limit) is still there on the next call: the same connection came back.
            let default = pool
                .with(|_b, c| {
                    c.set_limit(Limit::SQLITE_LIMIT_VARIABLE_NUMBER, 77)
                        .unwrap()
                })
                .await
                .unwrap();
            assert_ne!(default, 77);
            let seen = pool
                .with(|_b, c| c.limit(Limit::SQLITE_LIMIT_VARIABLE_NUMBER).unwrap())
                .await
                .unwrap();
            assert_eq!(seen, 77);
            // Calls beyond the pool's size wait for the one connection, and all finish.
            let calls: Vec<_> = (0..4)
                .map(|_| {
                    let pool = pool.clone();
                    saman::spawn("urdr-test", async move {
                        pool.with(|_b, c| c.limit(Limit::SQLITE_LIMIT_VARIABLE_NUMBER).unwrap())
                            .await
                            .unwrap()
                    })
                })
                .collect();
            for call in calls {
                assert_eq!(call.await.unwrap(), 77);
            }
            // A connection left inside a transaction is closed, not given back: the next call gets a fresh one.
            pool.with(|_b, c| c.execute_batch("begin; select x from t;").unwrap())
                .await
                .unwrap();
            let (fresh, autocommit) = pool
                .with(|_b, c| {
                    (
                        c.limit(Limit::SQLITE_LIMIT_VARIABLE_NUMBER).unwrap(),
                        c.is_autocommit(),
                    )
                })
                .await
                .unwrap();
            assert_eq!(fresh, default);
            assert!(autocommit);
            // A missing file is an error, not a panic.
            let gone = ReadPool::open(pool.path().with_file_name("missing.db"), 2);
            assert!(gone.with(|_, _| ()).await.is_err());
        })
    }
}
