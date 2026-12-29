//! Each way a store ends, asked while its queue is full: the stop is never refused, what was queued before it is written,
//! and the thread ends. test-pattern: [D] a real store in a temp folder; its thread is held by a write, so the queue is full
//! when the end is asked. The bounds only end a test that fails.

use super::*;
use std::path::Path;

/// How long a test waits for an end that never comes.
const FAIL: Duration = Duration::from_secs(30);

static TABLE: crate::Schema = crate::Schema::once("q.db", || "create table t(x integer);".into());

fn open(b: &saman::Blocking, path: &Path) -> (Store, Handle) {
    let spec = StoreSpec {
        path: path.to_path_buf(),
        mode: Mode::ReadWrite { file_mode: 0o600 },
        must_exist: false,
        schema: Some(&TABLE),
    };
    Store::spawn(b, spec).unwrap()
}

/// A store at PATH whose thread is held by a write until the returned sender answers, with its queue full of writes
/// behind it, one row each. No task and no other handle waits for them.
fn full(b: &saman::Blocking, path: &Path) -> (Store, Handle, std::sync::mpsc::Sender<()>) {
    let (store, h) = open(b, path);
    let (held, holding) = std::sync::mpsc::channel::<()>();
    let (release, released) = std::sync::mpsc::channel::<()>();
    h.post(move |_| {
        saman::delivered(held.send(()), "test: the hold started");
        // the store's own thread: no runtime owns it, so it takes a token of its own
        saman::entry(|b| saman::recv(b, &released))
            .unwrap()
            .expect("the test releases the hold");
        Ok(())
    })
    .unwrap();
    saman::recv_timeout(b, &holding, FAIL).expect("the thread runs the hold");
    for i in 0..QUEUE {
        h.post(move |c| {
            c.execute("insert into t values (?1)", [i as i64])?;
            Ok(())
        })
        .unwrap_or_else(|e| panic!("write {i} of {QUEUE}: {e}"));
    }
    assert_eq!(
        h.queued(),
        QUEUE,
        "what waits, with no place of the store's own"
    );
    let more = h.post(|_| Ok(()));
    assert!(matches!(more, Err(Error::Full)), "{more:?}");
    (store, h, release)
}

/// How many rows the file at PATH has, read by a new store.
fn rows(b: &saman::Blocking, path: &Path) -> usize {
    let (store, h) = open(b, path);
    let read = async move {
        h.read(|c| Ok(c.query_row("select count(*) from t", [], |r| r.get(0))?))
            .await
    };
    let n: i64 = saman::apart(b, "urdr-test-rows", read).unwrap().unwrap();
    store.shutdown();
    n as usize
}

// the hub's forced end: one ask, then a wait for the thread's end signal
#[test]
fn a_forced_end_on_a_full_queue_writes_it_and_ends() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("q.db");
        let (store, h, release) = full(b, &path);
        let stopper = store.stopper();
        stopper.ask();
        release.send(()).unwrap();
        assert!(
            stopper.wait_ended(b, FAIL),
            "the thread waits for a stop that the full queue refused"
        );
        drop((store, h));
        assert_eq!(rows(b, &path), QUEUE);
    })
    .unwrap();
}

// a close whose bound ends first is `Stuck`: its stop is in the queue all the same, so the thread ends once it can
#[test]
fn a_close_that_is_stuck_on_a_full_queue_still_ends_its_thread() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("q.db");
        let (store, h, release) = full(b, &path);
        let stopper = store.stopper();
        let state = store.close(Duration::from_millis(50));
        assert!(matches!(state, StoreState::Stuck { .. }), "{state:?}");
        release.send(()).unwrap();
        assert!(
            stopper.wait_ended(b, FAIL),
            "the thread waits for a stop that the full queue refused"
        );
        drop((store, h));
        assert_eq!(rows(b, &path), QUEUE);
    })
    .unwrap();
}

// the last handle dropped on a runtime's thread: that drop asks once and does not join
#[test]
fn a_drop_of_the_last_handle_on_a_full_queue_ends_its_thread() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("q.db");
        let (store, h, release) = full(b, &path);
        let stopper = store.stopper();
        saman::block_on_current(async move { drop((store, h)) });
        release.send(()).unwrap();
        assert!(
            stopper.wait_ended(b, FAIL),
            "the thread waits for a stop that the full queue refused"
        );
        assert_eq!(rows(b, &path), QUEUE);
    })
    .unwrap();
}

// a shutdown has no bound: with its stop refused it never returned
#[test]
fn a_shutdown_on_a_full_queue_writes_it_and_returns() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("q.db");
        let (store, h, release) = full(b, &path);
        let ends = store.ends.clone();
        let (done, returned) = std::sync::mpsc::channel::<()>();
        let stopping = saman::spawn_thread("urdr-test-shutdown", move |_b| {
            store.shutdown();
            saman::delivered(done.send(()), "test: the shutdown returned");
        })
        .unwrap();
        // the shutdown holds the thread's end while it waits for it
        skuld::wait_until("the shutdown waits for the thread", 30, || {
            ends.thread.try_lock().is_err().then_some(())
        });
        release.send(()).unwrap();
        saman::recv_timeout(b, &returned, FAIL)
            .expect("the shutdown waits for a thread that heard no stop");
        saman::join(b, stopping).unwrap();
        drop((ends, h));
        assert_eq!(rows(b, &path), QUEUE);
    })
    .unwrap();
}
