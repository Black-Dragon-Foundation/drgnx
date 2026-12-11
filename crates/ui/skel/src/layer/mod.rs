//! Layers on the OS compositor (docs/develop/render-plan.md, "Layers"): what the editor builds from [`Window`]'s layers.
//!
//! - [`tiles::Tiles`]: a pane's content as a column of opaque bands, each a layer. A scroll moves and crops them; it
//!   rasters nothing until a band comes into reach.
//! - [`caps::caps`]: four small layers over a card's corners, so that text scrolls under rounded corners.
//! - [`shadow::FloatShadow`]: a floating layer's shadow as a nine-slice, rastered once and stretched.
//! - [`pace::Pace`]: one window's frames, counted on its own output's clock.
//!
//! [`Window`]: crate::shell::Window

pub mod caps;
pub mod pace;
pub mod shadow;
pub mod tiles;

use crate::api::NhShellBuffer;

/// The most OS layers a window has; past it the layer that moves least is drawn into its parent (spec §14.1).
pub const MAX_OS_LAYERS: usize = 24;

/// BUF's pixels as premultiplied ARGB words: `(words, stride in words)`.
///
/// # Safety
/// BUF must be a buffer [`crate::shell::Window::buffer`] handed out that the compositor does not hold, and no other
/// slice of it may live while this one does.
pub unsafe fn words<'a>(buf: NhShellBuffer) -> (&'a mut [u32], usize) {
    let stride = buf.stride as usize / 4;
    let len = stride * buf.h.max(0) as usize;
    if buf.pixels.is_null() || len == 0 {
        return (&mut [], stride);
    }
    // SAFETY: the caller's contract; the mapping holds `stride * h` words.
    (
        unsafe { std::slice::from_raw_parts_mut(buf.pixels.cast::<u32>(), len) },
        stride,
    )
}
