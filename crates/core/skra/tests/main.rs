//! The crate's integration tests, one program (`cargo nextest run -p skra --test it`; a file's tests are
//! `<file>::<test>`). Each `tests/<name>.rs` is a module below, so the crate links once, not once per file; `scene` is
//! the timing tests' document (docs/develop/testing.md, "One test program per crate").

mod scene;

mod atomic;
mod format;
mod history;
mod kept;
mod log;
mod open;
mod pieces;
mod places;
mod private;
mod restart_model;
mod step;
mod timing;
