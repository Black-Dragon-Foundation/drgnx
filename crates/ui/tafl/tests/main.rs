//! The crate's integration tests, one program (`cargo nextest run -p tafl --test it`; a file's tests are
//! `<file>::<test>`). Each `tests/<name>.rs` is a module below, so the crate links once, not once per file; `common` is
//! their one harness. `propagate.rs` is a program of its own: it sets the global allocator (Cargo.toml says so;
//! docs/develop/testing.md, "One test program per crate").

mod common;

mod audit;
mod clock;
mod compile;
mod conformance;
mod cutoff;
mod frame;
mod list;
mod model;
mod panic;
mod reaction;
mod resource;
mod slab;
mod state;
