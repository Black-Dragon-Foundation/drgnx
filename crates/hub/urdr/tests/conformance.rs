//! The store standard (docs/develop/standards/store.md): a store is opened through urdr, and what urdr opens is made by its
//! schema: WAL, the file's mode, and the schema number in `meta`.
//!
//! test-pattern: pure (D): a store in a temp dir, opened and read back in the test's own order; no clock, no thread of the
//! test's own, no network.

use urdr::schema::Schema;
use urdr::{Mode, StoreSpec, open_readonly, open_store};

static CONFORMANT: Schema = Schema::once("conformance.db", || "create table t(x);".into());

fn spec(path: std::path::PathBuf) -> StoreSpec {
    StoreSpec {
        path,
        mode: Mode::ReadWrite {
            file_mode: 0o600,
            synchronous_full: false,
        },
        schema: Some(&CONFORMANT),
    }
}

#[test]
fn a_store_opened_through_urdr_is_wal_with_its_schema_number_in_meta() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("conformance.db");
        let c = open_store(b, &spec(file.clone())).unwrap();
        let mode: String = c
            .query_row("pragma journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        assert!(urdr::meta(&c, "schema").unwrap().is_some(), "meta.schema");
    })
    .unwrap();
}

#[test]
fn the_read_open_of_a_store_never_writes() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("conformance.db");
        drop(open_store(b, &spec(file.clone())).unwrap());
        let r = open_readonly(&file).unwrap();
        assert!(r.execute("insert into t values (1)", []).is_err());
    })
    .unwrap();
}
