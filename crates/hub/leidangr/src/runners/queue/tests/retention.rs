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
