//! streams.db's schema chain: the generated tests, and a newer file refused untouched.

use super::common::{bus, key};
use spor::Store;

urdr::schema_tests!(spor::SCHEMA_CHAIN);

#[test]
fn the_store_file_opens_only_through_its_schema() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        drop(Store::open_with(b, d.path(), key(), bus(), false).expect("a new store"));
        let file = d.path().join("streams.db");
        {
            let c = urdr::Connection::open(&file).expect("the file");
            c.execute("update meta set value = '99' where key = 'schema'", [])
                .expect("a newer schema number");
        }
        let before = eitri::fs::read(b, &file).expect("bytes");
        assert!(
            Store::open_with(b, d.path(), key(), bus(), false).is_err(),
            "a newer streams file must not open"
        );
        assert_eq!(
            eitri::fs::read(b, &file).expect("bytes"),
            before,
            "never written"
        );
        assert!(eitri::fs::present(b, &file), "never deleted");
    })
    .unwrap();
}
