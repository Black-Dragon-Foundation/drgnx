//! The one commit loop of a writable store (store batch 6, step 6a): groups, what a failed write does, the acks, the
//! lease and the re-open of a replaced file.

use crate::disk::Disks;
use crate::writes::{Done, OnFail, Publish, Writes};
use crate::{Error, Handle, Mode, Schema, Store, StoreSpec, StoreState};
use saman::beat::Health;
use std::path::Path;
use std::sync::{Arc, Mutex};

static GROUPS: Schema = Schema::once("g.db", || "create table t(x integer);".into());

fn spec(path: &Path) -> StoreSpec {
    StoreSpec {
        path: path.to_path_buf(),
        mode: Mode::ReadWrite { file_mode: 0o600 },
        must_exist: false,
        schema: Some(&GROUPS),
    }
}

fn open(b: &saman::Blocking, path: &Path, writes: Writes) -> crate::Result<(Store, Handle)> {
    Store::spawn_writes(b, spec(path), &Disks::default(), Health::Shown, writes)
}

/// The owner thread held by a read until the answer of the returned sender: what is sent meanwhile waits in the queue.
async fn hold(h: &Handle) -> std::sync::mpsc::Sender<()> {
    let (held, holding) = std::sync::mpsc::channel::<()>();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let h2 = h.clone();
    saman::spawn("urdr-test-hold", async move {
        h2.on_owner()
            .read(move |_| {
                saman::delivered(held.send(()), "test: the hold started");
                // the store's own thread: no runtime owns it, so it takes a token of its own
                saman::entry(|b| saman::recv(b, &released))
                    .unwrap()
                    .expect("the test releases the hold");
                Ok(())
            })
            .await
    })
    // a dropped task is aborted: the hold runs until the test's release, with no one awaiting it
    .detach("test: the hold ends at its release");
    saman::spawn_blocking("urdr-test", move |b| saman::recv(b, &holding).unwrap())
        .await
        .unwrap();
    release
}

/// Until H has N requests queued.
async fn queued(h: &Handle, n: usize) {
    let h = h.clone();
    saman::spawn_blocking("urdr-test", move |_b| {
        skuld::wait_until("the writes are queued", 30, || {
            (h.queued() >= n).then_some(())
        })
    })
    .await
    .unwrap();
}

fn insert(i: i64) -> impl FnOnce(&crate::Connection) -> crate::Result<()> + Send + 'static {
    move |c| {
        c.execute("insert into t values (?1)", [i])?;
        Ok(())
    }
}

/// Until the acks reach N. A write's answer comes before the acks move (`serve.rs`: the answers, then the acks), so a
/// test that has the answer waits here for the number.
async fn acked(h: &Handle, n: u64) {
    stund::real::timeout(
        std::time::Duration::from_secs(30),
        h.acks().wait_for(|a| *a == n),
    )
    .await
    .expect("the acks move within 30 s")
    .expect("the store's acks are open");
}

async fn rows(h: &Handle) -> Vec<i64> {
    h.read(|c| {
        let mut s = c.prepare("select x from t order by x")?;
        let v = s
            .query_map([], |r| r.get(0))?
            .collect::<std::result::Result<Vec<i64>, _>>()?;
        Ok(v)
    })
    .await
    .unwrap()
}

async fn end(store: Store) {
    saman::spawn_blocking("urdr-test", move |_b| store.shutdown())
        .await
        .unwrap();
}

// a group is what was queued when the thread took its first write, up to the limit: never what came within a time, so
// a lone write commits at once in a group of its own
#[test]
fn a_group_is_what_was_queued_not_what_came_in_a_time() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let sizes: Arc<Mutex<Vec<usize>>> = Arc::default();
        let seen = sizes.clone();
        let publish: Publish =
            Arc::new(move |_, done: &[Done], _| saman::lock(&seen).push(done.len()));
        let writes = Writes {
            group: 3,
            publish: Some(publish),
            ..Writes::default()
        };
        let (store, h) = open(b, &dir.path().join("g.db"), writes).unwrap();
        saman::block_on_current(async {
            let release = hold(&h).await;
            let mut asked = Vec::new();
            for i in 0..5 {
                let h = h.clone();
                asked.push(saman::spawn("urdr-test-write", async move {
                    h.write(insert(i)).await
                }));
            }
            queued(&h, 5).await;
            release.send(()).unwrap();
            for a in asked {
                a.await.unwrap().unwrap();
            }
            assert_eq!(
                *saman::lock(&sizes),
                vec![3, 2],
                "two groups: the limit, then the rest"
            );
            h.write(insert(9)).await.unwrap();
            assert_eq!(
                *saman::lock(&sizes),
                vec![3, 2, 1],
                "a lone write waits for no company"
            );
            assert_eq!(rows(&h).await, vec![0, 1, 2, 3, 4, 9]);
            end(store).await;
        })
    })
    .unwrap();
}

// `EndStore`: a write that fails aborts its whole group, acks none of it and ends the store; a later write is refused
#[test]
fn end_store_acks_none_of_a_failed_group() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let writes = Writes {
            on_fail: OnFail::EndStore,
            ..Writes::default()
        };
        let (store, h) = open(b, &dir.path().join("g.db"), writes).unwrap();
        saman::block_on_current(async {
            let release = hold(&h).await;
            let one = h.enqueue(insert(1)).unwrap();
            let two = h.enqueue(|_| Err(Error::Aborted)).unwrap();
            let three = h.enqueue(insert(3)).unwrap();
            assert_eq!(
                (one, two, three),
                (1, 2, 3),
                "the numbers are the queue's order"
            );
            release.send(()).unwrap();
            let h2 = h.clone();
            saman::spawn_blocking("urdr-test", move |_b| {
                skuld::wait_until("the store ends", 30, || h2.state().is_end().then_some(()))
            })
            .await
            .unwrap();
            assert!(
                matches!(h.state(), StoreState::Ended(crate::state::End::Failed(_))),
                "{:?}",
                h.state()
            );
            assert!(
                rows(&h).await.is_empty(),
                "nothing of the group was written"
            );
            let later = h.write(insert(4)).await;
            assert!(matches!(later, Err(Error::Ended(_))), "{later:?}");
            end(store).await;
            // the store's thread is gone: nothing moves the acks from here on
            assert_eq!(
                *h.acks().borrow(),
                0,
                "no write of the failed group is acked"
            );
        })
    })
    .unwrap();
}

// a read after commit that the thread takes after its write ended the store (it always comes behind that write in the
// queue): the write never commits, so the read is answered with what ended the store, and one with no answer is dropped
// unrun. Its caller waits on that drop (the job store's start), and would wait for ever
#[test]
fn a_read_after_the_write_that_ended_the_store_is_answered() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let writes = Writes {
            on_fail: OnFail::EndStore,
            ..Writes::default()
        };
        let (store, h) = open(b, &dir.path().join("g.db"), writes).unwrap();
        let release = saman::block_on_current(hold(&h));
        let seq = h.enqueue(|_| Err(Error::Aborted)).unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        h.after_commit_post(seq, move |_| {
            saman::delivered(tx.send(()), "test: the read of a write that failed");
        })
        .unwrap();
        release.send(()).unwrap();
        let bound = std::time::Duration::from_secs(10);
        assert_eq!(
            saman::recv_timeout(b, &rx, bound),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected),
            "the read is dropped unrun"
        );
        let asked = saman::block_on_current(async {
            stund::real::timeout(bound, h.after_commit(seq, |_| Ok(()))).await
        });
        assert!(matches!(asked, Ok(Err(Error::Ended(_)))), "{asked:?}");
        store.shutdown();
    })
    .unwrap();
}

// `Isolate`: a write that fails rolls back only itself; the acks reach the last write of the group
#[test]
fn isolate_answers_each_write_its_own_outcome_and_acks_the_group() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (store, h) = open(b, &dir.path().join("g.db"), Writes::default()).unwrap();
        saman::block_on_current(async {
            let release = hold(&h).await;
            let ok = {
                let h = h.clone();
                saman::spawn("urdr-test-write", async move { h.write(insert(1)).await })
            };
            queued(&h, 1).await;
            let bad = {
                let h = h.clone();
                saman::spawn("urdr-test-write", async move {
                    h.write(|c| {
                        c.execute("insert into t values (2)", [])?;
                        Err::<(), _>(Error::Aborted)
                    })
                    .await
                })
            };
            queued(&h, 2).await;
            release.send(()).unwrap();
            assert!(ok.await.unwrap().is_ok());
            assert!(matches!(bad.await.unwrap(), Err(Error::Aborted)));
            assert_eq!(rows(&h).await, vec![1]);
            // both writes have their final answer
            acked(&h, 2).await;
            assert_eq!(h.state(), StoreState::Ready);
            end(store).await;
        })
    })
    .unwrap();
}

/// The bytes of the write-ahead log of the store at PATH.
async fn log_bytes(path: &Path) -> u64 {
    let mut log = path.as_os_str().to_owned();
    log.push("-wal");
    eitri::fs::metadata_async(Path::new(&log))
        .await
        .unwrap()
        .len()
}

// a group in which every write says that it changed nothing is rolled back: the log does not grow, the hook is told that
// nothing was committed, and the order stays: the hook, the read parked behind the write, the answer, the ack
#[test]
fn an_unchanged_group_commits_nothing_and_keeps_the_order_of_its_answers() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("g.db");
        let order: Arc<Mutex<Vec<&str>>> = Arc::default();
        let told = order.clone();
        let publish: Publish = Arc::new(move |_, _: &[Done], took| {
            saman::lock(&told).push(match took {
                Some(_) => "hook: committed",
                None => "hook: nothing new",
            })
        });
        let writes = Writes {
            publish: Some(publish),
            ..Writes::default()
        };
        let (store, h) = open(b, &path, writes).unwrap();
        saman::block_on_current(async {
            h.write(insert(1)).await.unwrap();
            assert_eq!(*saman::lock(&order), vec!["hook: committed"]);
            saman::lock(&order).clear();
            let before = log_bytes(&path).await;
            let release = hold(&h).await;
            // the read waits for write 2, which comes after it in the queue: it is parked until 2 has its answer
            let seen = order.clone();
            h.after_commit_post(2, move |_| saman::lock(&seen).push("read"))
                .unwrap();
            let write = {
                let (h, ran) = (h.clone(), order.clone());
                let at = std::panic::Location::caller();
                saman::spawn("urdr-test-write", async move {
                    h.write_body(
                        at,
                        Box::new(move |_, turn| {
                            saman::lock(&ran).push("write");
                            turn.unchanged();
                            Ok(7)
                        }),
                    )
                    .await
                })
            };
            queued(&h, 2).await;
            release.send(()).unwrap();
            assert_eq!(write.await.unwrap().unwrap(), 7, "its own answer");
            h.acks().wait_for(|a| *a == 2).await.unwrap();
            assert_eq!(
                *saman::lock(&order),
                vec!["write", "hook: nothing new", "read"]
            );
            assert_eq!(log_bytes(&path).await, before, "nothing was committed");
            end(store).await;
        })
    })
    .unwrap();
}

// a write that says that it changed nothing does not take the change of its neighbour away, on either side of it
#[test]
fn an_unchanged_write_beside_a_real_one_is_committed_with_it() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let took: Arc<Mutex<Vec<(usize, bool)>>> = Arc::default();
        let told = took.clone();
        let publish: Publish = Arc::new(move |_, done: &[Done], took| {
            saman::lock(&told).push((done.len(), took.is_some()))
        });
        let writes = Writes {
            publish: Some(publish),
            ..Writes::default()
        };
        let (store, h) = open(b, &dir.path().join("g.db"), writes).unwrap();
        saman::block_on_current(async {
            let at = std::panic::Location::caller();
            let nothing = || -> crate::serve::Body<()> {
                Box::new(|_, turn| {
                    turn.unchanged();
                    Ok(())
                })
            };
            let release = hold(&h).await;
            h.post_body(at, nothing()).unwrap();
            h.post(insert(1)).unwrap();
            h.post_body(at, nothing()).unwrap();
            release.send(()).unwrap();
            h.acks().wait_for(|a| *a == 3).await.unwrap();
            h.write_body(at, nothing()).await.unwrap();
            assert_eq!(rows(&h).await, vec![1]);
            assert_eq!(
                *saman::lock(&took),
                vec![(3, true), (1, false)],
                "one commit for the group with a change, none for the one without"
            );
            end(store).await;
        })
    })
    .unwrap();
}

// `Isolate`: a group whose only write failed holds no change either (its savepoint was rolled back)
#[test]
fn a_group_whose_only_write_failed_commits_nothing() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("g.db");
        let (store, h) = open(b, &path, Writes::default()).unwrap();
        saman::block_on_current(async {
            h.write(insert(1)).await.unwrap();
            let before = log_bytes(&path).await;
            let bad = h
                .write(|c| {
                    c.execute("insert into t values (2)", [])?;
                    Err::<(), _>(Error::Aborted)
                })
                .await;
            assert!(matches!(bad, Err(Error::Aborted)), "{bad:?}");
            assert_eq!(log_bytes(&path).await, before, "nothing was committed");
            h.write(insert(3)).await.unwrap();
            assert_eq!(rows(&h).await, vec![1, 3], "the store writes on");
            end(store).await;
        })
    })
    .unwrap();
}

// the lease: a writer of the file in another process (here: a lock that no lease of this process holds) refuses a
// store and an owned connection; a second store of this process is refused too while the first lives, and opens once
// the first's joined end (`shutdown`) has returned
#[test]
fn a_second_writer_of_a_file_gets_conflict() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("g.db");
        let lock = crate::lease::lock_path(&path).unwrap();
        let elsewhere = eitri::open_lock(b, &lock, 0o600).unwrap();
        elsewhere.try_lock().unwrap();
        let refused = open(b, &path, Writes::default());
        assert!(
            matches!(refused, Err(Error::Leased { .. })),
            "{:?}",
            refused.err()
        );
        let owned = crate::open_owned(b, spec(&path), &Disks::default());
        assert!(
            matches!(owned, Err(Error::Leased { .. })),
            "{:?}",
            owned.err()
        );
        drop(elsewhere);
        let (first, _h) = open(b, &path, Writes::default()).unwrap();
        // on a thread of its own: an open that waited instead would hold the test, and the bound fails it
        let (tx, rx) = std::sync::mpsc::channel();
        let second = {
            let path = path.clone();
            saman::spawn_thread("urdr-test-second", move |b| {
                let got = open(b, &path, Writes::default()).map(|(s, _)| s);
                let refused = matches!(got, Err(Error::Leased { .. }));
                if let Ok(s) = got {
                    s.shutdown();
                }
                saman::delivered(tx.send(refused), "test: the second open");
            })
            .unwrap()
        };
        let refused = skuld::wait_until("the second open answers", 10, || rx.try_recv().ok());
        assert!(
            refused,
            "a second store of this process is refused while the first lives"
        );
        saman::join(b, second).unwrap();
        first.shutdown();
        open(b, &path, Writes::default()).unwrap().0.shutdown();
    })
    .unwrap();
}

// each store thread names its file: a thread that is left (a store dropped without its end) says which store it was
#[test]
fn the_store_thread_names_its_file() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (store, h) = open(b, &dir.path().join("g.db"), Writes::default()).unwrap();
        let name = saman::block_on_current(async {
            h.on_owner()
                .read(|_| Ok(std::thread::current().name().map(str::to_string)))
                .await
        })
        .unwrap();
        assert_eq!(name.as_deref(), Some("urdr:g.db"));
        store.shutdown();
    })
    .unwrap();
}

// another file at the path (the old one moved aside with its log): the group that sees it is refused, the store opens
// the new file, and the next write goes there
#[test]
fn a_replaced_file_reopens_at_the_next_group() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("g.db");
        let (store, h) = open(b, &path, Writes::default()).unwrap();
        saman::block_on_current(async {
            h.write(insert(1)).await.unwrap();
            for suffix in ["", "-wal", "-shm"] {
                let from = dir.path().join(format!("g.db{suffix}"));
                if eitri::fs::present_async(&from).await {
                    eitri::rename_file_async(&from, &dir.path().join(format!("old.db{suffix}")))
                        .await
                        .unwrap();
                }
            }
            let refused = h.write(insert(2)).await;
            assert!(matches!(refused, Err(Error::Replaced)), "{refused:?}");
            h.write(insert(3)).await.unwrap();
            assert_eq!(
                rows(&h).await,
                vec![3],
                "the new file at the path is written and read"
            );
            assert_eq!(h.state(), StoreState::Ready);
            end(store).await;
        })
    })
    .unwrap();
}

// the property test's smallest failing case, kept: a read after commit, then the file and its log moved away (outside
// the hub, as a user does); the next group is refused, the store makes the file again, and the read lane reads the new
// file (its old connections close without touching the new file's `-wal` and `-shm`)
#[test]
fn a_read_after_commit_then_a_moved_file_is_made_again_and_read() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("g.db");
        let (store, h) = open(b, &path, Writes::default()).unwrap();
        saman::block_on_current(async {
            h.write(insert(1)).await.unwrap();
            acked(&h, 1).await;
            let seq = *h.acks().borrow();
            let n = h
                .after_commit(seq, |c| {
                    Ok(c.query_row("select count(*) from t", [], |r| r.get::<_, i64>(0))?)
                })
                .await
                .unwrap();
            assert_eq!(n, 1);
            for suffix in ["", "-wal", "-shm"] {
                let from = dir.path().join(format!("g.db{suffix}"));
                if eitri::fs::present_async(&from).await {
                    eitri::rename_file_async(&from, &dir.path().join(format!("old.db{suffix}")))
                        .await
                        .unwrap();
                }
            }
            let refused = h.write(insert(2)).await;
            assert!(matches!(refused, Err(Error::Replaced)), "{refused:?}");
            h.write(insert(3)).await.unwrap();
            assert_eq!(
                rows(&h).await,
                vec![3],
                "the file made again is written and read"
            );
            assert_eq!(h.state(), StoreState::Ready);
            end(store).await;
        })
    })
    .unwrap();
}

// a file put at the path from outside with its own log (frames not yet copied into the file): the old file's connections
// close without touching the new file's `-wal` and `-shm` (SQLite finds them by the name), so the store opens the new
// file with every row its log holds
#[test]
fn a_new_file_keeps_its_log_when_the_old_connections_close() {
    use rusqlite::config::DbConfig;
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("g.db");
        let next = dir.path().join("next.db");
        let (store, h) = open(b, &path, Writes::default()).unwrap();
        // the new file: row 7 in the file, row 8 only in its log
        let (made, h2) = open(b, &next, Writes::default()).unwrap();
        saman::block_on_current(async {
            h2.write(insert(7)).await.unwrap();
            end(made).await;
        });
        let w = crate::open_fixture(&next).unwrap();
        w.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
        w.execute("insert into t values (8)", []).unwrap();
        w.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
            .unwrap();
        drop(w);
        assert!(
            eitri::fs::present(b, dir.path().join("next.db-wal")),
            "the new file's log"
        );
        saman::block_on_current(async {
            h.write(insert(1)).await.unwrap();
            assert_eq!(rows(&h).await, vec![1], "the read lane has its connections");
            for suffix in ["", "-wal", "-shm"] {
                let from = dir.path().join(format!("g.db{suffix}"));
                if eitri::fs::present_async(&from).await {
                    eitri::rename_file_async(&from, &dir.path().join(format!("old.db{suffix}")))
                        .await
                        .unwrap();
                }
            }
            for suffix in ["", "-wal", "-shm"] {
                let from = dir.path().join(format!("next.db{suffix}"));
                if eitri::fs::present_async(&from).await {
                    eitri::rename_file_async(&from, &dir.path().join(format!("g.db{suffix}")))
                        .await
                        .unwrap();
                }
            }
            let refused = h.write(insert(9)).await;
            assert!(matches!(refused, Err(Error::Replaced)), "{refused:?}");
            h.write(insert(9)).await.unwrap();
            assert_eq!(
                rows(&h).await,
                vec![7, 8, 9],
                "the new file's log is read, not deleted"
            );
            end(store).await;
        });
    })
    .unwrap();
}

/// H's store once it has ended: its state in words.
fn ended(h: &Handle) -> String {
    skuld::wait_until("the store ends", 10, || {
        let s = h.state();
        s.is_end().then(|| format!("{s:?}"))
    })
}

// `EndStore`, the file moved away with the store open: the next write ends the store with a reason that names the path, no
// file is made there, and a read behind the write is dropped unrun. What was written until then is in the moved file and
// the log that stayed at the path: the file put back holds it
#[test]
fn a_moved_file_ends_an_end_store_store_and_is_whole_when_put_back() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (path, away) = (dir.path().join("g.db"), dir.path().join("away.db"));
        let writes = || Writes {
            on_fail: OnFail::EndStore,
            ..Writes::default()
        };
        let (store, h) = open(b, &path, writes()).unwrap();
        saman::block_on_current(h.write(insert(1))).unwrap();
        eitri::rename_file(b, &path, &away).unwrap();
        let seq = h.enqueue(insert(2)).unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        h.after_commit_post(seq, move |_| {
            saman::delivered(tx.send(()), "test: the read of a refused write");
        })
        .unwrap();
        let why = ended(&h);
        assert!(
            why.contains("moved") && why.contains("g.db"),
            "the reason names the move and the path: {why}"
        );
        assert_eq!(
            saman::recv_timeout(b, &rx, std::time::Duration::from_secs(10)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected),
            "the read behind the write is dropped unrun"
        );
        store.shutdown();
        // the store's thread is gone: nothing moves the acks from here on
        assert_eq!(*h.acks().borrow(), 1, "the refused write is not acked");
        assert!(!eitri::fs::present(b, &path), "no file is made at the path");
        eitri::rename_file(b, &away, &path).unwrap();
        let (store, h) = open(b, &path, writes()).unwrap();
        assert_eq!(saman::block_on_current(rows(&h)), vec![1]);
        store.shutdown();
    })
    .unwrap();
}

// `EndStore`, another file (or none) at the path, and no write since: the close itself sees it, so the owner is not told that
// its file is as it left it. A file that is still there closes as before
#[test]
fn a_close_of_an_end_store_store_says_that_its_file_was_replaced() {
    use crate::state::End;
    saman::entry(|b| {
        for (at_path, word) in [(None, "moved"), (Some("other"), "replaced")] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("g.db");
            let writes = || Writes {
                on_fail: OnFail::EndStore,
                ..Writes::default()
            };
            let (store, h) = open(b, &path, writes()).unwrap();
            saman::block_on_current(h.write(insert(1))).unwrap();
            store.shutdown();
            assert_eq!(h.state(), StoreState::Ended(End::Closed));
            let (store, h) = open(b, &path, writes()).unwrap();
            eitri::rename_file(b, &path, &dir.path().join("away.db")).unwrap();
            if let Some(text) = at_path {
                eitri::fs::write(b, &path, text).unwrap();
            }
            store.shutdown();
            let end = h.state();
            assert!(
                matches!(&end, StoreState::Ended(End::FileChanged(w)) if w.contains(word) && w.contains("g.db")),
                "{word}: {end:?}"
            );
        }
    })
    .unwrap();
}

// `EndStore`, another file put at the path with a log of its own: the next write ends the store. The file at the path, its
// `-wal` and its `-shm` stay byte for byte as they were, through the store's close too; the old file, with its log beside
// it, holds what was written until then
#[test]
fn a_replaced_file_ends_an_end_store_store_and_is_not_touched() {
    use rusqlite::config::DbConfig;
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str, suffix: &str| dir.path().join(format!("{name}{suffix}"));
        let writes = || Writes {
            on_fail: OnFail::EndStore,
            ..Writes::default()
        };
        let (store, h) = open(b, &at("g.db", ""), writes()).unwrap();
        saman::block_on_current(h.write(insert(1))).unwrap();
        let (made, h2) = open(b, &at("next.db", ""), Writes::default()).unwrap();
        saman::block_on_current(h2.write(insert(7))).unwrap();
        made.shutdown();
        let w = crate::open_fixture(&at("next.db", "")).unwrap();
        w.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
        w.execute("insert into t values (8)", []).unwrap();
        w.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
            .unwrap();
        drop(w);
        for (from, to) in [("g.db", "old.db"), ("next.db", "g.db")] {
            for suffix in ["", "-wal", "-shm"] {
                if eitri::fs::present(b, at(from, suffix)) {
                    eitri::rename_file(b, &at(from, suffix), &at(to, suffix)).unwrap();
                }
            }
        }
        let on_disk = || ["", "-wal", "-shm"].map(|s| eitri::fs::read(b, at("g.db", s)).ok());
        let before = on_disk();
        assert!(before[1].is_some(), "the other file has a log of its own");
        h.enqueue(insert(2)).unwrap();
        let why = ended(&h);
        assert!(why.contains("replaced") && why.contains("g.db"), "{why}");
        store.shutdown();
        assert!(on_disk() == before, "the file at the path is not touched");
        for (name, holds) in [("old.db", vec![1]), ("g.db", vec![7, 8])] {
            let (store, h) = open(b, &at(name, ""), writes()).unwrap();
            assert_eq!(saman::block_on_current(rows(&h)), holds, "{name}");
            store.shutdown();
        }
    })
    .unwrap();
}

// a TRUNCATE checkpoint runs on the sync thread and cuts the log to nothing
#[test]
fn a_truncate_checkpoint_cuts_the_log_to_nothing() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("g.db");
        let (store, h) = open(b, &path, Writes::default()).unwrap();
        saman::block_on_current(async {
            h.write(insert(1)).await.unwrap();
            assert!(
                h.checkpoint_truncate().await.unwrap(),
                "no reader holds the log"
            );
            let wal = eitri::fs::metadata_async(&dir.path().join("g.db-wal"))
                .await
                .map(|m| m.len())
                .unwrap_or(0);
            assert_eq!(wal, 0, "the log is cut to nothing");
            end(store).await;
        })
    })
    .unwrap();
}

// a post never waits: a full queue refuses it and counts it
#[test]
fn a_post_into_a_full_queue_is_refused_and_counted() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (store, h) = open(b, &dir.path().join("g.db"), Writes::default()).unwrap();
        saman::block_on_current(async {
            let release = hold(&h).await;
            let mut refused = 0u64;
            for i in 0..400 {
                if matches!(h.post(insert(i)), Err(Error::Full)) {
                    refused += 1;
                }
            }
            assert!(refused > 0, "the queue's bound refuses some posts");
            assert_eq!(h.dropped_posts(), refused);
            release.send(()).unwrap();
            let n = 400 - usize::try_from(refused).unwrap();
            // the posts that were queued are written in the groups before this write's
            h.write(insert(1000)).await.unwrap();
            assert_eq!(rows(&h).await.len(), n + 1);
            end(store).await;
        })
    })
    .unwrap();
}

// a store with an opening rule whose folder is not there yet starts `NotReady(Missing)`: its writes are refused (nothing
// is written), and the first group after the folder is made takes the lease, opens the file and writes
#[test]
fn a_store_with_an_opening_rule_waits_for_its_folder() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("later");
        let path = folder.join("g.db");
        let rule: crate::writes::OpenRule = Arc::new(|_b, c, _path| {
            match c.execute_batch("create table if not exists t(x integer);") {
                Ok(()) => crate::writes::OpenOutcome::Ready { schema: 1 },
                Err(e) => crate::writes::OpenOutcome::Failed(e.to_string()),
            }
        });
        let writes = Writes {
            open: Some(rule),
            ..Writes::default()
        };
        let (store, h) = Store::spawn_writes(
            b,
            StoreSpec {
                path: path.clone(),
                mode: Mode::ReadWrite { file_mode: 0o600 },
                must_exist: false,
                schema: None,
            },
            &Disks::default(),
            Health::Shown,
            writes,
        )
        .expect("a store whose folder is not there starts");
        assert!(
            matches!(
                h.state(),
                StoreState::NotReady(crate::state::NotReady::Missing(_))
            ),
            "{:?}",
            h.state()
        );
        saman::block_on_current(async {
            // the refusal says why the file cannot be opened (the state's reason)
            match h.write(insert(1)).await {
                Err(Error::NotReady(text)) => assert!(text.contains("cannot open"), "{text}"),
                other => panic!("a missing folder refuses the write: {other:?}"),
            }
            eitri::fs::create_dir_all(b, &folder).unwrap();
            h.write(insert(2)).await.unwrap();
            assert_eq!(h.state(), StoreState::Ready);
            assert_eq!(rows(&h).await, [2]);
            assert!(
                eitri::fs::present(b, crate::lease::lock_path(&path).unwrap()),
                "the open took the lease"
            );
            end(store).await;
        });
    })
    .unwrap();
}

/// One step of the property test.
#[derive(Clone, Debug)]
enum Op {
    Write(i64),
    Fail,
    Post(i64),
    After,
    Replace,
    Reopen,
}

fn any_op() -> impl proptest::strategy::Strategy<Value = Op> {
    use proptest::prelude::*;
    prop_oneof![
        4 => (0i64..1000).prop_map(Op::Write),
        2 => Just(Op::Fail),
        2 => (0i64..1000).prop_map(Op::Post),
        2 => Just(Op::After),
        1 => Just(Op::Replace),
        1 => Just(Op::Reopen),
    ]
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(24))]
    // random writes, failing writes, posts, reads after commit, replaced files and re-opens: the acks never go back,
    // every write answered as written is in the file and no refused one is, a read after commit sees its write, a re-open
    // takes the lease again and finds the same rows, and the close ends the store
    #[test]
    fn the_store_keeps_its_rules_over_random_writes(ops in proptest::collection::vec(any_op(), 1..24)) {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("g.db");
            let (mut store, mut h) = open(b, &path, Writes::default()).unwrap();
            let mut want: Vec<i64> = Vec::new();
            let mut last_acks = 0;
            // the file was moved aside and no group has seen it yet: the next group is refused
            let mut replaced = false;
            for op in ops {
                match op {
                    Op::Write(i) => {
                        let out = saman::block_on_current(h.write(insert(i)));
                        match out {
                            Ok(()) => want.push(i),
                            // the group that saw a replaced file
                            Err(Error::Replaced) if replaced => {}
                            Err(e) => panic!("a write failed: {e}"),
                        }
                        replaced = false;
                    }
                    Op::Fail => {
                        let out = saman::block_on_current(h.write(|c| {
                            c.execute("insert into t values (-1)", [])?;
                            Err::<(), _>(Error::Aborted)
                        }));
                        assert!(out.is_err());
                        replaced = false;
                    }
                    Op::Post(i) => {
                        h.post(insert(i)).unwrap();
                        // a write behind it answers after the post's group: the post is written by then, unless the
                        // post's group saw a replaced file
                        match (saman::block_on_current(h.write(|_| Ok(()))), replaced) {
                            (Ok(()), false) => want.push(i),
                            (Ok(()) | Err(Error::Replaced), true) => {}
                            (Err(e), _) => panic!("a write failed: {e}"),
                        }
                        replaced = false;
                    }
                    Op::After => {
                        let seq = *h.acks().borrow();
                        let n = saman::block_on_current(h.after_commit(seq, |c| {
                            Ok(c.query_row("select count(*) from t", [], |r| r.get::<_, i64>(0))?)
                        }))
                        .unwrap();
                        if !replaced {
                            assert_eq!(usize::try_from(n).unwrap(), want.len(), "the read after commit sees its writes");
                        }
                    }
                    Op::Replace => {
                        saman::block_on_current(async {
                            for suffix in ["", "-wal", "-shm"] {
                                let from = dir.path().join(format!("g.db{suffix}"));
                                if eitri::fs::present_async(&from).await {
                                    eitri::rename_file_async(&from, &dir.path().join(format!("old.db{suffix}")))
                                        .await
                                        .unwrap();
                                }
                            }
                        });
                        want.clear();
                        replaced = true;
                    }
                    Op::Reopen => {
                        store.shutdown();
                        let (s, h2) = open(b, &path, Writes::default()).unwrap();
                        store = s;
                        h = h2;
                        last_acks = 0;
                        replaced = false;
                    }
                }
                let acks = *h.acks().borrow();
                assert!(acks >= last_acks, "the acks never go back");
                last_acks = acks;
            }
            // a write after the last op, so a replaced file is seen and opened again
            match saman::block_on_current(h.write(|_| Ok(()))) {
                Ok(()) => {}
                Err(Error::Replaced) if replaced => {}
                Err(e) => panic!("a write failed: {e}"),
            }
            let mut got = saman::block_on_current(rows(&h));
            got.sort_unstable();
            want.sort_unstable();
            assert_eq!(got, want, "the file holds exactly the writes answered as written");
            assert_eq!(store.close(std::time::Duration::from_secs(30)), StoreState::Ended(crate::state::End::Closed));
        })
        .unwrap();
    }
}

// the owner's wake (`Writes::on_acks`): called after each move of the acks, which have moved when it runs, and once when
// a group ends the store (the acks stay); a queue owner with no runtime is woken by it
#[test]
fn on_acks_wakes_the_owner_after_the_acks_and_at_an_end_store_end() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let seen: Arc<Mutex<Vec<u64>>> = Arc::default();
        let acks: Arc<std::sync::OnceLock<crate::writes::Acks>> = Arc::default();
        let (seen2, acks2) = (seen.clone(), acks.clone());
        let writes = Writes {
            on_fail: OnFail::EndStore,
            on_acks: Some(Arc::new(move || {
                let now = acks2.get().map_or(u64::MAX, |a| *a.borrow());
                saman::lock(&seen2).push(now);
            })),
            ..Writes::default()
        };
        let (store, h) = open(b, &dir.path().join("g.db"), writes).unwrap();
        acks.set(h.acks()).unwrap();
        assert_eq!(h.enqueue(insert(1)).unwrap(), 1);
        skuld::wait_until("the wake after the ack", 10, || {
            (!saman::lock(&seen).is_empty()).then_some(())
        });
        assert_eq!(
            *saman::lock(&seen),
            vec![1],
            "the acks moved before the wake"
        );
        h.enqueue(|_| Err(Error::Aborted)).unwrap();
        skuld::wait_until("the wake at the end", 10, || {
            (saman::lock(&seen).len() == 2).then_some(())
        });
        assert!(h.state().is_end(), "{:?}", h.state());
        assert_eq!(
            *saman::lock(&seen),
            vec![1, 1],
            "the end wakes once; the acks stay"
        );
        store.shutdown();
    })
    .unwrap();
}

// a read after commit with no answer (`Handle::after_commit_post`): it runs on the store thread after the group of its
// write has committed, and sees that write
#[test]
fn a_read_after_commit_with_no_answer_sees_its_write() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let writes = Writes {
            on_fail: OnFail::EndStore,
            ..Writes::default()
        };
        let (store, h) = open(b, &dir.path().join("g.db"), writes).unwrap();
        let release = saman::block_on_current(hold(&h));
        let seq = h.enqueue(insert(7)).unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<i64>();
        h.after_commit_post(seq, move |c| {
            let n = c
                .query_row("select count(*) from t", [], |r| r.get::<_, i64>(0))
                .unwrap_or(-1);
            saman::delivered(tx.send(n), "test: the read after commit");
        })
        .unwrap();
        release.send(()).unwrap();
        let n = saman::recv_timeout(b, &rx, std::time::Duration::from_secs(10));
        assert_eq!(n.ok(), Some(1), "the read ran after its write's commit");
        store.shutdown();
    })
    .unwrap();
}

// a close whose bound passes leaves the store `Stuck` and keeps it: the forced end's join waits for the thread's end
// through the same store, and the file's lease is free when the join returns
#[test]
fn a_stuck_close_is_joined_later_through_the_same_store() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("g.db");
        let (store, h) = open(b, &path, Writes::default()).unwrap();
        let release = saman::block_on_current(hold(&h));
        let stuck = store.close(std::time::Duration::from_millis(50));
        assert!(matches!(stuck, StoreState::Stuck { .. }), "{stuck:?}");
        release.send(()).unwrap();
        assert_eq!(
            store.join(),
            StoreState::Ended(crate::state::End::Closed),
            "the join waits for the end"
        );
        drop(h);
        open(b, &path, Writes::default()).unwrap().0.shutdown();
    })
    .unwrap();
}

// a store thread that panics (here: in the test's hook before a commit) is `Ended(Panicked)` at once, written by the
// thread itself as it unwinds: no close or join has to find it out
#[test]
fn a_store_thread_that_panics_reads_ended_panicked_at_once() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let writes = Writes {
            on_fail: OnFail::EndStore,
            before_commit: Some(Arc::new(|_| panic!("test: a panic before the commit"))),
            ..Writes::default()
        };
        let (store, h) = open(b, &dir.path().join("g.db"), writes).unwrap();
        h.enqueue(insert(1)).unwrap();
        skuld::wait_until("the store ends", 10, || h.state().is_end().then_some(()));
        assert_eq!(h.state(), StoreState::Ended(crate::state::End::Panicked));
        store.shutdown();
    })
    .unwrap();
}

// a store whose file must be there: a file that is missing, of 0 bytes or with no tables does not open, and stays as it is
#[test]
fn a_store_that_must_exist_is_never_made() {
    saman::entry(|b| {
        for rule in [false, true] {
            for holds in ["nothing", "0 bytes", "no tables"] {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("g.db");
                match holds {
                    "0 bytes" => eitri::fs::write(b, &path, "").unwrap(),
                    "no tables" => crate::open_fixture(&path)
                        .unwrap()
                        .pragma_update(None, "user_version", 7)
                        .unwrap(),
                    _ => {}
                }
                let before = eitri::fs::read(b, &path).ok();
                match open_existing(b, &path, rule) {
                    // a store with a rule starts, and waits for its file
                    Ok((store, h)) => {
                        assert!(rule, "{holds}: it opened");
                        let refused = saman::block_on_current(h.write(insert(1)));
                        assert!(matches!(refused, Err(Error::NotReady(_))), "{refused:?}");
                        store.shutdown();
                    }
                    Err(e) => {
                        assert!(!rule, "{holds}: {e}");
                        assert!(e.to_string().contains("g.db"), "{e}");
                    }
                }
                assert!(eitri::fs::read(b, &path).ok() == before, "{holds}, {rule}");
            }
        }
    })
    .unwrap();
}

// the same store, its file moved away while it runs: each write is refused and no file is made; with the file back at its
// place, the next write is in it
#[test]
fn a_store_that_must_exist_is_not_made_again_while_it_runs() {
    saman::entry(|b| {
        for rule in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("g.db");
            let (made, h) = open(b, &path, Writes::default()).unwrap();
            saman::block_on_current(h.write(insert(1))).unwrap();
            made.shutdown();
            let moved = |from: &str, to: &str| {
                for suffix in ["", "-wal", "-shm"] {
                    let from = dir.path().join(format!("{from}{suffix}"));
                    if eitri::fs::present(b, &from) {
                        eitri::rename_file(b, &from, &dir.path().join(format!("{to}{suffix}")))
                            .unwrap();
                    }
                }
            };
            let (store, h) = open_existing(b, &path, rule).unwrap();
            saman::block_on_current(h.write(insert(2))).unwrap();
            moved("g.db", "away.db");
            for i in 3..6 {
                let refused = saman::block_on_current(h.write(insert(i)));
                assert!(refused.is_err(), "{refused:?}");
                assert!(!eitri::fs::present(b, &path), "write {i}, {rule}");
            }
            assert!(
                matches!(
                    h.state(),
                    StoreState::NotReady(crate::state::NotReady::Missing(_))
                ),
                "{:?}",
                h.state()
            );
            moved("away.db", "g.db");
            saman::block_on_current(async {
                h.write(insert(6)).await.unwrap();
                assert_eq!(rows(&h).await, [1, 2, 6]);
                end(store).await;
            });
        }
    })
    .unwrap();
}

/// The store on the file at PATH that must be there: with its schema, or with an opening RULE that would make the table.
fn open_existing(b: &saman::Blocking, path: &Path, rule: bool) -> crate::Result<(Store, Handle)> {
    let open: crate::writes::OpenRule = Arc::new(|_b, c, _path| {
        match c.execute_batch("create table if not exists t(x integer);") {
            Ok(()) => crate::writes::OpenOutcome::Ready { schema: 1 },
            Err(e) => crate::writes::OpenOutcome::Failed(e.to_string()),
        }
    });
    let spec = StoreSpec {
        must_exist: true,
        schema: (!rule).then_some(&GROUPS),
        ..spec(path)
    };
    let writes = Writes {
        open: rule.then_some(open),
        ..Writes::default()
    };
    Store::spawn_writes(b, spec, &Disks::default(), Health::Shown, writes)
}
