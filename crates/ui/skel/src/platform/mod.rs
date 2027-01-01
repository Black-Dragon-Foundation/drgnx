//! What the shell asks of the system: the desktop's portal (a file dialog, less motion) and the calls that only macOS
//! needs around AppKit.

pub mod dialog;
pub mod less_motion;

#[cfg(not(any(feature = "wayland", all(feature = "macos", target_os = "macos"))))]
use crate::api::{ShellBackend, ShellError, ShellResult};
#[cfg(all(not(feature = "wayland"), feature = "macos", target_os = "macos"))]
use crate::api::{ShellBackend, ShellResult};
#[cfg(not(feature = "wayland"))]
use std::ffi::CStr;

/// macOS: the AppKit backend, on the main thread; there is no display name.
#[cfg(all(not(feature = "wayland"), feature = "macos", target_os = "macos"))]
pub fn open(_display: Option<&CStr>) -> ShellResult<Box<dyn ShellBackend>> {
    Ok(Box::new(crate::macos::MacShell::open()?))
}

/// Without a backend (the Android check builds without `wayland`), nothing can connect.
#[cfg(not(any(feature = "wayland", all(feature = "macos", target_os = "macos"))))]
pub fn open(_display: Option<&CStr>) -> ShellResult<Box<dyn ShellBackend>> {
    Err(ShellError::Unsupported)
}

/// Run `f` inside an autorelease pool on macOS, so the objects AppKit autoreleases during a glue call go at its end.
/// On every thread: the host's main thread runs no `NSApplication` run loop of its own, so it has no outer pool either.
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
