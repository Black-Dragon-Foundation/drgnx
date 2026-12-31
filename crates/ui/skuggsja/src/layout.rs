//! The visible lines: the rows in the window (and a little over), each shaped through the one line cache.
//!
//! Shaping goes only through `stafr::LineCache`; this module never calls `stafr::shape`. A row that is not in the window
//! (plus the overscan) is never measured for shaping, so a file of any size costs the rows on screen.

use crate::lines::{DisplayLine, DisplayMap};
use crate::tabs;
use glitnir::text::TextRun;
use kvardi::{Lp, Scale};
use skjal::Scroll;
use stafr::{Fonts, LineCache, Role};
use std::ops::Range;
use std::sync::Arc;
use vefr::Buffer;

/// How many rows are made above and below the window, so that a small scroll shapes nothing new.
const OVERSCAN: u32 = 8;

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

/// The rows of M that the window WIN shows, shaped. A map older than BUF is `Conflict`: nothing is shaped.
pub fn layout_visible(
    b: &saman::Blocking,
    m: &DisplayMap,
    buf: &Buffer,
    win: &Window<'_>,
    f: &Fonts,
    cache: &mut LineCache,
    hl: &dyn Highlights,
) -> villa::Result<Visible> {
    if m.version() != buf.local_version() {
        return Err(villa::Error::conflict(
            "The display map is older than its text: sync it before the layout.",
        ));
    }
    let line_h = i64::from(f.metrics(b, Role::Code, win.scale).line_height.0.max(1));
    let height = i64::from(win.height.to_px(win.scale).0.max(1));
    let visible = u64::try_from((height + line_h - 1) / line_h).unwrap_or(1);
    let top = m.top_row(win.scroll);
    let first = top.saturating_sub(u64::from(OVERSCAN));
    let end = (top + visible + u64::from(OVERSCAN)).min(m.display_lines());
    let mut lines = Vec::with_capacity(end.saturating_sub(first) as usize);
    for row in first..end {
        let line = m.window_line(buf, row, win.scroll.left_col, m.cols() as usize);
        let line = coloured(m, buf, line, hl);
        let run = cache.get(b, f, Role::Code, &line.text, None, win.scale);
        lines.push((line, run));
    }
    Ok(Visible {
        first,
        lines,
        overscan: OVERSCAN,
    })
}

/// LINE with the highlight spans of its chars.
pub fn coloured(
    m: &DisplayMap,
    buf: &Buffer,
    line: DisplayLine,
    hl: &dyn Highlights,
) -> DisplayLine {
    let spans = text_spans(m, buf, &line, hl);
    DisplayLine { spans, ..line }
}

/// The highlight spans of LINE, moved from buffer chars to chars of its drawn text (tabs became blanks, the inlay is in).
fn text_spans(
    m: &DisplayMap,
    buf: &Buffer,
    line: &DisplayLine,
    hl: &dyn Highlights,
) -> Vec<(Range<usize>, mot::Token)> {
    let tab_width = m.tab_width();
    let spans = hl.spans(line.chars.clone());
    if spans.is_empty() {
        return spans;
    }
    let raw = buf.slice(line.chars.clone());
    let mut at: Vec<usize> = if raw.contains('\t') {
        tabs::offsets(&raw, tab_width)
    } else {
        (0..=raw.chars().count()).collect()
    };
    at.iter_mut().for_each(|a| *a += line.pad as usize);
    let inlay = m
        .inlay()
        .filter(|(a, _)| line.chars.contains(a) && line.fold.is_none());
    let to_text = |c: usize| -> usize {
        let rel = c.clamp(line.chars.start, line.chars.end) - line.chars.start;
        let base = at
            .get(rel)
            .copied()
            .unwrap_or_else(|| at.last().copied().unwrap_or(0));
        match inlay {
            Some((a, n)) if c >= a => base + n,
            _ => base,
        }
    };
    spans
        .into_iter()
        .filter_map(|(r, t)| {
            let (s, e) = (to_text(r.start), to_text(r.end));
            (s < e).then_some((s..e, t))
        })
        .collect()
}
