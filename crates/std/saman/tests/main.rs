//! The crate's integration tests, one program (`cargo nextest run -p saman --test it`; a file's tests are
//! `<file>::<test>`). Each `tests/<name>.rs` is a module below, so the crate links once, not once per file. nextest runs
//! each test in a process of its own (docs/develop/testing.md, "One test program per crate").

mod await_holding;
mod conformance;
mod crew;
mod ordered;
#[path = "platform/task_dump.rs"]
mod task_dump;
mod thread_end;
mod tree;
mod ui;
