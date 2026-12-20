//! The crate's integration tests, one program (`cargo nextest run -p mynd --test it`; a file's tests are
//! `<file>::<test>`). Each `tests/<name>.rs` is a module below, so the crate links once, not once per file; `common` is
//! their one harness (docs/develop/testing.md, "One test program per crate").

mod common;

mod a11y_conformance;
mod build;
mod input;
mod items;
mod layout;
mod lists_conformance;
mod lua;
mod lua_conformance;
mod present;
mod samples;
mod save;
mod spatial;
mod store;
mod view;
