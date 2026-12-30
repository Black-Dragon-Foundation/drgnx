//! The crate's integration tests, one program (`cargo nextest run -p mynd --test it`; a file's tests are
//! `<file>::<test>`). Each `tests/<name>.rs` is a module below, so the crate links once, not once per file; `common` is
//! their one harness (docs/develop/testing.md, "One test program per crate"). The files that give `common::File` their
//! own `Present` are programs of their own (Cargo.toml says why).

mod common;

mod build;
mod control;
mod graph;
mod items;
mod kit;
mod layout;
mod link;
mod lists_conformance;
mod lua_conformance;
mod picture;
mod preview;
mod samples;
mod save;
mod store;
mod stream;
mod talk;
mod view;
