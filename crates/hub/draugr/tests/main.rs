//! The crate's integration tests, one program (`cargo nextest run -p draugr --test it`; a file's tests are
//! `<file>::<test>`). Each `tests/<name>.rs` is a module below, so the crate links once, not once per file. nextest runs
//! each test in a process of its own, so the reaper's subreaper flag and a test's descriptor counts stay that test's
//! (docs/develop/testing.md, "One test program per crate").

mod conformance;
mod direct;
mod exit;
mod exit_blocking;
mod fds;
mod fork_stall;
mod git;
mod places;
mod platform;
mod reap;
#[cfg(target_os = "linux")] // a seccomp filter is Linux's own
mod seccomp;
mod starts_at_once;
mod ui;
