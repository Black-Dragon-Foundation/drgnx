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

use draugr::groups::Owner;
use saman::beat::{Beat, Health};
use stund::real::timeout;
use tokio::sync::{oneshot, watch};

/// How long a stop follows the children that are still ending by themselves, in real time (the hub's own stop is real
/// time too). A child still live after it gets SIGTERM to its group.
const TERM_AFTER: Duration = Duration::from_secs(1);

/// How long a child has between SIGTERM and SIGKILL at the stop.
const KILL_AFTER: Duration = Duration::from_secs(1);

/// What the `proc` rows need to equal the live groups.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Delta {
    /// Groups that are live and have no row, with their owners.
    pub add: Vec<(Owner, draugr::Record)>,
    /// Rows (pid, start time) of groups that are gone.
    pub remove: Vec<(i32, u64)>,
}

/// The key of a record: the pair that names one process, never the pid alone.
fn key(r: &draugr::Record) -> Option<(i32, u64)> {
    Some((r.pid?, r.start_time?))
}

/// What turns the rows WRITTEN into the rows LIVE says.
pub fn diff(written: &BTreeSet<(i32, u64)>, live: &[(Owner, draugr::Record)]) -> Delta {
    let live_keys: BTreeSet<(i32, u64)> = live.iter().filter_map(|(_, r)| key(r)).collect();
    Delta {
        add: live
            .iter()
            .filter(|(_, r)| key(r).is_some_and(|k| !written.contains(&k)))
            .cloned()
            .collect(),
        remove: written
            .iter()
            .filter(|k| !live_keys.contains(k))
            .copied()
            .collect(),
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
        // a writer that ended already has nobody to tell, and nothing left to wait for
        saman::delivered(self.stop.send(()), "the process rows' writer");
        if self.done.await.is_err() {
            tracing::debug!("the process rows' writer ended before its stop");
        }
    }
}

/// The writer task, over WRITE (one transaction for a [`Delta`]): it ends after one last diff when STOP fires or is
/// dropped.
pub async fn run<W, F>(
    mut changes: watch::Receiver<u64>,
    beat: Arc<Beat>,
    synced: watch::Sender<u64>,
    mut stop: oneshot::Receiver<()>,
    mut write: W,
) where
    W: FnMut(Delta) -> F,
    F: Future<Output = villa::Result<()>>,
{
    let _guard = beat.guard();
    let mut written = BTreeSet::new();
    let mut round = 0u64;
    loop {
        sync(&mut written, &beat, &mut write).await;
        round += 1;
        synced.send_replace(round);
        // `changed` marks the count seen before the next read of the groups, so a change in between wakes the next turn
        tokio::select! {
            c = changes.changed() => {
                if c.is_err() {
                    return;
                }
            }
            // the owner's stop, or its end: the rows follow the children that are still ending (the local runner's
            // process is waited for a moment after its queue's end) until none is live, within STOP_DRAIN; then one
            // last diff, and the task ends
            _ = &mut stop => {
                // timer: deadline — the grace period for the hub's children to end; the loop inside wakes on changes
                let drained = timeout(TERM_AFTER, async {
                    loop {
                        sync(&mut written, &beat, &mut write).await;
                        // a job's process outlives the hub: only the hub's own children are waited for
                        let none_live = crate::clock::blocking(move |b| {
                            draugr::groups::live_of(b, Owner::Hub).is_empty()
                        })
                        .await
                        .unwrap_or(true);
                        if none_live || changes.changed().await.is_err() {
                            return;
                        }
                    }
                })
                .await;
                if drained.is_err() {
                    // a child that did not end in its share of the stop: SIGTERM to its group, SIGKILL after KILL_AFTER
                    // (one stop for every child at once), so the whole drain is TERM_AFTER + KILL_AFTER at most
                    let (pids, still): (Vec<i32>, String) = crate::clock::blocking(move |b| {
                        let pids: Vec<i32> = draugr::groups::live_of(b, Owner::Hub)
                            .iter()
                            .filter_map(|r| r.pid)
                            .collect();
                        let still = pids
                            .iter()
                            .map(|p| describe(b, *p))
                            .collect::<Vec<_>>()
                            .join("; ");
                        (pids, still)
                    })
                    .await
                    .unwrap_or_default();
                    tracing::warn!(
                        still,
                        "a child of the hub still ran at its stop: its group is ended"
                    );
                    let ending: Vec<_> = pids
                        .into_iter()
                        .map(|pid| {
                            saman::spawn("proc-rows:end-child", async move {
                                draugr::kill_group(pid, KILL_AFTER, &draugr::RealSignaller).await
                            })
                        })
                        .collect();
                    for task in ending {
                        annall::done(task.await, "ending a child of the hub");
                    }
                }
                sync(&mut written, &beat, &mut write).await;
                synced.send_replace(round + 1);
                return;
            }
        }
    }
}

/// A child for the log: its pid and the start of its command line (empty when `/proc` does not say).
fn describe(b2: &saman::Blocking, pid: i32) -> String {
    let cmd = eitri::read_file(
        b2,
        std::path::Path::new(&format!("/proc/{pid}/cmdline")),
        256,
    )
    .map(|b| String::from_utf8_lossy(&b).replace('\0', " "))
    .unwrap_or_default();
    format!("pid {pid} {}", cmd.trim())
}

/// One diff of the live groups against the rows written, and its write. A write that failed is logged and left for
/// the next turn: WRITTEN holds only what was committed.
async fn sync<W, F>(written: &mut BTreeSet<(i32, u64)>, beat: &Beat, write: &mut W)
where
    W: FnMut(Delta) -> F,
    F: Future<Output = villa::Result<()>>,
{
    let live = crate::clock::blocking(draugr::groups::live_all)
        .await
        .unwrap_or_default();
    let delta = diff(written, &live);
    if delta.add.is_empty() && delta.remove.is_empty() {
        return;
    }
    beat.busy(0);
    match write(delta.clone()).await {
        Ok(()) => {
            written.extend(delta.add.iter().filter_map(|(_, r)| key(r)));
            for k in &delta.remove {
                written.remove(k);
            }
        }
        Err(e) => tracing::warn!("the process rows were not written: {e}"),
    }
    beat.idle();
}

/// One transaction: the rows of DELTA.
async fn write_rows(db: urdr::Handle, delta: Delta) -> villa::Result<()> {
    let at = crate::clock::wall_secs();
    db.write(move |c| {
        for (owner, r) in &delta.add {
            let start = r.start_time.and_then(|t| i64::try_from(t).ok());
            // a job a hub adopts has its row from the last hub: the row is made again, never doubled
            c.execute(
                "delete from proc where pid = ?1 and start_time = ?2",
                rusqlite::params![r.pid, start],
            )?;
            c.execute(
                "insert into proc (purpose, pid, start_time, pgid, boot_id, at) values (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![owner.purpose(), r.pid, start, r.pgid, r.boot_id, at],
            )?;
        }
        for (pid, start) in &delta.remove {
            c.execute(
                "delete from proc where pid = ?1 and start_time = ?2",
                rusqlite::params![pid, i64::try_from(*start).ok()],
            )?;
        }
        Ok(())
    })
    .await
    .map_err(|e| villa::Error::invalid(format!("cannot write runtime.db's processes: {e}")))
}

/// Start the writer on DB: it takes the change count first, then reads the table, so a child registered before this call
/// has its row too. Call it after [`reap_recorded`] and before the first child of the hub's own is spawned.
pub fn start(db: urdr::Handle) -> Recorder {
    let changes = draugr::groups::subscribe();
    let beat = Beat::new(
        "proc-record",
        &["write"],
        Duration::from_secs(10),
        Health::Shown,
    );
    let (tx, synced) = watch::channel(0);
    let (stop, stop_rx) = oneshot::channel();
    let (done_tx, done) = oneshot::channel();
    let task_beat = beat.clone();
    crate::clock::spawn("proc:record", async move {
        run(changes, task_beat, tx, stop_rx, move |d| {
            write_rows(db.clone(), d)
        })
        .await;
        saman::delivered(done_tx.send(()), "the process rows' owner");
    });
    Recorder {
        beat,
        synced,
        stop,
        done,
    }
}

/// Whether the job process of a pid and start time was adopted (it reads the live groups from files, so it takes a token).
pub type Adopted = std::sync::Arc<dyn Fn(&saman::Blocking, i32, u64) -> bool + Send + Sync>;

/// The job store, at start, after it adopted the jobs it could: every `job` row it did not adopt (ADOPTED says, by pid and
/// start time) is ended (its group killed if it still lives) and its row goes. The rows of the adopted stay: their
/// groups are registered again by the adoption, and the writer makes each row again and removes it when the job ends. How
/// many groups were killed.
pub async fn end_unadopted_jobs(db: &urdr::Handle, adopted: Adopted) -> villa::Result<usize> {
    let rows = read_rows(db, true).await?;
    // ADOPTED reads the live groups from files: on the FS class, a row at a time
    let (mine, left): (Vec<_>, Vec<_>) = crate::clock::blocking(move |b| {
        rows.into_iter()
            .partition(|r| matches!((r.pid, r.start_time), (Some(p), Some(s)) if adopted(b, p, s)))
    })
    .await
    .map_err(|e| villa::Error::invalid(format!("the adopted jobs were not read: {e}")))?;
    let killed = reap_and_log(&left, "ended a job process nobody adopted").await;
    let gone: Vec<(Option<i32>, Option<i64>)> = left
        .iter()
        .map(|r| (r.pid, r.start_time.and_then(|t| i64::try_from(t).ok())))
        .collect();
    db.write(move |c| {
        for (pid, start) in &gone {
            c.execute(
                "delete from proc where purpose = 'job' and pid is ?1 and start_time is ?2",
                rusqlite::params![pid, start],
            )?;
        }
        Ok(())
    })
    .await
    .map_err(|e| villa::Error::invalid(format!("cannot clear runtime.db's job rows: {e}")))?;
    drop(mine);
    Ok(killed)
}

/// The `proc` rows: those of the job store (`job`) when JOBS, else every other (the hub's children, an older hub's backend).
async fn read_rows(db: &urdr::Handle, jobs: bool) -> villa::Result<Vec<draugr::Record>> {
    db.read(move |c| {
        let mut st = c.prepare(if jobs {
            "select pid, start_time, pgid, boot_id from proc where purpose = 'job'"
        } else {
            "select pid, start_time, pgid, boot_id from proc where purpose is not 'job'"
        })?;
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
    .map_err(|e| villa::Error::invalid(format!("cannot read runtime.db's processes: {e}")))
}

/// Reap ROWS and log each; how many groups were killed.
async fn reap_and_log(rows: &[draugr::Record], what: &str) -> usize {
    let outcomes = draugr::reap(rows, &draugr::RealSignaller).await;
    let mut killed = 0;
    for (r, o) in rows.iter().zip(&outcomes) {
        if *o == draugr::ReapOutcome::Killed {
            killed += 1;
            tracing::warn!(pid = ?r.pid, pgid = ?r.pgid, "{what}");
        } else {
            tracing::info!(pid = ?r.pid, outcome = ?o, "a recorded process");
        }
    }
    killed
}

/// Every process group of the hub `runtime.db` recorded (a crashed hub's, or an older hub's Lisp backend, purpose
/// `backend`) reaped: a live one whose pid, start time and boot still match is killed, a reused pid is left alone. Their
/// rows go. A `job` row is left: a job's process outlives the hub, and the job store adopts or ends it
/// ([`end_unadopted_jobs`]). How many groups were killed (each is logged once).
pub async fn reap_recorded(db: &urdr::Handle) -> villa::Result<usize> {
    let rows = read_rows(db, false).await?;
    let killed = reap_and_log(&rows, "killed an orphan a crashed or older hub left").await;
    db.write(|c| Ok(c.execute("delete from proc where purpose is not 'job'", [])?))
        .await
        .map_err(|e| villa::Error::invalid(format!("cannot clear runtime.db's processes: {e}")))?;
    Ok(killed)
}
