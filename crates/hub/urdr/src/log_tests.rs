//! The size of a store's write-ahead log (`-wal`): a long run of background writes does not make it grow without an end,
//! and what the store does while the log is cut.
//!
//! test-pattern: real store (D): each wait is for an answer of the store; nothing here decides by a clock.

use crate::disk::Disks;
use crate::pressure::Limits;
use crate::sync::Before;
use crate::thread::Opts;
use crate::{Handle, Mode, Schema, Store, StoreSpec};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const MIB: u64 = 1 << 20;

static BLOBS: Schema = Schema::once("log.db", || "create table t(x blob);".into());

/// A store in DIR whose log has the limit of HARD bytes, its sync thread told BEFORE.
fn open(b: &saman::Blocking, dir: &Path, hard: u64, before: Option<Before>) -> (Store, Handle) {
    open_on(b, dir, hard, before, &Disks::default())
}

/// [`open`] on DISKS, which the stores of one hub share.
fn open_on(
    b: &saman::Blocking,
    dir: &Path,
    hard: u64,
    before: Option<Before>,
    disks: &Disks,
) -> (Store, Handle) {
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
    let opts = Opts {
        limits,
        before,
        disks: Some(disks),
        ..Opts::standard()
    };
    Store::spawn_in(b, spec, opts).unwrap()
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
                largest <= 6 * MIB,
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

/// A failure bound of real time: nothing decides by it, a hang ends there.
const BOUND: std::time::Duration = std::time::Duration::from_secs(20);

/// Until F's answer holds; WHAT is named when it never does.
async fn until<F: std::future::Future<Output = bool>>(what: &str, f: impl Fn() -> F) {
    let seen = stund::real::timeout(BOUND, async {
        while !f().await {
            stund::real::sleep(std::time::Duration::from_millis(5)).await;
        }
    });
    assert!(seen.await.is_ok(), "never: {what}");
}

/// A question that keeps its state of the file until the sender is dropped. It runs when this returns.
async fn asks(
    h: &Handle,
    sql: &'static str,
    attached: Option<std::path::PathBuf>,
) -> (saman::Task<()>, std::sync::mpsc::Sender<()>) {
    let (release, released) = std::sync::mpsc::channel::<()>();
    let (began, begun) = tokio::sync::oneshot::channel();
    let h = h.clone();
    let question = saman::spawn("urdr-test-ask", async move {
        h.read(move |c| {
            if let Some(path) = attached {
                let uri = format!("file:{}?mode=ro", path.display());
                c.execute("attach database ?1 as other", [uri])?;
            }
            let tx = c.unchecked_transaction()?;
            tx.query_row(sql, [], |r| r.get::<_, i64>(0))?;
            assert!(began.send(()).is_ok());
            // the sender's drop ends the wait
            assert!(
                saman::entry(|b| saman::recv(b, &released))
                    .unwrap()
                    .is_err()
            );
            Ok(())
        })
        .await
        .unwrap();
    });
    begun.await.unwrap();
    (question, release)
}

/// Catches: a question that read for longer than the cut waited kept the log, and only the next write asked again: a
/// store that nobody wrote any more kept its log. The question can be one of the store, or one of another store that
/// attached the file (each question by meaning reads the cache of the vectors so).
#[test]
fn the_log_is_cut_when_the_question_that_held_it_ends_with_no_new_write() {
    for of_another_store in [false, true] {
        saman::entry(|b| {
            let (dir, else_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let disks = Disks::default();
            let (store, h) = open_on(b, dir.path(), 4 * MIB, None, &disks);
            let (other, o) = open_on(b, else_dir.path(), 4 * MIB, None, &disks);
            saman::block_on_current(async {
                write(&h, 1).await;
                let (question, release) = if of_another_store {
                    let file = Some(dir.path().join("log.db"));
                    asks(&o, "select count(*) from other.t", file).await
                } else {
                    asks(&h, "select count(*) from t", None).await
                };
                // the last write asks for a cut and for a checkpoint: both have run, and the question held the log
                write(&h, 5).await;
                until("the cut was tried", || async { h.checkpoints() >= 2 }).await;
                assert!(log_size(dir.path()).await >= 4 * MIB);
                drop(release);
                question.await.unwrap();
                until("the log is cut when the question has ended", || async {
                    log_size(dir.path()).await == 0
                })
                .await;
                shutdown(store).await;
                shutdown(other).await;
            });
        })
        .unwrap();
    }
}

/// Background work waits while a question holds the log at its limit, so the log does not grow with the length of that
/// question.
#[test]
fn the_log_does_not_grow_while_a_long_question_holds_it() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (store, h) = open(b, dir.path(), 4 * MIB, None);
        saman::block_on_current(async {
            write(&h, 1).await;
            let (question, release) = asks(&h, "select count(*) from t", None).await;
            let work = h.background();
            let pass = saman::spawn("urdr-test", async move {
                for _ in 0..30 {
                    write(&work, 1).await;
                }
            });
            until("the log is at its limit", || async {
                log_size(dir.path()).await >= 4 * MIB
            })
            .await;
            for _ in 0..200 {
                write(&h, 0).await;
            }
            let size = log_size(dir.path()).await;
            assert!(size <= 6 * MIB, "the log had {size} bytes");
            assert!(!pass.is_finished());
            drop(release);
            question.await.unwrap();
            pass.await.unwrap();
            assert_eq!(rows(&h).await, 231);
            shutdown(store).await;
        });
    })
    .unwrap();
}

/// A reader that is no question of this process (another program that looks at the file) gives no event at its end: the
/// background work goes on, one write for each cut that it held.
#[test]
fn a_reader_of_another_program_does_not_stop_the_background_work() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (store, h) = open(b, dir.path(), 4 * MIB, None);
        saman::block_on_current(async {
            write(&h, 1).await;
            let program = crate::open_readonly(&dir.path().join("log.db")).unwrap();
            let tx = program.unchecked_transaction().unwrap();
            let n: i64 = tx
                .query_row("select count(*) from t", [], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 1);
            let work = h.background();
            let pass = saman::spawn("urdr-test", async move {
                for _ in 0..12 {
                    write(&work, 1).await;
                }
            });
            until("the background work goes on", || async {
                pass.is_finished()
            })
            .await;
            pass.await.unwrap();
            drop(tx);
            drop(program);
            write(&h, 0).await;
            until("the log is cut", || async {
                log_size(dir.path()).await == 0
            })
            .await;
            shutdown(store).await;
        });
    })
    .unwrap();
}

/// Catches: a log of 625 MB that a program before this limit left stayed until a write asked for a cut. The store cuts it
/// when it opens.
#[test]
fn a_large_log_that_the_store_finds_is_cut_at_the_opening() {
    saman::entry(|b| {
        let (dir, left) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (before, release) = held();
        let (store, h) = open(b, dir.path(), 64 * MIB, Some(before));
        saman::block_on_current(async {
            for _ in 0..6 {
                write(&h, 1).await;
            }
        });
        // the files as a program that was killed leaves them
        for f in ["log.db", "log.db-wal"] {
            eitri::fs::copy(b, dir.path().join(f), left.path().join(f)).unwrap();
        }
        drop(release);
        let (found, f) = open(b, left.path(), 4 * MIB, None);
        saman::block_on_current(async {
            assert_eq!(rows(&f).await, 6);
            until("the log that was there is cut", || async {
                log_size(left.path()).await == 0
            })
            .await;
            assert_eq!(rows(&f).await, 6);
            shutdown(store).await;
            shutdown(found).await;
        });
    })
    .unwrap();
}
