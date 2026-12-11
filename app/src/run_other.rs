//! The window loop where there is no Wayland shell (macOS): the scenes and the self-check run as on Linux; the window
//! loop itself waits for the AppKit shell, which `skel::macos` has but this loop does not use yet.

use crate::args::Args;
use std::process::ExitCode;

/// Run the scene or the self-check; with neither, say that the window loop has no shell here.
pub fn run(b: &saman::Blocking, args: Args) -> villa::Result<ExitCode> {
    if let Some(scene) = &args.scene {
        return crate::scene::run(b, scene);
    }
    if args.self_check {
        return Ok(crate::self_check::run(b));
    }
    Err(villa::Error::internal(
        "The editor's window loop has no shell on this system yet.",
    ))
}
