//! The crate's integration tests, one program (`cargo nextest run -p stig --test it`; a file's tests are
//! `<file>::<test>`). Each `tests/<name>.rs` is a module below, so the crate links once, not once per file. nextest runs
//! each test in a process of its own, so a test that sets the process's environment has it to itself
//! (docs/develop/testing.md, "One test program per crate").

mod conformance;
mod env;
mod places;
mod profile;
mod program;
mod secret;
mod var;
