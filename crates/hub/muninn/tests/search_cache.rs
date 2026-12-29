//! The hub's vector caches (Hrafn redesign Tasks 12 and 13, `search::caches`): one file per fingerprint under
//! `<state>/vectors/`, one writer per file in the process, every repo store of the state a holder from the first open,
//! and the hourly sweep that collects what nobody holds.
//!
//! test-pattern: pure (D): the state is a temporary folder, the sweep's clock is passed in, nothing waits.
#![cfg(feature = "test-hooks")]

use hrafn::{CodeStore, KeyKind};
use muninn::search::caches::{CACHE_SWEEP, Caches};
/// A test process's vector caches by state directory: `Caches::shared(state)` is the one [`Caches`] of a state while
/// any test holds it (the hub holds its own, [`Caches::new`]).
mod shared_caches {
    use muninn::search::caches::{CacheSet, Caches};
    use std::path::Path;
    use std::sync::{Arc, LazyLock};

    static SET: LazyLock<CacheSet> = LazyLock::new(CacheSet::default);

    pub trait Shared {
        fn shared(state: &Path) -> Arc<Caches>;
    }

    impl Shared for Caches {
        fn shared(state: &Path) -> Arc<Caches> {
            SET.of(state)
        }
    }
}
use muninn::search::{TEST_TINY, builtin_identity};
use shared_caches::Shared as _;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// The holders' ids in the cache file F.
fn holders(f: &Path) -> Vec<String> {
    let c = urdr::open_readonly(f).unwrap();
    let mut st = c.prepare("select id from holder order by id").unwrap();
    st.query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<Vec<String>, _>>()
        .unwrap()
}

/// Pattern D. A state's caches are one object in the process, a fingerprint's cache is one file under
/// `<state>/vectors/` named by its hex16, opened once (its one writer), and another fingerprint is another file.
#[test]
fn one_file_and_one_writer_per_fingerprint() {
    saman::block_on_current(async move {
        let state = tempfile::tempdir().unwrap();
        let caches = Caches::shared(state.path());
        assert!(Arc::ptr_eq(&caches, &Caches::shared(state.path())));
        assert_eq!(caches.dir(), state.path().join("vectors"));
        let id = builtin_identity(hrafn_embed::default_model());
        let c = caches.get(&id).await.unwrap();
        assert_eq!(
            c.path(),
            state
                .path()
                .join("vectors")
                .join(format!("{}.db", id.fp.hex16()))
        );
        assert_eq!(c.fp_hex(), id.fp.hex());
        assert!(Arc::ptr_eq(&c, &caches.get(&id).await.unwrap()));
        let tiny = builtin_identity(&TEST_TINY);
        let t = caches.get(&tiny).await.unwrap();
        assert_ne!(t.path(), c.path());
        let mut opened: Vec<String> = caches
            .opened()
            .await
            .iter()
            .map(|c| c.fp_hex().to_string())
            .collect();
        opened.sort();
        let mut want = vec![id.fp.hex(), tiny.fp.hex()];
        want.sort();
        assert_eq!(opened, want);
        // another state, other caches
        let other = tempfile::tempdir().unwrap();
        assert!(!Arc::ptr_eq(&caches, &Caches::shared(other.path())));
    })
}

/// Pattern D. A `get` that is dropped while its cache opens (a stop aborts the task that asked) leaves the open on its
/// blocking thread, and the next `get` waits for it and takes its cache: never a second writer, never `Busy`.
#[test]
fn a_get_dropped_while_the_cache_opens_leaves_one_writer() {
    use std::future::Future;
    saman::block_on_current(async move {
        for round in 0..30 {
            let state = tempfile::tempdir().unwrap();
            let caches = Caches::new(state.path());
            let id = builtin_identity(&TEST_TINY);
            // another thread holds the turn of the opens, so no open can end until the test lets it
            let turn = caches.open_turn();
            let (held, is_held) = tokio::sync::oneshot::channel();
            let (release, released) = tokio::sync::oneshot::channel::<()>();
            saman::spawn_thread("search-cache-test-turn", move |b| {
                let _turn = turn.enter(b);
                held.send(()).expect("the test waits for the turn");
                assert!(released.blocking_recv().is_err(), "the sender is dropped");
            })
            .unwrap();
            is_held.await.unwrap();
            {
                // one poll starts the open on a blocking thread; the future is dropped before the open ends
                let mut asked = Box::pin(caches.get(&id));
                std::future::poll_fn(|cx| {
                    assert!(
                        asked.as_mut().poll(cx).is_pending(),
                        "the open ended while its turn was held"
                    );
                    std::task::Poll::Ready(())
                })
                .await;
            }
            drop(release);
            let c = caches
                .get(&id)
                .await
                .unwrap_or_else(|e| panic!("round {round}: the second get was refused: {e}"));
            assert_eq!(caches.opened().await.len(), 1, "round {round}");
            drop(c);
        }
    })
}

/// Pattern D. The hub's stop ends every opened cache: what was put is in the file, the cache answers no more, and a
/// second end finds nothing to do.
#[test]
fn the_caches_end_at_the_hubs_stop_with_their_writes_in_the_file() {
    saman::block_on_current(async move {
        let state = tempfile::tempdir().unwrap();
        let caches = Caches::shared(state.path());
        let c = caches.get(&builtin_identity(&TEST_TINY)).await.unwrap();
        let dims = TEST_TINY.dims as u32;
        let rows: Vec<([u8; 32], Vec<f32>)> = (0..3u8)
            .map(|i| ([i; 32], vec![1.0; TEST_TINY.dims]))
            .collect();
        c.put(KeyKind::Chunk, dims, &rows).await.unwrap();
        assert!(!c.is_closed());
        caches.close().await;
        assert!(c.is_closed());
        assert!(
            c.put(KeyKind::Chunk, dims, &rows).await.is_err(),
            "an ended cache takes no write"
        );
        let file = urdr::open_readonly(c.path()).unwrap();
        let n: i64 = file
            .query_row("select count(*) from chunk_vec", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 3, "what was put is in the file");
        caches.close().await;
    })
}

/// Pattern D (MP-21). A cache's first open makes every repo store of the state a holder, open or not, so a key only a
/// closed project uses is not collected before that project's next refresh says what it holds.
#[test]
fn first_open_registers_every_repo_store() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let state = tempfile::tempdir().unwrap();
            eitri::fs::create_dir_all_async(state.path().join("code"))
                .await
                .unwrap();
            for name in ["alpha", "beta"] {
                drop(
                    CodeStore::open(b, &state.path().join("code").join(format!("{name}.db")))
                        .unwrap(),
                );
            }
            let caches = Caches::shared(state.path());
            let c = caches
                .get(&builtin_identity(hrafn_embed::default_model()))
                .await
                .unwrap();
            assert_eq!(holders(c.path()), ["alpha", "beta"]);
        })
    })
    .unwrap()
}

/// Pattern D (MP-7). The sweep runs at most once per [`CACHE_SWEEP`]: the first is due at once, the next only an hour
/// later. With a cap of 0 bytes it collects every vector no holder holds, in every open cache.
#[test]
fn the_sweep_is_hourly_and_collects_unheld_vectors() {
    saman::block_on_current(async move {
        tokio::time::pause();
        let state = tempfile::tempdir().unwrap();
        let caches = Caches::shared(state.path());
        caches.set_cap(Some(0));
        let c = caches.get(&builtin_identity(&TEST_TINY)).await.unwrap();
        let dims = TEST_TINY.dims as u32;
        let rows: Vec<([u8; 32], Vec<f32>)> = (0..3u8)
            .map(|i| ([i; 32], vec![1.0; TEST_TINY.dims]))
            .collect();
        c.put(KeyKind::Chunk, dims, &rows).await.unwrap();
        let t0 = stund::Instant::ORIGIN;
        assert_eq!(caches.sweep_if_due(t0, 1_000).await.unwrap(), Some(3));
        assert!(c.get(KeyKind::Chunk, &[[0; 32]]).await.unwrap().is_empty());
        c.put(KeyKind::Chunk, dims, &rows).await.unwrap();
        let early = t0 + CACHE_SWEEP - Duration::from_secs(1);
        assert_eq!(caches.sweep_if_due(early, 2_000).await.unwrap(), None);
        assert_eq!(c.get(KeyKind::Chunk, &[[0; 32]]).await.unwrap().len(), 1);
        assert_eq!(
            caches.sweep_if_due(t0 + CACHE_SWEEP, 3_000).await.unwrap(),
            Some(3)
        );
    })
}
