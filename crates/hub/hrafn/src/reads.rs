//! Reads off the store thread (speed design §2.5). A query's index reads run on a read-only connection of a small pool
//! (`urdr::open_readonly`: WAL, never a write), in the query's own job on the blocking pool, never in async code; the
//! store thread runs the writer's transactions only.
//!
//! **One version per query (P4).** A planned read begins a transaction on its connection, reads the epoch `e` its
//! snapshot of the file is at, and takes the published snapshot of epoch `e` (the current one or the one before it; a
//! commit not published yet is waited for, an event). Merges drop only blobs no file names, and a transaction of epoch
//! `e` sees no later commit, so every blob `e`'s snapshot names is in its view of the index. When both kept values are
//! newer than `e` the read begins again. A worktree's view is not published: its rows are read inside the transaction
//! (kept per epoch).

use crate::ngram::{Candidates, Need};
use crate::published::{At, Base, Published, Snapshot};
use crate::snapshot::{Narrowed, read_epoch, read_rows};
use crate::store::StoreError;
use crate::tree::View;
use rusqlite::Connection;
use std::collections::HashMap;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

/// A seam for rows: what runs in each planned read after its transaction began and before it looks for its snapshot.
type Hook = Arc<dyn Fn() + Send + Sync>;

/// The read-only connections of a store: up to `max` of them, made when asked for and kept.
pub(crate) struct ReadPool {
    path: PathBuf,
    max: usize,
    state: Mutex<PoolState>,
    cv: Condvar,
}

struct PoolState {
    idle: Vec<Connection>,
    open: usize,
    /// [`ReadPool::close`] ran: no connection is made or lent, and a returned one is closed.
    closed: bool,
}

/// A connection of the pool, back in it when dropped (its transaction ended).
pub(crate) struct Lease {
    conn: Option<Connection>,
    pool: Arc<ReadPool>,
}

impl Deref for Lease {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        match &self.conn {
            Some(c) => c,
            None => unreachable!("a lease holds its connection until it is dropped"),
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let Some(conn) = self.conn.take() else {
            return;
        };
        let ended = conn.is_autocommit() || conn.execute_batch("ROLLBACK").is_ok();
        {
            let mut s = saman::lock(&self.pool.state);
            if ended && !s.closed {
                s.idle.push(conn);
                self.pool.cv.notify_all();
                return;
            }
        }
        // a connection that cannot end its transaction is not kept, nor is one returned after the close: it is closed
        // before it stops counting, so the close that waits for the last one finds its file free
        drop(conn);
        let mut s = saman::lock(&self.pool.state);
        s.open -= 1;
        self.pool.cv.notify_all();
    }
}

impl ReadPool {
    pub(crate) fn new(path: &Path, max: usize) -> Arc<ReadPool> {
        Arc::new(ReadPool {
            path: path.to_path_buf(),
            max: max.max(1),
            state: Mutex::new(PoolState {
                idle: Vec::new(),
                open: 0,
                closed: false,
            }),
            cv: Condvar::new(),
        })
    }

    /// The pool ends: nothing is lent or made from now on ([`urdr::Error::Closed`]), the idle connections are closed, and
    /// this returns when the lent ones are back (and closed): a read in flight ends first, none begins. After it the pool
    /// holds no connection on the file. Blocking: for the blocking pool. A second call finds nothing to do.
    pub(crate) fn close(&self) {
        let idle = {
            let mut s = saman::lock(&self.state);
            s.closed = true;
            self.cv.notify_all();
            std::mem::take(&mut s.idle)
        };
        let n = idle.len();
        drop(idle);
        let mut s = saman::lock(&self.state);
        s.open -= n;
        while s.open > 0 {
            s = self
                .cv
                .wait(s)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    /// A connection: an idle one, a new one while fewer than `max` are open, else the next one given back.
    pub(crate) fn acquire(self: &Arc<Self>) -> urdr::Result<Lease> {
        let mut s = saman::lock(&self.state);
        loop {
            if s.closed {
                return Err(urdr::Error::Closed);
            }
            if let Some(conn) = s.idle.pop() {
                return Ok(Lease {
                    conn: Some(conn),
                    pool: Arc::clone(self),
                });
            }
            if s.open < self.max {
                s.open += 1;
                drop(s);
                return match urdr::open_readonly(&self.path) {
                    Ok(conn) => Ok(Lease {
                        conn: Some(conn),
                        pool: Arc::clone(self),
                    }),
                    Err(e) => {
                        saman::lock(&self.state).open -= 1;
                        self.cv.notify_all();
                        Err(e)
                    }
                };
            }
            s = self
                .cv
                .wait(s)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

/// What a store shares with its jobs and its readers: the published snapshot, the read pool, and the settings and
/// seams the rows use.
pub(crate) struct Shared {
    pub(crate) published: Published,
    pool: Arc<ReadPool>,
    reads: AtomicU64,
    fold_min: AtomicUsize,
    merge_chunk: AtomicUsize,
    hook: Mutex<Option<Hook>>,
    trees: Mutex<HashMap<View, Arc<Snapshot>>>,
}

/// The delta size from which a fold is due (or 1% of the base, whichever is more).
const FOLD_MIN: usize = 1024;

impl Shared {
    /// The store's shared state, with the base view's snapshot read once from the rows.
    pub(crate) fn open(path: &Path) -> Result<Shared, StoreError> {
        let workers = std::thread::available_parallelism().map_or(2, usize::from);
        let pool = ReadPool::new(path, workers.clamp(2, 8));
        let first = {
            let c = pool.acquire()?;
            c.execute_batch("BEGIN")?;
            let epoch = read_epoch(&c)?;
            let rows = read_rows(&c, View::Base)?;
            c.execute_batch("ROLLBACK")?;
            Snapshot::new(epoch, View::Base, Base::build(rows))
        };
        Ok(Shared {
            published: Published::new(first),
            pool,
            reads: AtomicU64::new(1),
            fold_min: AtomicUsize::new(FOLD_MIN),
            merge_chunk: AtomicUsize::new(crate::ngram::merge::CHUNK),
            hook: Mutex::new(None),
            trees: Mutex::new(HashMap::new()),
        })
    }

    /// How many times a view's snapshot was built by reading every file row.
    pub(crate) fn snapshot_reads(&self) -> u64 {
        self.reads.load(Ordering::SeqCst)
    }

    pub(crate) fn set_hook(&self, f: Option<Hook>) {
        *saman::lock(&self.hook) = f;
    }

    pub(crate) fn set_fold_min(&self, n: usize) {
        self.fold_min.store(n, Ordering::SeqCst);
    }

    pub(crate) fn fold_min(&self) -> usize {
        self.fold_min.load(Ordering::SeqCst)
    }

    pub(crate) fn set_merge_chunk(&self, n: usize) {
        self.merge_chunk.store(n.max(1), Ordering::SeqCst);
    }

    pub(crate) fn merge_chunk(&self) -> usize {
        self.merge_chunk.load(Ordering::SeqCst)
    }

    /// The read pool ends (see [`ReadPool::close`]). Blocking.
    pub(crate) fn close_pool(&self) {
        self.pool.close();
    }

    /// F in a read transaction of the pool (it ends when F does). Blocking: for the blocking pool.
    pub(crate) fn pooled<R>(
        &self,
        f: impl FnOnce(&Connection) -> urdr::Result<R>,
    ) -> urdr::Result<R> {
        let c = self.pool.acquire()?;
        c.execute_batch("BEGIN")?;
        let out = f(&c);
        c.execute_batch("ROLLBACK")?;
        out
    }

    /// VIEW's snapshot of the rows C's transaction sees, at EPOCH (built by reading every file row).
    fn read_snapshot(&self, c: &Connection, epoch: u64, view: View) -> urdr::Result<Arc<Snapshot>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok(Arc::new(Snapshot::new(
            epoch,
            view,
            Base::build(read_rows(c, view)?),
        )))
    }

    /// A worktree's snapshot at EPOCH: the one kept for that epoch, else read in C's transaction and kept.
    fn tree_snapshot(&self, c: &Connection, epoch: u64, view: View) -> urdr::Result<Arc<Snapshot>> {
        if let Some(s) = saman::lock(&self.trees).get(&view)
            && s.epoch == epoch
        {
            return Ok(Arc::clone(s));
        }
        let s = self.read_snapshot(c, epoch, view)?;
        let mut kept = saman::lock(&self.trees);
        if kept.get(&view).is_none_or(|k| k.epoch <= epoch) {
            kept.insert(view, Arc::clone(&s));
        }
        Ok(s)
    }

    /// VIEW's snapshot now.
    pub(crate) fn snapshot(&self, view: View) -> urdr::Result<Arc<Snapshot>> {
        match view {
            View::Base => Ok(self.published.current()),
            View::Tree(_) => self.pooled(|c| {
                let e = read_epoch(c)?;
                self.tree_snapshot(c, e, view)
            }),
        }
    }

    /// VIEW's snapshot and, in one transaction of the pool (so one epoch), the candidates of NEED: see the module doc.
    /// Blocking: for the blocking pool.
    pub(crate) fn planned(&self, view: View, need: &Need) -> urdr::Result<Narrowed> {
        loop {
            if let Some(n) = self.pooled(|c| self.planned_in(c, view, need))? {
                return Ok(n);
            }
        }
    }

    fn planned_in(
        &self,
        c: &Connection,
        view: View,
        need: &Need,
    ) -> urdr::Result<Option<Narrowed>> {
        // the first read pins the transaction's view of the store
        let epoch = read_epoch(c)?;
        let hook = saman::lock(&self.hook).clone();
        if let Some(h) = hook {
            h();
        }
        let snap = match view {
            View::Base => match self.published.wait(epoch) {
                At::Found(s) => s,
                At::Newer => return Ok(None),
                // another writer's commit: nothing here will publish it, so read the rows (the transaction's own)
                At::Later => self.read_snapshot(c, epoch, view)?,
            },
            View::Tree(_) => self.tree_snapshot(c, epoch, view)?,
        };
        let planned = crate::ngram::seg::plan(c, need)?;
        Ok(Some(Narrowed {
            snap,
            narrow: planned.ids.map(Candidates::new),
            reads: planned.reads,
        }))
    }
}
