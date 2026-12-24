//! The minimap's bars: marks over buffer lines (search hits, selections, diff, problems) become pixel bars over the
//! display rows (docs/develop/text-stack.md, "Minimap bars").
//!
//! A mark covers the display rows of its lines, so a fold moves the marks below it up and a wrapped line is as tall as
//! its rows. Each row range maps to pixels in proportion to the whole display (`row * height / rows`); a bar is at least
//! one pixel high, and the bars of one layer that touch in pixels are one bar. So the count of bars for each layer is
//! bounded by the height, never by the count of marks. The result holds the map's `version`: a bar set is derived from
//! one display version and the caller derives it again when the version changes.

use std::collections::BTreeMap;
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
    /// The `version` of the display map the bars come from.
    pub version: u64,
    /// In draw order: by layer, then top to bottom.
    pub bars: Vec<Bar>,
    /// The visible rows as `(y, h)` pixels.
    pub viewport: (u32, u32),
}

/// The bars of MARKS over MAP in a minimap HEIGHT_PX pixels high. VISIBLE is the range of display rows on screen.
pub fn bars(map: &DisplayMap, marks: &[Mark], visible: Range<u64>, height_px: u32) -> Bars {
    let total = map.display_lines().max(1);
    let px = |row: u64| -> u32 {
        let y = u128::from(row.min(total)) * u128::from(height_px) / u128::from(total);
        u32::try_from(y).unwrap_or(height_px)
    };
    let version = map.version();
    if height_px == 0 {
        return Bars {
            version,
            bars: Vec::new(),
            viewport: (0, 0),
        };
    }
    // the pixel stretches of each layer
    let mut per: BTreeMap<MarkLayer, Vec<(u32, u32)>> = BTreeMap::new();
    for m in marks {
        let first = m.lines.start;
        let last = m.lines.end.max(first + 1) - 1;
        let r0 = map.row_of_line(first);
        let r1 = map
            .row_of_line(last + 1)
            .max(map.row_of_line(last) + 1)
            .min(total);
        let y0 = px(r0).min(height_px - 1);
        let y1 = px(r1).max(y0 + 1).min(height_px);
        per.entry(m.layer).or_default().push((y0, y1));
    }
    let mut out = Vec::new();
    for (layer, mut spans) in per {
        spans.sort_unstable();
        let mut cur: Option<(u32, u32)> = None;
        for (y0, y1) in spans {
            cur = match cur {
                Some((c0, c1)) if y0 <= c1 => Some((c0, c1.max(y1))),
                Some((c0, c1)) => {
                    out.push(Bar {
                        y: c0,
                        h: c1 - c0,
                        layer,
                    });
                    Some((y0, y1))
                }
                None => Some((y0, y1)),
            };
        }
        if let Some((c0, c1)) = cur {
            out.push(Bar {
                y: c0,
                h: c1 - c0,
                layer,
            });
        }
    }
    let v0 = px(visible.start);
    let v1 = px(visible.end).max(v0 + 1);
    Bars {
        version,
        bars: out,
        viewport: (v0, v1 - v0),
    }
}
