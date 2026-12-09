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
