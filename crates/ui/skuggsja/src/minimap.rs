//! The minimap's bars: marks over buffer lines (search hits, selections, diff, problems) become pixel bars over the
//! display rows (stub).

use std::ops::Range;

use crate::DisplayMap;

/// A layer of marks, in draw order: the last is on top.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MarkLayer {
    Search,
    Selection,
    Diff,
    Problems,
}

/// A mark: a layer over buffer lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    pub layer: MarkLayer,
    pub lines: Range<usize>,
}

/// One bar: `y` and `h` in pixels from the minimap's top.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bar {
    pub y: u32,
    pub h: u32,
    pub layer: MarkLayer,
}

/// The bars of one display version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bars {
    pub version: u64,
    pub bars: Vec<Bar>,
    /// The visible rows as `(y, h)` pixels.
    pub viewport: (u32, u32),
}

/// The bars of MARKS over MAP, VISIBLE being the display rows on screen (stub).
pub fn bars(map: &DisplayMap, _marks: &[Mark], _visible: Range<u64>, _height_px: u32) -> Bars {
    Bars {
        version: map.version(),
        bars: Vec::new(),
        viewport: (0, 0),
    }
}
