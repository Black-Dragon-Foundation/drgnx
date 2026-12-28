//! The read lane of a read-only store: its reads run on lane threads (never the owner thread), the lane has the readers
//! its mode names, and `read_tx` gives a read one snapshot.
//!
//! test-pattern: handshake (C): a read holds a lane thread until the test lets it go; each wait is a bounded receive.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use rusqlite::Connection;
use urdr::disk::Disks;
use urdr::{Handle, Mode, Reopen, Store, StoreSpec};

/// Each wait of a handshake ends, and fails its test, after this long.
const BOUND: Duration = Duration::from_secs(3);

/// A WAL file with one table `t` that holds one row, made by a plain connection (the file's writer).
fn made(dir: &Path) -> PathBuf {
    let file = dir.join("lane.db");
    let writer = Connection::open(&file).unwrap();
    writer.pragma_update(None, "journal_mode", "wal").unwrap();
    writer.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    writer
        .execute_batch("create table t(x); insert into t values (1);")
        .unwrap();
    file
}

fn read_only(b: &saman::Blocking, file: &Path, readers: usize) -> (Store, Handle) {
    Store::spawn(
        b,
        StoreSpec {
            path: file.to_path_buf(),
            mode: Mode::ReadOnly { readers },
            must_exist: false,
            schema: None,
        },
    )
    .unwrap()
}

fn count(c: &Connection) -> urdr::Result<i64> {
    Ok(c.query_row("select count(*) from t", [], |r| r.get(0))?)
}

// [D] pure (a file): a read of a read-only store runs on a lane thread, not on the owner thread
#[test]
fn a_read_only_stores_read_runs_on_its_lane() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let file = made(dir.path());
        let (store, handle) = read_only(b, &file, 2);
        saman::block_on_current(async {
            let owner = handle
                .on_owner()
                .read(|_| Ok(std::thread::current().id()))
                .await
                .unwrap();
            let lane = handle
                .read(|_| Ok(std::thread::current().id()))
                .await
                .unwrap();
            assert_ne!(lane, owner, "a lane read does not run on the owner thread");
            assert_ne!(lane, std::thread::current().id());
            saman::spawn_blocking("urdr-test", move |_b| store.shutdown())
                .await
                .unwrap();
        });
    })
    .unwrap();
}

// [D] pure (a file): the mode names the number of reader threads: that many reads run at once
#[test]
fn the_lane_has_the_readers_its_mode_names() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let file = made(dir.path());
        let (store, handle) = read_only(b, &file, 3);
        saman::block_on_current(async {
            let (here_tx, here_rx) = mpsc::channel::<()>();
            let (go_tx, go_rx) = mpsc::channel::<()>();
            let go_rx = std::sync::Arc::new(std::sync::Mutex::new(go_rx));
            let one = || {
                let (here, go) = (here_tx.clone(), go_rx.clone());
                handle.read_with(move |b, _c| {
                    here.send(()).unwrap();
                    // the read waits for the test; the lock is the queue of the waiters
                    saman::recv_timeout(b, &saman::lock(&go), BOUND).unwrap();
                })
            };
            // three reads are inside their closures at the same time: three lane threads
            let gate = saman::spawn_blocking("urdr-test", move |b| {
                // a read that never arrives fails the test here, at the bound
                let mut seen = 0;
                for _ in 0..3 {
                    saman::recv_timeout(b, &here_rx, BOUND).unwrap();
                    seen += 1;
                }
                for _ in 0..3 {
                    go_tx.send(()).unwrap();
                }
                seen
            });
            let (a, b2, c, seen) = tokio::join!(one(), one(), one(), gate);
            a.unwrap();
            b2.unwrap();
            c.unwrap();
            assert_eq!(
                seen.unwrap(),
                3,
                "three reads ran at once on a lane of three"
            );
            saman::spawn_blocking("urdr-test", move |_b| store.shutdown())
                .await
                .unwrap();
        });
    })
    .unwrap();
}

// [D] pure (a file): a read pool over a lane handle has no connection of its own: its closures run on the lane's threads
// and `in_use` is the lane's reads in flight
#[test]
fn a_pool_over_a_lane_reads_on_the_lane() {
    saman::entry(|_b| {
        let dir = tempfile::tempdir().unwrap();
        let file = made(dir.path());
        let lane = std::sync::Arc::new(Reopen::new(&file, 2, Disks::default()));
        let pool = urdr::graph::ReadPool::on(lane.clone());
        saman::block_on_current(async {
            let owner = lane
                .handle()
                .await
                .unwrap()
                .on_owner()
                .read(|_| Ok(std::thread::current().id()))
                .await
                .unwrap();
            let (here_tx, here_rx) = mpsc::channel::<()>();
            let (go_tx, go_rx) = mpsc::channel::<()>();
            let read = pool.with(move |b, c| {
                here_tx.send(()).unwrap();
                saman::recv_timeout(b, &go_rx, BOUND).unwrap();
                (std::thread::current().id(), count(c).unwrap())
            });
            let during = saman::spawn_blocking("urdr-test", {
                let pool = pool.clone();
                move |b| {
                    saman::recv_timeout(b, &here_rx, BOUND).unwrap();
                    let in_use = pool.in_use();
                    go_tx.send(()).unwrap();
                    in_use
                }
            });
            let (read, in_use) = tokio::join!(read, during);
            let (lane, n) = read.unwrap();
            assert_ne!(lane, owner, "the pool's closure runs on a lane thread");
            assert_eq!(n, 1);
            assert_eq!(in_use.unwrap(), 1, "the lane's read in flight is in use");
            assert_eq!(pool.in_use(), 0);
            // a write through the pool still fails: the lane's connections are read-only
            let wrote = pool
                .with(|_b, c| c.execute("insert into t values (3)", []))
                .await
                .unwrap();
            assert!(wrote.is_err());
        });
    })
    .unwrap();
}

/// The file at FILE made again with ROWS rows in `t` (a plain writer, WAL).
fn made_at(file: &Path, rows: i64) {
    let writer = Connection::open(file).unwrap();
    writer.pragma_update(None, "journal_mode", "wal").unwrap();
    writer.execute_batch("create table t(x)").unwrap();
    for i in 0..rows {
        writer.execute("insert into t values (?1)", [i]).unwrap();
    }
}

// [D] pure (a file): no file is a typed error, and the lane opens when the file appears (a fresh install)
#[test]
fn a_lane_opens_when_the_file_appears() {
    saman::entry(|_b| {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("late.db");
        let lane = Reopen::new(&file, 2, Disks::default());
        saman::block_on_current(async {
            let none = lane.handle().await;
            assert!(matches!(none, Err(urdr::Error::Missing)), "no file yet");
            made_at(&file, 1);
            let n = lane.handle().await.unwrap().read(count).await.unwrap();
            assert_eq!(n, 1);
        });
    })
    .unwrap();
}

// [D] pure (a file): a file put in the place of the one the lane holds (a restore while the hub runs) is read, not the old
// one through its unlinked inode
#[test]
fn a_replaced_file_is_read_through_the_new_one() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("work.db");
        made_at(&file, 1);
        let lane = Reopen::new(&file, 2, Disks::default());
        saman::block_on_current(async {
            let first = lane.handle().await.unwrap().read(count).await.unwrap();
            assert_eq!(first, 1);
            // the same file again: the same store (a read does not open the file again)
            let again = lane.handle().await.unwrap().read(count).await.unwrap();
            assert_eq!(again, 1);
        });
        let other = dir.path().join("restored.db");
        made_at(&other, 3);
        for tail in ["-wal", "-shm"] {
            // a sidecar that is not there is no error
            if let Err(e) = eitri::fs::remove_file(b, dir.path().join(format!("work.db{tail}")))
                && e.kind() != std::io::ErrorKind::NotFound
            {
                panic!("cannot remove a sidecar: {e}");
            }
        }
        eitri::fs::rename(b, &other, &file).unwrap();
        saman::block_on_current(async {
            let now = lane.handle().await.unwrap().read(count).await.unwrap();
            assert_eq!(now, 3, "the lane reads the file that stands at the path");
        });
    })
    .unwrap();
}

/// The two counts of `t` that one read of HANDLE takes, with a commit of the file's writer between them.
async fn two_counts(handle: &Handle, file: &Path, tx: bool) -> (i64, i64) {
    let file = file.to_path_buf();
    // the file's writer commits between the two statements, on its own connection: no wait is needed
    let body = move |c: &Connection| -> urdr::Result<(i64, i64)> {
        let first = count(c)?;
        Connection::open(&file)?.execute("insert into t values (2)", [])?;
        Ok((first, count(c)?))
    };
    let read = if tx {
        handle.read_tx(body).await
    } else {
        handle.read(body).await
    };
    read.unwrap()
}

// [D] pure (a file): `read_tx` sees one snapshot; a plain read sees the commit between its two statements
#[test]
fn a_read_tx_sees_one_snapshot() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let file = made(dir.path());
        let (store, handle) = read_only(b, &file, 2);
        saman::block_on_current(async {
            assert_eq!(
                two_counts(&handle, &file, false).await,
                (1, 2),
                "a plain read: each statement has its own snapshot"
            );
            // the table now holds two rows; the next commit makes it three
            assert_eq!(
                two_counts(&handle, &file, true).await,
                (2, 2),
                "a read_tx: the commit between its statements is not seen"
            );
            saman::spawn_blocking("urdr-test", move |_b| store.shutdown())
                .await
                .unwrap();
        });
    })
    .unwrap();
}

static VERSIONED: urdr::schema::Schema =
    urdr::schema::Schema::once("versioned.db", || "create table t(x);".into());

// [D] pure (a file): the version counts each write before the write is answered, so what is kept under it is never older; the
// versions of two opens, and of a file that this process only reads, reach nothing
#[test]
fn a_version_counts_every_answered_write() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("versioned.db");
        let spec = || StoreSpec {
            path: path.clone(),
            mode: Mode::ReadWrite { file_mode: 0o600 },
            must_exist: false,
            schema: Some(&VERSIONED),
        };
        let (store, handle) = Store::spawn(b, spec()).unwrap();
        saman::block_on_current(async {
            for i in 0..20 {
                let before = handle.version();
                assert!(before.reaches(handle.version()), "nothing was written");
                handle
                    .write(move |c| {
                        c.execute("insert into t values (?1)", [i])?;
                        Ok(())
                    })
                    .await
                    .unwrap();
                let after = handle.version();
                assert!(after.reaches(before));
                assert!(!before.reaches(after), "write {i} is not counted");
                assert_eq!(handle.read(count).await.unwrap(), i + 1);
            }
        });
        let last = handle.version();
        store.shutdown();
        let (theirs, reader) = read_only(b, &path, 1);
        assert!(!reader.version().reaches(reader.version()));
        theirs.shutdown();
        let (again, handle) = Store::spawn(b, spec()).unwrap();
        assert!(!last.reaches(handle.version()) && !handle.version().reaches(last));
        again.shutdown();
    })
    .unwrap();
}
