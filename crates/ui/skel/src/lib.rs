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
#[cfg(all(feature = "wayland", target_os = "linux"))]
pub mod wayland;
pub mod wheel;

use api::{ShellBackend, ShellResult};
use std::ffi::CStr;

/// Connect to `display` (`None`: the environment's).  The backends are added here as they are written.
#[cfg(all(feature = "wayland", target_os = "linux"))]
pub fn open(b: &saman::Blocking, display: Option<&CStr>) -> ShellResult<Box<dyn ShellBackend>> {
    let shell = wayland::WaylandShell::open(b, display)?;
    Ok(Box::new(shell))
}

/// macOS: the AppKit backend, on the main thread; there is no display name.
#[cfg(all(feature = "macos", target_os = "macos"))]
pub fn open(_display: Option<&CStr>) -> ShellResult<Box<dyn ShellBackend>> {
    Ok(Box::new(macos::MacShell::open()?))
}

/// Without a backend (the Android check builds without `wayland`), nothing can connect.
#[cfg(not(any(
    all(feature = "wayland", target_os = "linux"),
    all(feature = "macos", target_os = "macos")
)))]
pub fn open(_display: Option<&CStr>) -> ShellResult<Box<dyn ShellBackend>> {
    Err(api::ShellError::Unsupported)
}

#[cfg(all(feature = "wayland", target_os = "linux"))]
pub use wayland::reader::is_reader_thread;
/// Whether the calling thread is a backend's reader thread: never, without a backend.
#[cfg(not(all(feature = "wayland", target_os = "linux")))]
pub fn is_reader_thread() -> bool {
    false
}

/// Run `f` inside an autorelease pool on macOS, so the objects AppKit autoreleases during a glue call go at its end.
/// On every thread: Emacs's main thread runs no `NSApplication` run loop of its own, so it has no outer pool either.
#[cfg(all(feature = "macos", target_os = "macos"))]
pub fn with_pool<R>(f: impl FnOnce() -> R) -> R {
    objc2::rc::autoreleasepool(|_| f())
}
/// Run `f` (an autorelease pool on macOS).
#[cfg(not(all(feature = "macos", target_os = "macos")))]
pub fn with_pool<R>(f: impl FnOnce() -> R) -> R {
    f()
}

/// Run `f`, turning an Objective-C exception raised in it into a panic, which the glue's guard catches and poisons
/// the display for: an exception that reached `catch_unwind` itself would abort.
#[cfg(all(feature = "macos", target_os = "macos"))]
pub fn catch_objc<R>(f: impl FnOnce() -> R) -> R {
    match objc2::exception::catch(std::panic::AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(e) => {
            let what = e.map_or_else(|| "nil".to_string(), |e| format!("{e:?}"));
            panic!("an Objective-C exception: {what}")
        }
    }
}
/// Run `f` (an Objective-C exception becomes a panic on macOS).
#[cfg(not(all(feature = "macos", target_os = "macos")))]
pub fn catch_objc<R>(f: impl FnOnce() -> R) -> R {
    f()
}
