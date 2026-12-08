//! Paths (Task 14): closed outlines of lines and curves, filled by the share of each pixel inside them (non-zero
//! winding), as an SVG renderer draws them.

use crate::geom::Rect;

/// A closed path in device px: one or more contours, each a list of points joined by lines (curves are flattened when
/// they are added).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Path {
    pub contours: Vec<Vec<(f32, f32)>>,
}

impl Path {
    /// The polygon through PTS, closed.
    pub fn polygon(pts: &[(f32, f32)]) -> Path {
        Path {
            contours: vec![pts.to_vec()],
        }
    }
}

/// The rectangle PATH's pixels lie in (device px).
pub fn bounds(_path: &Path) -> Rect {
    Rect::default()
}

/// PATH's coverage (0 to 255) of each pixel of AREA, row by row (`area.w * area.h` bytes).
pub fn fill_coverage(_path: &Path, area: Rect) -> Vec<u8> {
    vec![0; (area.w.max(0) * area.h.max(0)) as usize]
}
