//! Client-side decoration geometry: where a window's content is inside its surface, which edges a pointer grabs to
//! resize it, and the cursor that shows it. The window's buttons are commands of the title-row document; nothing here
//! draws.
//!
//! The surface is the content plus a shadow margin on every side. A press in that margin, or in a thin band inside the
//! content's edge, grabs an edge; near a corner it grabs two. Lengths are logical and reach pixels through
//! `Lp::to_px`, so the bands are as wide to the eye at every scale.

use crate::resize::{BOTTOM, Edges, LEFT, RIGHT, TOP};
use kvardi::{Lp, Scale};

/// The shadow margin around the content.
pub const SHADOW: Lp = Lp(8.0);
/// How far inside the content's edge a press still grabs it.
pub const BAND_IN: Lp = Lp(4.0);
/// How far from a corner, along an edge, a press grabs both edges.
pub const CORNER: Lp = Lp(16.0);

/// A rectangle in surface pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// The decoration's measures at one scale, in device pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Csd {
    shadow: i32,
    band_in: i32,
    corner: i32,
}

impl Csd {
    pub fn new(scale: &Scale) -> Csd {
        Csd {
            shadow: SHADOW.to_px(scale).0,
            band_in: BAND_IN.to_px(scale).0,
            corner: CORNER.to_px(scale).0,
        }
    }

    /// The shadow margin on the left, top, right and bottom: what the surface has beyond the window's geometry.
    pub fn offsets(&self) -> (i32, i32, i32, i32) {
        (self.shadow, self.shadow, self.shadow, self.shadow)
    }

    /// The content inside a surface of SURFACE (w, h).
    pub fn layout(&self, surface: (i32, i32)) -> Rect {
        Rect {
            x: self.shadow,
            y: self.shadow,
            w: (surface.0 - 2 * self.shadow).max(0),
            h: (surface.1 - 2 * self.shadow).max(0),
        }
    }

    /// The edges a press at P grabs on a surface of SURFACE, or none.
    pub fn hit(&self, surface: (i32, i32), p: (f64, f64)) -> Option<Edges> {
        let (x, y) = p;
        if x < 0.0 || y < 0.0 || x >= f64::from(surface.0) || y >= f64::from(surface.1) {
            return None;
        }
        let c = self.layout(surface);
        let l = x - f64::from(c.x);
        let r = f64::from(c.x + c.w) - x;
        let t = y - f64::from(c.y);
        let b = f64::from(c.y + c.h) - y;
        let shadow = f64::from(self.shadow);
        let band = f64::from(self.band_in);
        let grabs = |d: f64| d >= -shadow && d < band;
        let mut e: Edges = 0;
        for (d, edge) in [(l, LEFT), (r, RIGHT), (t, TOP), (b, BOTTOM)] {
            if grabs(d) {
                e |= edge;
            }
        }
        let corner = f64::from(self.corner);
        if e & (LEFT | RIGHT) != 0 && e & (TOP | BOTTOM) == 0 {
            if t < corner {
                e |= TOP;
            } else if b < corner {
                e |= BOTTOM;
            }
        } else if e & (TOP | BOTTOM) != 0 && e & (LEFT | RIGHT) == 0 {
            if l < corner {
                e |= LEFT;
            } else if r < corner {
                e |= RIGHT;
            }
        }
        (e != 0).then_some(e)
    }
}

/// The cursor (an XDG cursor name) that shows EDGES.
pub fn cursor(edges: Option<Edges>) -> &'static str {
    match edges {
        Some(e) if e == LEFT | TOP => "nw-resize",
        Some(e) if e == RIGHT | TOP => "ne-resize",
        Some(e) if e == LEFT | BOTTOM => "sw-resize",
        Some(e) if e == RIGHT | BOTTOM => "se-resize",
        Some(LEFT) => "w-resize",
        Some(RIGHT) => "e-resize",
        Some(TOP) => "n-resize",
        Some(BOTTOM) => "s-resize",
        _ => "default",
    }
}
