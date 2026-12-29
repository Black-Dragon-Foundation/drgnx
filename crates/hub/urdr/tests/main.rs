//! The crate's integration tests, one program (`cargo nextest run -p urdr --test it`; a file's tests are
//! `<file>::<test>`, the schema manager's `schema::<file>::<test>`). Each `tests/<name>.rs` and `tests/schema/` is a
//! module below, so the crate links once, not once per file (docs/develop/testing.md, "One test program per crate").

mod conformance;
mod one_write_path;
mod owned;
mod read_lane;
mod readonly;
#[path = "schema/main.rs"]
mod schema;
mod seed;
mod ui;
mod wal_writers;
