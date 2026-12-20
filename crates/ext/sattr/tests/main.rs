//! The crate's integration tests, one program (`cargo nextest run -p sattr --test it`; a file's tests are
//! `<file>::<test>`). Each `tests/<name>.rs` is a module below, so the hosts link once, not once per file; `common` is
//! their one harness (docs/develop/testing.md, "One test program per crate").

mod common;

mod buffers;
mod conformance;
mod handles;
mod limits;
mod nested;
mod resources;
mod runtime;
