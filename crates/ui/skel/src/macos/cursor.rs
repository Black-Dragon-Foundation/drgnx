//! Cursor shapes as AppKit's cursors.

use super::resize;
use crate::api::*;
use crate::resize::{LEFT, RIGHT, TOP};
use objc2::rc::Retained;
use objc2_app_kit::{NSCursor, NSEvent, NSWindow};

/// The cursor of an `NHSHELL_CURSOR_*` shape. AppKit has none for `WAIT` and `HELP`: the arrow stands for them.
/// `HIDDEN` is no cursor (AppKit counts its hides), so it is unsupported.
fn cursor_of(shape: u32) -> ShellResult<Retained<NSCursor>> {
    Ok(match shape {
        NHSHELL_CURSOR_DEFAULT | NHSHELL_CURSOR_WAIT | NHSHELL_CURSOR_HELP => {
            NSCursor::arrowCursor()
        }
        NHSHELL_CURSOR_TEXT => NSCursor::IBeamCursor(),
        NHSHELL_CURSOR_POINTER => NSCursor::pointingHandCursor(),
        NHSHELL_CURSOR_CROSSHAIR => NSCursor::crosshairCursor(),
        NHSHELL_CURSOR_MOVE => NSCursor::openHandCursor(),
        NHSHELL_CURSOR_NOT_ALLOWED => NSCursor::operationNotAllowedCursor(),
        NHSHELL_CURSOR_RESIZE_NS => resize::cursor(TOP),
        NHSHELL_CURSOR_RESIZE_EW => resize::cursor(RIGHT),
        NHSHELL_CURSOR_RESIZE_NWSE => resize::cursor(TOP | LEFT),
        NHSHELL_CURSOR_RESIZE_NESW => resize::cursor(TOP | RIGHT),
        NHSHELL_CURSOR_HIDDEN => return Err(ShellError::Unsupported),
        _ => return Err(ShellError::Arg),
    })
}

/// Show SHAPE over the pointer in WINDOW. The band at the window's edges has its own cursors (`resize.rs`), and a drag
/// keeps the cursor it began with: a button that is down changes nothing. AppKit sets the arrow by itself when the
/// pointer enters a window, so a shape is set again also when it was the last one.
pub(super) fn show(window: &NSWindow, shape: u32) -> ShellResult {
    let cursor = cursor_of(shape)?;
    let held = NSEvent::pressedMouseButtons() != 0;
    if !held && resize::edges_at(window, NSEvent::mouseLocation()).is_none() {
        cursor.set();
    }
    Ok(())
}
