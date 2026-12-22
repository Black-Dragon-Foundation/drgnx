//! The crate's integration tests, one program (`cargo nextest run -p sleipnir --test it`; a file's tests are
//! `<file>::<test>`). Each `tests/<name>.rs` is a module below, so the runner links once, not once per file; a file that
//! needs a feature is behind its `cfg` here (the old `required-features`). The programs that a fake runner or a stage
//! runs by name are `[[test]]`s of their own (Cargo.toml says why; docs/develop/testing.md, "One test program per
//! crate"). nextest runs each test in a process of its own, so a test that sets `HOME` or holds a lock no other
//! thread may fork still has the process to itself.

#[cfg(feature = "std-owners")]
mod support;

#[cfg(feature = "linux")]
mod bundle_host;
mod capture_home;
mod dep_info;
mod jobserver_cargo;
#[cfg(feature = "std-owners")]
mod key_bin;
#[cfg(feature = "std-owners")]
mod one_writer;
#[cfg(feature = "linux")]
mod rk;
mod slot_locks;
mod sync_git;
mod trace_tables;
#[cfg(feature = "linux")]
mod view;
