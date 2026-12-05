//! history.db's schema chain: the generated tests, and a newer history (a source store) refused untouched.

use verdandi::History;

urdr::schema_tests!(verdandi::SCHEMA_CHAIN);

#[test]
fn a_newer_history_is_refused_untouched() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().join("p");
    drop(History::open(&dir).unwrap());
    let file = dir.join("history.db");
    {
        let c = urdr::Connection::open(&file).unwrap();
        c.execute("update meta set value = '99' where key = 'schema'", [])
            .unwrap();
    }
    let before = std::fs::read(&file).unwrap();
    assert!(
        History::open(&dir).is_err(),
        "a newer history must not open"
    );
    assert_eq!(std::fs::read(&file).unwrap(), before, "never written");
    assert!(file.exists(), "never deleted");
}
