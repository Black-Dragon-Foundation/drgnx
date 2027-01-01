//! skel, the editor's native shell layer: windows, events, input and the presenter, behind `ShellBackend`.
//!
//! A Rust library (an rlib; no C entry point).  The Wayland backend sits behind the default feature `wayland`.

pub mod api;
pub mod caps;
pub mod csd;
pub mod dnd_map;
pub mod event;
pub mod ime;
pub mod layer;
pub mod mac_child;
pub mod mac_input;
#[cfg(all(feature = "macos", target_os = "macos"))]
pub mod macos;
pub mod menu;
pub mod outputs;
pub mod pasteboard;
mod platform;
pub mod resize;
pub mod ring;
pub mod scope;
pub mod shapes;
pub mod shell;
#[cfg(feature = "svg")]
pub mod svg;
pub mod trace;
pub mod units;
pub mod vars;
pub mod wait;
#[cfg(feature = "wayland")]
pub mod wayland;
pub mod wheel;

pub use platform::{catch_objc, dialog, less_motion, with_pool};

#[cfg(feature = "wayland")]
use api::{ShellBackend, ShellResult};
#[cfg(feature = "wayland")]
use std::ffi::CStr;

/// Connect to `display` (`None`: the environment's).  The backends are added here as they are written.
#[cfg(feature = "wayland")]
pub fn open(b: &saman::Blocking, display: Option<&CStr>) -> ShellResult<Box<dyn ShellBackend>> {
    let shell = wayland::WaylandShell::open(b, display)?;
    Ok(Box::new(shell))
}

#[cfg(not(feature = "wayland"))]
pub use platform::open;

#[cfg(feature = "wayland")]
pub use wayland::reader::is_reader_thread;
/// Whether the calling thread is a backend's reader thread: never, without a backend.
#[cfg(not(feature = "wayland"))]
pub fn is_reader_thread() -> bool {
    false
}
