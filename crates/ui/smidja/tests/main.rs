//! The crate's integration tests, one program (`cargo nextest run -p smidja --test it`; a file's tests are
//! `<file>::<test>`). Each `tests/<name>.rs` is a module below, so the crate links once, not once per file; `fixture` is
//! their one workbench (docs/develop/testing.md, "One test program per crate").

mod fixture;

mod decl;
mod drag;
mod focus;
mod fold;
mod keep;
mod kit;
mod layout;
mod multi;
mod open;
mod origin;
mod persist;
mod preset;
mod read;
mod realise;
mod rules;
mod select;
mod temp;
