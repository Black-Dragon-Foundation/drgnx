//! The crate's integration tests, one program (`cargo nextest run -p skjal --test it`; a file's tests are
//! `<file>::<test>`). Each `tests/<name>.rs` is a module below, so the crate links once, not once per file
//! (docs/develop/testing.md, "One test program per crate").

mod deleted;
mod disk;
mod document;
mod excerpt;
mod kept;
mod older;
mod past;
mod restart;
mod scope;
mod seqs;
mod state;
mod undo;
