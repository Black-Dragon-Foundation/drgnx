//! The visible lines: the rows in the window (and a little over), each shaped through the one line cache.

use crate::lines::{DisplayLine, DisplayMap};
use glitnir::text::TextRun;
use kvardi::{Lp, Scale};
use skjal::Scroll;
use stafr::{Fonts, LineCache};
use std::ops::Range;
use std::sync::Arc;
use vefr::Buffer;

/// Where the colours of a range of chars come from: a parse, or nothing.
pub trait Highlights {
    /// The spans of the buffer chars CHARS as theme tokens, in the order they paint (a later one over an earlier).
    fn spans(&self, chars: Range<usize>) -> Vec<(Range<usize>, mot::Token)>;
}

/// No highlighting: every span list is empty (the first paint, a file that is plain text).
pub struct NoHighlights;

impl Highlights for NoHighlights {
    fn spans(&self, _chars: Range<usize>) -> Vec<(Range<usize>, mot::Token)> {
        Vec::new()
    }
}

/// The rows to draw.
pub struct Visible {
    /// The first row in `lines`.
    pub first: u64,
    pub lines: Vec<(DisplayLine, Arc<TextRun>)>,
    /// How many of the rows are over the window (above and below it) so that a small scroll shapes nothing.
    pub overscan: u32,
}

/// The window a layout is made for: where it scrolls to, how tall it is, at which scale.
pub struct Window<'a> {
    pub scroll: &'a Scroll,
    pub height: Lp,
    pub scale: &'a Scale,
}

/// The rows of M that the window WIN shows, shaped. A map older than BUF is `Conflict`.
pub fn layout_visible(
    _m: &DisplayMap,
    _buf: &Buffer,
    _win: &Window<'_>,
    _f: &Fonts,
    _cache: &mut LineCache,
    _hl: &dyn Highlights,
) -> villa::Result<Visible> {
    Ok(Visible {
        first: u64::MAX,
        lines: Vec::new(),
        overscan: 0,
    })
}
