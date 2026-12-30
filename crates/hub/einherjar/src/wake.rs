//! Waking instead of polling (agent system part 1, Task 15; `docs/guide/jobs.md`): the hub listens to the runner and
//! prompts the session that started a job when the job ends, with its summary.  The session between the job's start
//! and its end spends no model request; one idle past `agents-close-idle-after` is closed and resumed here.

use crate::host::Host;
use runstav::methods::exec::ExecDone;
use std::sync::Arc;
use stjorn::host::{EndsGap, JobEnds};

/// What the woken agent reads: the job, how it ended, the parsed summary and where the whole log is.
/// What the session's prompt for JOB's end is keyed by.
pub fn wake_key(job: &str) -> String {
    format!("wake:{job}")
}

pub fn now() -> f64 {
    crate::clock::wall_secs()
}

/// A wake that has to be delivered is a `wake` row of `runtime.db` (migration 7).  It is deleted in the transaction
/// that writes the session's row holding its prompt ([`crate::session::store::write`]), so a restart wakes once: a row
/// still on file is delivered at the next start, and a session that holds the prompt already does not take it twice.
pub async fn write<R: Send + 'static>(
    front: &dyn Host,
    f: impl FnOnce(&urdr::Connection) -> Result<R, urdr::Error> + Send + 'static,
) -> Option<R> {
    match front.agent_hub().db()?.write(f).await {
        Ok(r) => Some(r),
        Err(e) => {
            tracing::warn!("wake not kept: {e}");
            None
        }
    }
}

/// File the end of a job as a wake to deliver (once).
pub async fn record(front: &dyn Host, done: &ExecDone) {
    let Some(sid) = done.session.clone() else {
        return;
    };
    let (job, at) = (done.id.clone(), now());
    write(front, move |c| {
        Ok(c.execute(
            "insert or ignore into wake(job, session, at) values (?1, ?2, ?3)",
            (job, sid, at),
        )?)
    })
    .await;
}

/// Deliver JOB's end to its session's cell ([`crate::Hub::wake`]): its row takes the prompt (a closed session is
/// resumed by it) and the wake row goes with that row's write.  A session that is not there yet, or that holds the
/// prompt already, leaves the row as it is.
pub async fn deliver(front: &dyn Host, done: &ExecDone) {
    let Some(sid) = done.session.clone() else {
        return;
    };
    match front
        .agent_hub()
        .wake(
            front,
            &sid,
            stjorn::cleared::Out::relayed(front.jobs().wake_text(done)),
            wake_key(&done.id),
        )
        .await
    {
        Ok(woke @ crate::session::Woke::Ignored { .. }) => {
            tracing::warn!(sid, job = done.id, ?woke, "wake: no core took it")
        }
        Ok(woke) => tracing::info!(sid, job = done.id, ?woke, "wake: at the session's cell"),
        Err(e) => tracing::warn!(sid, job = done.id, "no wake yet: {}", e.message),
    }
}

/// After the sessions' cells are back: every wake still on file is delivered (a session that holds its prompt already
/// does not take it twice).
pub async fn recover(front: &dyn Host) -> bool {
    let Some(rows) = write(front, |c| {
        let mut q = c.prepare("select job from wake order by at")?;
        let rows = q
            .query_map([], |r| r.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        Ok(rows)
    })
    .await
    else {
        return false;
    };
    let mut complete = true;
    let known: std::collections::HashSet<String> = rows.iter().cloned().collect();
    let drop_row = |job: String| {
        write(front, move |c| {
            Ok(c.execute("delete from wake where job = ?1", [job])?)
        })
    };
    for job in rows {
        let done = match front.jobs().done(&job).await {
            Ok(Some(done)) => done,
            Ok(None) => {
                drop_row(job).await;
                continue;
            }
            // no answer: the row stays for the next sweep
            Err(e) => {
                tracing::warn!("wake: job {job} cannot be read: {}", e.message());
                complete = false;
                continue;
            }
        };
        deliver(front, &done).await;
    }
    // a job that ended with no row on file: the hub died between its result and the row
    let mut after: Option<String> = None;
    loop {
        let (listed, more) = match front.jobs().ended(after.as_deref()).await {
            Ok(page) => page,
            Err(e) => {
                // the jobs cannot be read: the sweep is not done, and the log says so (the next end or gap sweeps again)
                tracing::warn!(
                    "wake: the ended jobs with no row on file are not swept: {}",
                    e.message
                );
                return false;
            }
        };
        after = listed.last().map(|(id, _)| id.clone());
        for (id, sid) in listed {
            if known.contains(&id) {
                continue;
            }
            let held = match front.agent_hub().find_cell(&sid) {
                Ok(cell) if cell.holds_key(&wake_key(&id)) => true,
                Ok(cell) if cell.process().is_some() => false,
                Ok(_) => match transcript_holds(front, &sid, &id).await {
                    Ok(held) => held,
                    // nothing is known: the next sweep asks again
                    Err(e) => {
                        tracing::warn!(sid, job = id, "the transcript cannot be read: {e}");
                        complete = false;
                        continue;
                    }
                },
                Err(_) => true,
            };
            if held {
                continue;
            }
            let done = match front.jobs().done(&id).await {
                Ok(Some(done)) => done,
                Ok(None) => continue,
                Err(e) => {
                    tracing::warn!("wake: job {id} cannot be read: {}", e.message());
                    complete = false;
                    continue;
                }
            };
            record(front, &done).await;
            deliver(front, &done).await;
        }
        if !more || after.is_none() {
            break;
        }
    }
    complete
}

/// Does the transcript on disk of session SID hold JOB's wake?  (A session with no process has none read in: one woken
/// before its process went, or before the hub started again, has the wake there.)
/// An error when the transcript cannot be read: the caller then knows nothing, and keeps the wake's row.
pub(crate) async fn transcript_holds(
    front: &dyn Host,
    sid: &str,
    job: &str,
) -> villa::Result<bool> {
    let writes = front.agent_hub().transcript_writes.clone();
    let Some(store) = front
        .dirs()
        .get()
        .map(|d| crate::transcript::Store::new(&d.hub, writes))
    else {
        return Ok(false);
    };
    let (id, key) = (sid.to_owned(), wake_key(job));
    let entries = crate::clock::blocking(move |b| store.try_load(b, &id)).await??;
    Ok(entries.iter().any(|e| {
        e.kind == runstav::methods::agents::EntryType::User
            && e.rest.get("key").and_then(serde_json::Value::as_str) == Some(key.as_str())
    }))
}

/// Until the hub ends: every change of the live jobs that the service says (CHANGES), and each loss of its link, looks at
/// which sessions' running jobs moved and tells those cells, so a session waiting on a job (or no longer) shows it from
/// that change, not from a turn's end.  What this keeps between two changes is only what it last told, to tell a cell
/// once.
pub async fn watch(front: Arc<dyn Host>, mut changes: tokio::sync::watch::Receiver<u64>) {
    let mut told: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    // the last read failed: what each session shows is not known to be right
    let mut unread = true;
    loop {
        // a change of what is known of the jobs may free a session: the messages that wait for it get a pass
        front.writer().signals.deliver.notify_one();
        // the jobs are read from the job store's owner, which is the truth; the first read is at once
        let mut now: std::collections::BTreeMap<String, Vec<String>> = Default::default();
        let running = match front.jobs().live().await {
            Ok(rows) => rows,
            Err(e) => {
                // an unreadable store is no "no jobs": what was told stays told until a read succeeds
                tracing::warn!("wake: the running jobs cannot be read: {}", e.message);
                // a session may have stopped or started to wait all the same
                tell_all(front.as_ref());
                unread = true;
                if changes.changed().await.is_err() {
                    return;
                }
                continue;
            }
        };
        for r in running {
            if let Some(sid) = r.session {
                now.entry(sid).or_default().push(r.id);
            }
        }
        for v in now.values_mut() {
            v.sort();
        }
        for sid in now.keys().chain(told.keys()) {
            if now.get(sid) != told.get(sid)
                && let Ok(cell) = front.agent_hub().find_cell(sid)
            {
                cell.changed();
            }
        }
        told = now;
        if std::mem::take(&mut unread) {
            tell_all(front.as_ref());
        }
        if changes.changed().await.is_err() {
            return;
        }
    }
}

/// Each live session's cell shows its session anew.
fn tell_all(front: &dyn Host) {
    for session in front.agent_hub().live_sessions() {
        if let Ok(cell) = front.agent_hub().find_cell(&session.id) {
            cell.changed();
        }
    }
}

/// Until the hub ends: a job's end is a prompt to its starter.  ENDS was subscribed before
/// the jobs of a hub before this one were watched again, so none of their ends is missed.
pub async fn run(front: Arc<dyn Host>, mut ends: Box<dyn JobEnds>) {
    // a sweep that the service did not answer in whole: swept again at the next end or gap
    let mut missed = false;
    loop {
        match ends.next().await {
            Ok(done) => {
                if missed {
                    missed = !recover(front.as_ref()).await;
                }
                front.manager().job_ended(&done);
                tracing::info!(job = done.id, session = ?done.session, "wake: a job ended");
                if done.session.is_some() {
                    let front = front.clone();
                    crate::clock::spawn("wake:job-end", async move {
                        super::die_at("before-wake-row");
                        record(&front, &done).await;
                        deliver(&front, &done).await;
                    });
                }
            }
            // the receiver fell behind: the job store is the truth, and the owner catches up from it (data-flow design
            // §8.7): every job end with no wake row is filed and delivered, as after a restart
            Err(EndsGap::Lagged(n)) => {
                tracing::warn!("{n} job events missed: catching up from the job store");
                missed = !recover(front.as_ref()).await;
            }
            Err(EndsGap::Closed) => return,
        }
    }
}
