//! The hub's record of its children's process groups, in `runtime.db`'s `proc` table (docs/develop/hub.md, "The orphan
//! reaper"), and the reap at the next start.
//!
//! One owner, one writer. `draugr::groups` is the one place that knows which groups the hub's children lead; this module
//! holds one task, [`run`], that makes the `proc` rows equal to it: it takes the table's change count, reads
//! `groups::live()`, and writes the difference ([`diff`]) in one transaction. Nothing else writes `proc` rows while the
//! hub runs; [`reap_recorded`] reads them and clears them once, at start, before the task exists.
//!
//! The change count is a counter, not a queue: a spawn never waits for the writer and never loses a change, and a held
//! writer shows as its [`Beat`] (`Busy`, label `write`, a growing age) for the control thread, not as a full queue.
//! A hub killed between a child's spawn and the row's commit leaves that one child unrecorded.

use std::collections::BTreeSet;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use saman::beat::Beat;
use tokio::sync::{oneshot, watch};

/// What the `proc` rows need to equal the live groups.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Delta {
    /// Groups that are live and have no row.
    pub add: Vec<draugr::Record>,
    /// Rows (pid, start time) of groups that are gone.
    pub remove: Vec<(i32, u64)>,
}

/// What turns the rows WRITTEN into the rows LIVE says.
pub fn diff(written: &BTreeSet<(i32, u64)>, live: &[draugr::Record]) -> Delta {
    // stub: every live group is new, every written row is gone
    Delta {
        add: live.to_vec(),
        remove: written.iter().copied().collect(),
    }
}

/// The writer, owned by the hub: [`Recorder::stop`] ends it after its last diff; a dropped recorder ends it too.
pub struct Recorder {
    /// The writer's beat: `Busy` with label `write` while a commit is out.
    pub beat: Arc<Beat>,
    /// How many times the rows were made equal to the groups (a sync with nothing to write counts); a test waits on it.
    pub synced: watch::Receiver<u64>,
    stop: oneshot::Sender<()>,
    done: oneshot::Receiver<()>,
}

impl Recorder {
    /// The writer makes the rows equal to the groups one last time and ends; returns once it has.
    pub async fn stop(self) {
        drop((self.stop, self.done));
    }
}

/// The writer task, over WRITE (one transaction for a [`Delta`]): it ends after one last diff when STOP fires or is
/// dropped.
pub async fn run<W, F>(
    changes: watch::Receiver<u64>,
    beat: Arc<Beat>,
    synced: watch::Sender<u64>,
    stop: oneshot::Receiver<()>,
    write: W,
) where
    W: FnMut(Delta) -> F,
    F: Future<Output = villa::Result<()>>,
{
    drop((changes, beat, synced, stop, write));
}

/// Start the writer on DB: it takes the change count first, then reads the table, so a child registered before this call
/// has its row too. Call it after [`reap_recorded`] and before the first child of the hub's own is spawned.
pub fn start(db: urdr::Handle) -> Recorder {
    drop(db);
    let beat = Beat::new("proc-record", &["write"], Duration::from_secs(10), false);
    let (_tx, synced) = watch::channel(0);
    let (stop, _stop_rx) = oneshot::channel();
    let (_done_tx, done) = oneshot::channel();
    Recorder {
        beat,
        synced,
        stop,
        done,
    }
}

/// Every process group `runtime.db` recorded (a crashed hub's, or an older hub's Lisp backend, purpose `backend`)
/// reaped: a live one whose pid, start time and boot still match is killed, a reused pid is left alone.  The rows go.
/// How many groups were killed (each is logged once).
pub async fn reap_recorded(db: &urdr::Handle) -> villa::Result<usize> {
    let rows: Vec<draugr::Record> = db
        .read(|c| {
            let mut st = c.prepare("select pid, start_time, pgid, boot_id from proc")?;
            let rows = st
                .query_map([], |r| {
                    let int = |i: usize| r.get::<_, Option<i64>>(i).ok().flatten();
                    Ok(draugr::Record {
                        pid: int(0).and_then(|p| i32::try_from(p).ok()),
                        start_time: int(1).and_then(|t| u64::try_from(t).ok()),
                        pgid: int(2).and_then(|p| i32::try_from(p).ok()),
                        boot_id: r.get::<_, Option<String>>(3).ok().flatten(),
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
        .map_err(|e| villa::Error::invalid(format!("cannot read runtime.db's processes: {e}")))?;
    let outcomes = draugr::reap(&rows, &draugr::RealSignaller).await;
    let mut killed = 0;
    for (r, o) in rows.iter().zip(&outcomes) {
        if *o == draugr::ReapOutcome::Killed {
            killed += 1;
            tracing::warn!(pid = ?r.pid, pgid = ?r.pgid, "killed an orphan a crashed or older hub left");
        } else {
            tracing::info!(pid = ?r.pid, outcome = ?o, "a recorded process");
        }
    }
    db.write(|c| Ok(c.execute("delete from proc", [])?))
        .await
        .map_err(|e| villa::Error::invalid(format!("cannot clear runtime.db's processes: {e}")))?;
    Ok(killed)
}
