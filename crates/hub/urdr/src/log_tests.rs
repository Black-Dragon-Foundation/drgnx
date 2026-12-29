//! The size of a store's write-ahead log (`-wal`): a long run of background writes does not make it grow without an end,
//! and what the store does while the log is cut.
//!
//! test-pattern: real store (D): each wait is for an answer of the store; nothing here decides by a clock.

use crate::disk::Disks;
use crate::pressure::Limits;
use crate::sync::{At, Before};
use crate::thread::Opts;
use crate::{Handle, Mode, Schema, Store, StoreSpec};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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
    open_as(b, dir, hard, before, disks, &BLOBS)
}

/// [`open_on`] with the file of SCHEMA.
fn open_as(
    b: &saman::Blocking,
    dir: &Path,
    hard: u64,
    before: Option<Before>,
    disks: &Disks,
    schema: &'static Schema,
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
        must_exist: false,
        schema: Some(schema),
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

/// Four askers until STOP: always some question reads, each with a snapshot of its own time.
fn questions(h: &Handle, stop: &Arc<AtomicBool>) -> Vec<saman::Task<()>> {
    let ask = |_| {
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
    };
    (0..4).map(ask).collect()
}

/// What [`load`] saw.
struct Seen {
    /// The largest log, in bytes.
    largest: u64,
    /// The interactive writes that were at a cut (the log was smaller after them than before), and the others.
    at_cut: Vec<Duration>,
    other: Vec<Duration>,
}

/// The whole load at once: MIB MiB of background writes, questions that overlap, and small interactive writes with PAUSE
/// between them, until the background work is done.
async fn load(h: &Handle, dir: &Path, mib: usize, pause: Duration) -> Seen {
    let stop = Arc::new(AtomicBool::new(false));
    let asking = questions(h, &stop);
    let work = {
        let (h, stop) = (h.background(), stop.clone());
        saman::spawn("urdr-test-work", async move {
            for _ in 0..mib {
                write(&h, 1).await;
            }
            stop.store(true, Ordering::SeqCst);
        })
    };
    let (mut at_cut, mut other, mut largest, mut before) = (Vec::new(), Vec::new(), 0, 0);
    while !stop.load(Ordering::SeqCst) {
        let start = stund::real::instant();
        write(h, 0).await;
        let took = start.elapsed();
        let size = log_size(dir).await;
        if size < before {
            at_cut.push(took);
        } else {
            other.push(took);
        }
        (largest, before) = (largest.max(size), size);
        stund::real::sleep(pause).await;
    }
    work.await.unwrap();
    for q in asking {
        q.await.unwrap();
    }
    Seen {
        largest,
        at_cut,
        other,
    }
}

/// Catches: a cut ran only when nothing was left to copy and waited for no read. With interactive writes that go on that
/// moment does not come, and with questions that overlap some read always runs: the log was never cut.
#[test]
fn the_log_is_cut_while_interactive_writes_and_questions_go_on() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (store, h) = open(b, dir.path(), 4 * MIB, None);
        saman::block_on_current(async {
            let seen = load(&h, dir.path(), 40, Duration::from_millis(1)).await;
            // how large it was between two cuts says how busy the machine is: when the questions leave no gap, the background
            // work goes on after two waits (a full gate, 2026-12-28: 22 MiB). A log that is never cut has all 40 MiB
            assert!(
                !seen.at_cut.is_empty(),
                "40 MiB written, the log's limit is 4 MiB, and it was never cut: it had {} bytes",
                seen.largest
            );
            shutdown(store).await;
        });
    })
    .unwrap();
}

static DURABLE: Schema = Schema {
    commit: Some(crate::schema::Commit::Durable),
    ..Schema::once("log.db", || "create table t(x blob);".into())
};

/// The middle, the 99th of 100 and the longest of TIMES.
fn told(times: &mut [Duration]) -> String {
    times.sort_unstable();
    let Some(last) = times.len().checked_sub(1) else {
        return "none".into();
    };
    let ms = |i: usize| times[i].as_secs_f64() * 1e3;
    format!(
        "{} writes, middle {:.1} ms, 99 % under {:.1} ms, longest {:.1} ms",
        times.len(),
        ms(last / 2),
        ms(last * 99 / 100),
        ms(last)
    )
}

/// How long an interactive write waits at a cut, over at least 50 cuts on the disk that `TMPDIR` names. A control call must
/// end within 250 ms. The rows write about 1 GB.
#[test]
#[ignore = "timing: interactive writes while the log is cut, on the real disk"]
fn an_interactive_write_waits_less_than_a_control_call_may() {
    for (name, schema, limit, mib, pause) in [
        ("limit 4, fast, one each 5 ms", &BLOBS, 4, 220, 5),
        ("limit 4, durable, one each 5 ms", &DURABLE, 4, 220, 5),
        ("limit 4, fast, no pause", &BLOBS, 4, 60, 0),
    ] {
        tell(name, schema, limit, mib, pause);
    }
}

/// The same at the limit that a store has. The first cuts left the flush of the whole log to the step that holds the writes,
/// and the time of a flush grows with the log, which a small limit does not show. Ten cuts, which write about 1.3 GB.
#[test]
#[ignore = "timing: interactive writes while a log of 64 MiB is cut, on the real disk"]
fn an_interactive_write_waits_less_than_a_control_call_may_at_the_real_limit() {
    tell("limit 64, fast, one each 5 ms", &BLOBS, 64, 660, 5);
}

/// Says what [`load`] saw on a new store.
fn tell(name: &str, schema: &'static Schema, limit: u64, mib: usize, pause: u64) {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let disks = Disks::default();
        let (store, h) = open_as(b, dir.path(), limit * MIB, None, &disks, schema);
        saman::block_on_current(async {
            let mut seen = load(&h, dir.path(), mib, Duration::from_millis(pause)).await;
            annall::cli_out(&format!(
                "{name}: the log had {:.1} MiB at most\n  at a cut: {}\n  else: {}",
                seen.largest as f64 / MIB as f64,
                told(&mut seen.at_cut),
                told(&mut seen.other)
            ))
            .unwrap();
            shutdown(store).await;
        });
    })
    .unwrap();
}

/// The same while a reader of another process holds the log: each try of a cut holds the writes for its whole time.
#[test]
#[ignore = "timing: interactive writes while a reader of another process holds the log, on the real disk"]
fn an_interactive_write_waits_less_than_a_control_call_may_while_the_log_is_held_outside() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (store, h) = open(b, dir.path(), 4 * MIB, None);
        saman::block_on_current(async {
            write(&h, 1).await;
            let program = crate::open_readonly(&dir.path().join("log.db")).unwrap();
            let tx = program.unchecked_transaction().unwrap();
            tx.query_row("select count(*) from t", [], |r| r.get::<_, i64>(0))
                .unwrap();
            let mut seen = load(&h, dir.path(), 40, Duration::from_millis(5)).await;
            seen.other.append(&mut seen.at_cut);
            annall::cli_out(&format!(
                "held outside: the log had {:.1} MiB at most\n  {}",
                seen.largest as f64 / MIB as f64,
                told(&mut seen.other)
            ))
            .unwrap();
            drop(tx);
            shutdown(store).await;
        });
    })
    .unwrap();
}

/// Questions of this process, one after the other, each LENGTH long, until STOP; QUESTION is the first, which runs. Between
/// two is a time of GAP; with none, the next one begins before the last one ends, so some question always runs.
fn chain(
    h: &Handle,
    question: (saman::Task<()>, std::sync::mpsc::Sender<()>),
    length: Duration,
    gap: Option<Duration>,
    stop: &Arc<AtomicBool>,
) -> saman::Task<()> {
    const ASK: &str = "select count(*) from t";
    let (h, stop) = (h.clone(), stop.clone());
    saman::spawn("urdr-test-chain", async move {
        let (mut runs, mut release) = question;
        while !stop.load(Ordering::SeqCst) {
            stund::real::sleep(length).await;
            let next = if let Some(gap) = gap {
                drop(release);
                runs.await.unwrap();
                if !gap.is_zero() {
                    stund::real::sleep(gap).await;
                }
                asks(&h, ASK, None).await
            } else {
                let next = asks(&h, ASK, None).await;
                drop(release);
                runs.await.unwrap();
                next
            };
            (runs, release) = next;
        }
        drop(release);
        runs.await.unwrap();
    })
}

/// How much of the time the tries of a cut hold the writes, while questions of this process hold the log of 64 MiB one
/// after the other, with one interactive write each 5 ms, and background writes of 64 KiB with 5 ms between them. A write
/// must end within 250 ms, and the tries together must hold the writes for no more than about a tenth of the time. It says
/// too when the cut came, and how long the background work waited. The row writes about 1.2 GB.
#[test]
#[ignore = "timing: interactive writes while questions hold the log one after the other, on the real disk"]
fn the_tries_of_a_cut_leave_the_time_to_the_writes_while_questions_hold_the_log() {
    for (length, gap) in [
        (60, None),
        (60, Some(0)),
        (60, Some(5)),
        (60, Some(20)),
        (100, None),
        (300, None),
    ] {
        let gap = gap.map(Duration::from_millis);
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            // the beginning and the end of each step that holds the writes
            let tries = Arc::new(Mutex::new(Vec::new()));
            let began = Mutex::new(None);
            let noted = tries.clone();
            let before: Before = Arc::new(move |at| match at {
                At::Holds => *saman::lock(&began) = Some(stund::real::instant()),
                At::Ran => {
                    if let Some(from) = saman::lock(&began).take() {
                        saman::lock(&noted).push((from, from.elapsed()));
                    }
                }
                At::Checkpoint | At::Noted => {}
            });
            let (store, h) = open(b, dir.path(), 64 * MIB, Some(before));
            saman::block_on_current(async {
                write(&h, 1).await;
                let first = asks(&h, "select count(*) from t", None).await;
                for _ in 0..64 {
                    write(&h, 1).await;
                }
                let stop = Arc::new(AtomicBool::new(false));
                let start = stund::real::instant();
                let questions = chain(&h, first, Duration::from_millis(length), gap, &stop);
                let work = {
                    let (h, stop) = (h.background(), stop.clone());
                    saman::spawn("urdr-test-work", async move {
                        let mut waits = Vec::new();
                        while !stop.load(Ordering::SeqCst) {
                            let asked = stund::real::instant();
                            h.write(|c| {
                                Ok(c.execute("insert into t values (zeroblob(65536))", [])?)
                            })
                            .await
                            .unwrap();
                            waits.push(asked.elapsed());
                            stund::real::sleep(Duration::from_millis(5)).await;
                        }
                        waits
                    })
                };
                let (mut waits, mut cut_after) = (Vec::new(), None);
                while start.elapsed() < Duration::from_secs(5) {
                    let asked = stund::real::instant();
                    write(&h, 0).await;
                    waits.push(asked.elapsed());
                    if cut_after.is_none() && log_size(dir.path()).await < 32 * MIB {
                        cut_after = Some(start.elapsed());
                    }
                    stund::real::sleep(Duration::from_millis(5)).await;
                }
                let took = start.elapsed().as_secs_f64();
                stop.store(true, Ordering::SeqCst);
                questions.await.unwrap();
                let mut work = work.await.unwrap();
                let worked: f64 = work.iter().map(Duration::as_secs_f64).sum();
                let size = log_size(dir.path()).await as f64 / MIB as f64;
                let tries: Vec<_> = saman::lock(&tries)
                    .iter()
                    .copied()
                    .filter(|(at, _)| *at >= start && at.duration_since(start).as_secs_f64() < took)
                    .collect();
                let ms = |d: Duration| d.as_secs_f64() * 1e3;
                let held: f64 = tries.iter().map(|(_, d)| ms(*d)).sum();
                let worst = tries
                    .iter()
                    .map(|(from, _)| {
                        tries
                            .iter()
                            .filter(|(at, _)| {
                                at >= from && at.duration_since(*from) < Duration::from_secs(1)
                            })
                            .map(|(_, d)| ms(*d))
                            .sum()
                    })
                    .fold(0.0, f64::max);
                annall::cli_out(&format!(
                    "questions of {length} ms, gap {gap:?}: {:.1} steps a second that hold the writes, for {:.0} ms a \
                     second, {worst:.0} in the worst second, {:.1} by the longest\n  the log was cut: {}, and has \
                     {size:.1} MiB at the end\n  interactive: {}\n  background: {}, {:.0} % of the time in a write",
                    tries.len() as f64 / took,
                    held / took,
                    tries.iter().map(|(_, d)| ms(*d)).fold(0.0, f64::max),
                    cut_after.map_or("never".into(), |d| format!("after {:.0} ms", ms(d))),
                    told(&mut waits),
                    told(&mut work),
                    worked / took * 100.0
                ))
                .unwrap();
                shutdown(store).await;
            });
        })
        .unwrap();
    }
}

/// [`held_at`] for the step of a cut that holds the writes, and how many times the sync thread came there.
fn held_steps() -> (Before, Arc<AtomicUsize>, std::sync::mpsc::Sender<()>) {
    let (at_step, release) = held_at(At::Holds);
    let steps = Arc::new(AtomicUsize::new(0));
    let counted = steps.clone();
    let before: Before = Arc::new(move |at| {
        if at == At::Holds {
            counted.fetch_add(1, Ordering::SeqCst);
        }
        at_step(at);
    });
    (before, steps, release)
}

/// Catches: while questions of this process held the log one after the other, the cut was tried at the end of each, and
/// each try held the writes for 50 ms: 80 % of the time with questions of 60 ms. After the tries of the cut, one that finds
/// a question on the log ends before the step that holds the writes.
#[test]
fn a_later_try_holds_no_write_while_a_question_holds_the_log() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (before, steps, release) = held_steps();
        // only counted
        drop(release);
        // under the size that asks for a checkpoint of its own: only cuts are counted
        let (store, h) = open(b, dir.path(), MIB, Some(before));
        saman::block_on_current(async {
            const ASK: &str = "select count(*) from t";
            write(&h, 0).await;
            let (mut runs, mut release) = asks(&h, ASK, None).await;
            write(&h, 1).await;
            until("the first try", || async { h.checkpoints() == 1 }).await;
            for n in 2..=8 {
                let next = asks(&h, ASK, None).await;
                // the next question is on an older state now
                write(&h, 0).await;
                drop(release);
                runs.await.unwrap();
                (runs, release) = next;
                until("the next try", || async { h.checkpoints() == n }).await;
            }
            // the first question kept the whole large commit from being copied, the next two only a small one
            assert_eq!(steps.load(Ordering::SeqCst), 2, "the tries of the cut");
            assert!(log_size(dir.path()).await >= MIB);
            drop(release);
            runs.await.unwrap();
            until("the log is cut", || async {
                log_size(dir.path()).await == 0
            })
            .await;
            shutdown(store).await;
        });
    })
    .unwrap();
}

/// A question that begins after the last commit does not stop the copy, but it stops the last step of the cut. It is no
/// reader outside, however often it happens: the log is cut at the end of the last one, with no more write.
#[test]
fn questions_on_the_newest_state_are_no_holder_outside() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (before, steps, release) = held_steps();
        let (store, h) = open(b, dir.path(), MIB, Some(before));
        // dropped before the store when the test fails: the sync thread must not stand for good
        let release = release;
        saman::block_on_current(async {
            write(&h, 1).await;
            for n in 1..=5 {
                until("the step that holds the writes", || async {
                    steps.load(Ordering::SeqCst) == n
                })
                .await;
                // all before this is copied, so a question holds the log only on a state with a new commit
                write(&h, 0).await;
                let (question, end) = asks(&h, "select count(*) from t", None).await;
                release.send(()).unwrap();
                until("the try failed", || async {
                    h.checkpoints() == u64::try_from(n).unwrap()
                })
                .await;
                assert!(log_size(dir.path()).await >= MIB);
                drop(end);
                question.await.unwrap();
            }
            drop(release);
            until("the log is cut", || async {
                log_size(dir.path()).await == 0
            })
            .await;
            shutdown(store).await;
        });
    })
    .unwrap();
}

/// Catches: a write of this process that ran during the last step of each try, and was rolled back, left the numbers of the
/// log as they were. That read as a reader outside: the tries ended, and the log stayed with no more write.
#[test]
fn writes_that_run_during_the_tries_are_no_holder_outside() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (before, steps, release) = held_steps();
        let (store, h) = open(b, dir.path(), MIB, Some(before));
        // dropped before the store when the test fails: the sync thread must not stand for good
        let release = release;
        saman::block_on_current(async {
            write(&h, 1).await;
            for n in 1..=3 {
                until("the step that holds the writes", || async {
                    steps.load(Ordering::SeqCst) == n
                })
                .await;
                let (end, ends) = std::sync::mpsc::channel::<()>();
                let (began, begun) = tokio::sync::oneshot::channel();
                let writes = h.clone();
                let work = saman::spawn("urdr-test", async move {
                    writes
                        .write(move |c| {
                            c.execute("insert into t values (zeroblob(1))", [])?;
                            assert!(began.send(()).is_ok());
                            // the sender's drop ends the wait
                            assert!(saman::entry(|b| saman::recv(b, &ends)).unwrap().is_err());
                            Err::<(), _>(crate::Error::Aborted)
                        })
                        .await
                });
                begun.await.unwrap();
                release.send(()).unwrap();
                until("the try failed", || async {
                    h.checkpoints() == u64::try_from(n).unwrap()
                })
                .await;
                drop(end);
                assert!(work.await.unwrap().is_err());
            }
            drop(release);
            until("the log is cut", || async {
                log_size(dir.path()).await == 0
            })
            .await;
            shutdown(store).await;
        });
    })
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
            let questions = questions(&h, &stop);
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
    held_at(At::Checkpoint)
}

/// [`held`] at PLACE.
fn held_at(place: At) -> (Before, std::sync::mpsc::Sender<()>) {
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = Mutex::new(released);
    let before: Before = Arc::new(move |at| {
        if at != place {
            return;
        }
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
            // under the size that asks for a checkpoint of its own: only cuts are counted
            let (store, h) = open_on(b, dir.path(), MIB, None, &disks);
            let (other, o) = open_on(b, else_dir.path(), MIB, None, &disks);
            saman::block_on_current(async {
                write(&h, 0).await;
                let (question, release) = if of_another_store {
                    let file = Some(dir.path().join("log.db"));
                    asks(&o, "select count(*) from other.t", file).await
                } else {
                    asks(&h, "select count(*) from t", None).await
                };
                write(&h, 1).await;
                until("the cut was tried", || async { h.checkpoints() >= 1 }).await;
                // longer than all tries take that wait for no read (50 ms each)
                for _ in 0..60 {
                    write(&h, 0).await;
                    stund::real::sleep(Duration::from_millis(5)).await;
                }
                assert_eq!(h.checkpoints(), 1, "the next try waits for the question");
                assert!(log_size(dir.path()).await >= MIB);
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
/// background work goes on. The first commit after its end that has let the log grow by a quarter of the limit cuts it.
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
            // it has its turn only when no cut runs: the next cut is one that a commit asks for
            write(&h.background(), 0).await;
            drop(tx);
            drop(program);
            write(&h, 1).await;
            until("the log is cut", || async {
                log_size(dir.path()).await == 0
            })
            .await;
            shutdown(store).await;
        });
    })
    .unwrap();
}

/// Catches: after a cut that a reader of another program held, each interactive commit asked for the next one at once. Each
/// holds the writes for a moment, and the background work almost never had its turn.
#[test]
fn a_cut_that_failed_is_not_asked_again_by_each_commit() {
    let log = annall::daily::capture_all();
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        // under the size that asks for a checkpoint of its own: only cuts are counted
        let (store, h) = open(b, dir.path(), MIB, None);
        saman::block_on_current(async {
            write(&h, 0).await;
            let program = crate::open_readonly(&dir.path().join("log.db")).unwrap();
            let tx = program.unchecked_transaction().unwrap();
            tx.query_row("select count(*) from t", [], |r| r.get::<_, i64>(0))
                .unwrap();
            let tries = 1 + u64::from(crate::cuts::CUT_WAITS);
            write(&h, 1).await;
            until("the cut has failed", || async { h.checkpoints() == tries }).await;
            for _ in 0..10 {
                write(&h, 0).await;
            }
            // it has its turn only when no cut runs, and nothing but the report of the cut wakes the store for it
            let work = h.background();
            let waits = saman::spawn("urdr-test", async move { write(&work, 0).await });
            until("the background work goes on", || async {
                waits.is_finished()
            })
            .await;
            waits.await.unwrap();
            assert_eq!(h.checkpoints(), tries, "small commits ask for no cut");
            let named = "the log was not cut two times";
            let said = || String::from_utf8_lossy(&saman::lock(&log)).contains(named);
            assert!(!said(), "one cut that failed is no condition yet");
            write(&h, 1).await;
            until("a log that has grown is cut again", || async {
                h.checkpoints() == 2 * tries
            })
            .await;
            assert!(said(), "the second one names the condition");
            drop(tx);
            shutdown(store).await;
        });
    })
    .unwrap();
}

/// Each commit that is larger than the limit is cut, also when it is no larger than the one before the last cut.
#[test]
fn each_large_commit_is_cut() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (store, h) = open(b, dir.path(), 4 * MIB, None);
        saman::block_on_current(async {
            for _ in 0..3 {
                write(&h, 5).await;
                until("the log is cut", || async {
                    log_size(dir.path()).await == 0
                })
                .await;
            }
            shutdown(store).await;
        });
    })
    .unwrap();
}

/// Catches: a commit that came after the log was cut, and before the store knew of it, asked for no cut (its ask was refused
/// as "a cut runs", or its size was compared with the log that was gone). It was the last one, so the log stayed.
#[test]
fn a_commit_between_a_cut_and_its_report_is_cut_too() {
    for place in [At::Ran, At::Noted] {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let (before, release) = held_at(place);
            let (store, h) = open(b, dir.path(), 4 * MIB, Some(before));
            saman::block_on_current(async {
                write(&h, 5).await;
                until("the log is cut", || async {
                    log_size(dir.path()).await == 0
                })
                .await;
                // the sync thread stands at PLACE
                write(&h, 5).await;
                assert!(log_size(dir.path()).await >= 4 * MIB);
                drop(release);
                until(
                    &format!("held at {place:?}, the log is cut again"),
                    || async { log_size(dir.path()).await == 0 },
                )
                .await;
                shutdown(store).await;
            });
        })
        .unwrap();
    }
}

/// A log of a MIB whose cut a reader of another program has held, in DIR; that reader has ended, and the size of the failed cut
/// is still what the next commit is compared with.
async fn failed_cut(dir: &Path, h: &Handle) {
    write(h, 0).await;
    let program = crate::open_readonly(&dir.join("log.db")).unwrap();
    let tx = program.unchecked_transaction().unwrap();
    tx.query_row("select count(*) from t", [], |r| r.get::<_, i64>(0))
        .unwrap();
    let tries = 1 + u64::from(crate::cuts::CUT_WAITS);
    write(h, 1).await;
    until("the cut has failed", || async { h.checkpoints() == tries }).await;
    drop(tx);
}

/// The scrub cuts the log too: the next commit at the limit asks for a cut, also when it is no larger than the log of the last
/// cut that failed.
#[test]
fn a_large_commit_after_a_scrub_is_cut() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (store, h) = open(b, dir.path(), MIB, None);
        saman::block_on_current(async {
            failed_cut(dir.path(), &h).await;
            assert!(h.checkpoint_truncate().await.unwrap());
            write(&h, 1).await;
            until("the log is cut", || async {
                log_size(dir.path()).await == 0
            })
            .await;
            shutdown(store).await;
        });
    })
    .unwrap();
}

/// The same for a commit that comes between the scrub's cut and its note, and is the last one.
#[test]
fn a_large_commit_before_the_note_of_a_scrub_is_cut() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (at_ran, release) = held_at(At::Ran);
        let armed = Arc::new(AtomicBool::new(false));
        let is_armed = armed.clone();
        let before: Before = Arc::new(move |at| {
            if is_armed.load(Ordering::SeqCst) {
                at_ran(at);
            }
        });
        let (store, h) = open(b, dir.path(), MIB, Some(before));
        saman::block_on_current(async {
            failed_cut(dir.path(), &h).await;
            armed.store(true, Ordering::SeqCst);
            let scrub = h.clone();
            let scrub = saman::spawn("urdr-test", async move {
                scrub.checkpoint_truncate().await.unwrap()
            });
            until("the scrub has cut the log", || async {
                log_size(dir.path()).await == 0
            })
            .await;
            write(&h, 1).await;
            assert!(log_size(dir.path()).await >= MIB);
            drop(release);
            assert!(scrub.await.unwrap());
            until("the log is cut", || async {
                log_size(dir.path()).await == 0
            })
            .await;
            shutdown(store).await;
        });
    })
    .unwrap();
}

/// Catches: a cut whose tries were used up by questions of this process that followed each other, with writes between them,
/// was not asked again at the end of the last question: with no more write the log stayed. The background work does not wait
/// for that last question.
#[test]
fn a_log_that_questions_held_in_turn_is_cut_when_the_last_one_ends() {
    let log = annall::daily::capture_all();
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        // under the size that asks for a checkpoint of its own: only cuts are counted
        let (store, h) = open(b, dir.path(), MIB, None);
        saman::block_on_current(async {
            write(&h, 0).await;
            let mut holds = asks(&h, "select count(*) from t", None).await;
            write(&h, 1).await;
            let tries = 1 + u64::from(crate::cuts::CUT_WAITS);
            until("the first try", || async { h.checkpoints() == 1 }).await;
            for done in 2..=tries {
                let next = asks(&h, "select count(*) from t", None).await;
                write(&h, 0).await;
                let (question, release) = std::mem::replace(&mut holds, next);
                drop(release);
                question.await.unwrap();
                until("the next try", || async { h.checkpoints() == done }).await;
            }
            write(&h.background(), 0).await;
            assert!(
                log_size(dir.path()).await >= MIB,
                "a question holds the log"
            );
            let (question, release) = holds;
            drop(release);
            question.await.unwrap();
            until(
                "the log is cut when the last question has ended",
                || async { log_size(dir.path()).await == 0 },
            )
            .await;
            shutdown(store).await;
            // the hub's log tells how often that happens, and what it costs
            let log = String::from_utf8_lossy(&saman::lock(&log)).into_owned();
            let said: Vec<serde_json::Value> = log
                .lines()
                .filter(|l| l.contains("questions left no gap"))
                .map(|l| serde_json::from_str(l).unwrap())
                .collect();
            assert_eq!(said.len(), 2, "the cut that failed, and its end: {said:?}");
            for line in &said {
                assert_eq!(line["fields"]["failed"], 1, "{line}");
                assert!(line["fields"]["largest"].as_u64().unwrap() >= MIB, "{line}");
            }
        });
    })
    .unwrap();
}

/// Catches: a question kept 64 MiB from being copied and ended while the last step of the cut waited for it. That step then
/// copied and flushed all of it with the writes held, and a write waited 335 ms. A try that finds much left ends there.
#[test]
fn a_try_that_finds_much_left_holds_no_write() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (before, steps, release) = held_steps();
        // only counted
        drop(release);
        // under the size that asks for a checkpoint of its own: only cuts are counted
        let (store, h) = open(b, dir.path(), 2 * MIB, Some(before));
        saman::block_on_current(async {
            write(&h, 0).await;
            let (question, end) = asks(&h, "select count(*) from t", None).await;
            write(&h, 3).await;
            until("the first try", || async { h.checkpoints() == 1 }).await;
            assert_eq!(steps.load(Ordering::SeqCst), 0);
            drop(end);
            question.await.unwrap();
            until("the log is cut", || async {
                log_size(dir.path()).await == 0
            })
            .await;
            assert_eq!(steps.load(Ordering::SeqCst), 1);
            shutdown(store).await;
        });
    })
    .unwrap();
}

/// A question that began while an older one held the log can be on an older state too: the cut waits for its end as well,
/// and no new write is needed.
#[test]
fn a_cut_waits_also_for_the_questions_that_began_meanwhile() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        // under the size that asks for a checkpoint of its own: only cuts are counted
        let (store, h) = open(b, dir.path(), MIB, None);
        saman::block_on_current(async {
            write(&h, 0).await;
            let (first, end_first) = asks(&h, "select count(*) from t", None).await;
            write(&h, 1).await;
            until("the first try", || async { h.checkpoints() == 1 }).await;
            let (second, end_second) = asks(&h, "select count(*) from t", None).await;
            write(&h, 0).await;
            drop(end_first);
            first.await.unwrap();
            until("the second try", || async { h.checkpoints() == 2 }).await;
            assert!(
                log_size(dir.path()).await >= MIB,
                "a question holds the log"
            );
            drop(end_second);
            second.await.unwrap();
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
