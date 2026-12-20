//! The crate's integration tests, one program (`cargo nextest run -p skel --test it`; a file's tests are
//! `<file>::<test>`). Each `tests/<name>.rs` is a module below, so the crate links once, not once per file. nextest runs
//! each test in a process of its own, so a test that counts the process's descriptors or threads, or sets its
//! environment, still has the process to itself (docs/develop/testing.md, "One test program per crate").

mod common;

mod activation;
mod child;
mod csd;
mod cursor;
mod dnd;
mod extras;
mod ime;
mod keyboard;
mod layer;
mod pacer;
mod pointer;
mod popup;
mod present;
mod reader;
mod reconnect;
mod scale;
mod selection;
mod teardown;
mod text_input;
mod toplevel;
mod touch;
mod wheel;
