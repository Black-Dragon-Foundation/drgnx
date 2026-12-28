//! The job store's retention is run by the queue's owner: at its first tick and once a day, by the bounds the settings say
//! at the run (hub supervisor design, "S4").
//!
//! test-pattern: [D] pure: a queue fed by hand (`test_queue`), the file read back.

use super::*;

const DAY: u64 = 86_400;

/// The rows of `disk_evictions` on the file (a read-only connection beside the store's writer).
fn evictions(b2: &saman::Blocking, dir: &std::path::Path) -> i64 {
    let path = dir.join("jobs.db");
    let file = crate::blocking(b2, move |b| {
        urdr::open_store(
            b,
            &urdr::StoreSpec {
                path,
                mode: urdr::Mode::ReadOnly {
                    readers: urdr::READERS,
                },
                must_exist: false,
                schema: Some(&crate::jobs_db::SCHEMA),
            },
        )
    })
    .unwrap();
    file.query_row("select count(*) from disk_evictions", [], |r| r.get(0))
        .unwrap()
}

/// One old eviction row, put in by a connection of its own.
fn put_eviction(b2: &saman::Blocking, dir: &std::path::Path, id: &str, at: u64) {
    let path = dir.join("jobs.db");
    let id = id.to_owned();
    crate::blocking(b2, move |b| {
        let c = urdr::open_store(
            b,
            &urdr::StoreSpec {
                path,
                mode: urdr::Mode::ReadWrite { file_mode: 0o600 },
                must_exist: false,
                schema: Some(&crate::jobs_db::SCHEMA),
            },
        )
        .unwrap();
        c.execute(
            "insert into disk_evictions(machine, id, kind, owner, bytes, why, at) values ('m', ?1, 'k', 'o', 1, 'w', ?2)",
            (id, at as i64),
        )
        .unwrap();
    });
}

/// The events of the graph before AT on the file, read by the writer after every batch sent before the first poll. The
/// owner answers after the writer's ack, so with the writer held this waits.
async fn events_before(q: &Queue, at: u64) -> i64 {
    let read = q
        .setup_ask(move |_, _, st| {
            st.store.later(move |c| {
                c.query_row(
                    "select count(*) from graph_event where at < ?1",
                    [at as i64],
                    |r| r.get(0),
                )
                .unwrap()
            })
        })
        .await;
    read.unwrap().await.unwrap()
}

// [D] pure: the prune of the graph's events is many short transactions, and the writer takes other work between them: a
// read that waits behind the first step is answered when one step is done, not the whole prune; the rest follows with
// no further tick
#[test]
fn the_writer_takes_other_work_between_the_steps_of_the_graphs_prune() {
    use crate::runners::graph::{Edge, Event, PRUNE_ROWS, Rel, save};
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            let now = 4_000_000_000;
            q.sync_clock(now);
            let cut = now - 14 * DAY;
            // each job came and went, but the last one, which is still there
            let n = PRUNE_ROWS as u64 * 2 + 500;
            let events: Vec<Event> = (0..=n)
                .map(|i| Event {
                    at: cut - DAY,
                    add: i % 2 == 0,
                    edge: Edge {
                        from: format!("job:x{}", i / 2),
                        to: "slot:local/1".into(),
                        rel: Rel::RunsIn,
                        note: String::new(),
                    },
                })
                .collect();
            let total = events.len() as i64;
            q.core(move |st| {
                st.store
                    .write_rows(Box::new(move |c| save(c, &events)))
                    .unwrap();
            });
            assert_eq!(events_before(&q, cut).await, total);
            let hold = q.pause_writer(b);
            q.tick_soon();
            // the owner's turn has ended: its first step is on its way to the held writer
            q.settle_owner(false);
            let mut behind_one_step = Box::pin(events_before(&q, cut));
            assert!(
                super::writer::polled(&mut behind_one_step).is_none(),
                "the read is sent, and waits for the held writer"
            );
            // the owner has handed the read to the writer too, so the first group that the writer takes after the hold is
            // the first step and the read, and the read runs right after its commit. A read still in the owner's mailbox
            // could share a group with the second step, which the owner sends after the commit of the first
            q.settle_owner(false);
            hold.release();
            assert_eq!(
                behind_one_step.await,
                total - PRUNE_ROWS as i64,
                "one step is done when the read behind it is answered"
            );
            // each flush ends with the next step in the owner's mailbox: three steps, the last one of 501 rows
            for _ in 0..4 {
                q.flush().await;
            }
            assert_eq!(
                events_before(&q, cut).await,
                1,
                "the job that is still there"
            );
        })
    })
    .unwrap();
}

/// The time of the last whole retention that the file keeps, read by the writer after every batch sent before.
async fn last_whole_run(q: &Queue) -> Option<String> {
    let read = q
        .setup_ask(|_, _, st| st.store.later(|c| urdr::meta(c, "retained_at").unwrap()))
        .await;
    read.unwrap().await.unwrap()
}

// [D] pure: a hub that starts less than a day after the last retention runs none, and its clock waits for the rest of
// that day
#[test]
fn a_restart_within_the_day_runs_no_retention() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let now = 4_000_000_000;
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            q.tick(now);
            q.flush().await;
            assert_eq!(last_whole_run(&q).await, Some(now.to_string()));
            assert!(q.end(b).is_some(), "the last queue ended");
            let (again, _rx) = test_queue(b, dir.path(), None, false);
            put_eviction(b, dir.path(), "old", now - 60 * DAY);
            assert_eq!(again.next_due_on_owner(now + 3600), Some(now + DAY));
            again.tick(now + 3600);
            again.flush().await;
            assert_eq!(evictions(b, dir.path()), 1, "not before a day has passed");
            again.tick(now + DAY);
            again.flush().await;
            assert_eq!(evictions(b, dir.path()), 0, "the day's run");
            assert_eq!(last_whole_run(&again).await, Some((now + DAY).to_string()));
        })
    })
    .unwrap();
}

// [D] pure: a hub that was stopped for more than a day runs the retention at its first tick, and so does one whose clock
// went back behind the last run; each keeps its own time
#[test]
fn a_restart_after_days_or_with_a_clock_that_went_back_runs_the_retention() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let first = 4_000_000_000;
            for now in [first, first + 3 * DAY, first - 2 * DAY] {
                let (q, _rx) = test_queue(b, dir.path(), None, false);
                put_eviction(b, dir.path(), "old", first - 60 * DAY);
                q.tick(now);
                q.flush().await;
                assert_eq!(evictions(b, dir.path()), 0, "the start's run at {now}");
                assert_eq!(last_whole_run(&q).await, Some(now.to_string()));
                assert!(q.end(b).is_some(), "the queue ended");
            }
        })
    })
    .unwrap();
}

// [D] pure: a retention that the hub's end cut off between two steps of the graph's prune is not a run: the file keeps no
// time for it, and the next start does the rest at its first tick, within the day too
#[test]
fn a_retention_that_stopped_part_way_runs_again_at_the_next_start() {
    use crate::runners::graph::{Edge, Event, PRUNE_ROWS, Rel, save};
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            let now = 4_000_000_000;
            q.sync_clock(now);
            let cut = now - 14 * DAY;
            // four steps; each job came and went, but the last one, which is still there
            let n = PRUNE_ROWS as u64 * 3 + 500;
            let events: Vec<Event> = (0..=n)
                .map(|i| Event {
                    at: cut - DAY,
                    add: i % 2 == 0,
                    edge: Edge {
                        from: format!("job:x{}", i / 2),
                        to: "slot:local/1".into(),
                        rel: Rel::RunsIn,
                        note: String::new(),
                    },
                })
                .collect();
            let total = events.len() as i64;
            q.core(move |st| {
                st.store
                    .write_rows(Box::new(move |c| save(c, &events)))
                    .unwrap();
            });
            assert_eq!(events_before(&q, cut).await, total);
            let hold = q.pause_writer(b);
            q.tick_soon();
            q.settle_owner(false);
            // behind the first step the writer waits again, with that step committed
            let (reached, here) = tokio::sync::oneshot::channel::<()>();
            let (go, wait) = std::sync::mpsc::channel::<()>();
            let mut behind = Box::pin(q.setup_ask(move |_, _, st| {
                st.store.later(move |_| {
                    saman::delivered(reached.send(()), "the first step is done");
                    if !matches!(saman::entry(|b| saman::recv(b, &wait)), Ok(Ok(()))) {
                        tracing::debug!("the test ended before its word");
                    }
                })
            }));
            assert!(super::writer::polled(&mut behind).is_none());
            q.settle_owner(false);
            hold.release();
            here.await.unwrap();
            // the second step waits for the writer, and the batch behind it fails: the queue ends before the third
            q.settle_owner(false);
            q.fail_next_batch();
            go.send(()).unwrap();
            assert!(q.end(b).is_some(), "the queue ended");

            let (again, _rx) = test_queue(b, dir.path(), None, false);
            assert_eq!(last_whole_run(&again).await, None, "it did not end");
            let left = events_before(&again, cut).await;
            assert!((2..total).contains(&left), "part of it is done: {left}");
            again.tick(now + 60);
            // each flush ends with the next step in the owner's mailbox
            for _ in 0..6 {
                again.flush().await;
            }
            // the job that is still there: its row is moved to just before the cut of this run
            assert_eq!(events_before(&again, cut + 60).await, 1);
            assert_eq!(last_whole_run(&again).await, Some((now + 60).to_string()));
        })
    })
    .unwrap();
}

// [D] pure: the first tick runs the retention (the start), and the next one a day after, never in between; the bounds are
// the ones the reader says at the run
#[test]
fn retention_runs_at_start_and_daily_by_its_owner() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            // after any time the queue's own restore ticked at: the first tick here is a run
            let now = 4_000_000_000;
            q.read_retention(Arc::new(|| crate::runners::job::retention::Bounds {
                disk_evictions_days: 30,
                ..Default::default()
            }));
            put_eviction(b, dir.path(), "first", now - 40 * DAY);
            q.tick(now);
            q.flush().await;
            assert_eq!(evictions(b, dir.path()), 0, "the start's run");
            put_eviction(b, dir.path(), "second", now - 40 * DAY);
            q.tick(now + 3600);
            q.flush().await;
            assert_eq!(evictions(b, dir.path()), 1, "not before a day has passed");
            q.tick(now + DAY + 10);
            q.flush().await;
            assert_eq!(evictions(b, dir.path()), 0, "the daily run");
        })
    })
    .unwrap();
}
