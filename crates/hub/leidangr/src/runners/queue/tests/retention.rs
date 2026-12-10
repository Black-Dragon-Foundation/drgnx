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
                mode: urdr::Mode::ReadOnly,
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
                mode: urdr::Mode::ReadWrite {
                    file_mode: 0o600,
                    synchronous_full: false,
                },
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
