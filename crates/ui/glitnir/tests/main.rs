//! The crate's integration tests, one program (`cargo nextest run -p glitnir --test it`; a file's tests are
//! `<file>::<test>`). Each `tests/<name>.rs` is a module below, so the crate links once, not once per file
//! (docs/develop/testing.md, "One test program per crate").

mod bands;
mod buffers;
mod conformance;
mod frames;
mod path;
mod plan;
mod prim;
mod shapes;
mod tint;
