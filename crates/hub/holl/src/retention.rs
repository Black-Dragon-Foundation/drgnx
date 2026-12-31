//! The hub's retention (hub supervisor design, "S4"): every store that grows is bounded by settings (`retention.*`,
//! `docs/guide/settings.md`). Each store's prune is its owner's: `work.db`'s through the graph writer, `runtime.db`'s on its
//! store thread, `streams.db`'s on the streams owner thread, `jobs.db`'s by the queue's owner (`leidangr`). This module
//! holds the ones the hub's task owns, and [`run`], the one rule of when: once at the end of the start, then each day
//! (one sleep of a day, never a look on an interval). A run that fails is not tried again on a clock: the next one is the
//! next day's, and the failure goes out as a notice.

use std::path::Path;

use hattr::retention::Retention;
use norn::write::retention as work_rt;

use crate::front::Front;

/// One day, in seconds.
pub(crate) const DAY: u64 = 86_400;

/// The refusal text of a run that removed nothing: it is rolled back, never a write.
const NOTHING_PRUNED: &str = "nothing to prune";

/// The most messages one run archives (the next run takes the rest).
const MESSAGES_PER_RUN: usize = 5_000;

/// The bounds of `work.db` as the settings say.
pub(crate) fn work_bounds(r: &Retention) -> work_rt::Bounds {
    work_rt::Bounds {
        event_days: r.event_days,
        event_rows: r.event_rows,
        step_detail_days: r.step_detail_days,
        step_days: r.step_days,
        spend_days: r.spend_days,
        message_days: r.message_days,
        answer_days: r.answer_days,
    }
}

/// The bounds of `runtime.db` as the settings say.
pub(crate) fn runtime_bounds(r: &Retention) -> vitni::retention::Bounds {
    vitni::retention::Bounds {
        outbox_days: r.outbox_days,
        req_days: r.req_days,
    }
}

/// The retention of `work.db` at NOW: the due messages are written to the archive in ARCHIVE first (a failure keeps
/// them), then one transaction of the graph writer prunes every table. FEED is the id the `events` feed has read.
pub(crate) async fn work(
    w: &vitni::coord::Writer,
    read: &stjorn::store::WorkDb,
    r: &Retention,
    now: f64,
    archive: &Path,
) -> villa::Result<work_rt::Pruned> {
    let b = work_bounds(r);
    let due = read
        .read(move |c| match c {
            None => Ok(Vec::new()),
            Some(c) => work_rt::messages_due(c, now, b.message_days, MESSAGES_PER_RUN)
                .map_err(|e| villa::Error::io(e.to_string())),
        })
        .await?;
    let mut archived = Vec::new();
    if !due.is_empty() {
        let (dir, rows) = (archive.to_path_buf(), due.clone());
        match crate::clock::blocking(move |b| work_rt::archive(b, &dir, &rows)).await {
            Ok(Ok(())) => archived = due.iter().map(|d| d.id).collect(),
            Ok(Err(e)) | Err(e) => {
                tracing::warn!(
                    "retention: the messages were not archived, so none goes: {}",
                    e.message()
                );
            }
        }
    }
    let feed = read.oldest_cursor();
    let caller = crate::dispatch::Caller {
        class: runstav::registry::Class::Service,
        sid: None,
        job: None,
        conn_id: 0,
    };
    // a run that removes nothing is rolled back (the refusal is the writer's way to say so): it leaves no transaction
    // row and no write that a reader or the store's count would see
    let seen: std::sync::Arc<std::sync::Mutex<Option<work_rt::Pruned>>> = std::sync::Arc::default();
    let into = std::sync::Arc::clone(&seen);
    let written = w
        .write(&caller, "coord/retention", move |tx| {
            let pruned = work_rt::run(tx, &b, now, feed, &archived)?;
            *saman::lock(&into) = Some(pruned);
            if pruned == work_rt::Pruned::default() {
                return Err(norn::store::CoordError::Refused(NOTHING_PRUNED.into()));
            }
            Ok(())
        })
        .await;
    let Some(pruned) = saman::lock(&seen).take() else {
        return Err(villa::Error::io(written.err().map_or_else(
            || "nothing was pruned".to_string(),
            |e| e.to_string(),
        )));
    };
    if let Err(e) = written
        && pruned != work_rt::Pruned::default()
    {
        return Err(villa::Error::io(e.to_string()));
    }
    tracing::info!(
        events = pruned.events,
        step_details = pruned.step_details,
        steps = pruned.steps,
        spend_rolled = pruned.spend_rolled,
        messages = pruned.messages,
        "retention: work.db pruned"
    );
    Ok(pruned)
}

/// The retention of `runtime.db` at NOW, in one transaction on its store thread.
pub(crate) async fn runtime(
    db: &urdr::Handle,
    r: &Retention,
    now: u64,
) -> villa::Result<vitni::retention::Pruned> {
    let b = runtime_bounds(r);
    let pruned = db
        .write(move |c| vitni::retention::run(c, &b, now))
        .await
        .map_err(|e| villa::Error::io(format!("runtime.db's retention: {e}")))?;
    tracing::info!(
        outbox = pruned.outbox,
        req = pruned.req,
        "retention: runtime.db pruned"
    );
    Ok(pruned)
}

/// The retention of `streams.db` at NOW, on the streams owner thread.
pub(crate) async fn streams(
    svc: &laekr::streams::Service,
    r: &Retention,
    now: u64,
) -> villa::Result<(usize, usize)> {
    // streams.db keeps the time of its rows in milliseconds
    let now = now.saturating_mul(1000);
    let (outbox, req) = (
        now.saturating_sub(r.outbox_days.saturating_mul(DAY * 1000)),
        now.saturating_sub(r.req_days.saturating_mul(DAY * 1000)),
    );
    let gone = svc.call(move |_b, st| st.retain(outbox, req)).await??;
    tracing::info!(
        outbox = gone.0,
        req = gone.1,
        "retention: streams.db pruned"
    );
    Ok(gone)
}

/// One run: every store the hub owns here is pruned. A store whose prune fails says so (the log and a notice); the next
/// run is the next day's.
async fn tick(front: &Front) {
    let now = crate::clock::wall_secs();
    let r = front.settings.current().loaded.values.retention;
    let mut ok = true;
    match front.dirs.get() {
        Some(dirs) => {
            if let Err(e) = work(
                &front.writer,
                &front.work_db,
                &r,
                now,
                &dirs.hub.join("archive"),
            )
            .await
            {
                tracing::warn!("retention: work.db: {}", e.message());
                ok = false;
            }
        }
        None => ok = false,
    }
    if let Some(db) = front.core.agents.db()
        && let Err(e) = runtime(db, &r, now as u64).await
    {
        tracing::warn!("retention: runtime.db: {}", e.message());
        ok = false;
    }
    if let Some(svc) = laekr::streams::service_of(front)
        && let Err(e) = streams(&svc, &r, now as u64).await
    {
        tracing::warn!("retention: streams.db: {}", e.message());
        ok = false;
    }
    if !ok {
        front.broadcast(
            "notice",
            serde_json::json!({
                "source": "hub", "level": "warning", "key": "retention-failed", "life": "event",
                "text": "The hub could not prune a store of old rows; it tries again tomorrow. The log names the store.",
            }),
        );
    }
}

/// The hub's retention task: one run when it starts (the end of the hub's start: the stores are open), then one each
/// day. The one wait is the schedule of a day; no event can replace it.
pub async fn run(front: std::sync::Arc<Front>) {
    loop {
        tick(&front).await;
        // timer: user-schedule — the retention's day; nothing announces that a day has passed
        crate::clock::sleep(std::time::Duration::from_secs(DAY)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] pure (a work.db in a folder): an old message is written to the archive of its month, then it goes; a message that
    // waits to be sent and a new one stay; the events the feed has not read stay
    #[test]
    fn work_retention_archives_the_old_messages_then_prunes() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("work.db");
            let db = crate::clock::blocking({
                let file = file.clone();
                move |b| norn::store::CoordDb::spawn(b, file)
            })
            .await
            .unwrap();
            let writer = vitni::coord::Writer {
                db,
                signals: std::sync::Arc::new(vitni::coord::Signals::default()),
            };
            let now = 400.0 * DAY as f64;
            let old = now - 200.0 * DAY as f64;
            let caller = crate::dispatch::Caller {
                class: runstav::registry::Class::Service,
                sid: None,
                job: None,
                conn_id: 0,
            };
            writer
                .write(&caller, "coord/test", move |tx| {
                    for (text, state, at) in [("old", "read", old), ("waiting", "queued", old), ("new", "read", now - 1.0)] {
                        tx.sql().execute(
                            "insert into message (sender, recipient, text, state, at) values ('a', 'b', ?1, ?2, ?3)",
                            (text, state, at),
                        )?;
                    }
                    tx.sql().execute(
                        "insert into event (at, kind, summary) values (?1, 'edit', 's')",
                        [now - 40.0 * DAY as f64],
                    )?;
                    Ok(())
                })
                .await
                .unwrap();
            let read = stjorn::store::WorkDb::spawn(file).unwrap();
            let archive = dir.path().join("archive");
            let pruned = work(&writer, &read, &Retention::default(), now, &archive)
                .await
                .unwrap();
            assert_eq!(pruned.messages, 1);
            assert_eq!(pruned.events, 1);
            let month_file = eitri::fs::read_dir_async(&archive)
                .await
                .unwrap()
                .map(|e| e.unwrap().path())
                .next()
                .expect("an archive file");
            assert!(
                month_file
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .starts_with("messages-")
            );
            let text = eitri::read_string_async(&month_file, 1 << 20)
                .await
                .unwrap();
            assert!(text.contains("\"text\":\"old\""));
        })
    }

    // [D] pure (a work.db in a folder): a run that removes nothing is rolled back, so it is no write (the signals count
    // none and nothing wakes); a run that removes a row is one
    #[test]
    fn a_run_that_prunes_nothing_writes_nothing() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("work.db");
            let db = crate::clock::blocking({
                let file = file.clone();
                move |b| norn::store::CoordDb::spawn(b, file)
            })
            .await
            .unwrap();
            let signals = std::sync::Arc::new(vitni::coord::Signals::default());
            let writer = vitni::coord::Writer {
                db,
                signals: signals.clone(),
            };
            let now = 400.0 * DAY as f64;
            let read = stjorn::store::WorkDb::spawn(file).unwrap();
            let archive = dir.path().join("archive");
            let pruned = work(&writer, &read, &Retention::default(), now, &archive)
                .await
                .unwrap();
            assert_eq!(pruned, work_rt::Pruned::default());
            assert_eq!(signals.writes(), 0, "an empty run is no write");
            let caller = crate::dispatch::Caller {
                class: runstav::registry::Class::Service,
                sid: None,
                job: None,
                conn_id: 0,
            };
            writer
                .write(&caller, "coord/test", move |tx| {
                    tx.sql().execute(
                        "insert into event (at, kind, summary) values (?1, 'edit', 's')",
                        [now - 40.0 * DAY as f64],
                    )?;
                    Ok(())
                })
                .await
                .unwrap();
            assert_eq!(signals.writes(), 1);
            let pruned = work(&writer, &read, &Retention::default(), now, &archive)
                .await
                .unwrap();
            assert_eq!(pruned.events, 1);
            assert_eq!(signals.writes(), 2, "a run that removed a row is one write");
        })
    }

    // [D] pure (a runtime.db in a folder): the old settled rows go from every store of the file
    #[test]
    fn runtime_retention_runs_on_the_store_thread() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let (store, db) = vitni::runtime_db::open(b, dir.path()).unwrap();
            let now = 100 * DAY;
            let pruned = saman::block_on_current(async move {
                db.write(move |c| {
                    let id = urdr::outbox::put(
                        c,
                        "agents",
                        "x",
                        "{}",
                        urdr::outbox::Delivery::AtLeastOnce,
                        now - 9 * DAY,
                    )?;
                    urdr::outbox::ack(c, id)?;
                    Ok(())
                })
                .await
                .unwrap();
                runtime(&db, &Retention::default(), now).await.unwrap()
            });
            assert_eq!(pruned.outbox, 1);
            store.shutdown();
            drop(dir);
        })
        .unwrap();
    }
}
