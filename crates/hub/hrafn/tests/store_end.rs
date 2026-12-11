//! A code store's end and its one opener (hub supervisor S3): the thread of a store ends when its owner says so, whoever
//! else holds a clone of the store, and a project's file has one handle in the process while it is open.
//!
//! test-pattern: pure (D): `close` returns when the store thread has ended, so every step follows the one before it; no
//! clock and no timeout.

use hrafn::CodeStore;
use std::sync::Arc;

fn parsers() -> Arc<hrafn::chunk::Parsers> {
    Arc::new(hrafn::chunk::Parsers::text_only())
}

/// [D] The owner ends the store while another clone of it is held (a reader that has not let go): the thread ends, the
/// clone answers `Closed` at once, and the file opens again under a new store that works.
#[test]
fn a_closed_store_ends_under_a_held_clone_and_its_file_opens_again() {
    saman::entry(|b| {
        let state = tempfile::tempdir().unwrap();
        let first = Arc::new(CodeStore::open_project(b, state.path(), "p1", parsers()).unwrap());
        let held = first.clone();
        saman::block_on_current(first.meta_set("k", "old")).unwrap();
        assert!(!held.is_closed(), "open until its owner ends it");
        first.closer().close();
        assert!(held.is_closed(), "the clone sees the end");
        assert!(
            saman::block_on_current(held.meta_get("k")).is_err(),
            "the held clone answers nothing once the thread ended"
        );
        let again = CodeStore::open_project(b, state.path(), "p1", parsers()).unwrap();
        assert_eq!(
            saman::block_on_current(again.meta_get("k"))
                .unwrap()
                .as_deref(),
            Some("old"),
            "the new store reads what the first one wrote"
        );
        saman::block_on_current(again.meta_set("k", "new")).unwrap();
    })
    .unwrap();
}

/// [D] Two openers of one file at once (threads let go together) both get the one store: neither opens a second thread on
/// the file. Many rounds, each a new file.
#[test]
fn openers_of_one_file_at_once_get_one_store() {
    saman::entry(|b| {
        let state = Arc::new(tempfile::tempdir().unwrap());
        let stores = Arc::new(hrafn::CodeStores::default());
        for round in 0..20 {
            let go = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let openers: Vec<_> = (0..4)
                .map(|_| {
                    let (state, stores, go) =
                        (Arc::clone(&state), Arc::clone(&stores), Arc::clone(&go));
                    saman::spawn_thread("store-opener", move |b| {
                        while !go.load(std::sync::atomic::Ordering::Acquire) {
                            std::hint::spin_loop();
                        }
                        stores
                            .open_project(b, state.path(), &format!("p{round}"), parsers())
                            .map_err(|e| e.to_string())
                    })
                    .unwrap()
                })
                .collect();
            go.store(true, std::sync::atomic::Ordering::Release);
            let got: Vec<_> = openers
                .into_iter()
                .map(|h| saman::join(b, h).expect("an opener ends"))
                .collect();
            let first = got[0]
                .as_ref()
                .unwrap_or_else(|e| panic!("round {round}: {e}"));
            for g in &got {
                let g = g.as_ref().unwrap_or_else(|e| panic!("round {round}: {e}"));
                assert!(
                    Arc::ptr_eq(first, g),
                    "round {round}: two openers of one file got two stores"
                );
            }
        }
    })
    .unwrap();
}

/// [D] One project, one handle: a second open of the same file gets the first store, a closed store is not handed out
/// again, and another project's file is its own.
#[test]
fn a_second_code_store_open_gets_the_first_handle() {
    saman::entry(|b2| {
        let state = tempfile::tempdir().unwrap();
        let stores = hrafn::CodeStores::default();
        let a = stores
            .open_project(b2, state.path(), "p1", parsers())
            .unwrap();
        let b = stores
            .open_project(b2, state.path(), "p1", parsers())
            .unwrap();
        assert!(Arc::ptr_eq(&a, &b), "the same file, the same store");
        let other = stores
            .open_project(b2, state.path(), "p2", parsers())
            .unwrap();
        assert!(!Arc::ptr_eq(&a, &other), "another file, another store");
        a.closer().close();
        let c = stores
            .open_project(b2, state.path(), "p1", parsers())
            .unwrap();
        assert!(!Arc::ptr_eq(&a, &c), "a closed store is not handed out");
        assert!(!c.is_closed());
        assert!(saman::block_on_current(c.meta_get("k")).is_ok());
    })
    .unwrap();
}
