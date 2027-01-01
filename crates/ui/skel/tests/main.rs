//! The crate's integration tests, one program (`cargo nextest run -p skel --test it`; a file's tests are
//! `<file>::<test>`). Each `tests/<name>.rs` is a module below, so the crate links once, not once per file. nextest runs
//! each test in a process of its own, so a test that counts the process's descriptors or threads, or sets its
//! environment, still has the process to itself (docs/develop/testing.md, "One test program per crate").
//!
//! The modules that drive the Wayland backend (`skel::wayland`, rustix, a compositor double) need the feature `wayland`:
//! the `clippy-lean` stage builds the crate with its features off, where they are not built. `csd`, `ime` and `wheel`
//! are pure.

#[cfg(feature = "wayland")]
mod common;

#[cfg(feature = "wayland")]
mod activation;
#[cfg(feature = "wayland")]
mod child;
mod csd;
#[cfg(feature = "wayland")]
mod cursor;
#[cfg(target_os = "linux")]
#[path = "platform/dialog.rs"]
mod dialog;
#[cfg(feature = "wayland")]
mod dnd;
#[cfg(feature = "wayland")]
mod extras;
mod ime;
#[cfg(feature = "wayland")]
mod keyboard;
#[cfg(feature = "wayland")]
mod layer;
#[cfg(target_os = "linux")]
#[path = "platform/less_motion.rs"]
mod less_motion;
#[cfg(feature = "wayland")]
mod pacer;
#[cfg(feature = "wayland")]
mod pointer;
#[cfg(feature = "wayland")]
mod popup;
#[cfg(feature = "wayland")]
mod present;
#[cfg(feature = "wayland")]
mod reader;
#[cfg(feature = "wayland")]
mod reconnect;
#[cfg(feature = "wayland")]
mod scale;
#[cfg(feature = "wayland")]
mod selection;
#[cfg(feature = "wayland")]
mod teardown;
#[cfg(feature = "wayland")]
mod text_input;
#[cfg(feature = "wayland")]
mod toplevel;
#[cfg(feature = "wayland")]
mod touch;
mod wheel;
