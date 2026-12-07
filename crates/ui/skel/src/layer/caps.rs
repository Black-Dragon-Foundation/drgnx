//! Corner caps: four layers of `radius` x `radius` device px over a card's corners, above its bands. Each shows the
//! gap colour outside the corner's arc and nothing inside it, so the content scrolls under a rounded corner and no
//! band is rastered for it.

use crate::shell::Window;
use glitnir::geom::Rect;
use glitnir::layer::LayerId;

/// The caps of CARD (device px in PARENT) with corners of RADIUS device px, in THEME's gap colour; top-left,
/// top-right, bottom-left, bottom-right. The window shows them at its next commit.
pub fn caps(
    w: &mut dyn Window,
    parent: LayerId,
    card: Rect,
    radius: i32,
    theme: &mot::Theme,
) -> villa::Result<[LayerId; 4]> {
    let _stub = (w, card, radius, theme);
    Ok([parent; 4])
}

/// One cap's pixels: RADIUS x RADIUS premultiplied ARGB, the corner's centre at (`cx`, `cy`) of the square (0 or
/// RADIUS), GAP outside the arc and clear inside it, with the arc anti-aliased.
pub fn cap_pixels(radius: i32, cx: i32, cy: i32, gap: u32) -> Vec<u32> {
    let _stub = (cx, cy, gap);
    vec![0; (radius.max(0) * radius.max(0)) as usize]
}
