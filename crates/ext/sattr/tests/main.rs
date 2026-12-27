//! The crate's integration tests, one program (`cargo nextest run -p sattr --test it`; a file's tests are
//! `<file>::<test>`). Each `tests/<name>.rs` is a module below, so the hosts link once, not once per file; `common` is
//! their one harness and `guest` their one component builder (docs/develop/testing.md, "One test program per crate").
//! `nested.rs` and `resources.rs` are programs of their own (Cargo.toml says why).

mod common;
#[path = "common/guest.rs"]
mod guest;

mod buffers;
mod conformance;
mod handles;
mod limits;
mod runtime;
mod ui;
