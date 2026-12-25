//! The size of a store's write-ahead log (`-wal`): a long run of background writes does not make it grow without an end,
//! and what the store does while the log is cut.
//!
//! test-pattern: real store (D): each wait is for an answer of the store; nothing here decides by a clock.

use crate::pressure::Limits;
use crate::sync::Before;
use crate::{Handle, Mode, Schema, Store, StoreSpec};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const MIB: u64 = 1 << 20;

static BLOBS: Schema = Schema::once("log.db", || "create table t(x blob);".into());

/// A store in DIR whose log has the limit of HARD bytes, its sync thread told BEFORE.
fn open(b: &saman::Blocking, dir: &Path, hard: u64, before: Option<Before>) -> (Store, Handle) {
    let limits = Limits {
        wal_warn: hard / 2,
        wal_clear: hard / 4,
        wal_hard: hard,
        ..Limits::DEFAULT
    };
    let spec = StoreSpec {
        path: dir.join("log.db"),
        mode: Mode::ReadWrite { file_mode: 0o600 },
        schema: Some(&BLOBS),
    };
    Store::spawn_tuned(b, spec, limits, before).unwrap()
}

/// A row of N MiB, written with H.
async fn write(h: &Handle, n: u64) {
    let bytes = i64::try_from(n * MIB).unwrap();
    h.write(move |c| Ok(c.execute("insert into t values (zeroblob(?1))", [bytes])?))
        .await
        .unwrap();
}

async fn rows(h: &Handle) -> i64 {
    h.on_owner()
        .read(|c| Ok(c.query_row("select count(*) from t", [], |r| r.get(0))?))
        .await
        .unwrap()
}

/// The size of the log of the store in DIR.
async fn log_size(dir: &Path) -> u64 {
    let wal = dir.join("log.db-wal");
    saman::spawn_blocking("urdr-test", move |b| {
        eitri::fs::metadata(b, &wal).map_or(0, |m| m.len())
    })
    .await
    .unwrap()
}

async fn shutdown(store: Store) {
    saman::spawn_blocking("urdr-test", move |_b| store.shutdown())
        .await
        .unwrap();
}

/// Catches: the first pass over 175,000 files left a log of 34.6 GB beside a database of 0.6 GB. Each checkpoint copied
/// what there was, and a commit came before it ended, so the log never began again.
#[test]
fn the_log_stays_small_in_a_long_run_of_background_writes_while_questions_read() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (store, h) = open(b, dir.path(), 4 * MIB, None);
        saman::block_on_current(async {
            let stop = Arc::new(AtomicBool::new(false));
            // always some question reads, each with a snapshot of its own time
            let questions: Vec<_> = (0..4)
                .map(|_| {
                    let (h, stop) = (h.clone(), stop.clone());
                    saman::spawn("urdr-test-ask", async move {
                        while !stop.load(Ordering::SeqCst) {
                            h.read(|c| {
                                Ok(c.query_row(
                                    "with recursive n(i) as (select 1 union all select i + 1 from n where i < 20000)
                                     select count(*) + (select count(*) from t) from n",
                                    [],
                                    |r| r.get::<_, i64>(0),
                                )?)
                            })
                            .await
                            .unwrap();
                        }
                    })
                })
                .collect();
            let work = h.background();
            let mut largest = 0;
            for _ in 0..40 {
                write(&work, 1).await;
                largest = largest.max(log_size(dir.path()).await);
            }
            stop.store(true, Ordering::SeqCst);
            for q in questions {
                q.await.unwrap();
            }
            assert_eq!(rows(&h).await, 40);
            assert!(
                largest <= 12 * MIB,
                "40 MiB written, the log's limit is 4 MiB, and it had {largest} bytes"
            );
            shutdown(store).await;
        });
    })
    .unwrap();
}

/// A sync thread that stands still before its next checkpoint until the sender is used (or dropped).
fn held() -> (Before, std::sync::mpsc::Sender<()>) {
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = Mutex::new(released);
    let before: Before = Arc::new(move || {
        // a dropped sender lets it go for good
        if saman::entry(|b| saman::recv(b, &saman::lock(&released))).is_err() {
            tracing::debug!("the test's hold has no token");
        }
    });
    (before, release)
}

/// While the log is cut, background work waits and an interactive write does not; the end of the cut lets it go on.
#[test]
fn only_background_work_waits_while_the_log_is_cut() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (before, release) = held();
        let (store, h) = open(b, dir.path(), 4 * MIB, Some(before));
        saman::block_on_current(async {
            write(&h, 5).await;
            let work = h.background();
            let waits = saman::spawn("urdr-test", async move { write(&work, 1).await });
            for _ in 0..20 {
                write(&h, 0).await;
            }
            assert_eq!(rows(&h).await, 21, "the background write waits");
            assert!(!waits.is_finished());
            drop(release);
            waits.await.unwrap();
            assert_eq!(rows(&h).await, 22);
            assert!(log_size(dir.path()).await < 4 * MIB, "the log was cut");
            shutdown(store).await;
        });
    })
    .unwrap();
}

/// What waits for the cut is written when the store stops: a stop loses nothing.
#[test]
fn a_stop_writes_the_background_work_that_waits_for_the_cut() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (before, release) = held();
        let (store, h) = open(b, dir.path(), 4 * MIB, Some(before));
        saman::block_on_current(async {
            write(&h, 5).await;
            let work = h.background();
            let waits = saman::spawn("urdr-test", async move { write(&work, 1).await });
            for _ in 0..20 {
                write(&h, 0).await;
            }
            assert!(!waits.is_finished(), "the background write waits");
            let stopped = saman::spawn("urdr-test", shutdown(store));
            waits.await.unwrap();
            drop(release);
            stopped.await.unwrap();
        });
    })
    .unwrap();
}
