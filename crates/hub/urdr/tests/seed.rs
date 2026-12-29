//! A harness's seed doors (`urdr::seed`, `urdr::seed_into`): a new file only, or an existing file that no writer
//! holds; neither can write a live store, and each closes its file before it returns.
//!
//! test-pattern: pure (a file).

use urdr::schema::Schema;
use urdr::{Mode, Store, StoreSpec};

static SEEDED: Schema = Schema::once("seeded.db", || "create table t(x integer);".into());

/// The rows of `t` in the file at PATH, read on a read-only probe.
fn rows(path: &std::path::Path) -> i64 {
    let c = urdr::open_probe(path).unwrap();
    c.query_row("select count(*) from t", [], |r| r.get(0))
        .unwrap()
}

// [D] pure (a file): a seed makes the new file with its script and closes it: the file reads at once, and no lock or
// connection of the seed is left (a store opens it next)
#[test]
fn a_seed_makes_a_new_file_and_closes_it() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new.db");
        urdr::seed(
            b,
            &path,
            "create table t(x integer); insert into t values (1), (2);",
        )
        .unwrap();
        assert_eq!(rows(&path), 2);
        let w = urdr::seed_into(b, &path, "insert into t values (3);");
        assert!(w.is_ok(), "the seed let its file go: {:?}", w.err());
        assert_eq!(rows(&path), 3);
    })
    .unwrap();
}

// [D] pure (a file): a seed never writes into a file that exists: refused with the typed reason, the file unchanged
#[test]
fn a_seed_refuses_a_path_that_exists() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("there.db");
        urdr::seed(
            b,
            &path,
            "create table t(x integer); insert into t values (1);",
        )
        .unwrap();
        let again = urdr::seed(b, &path, "insert into t values (2);");
        assert!(
            matches!(&again, Err(urdr::Error::Exists(p)) if p.ends_with("there.db")),
            "{:?}",
            again.err()
        );
        assert_eq!(rows(&path), 1, "nothing was written");
    })
    .unwrap();
}

// [D] pure (a file): a write into an existing file is refused while a store holds it (its writer lease), and runs
// once the store has ended; a missing file is refused too
#[test]
fn a_seed_into_a_live_store_is_refused() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("seeded.db");
        let missing = urdr::seed_into(b, &path, "insert into t values (1);");
        assert!(
            matches!(missing, Err(urdr::Error::Missing)),
            "{:?}",
            missing.err()
        );
        let spec = StoreSpec {
            path: path.clone(),
            mode: Mode::ReadWrite { file_mode: 0o600 },
            must_exist: false,
            schema: Some(&SEEDED),
        };
        let (store, handle) = Store::spawn(b, spec).unwrap();
        let live = urdr::seed_into(b, &path, "insert into t values (1);");
        assert!(
            matches!(live, Err(urdr::Error::Leased { .. })),
            "{:?}",
            live.err()
        );
        drop(handle);
        store.shutdown();
        assert_eq!(rows(&path), 0, "the refused write wrote nothing");
        urdr::seed_into(b, &path, "insert into t values (1);").unwrap();
        assert_eq!(rows(&path), 1);
    })
    .unwrap();
}
