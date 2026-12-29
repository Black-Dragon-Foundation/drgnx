//! The crate's integration tests, one program (`cargo nextest run -p eitri --test it`; a file's tests are
//! `<file>::<test>`). Each `tests/<name>.rs` is a module below, so the crate links once, not once per file. nextest runs
//! each test in a process of its own (docs/develop/testing.md, "One test program per crate").

mod async_forms;
mod blocking_ban;
mod claim;
mod conformance;
mod cow;
mod create_new;
mod exchange;
mod in_place;
mod kept_copies;
mod open_files;
mod open_lock;
mod sockets;
mod std_forms;
mod sync;
mod tree;
mod tree_slices;
mod tree_walk;
mod ui;
mod watch;
