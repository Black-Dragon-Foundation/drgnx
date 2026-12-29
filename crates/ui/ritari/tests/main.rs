//! The recorder's integration tests, one program (`cargo nextest run -p ritari --test it`; a file's tests are
//! `<file>::<test>`). Each `tests/<name>.rs` is a module below, so the test code links once, not once per file; `common`
//! is their one harness (docs/develop/testing.md, "One test program per crate").

mod common;

mod clock;
mod core;
mod input;
mod pacing;
mod render;
mod scale;
mod shell;
mod w1;
mod w2;
mod w3;
mod wait;
