//! Reads off the store thread (speed design §2.5). A query's index reads run on the store's read lane
//! (`urdr::Handle::read_tx`: a reader thread's read-only connection, WAL, never a write), never in async code; the
//! store thread runs the writer's transactions only.
//!
//! **One version per query (P4).** A planned read begins a transaction on its lane connection, reads the epoch `e` its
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
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// A seam for rows: what runs in each planned read after its transaction began and before it looks for its snapshot.
type Hook = Arc<dyn Fn() + Send + Sync>;

/// What a store shares with its jobs and its readers: the published snapshot, the read lane, and the settings and
/// seams the rows use.
pub(crate) struct Shared {
    pub(crate) published: Published,
    /// The store's read lane: the one owner of the reader connections (it ends with the store: a read in flight ends
    /// first, a read that begins after is `Closed`).
    lane: urdr::Handle,
    reads: AtomicU64,
    fold_min: AtomicUsize,
    merge_chunk: AtomicUsize,
    fresh_min: AtomicUsize,
    hook: Mutex<Option<Hook>>,
    trees: Mutex<HashMap<View, Arc<Snapshot>>>,
}

/// The delta size from which a fold is due (or 1% of the base, whichever is more).
const FOLD_MIN: usize = 1024;

impl Shared {
    /// The store's shared state over LANE, with the base view's snapshot read once from the rows.
    pub(crate) fn open(b: &saman::Blocking, lane: urdr::Handle) -> Result<Shared, StoreError> {
        let first = saman::apart(b, "hrafn-open-snapshot", async {
            lane.read_tx(|c| {
                let epoch = read_epoch(c)?;
                let rows = read_rows(c, View::Base)?;
                Ok(Snapshot::new(epoch, View::Base, Base::build(rows)))
            })
            .await
        })??;
        Ok(Shared {
            published: Published::new(first),
            lane,
            reads: AtomicU64::new(1),
            fold_min: AtomicUsize::new(FOLD_MIN),
            merge_chunk: AtomicUsize::new(crate::ngram::merge::CHUNK),
            fresh_min: AtomicUsize::new(crate::ngram::merge::FRESH),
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

    pub(crate) fn set_fresh_min(&self, n: usize) {
        self.fresh_min.store(n.max(1), Ordering::SeqCst);
    }

    pub(crate) fn fresh_min(&self) -> usize {
        self.fresh_min.load(Ordering::SeqCst)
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
    pub(crate) async fn snapshot(self: &Arc<Self>, view: View) -> urdr::Result<Arc<Snapshot>> {
        match view {
            View::Base => Ok(self.published.current()),
            View::Tree(_) => {
                let me = Arc::clone(self);
                self.lane
                    .read_tx(move |c| {
                        let e = read_epoch(c)?;
                        me.tree_snapshot(c, e, view)
                    })
                    .await
            }
        }
    }

    /// VIEW's snapshot and, in one transaction of the lane (so one epoch), the candidates of NEED: see the module doc.
    pub(crate) async fn planned(
        self: &Arc<Self>,
        view: View,
        need: Need,
    ) -> urdr::Result<Narrowed> {
        let need = Arc::new(need);
        loop {
            let (me, need) = (Arc::clone(self), Arc::clone(&need));
            if let Some(n) = self
                .lane
                .read_tx(move |c| me.planned_in(c, view, &need))
                .await?
            {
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
