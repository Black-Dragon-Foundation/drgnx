//! The crate's integration tests, one program (`cargo nextest run -p spor --test it`; a file's tests are
//! `<file>::<test>`, the store's `store_of_streams::<file>::<test>`). Each `tests/<name>.rs` and `tests/spor/` is a module
//! below, so the crate links once, not once per file (docs/develop/testing.md, "One test program per crate").

mod bench_rows;
mod egwalker;
mod skra_replay;
// tests/spor/: named for what it tests, not `spor`, which is the crate under test
#[path = "spor/main.rs"]
mod store_of_streams;
mod timing;
mod traces;
