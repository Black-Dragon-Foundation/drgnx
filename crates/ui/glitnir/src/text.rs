//! Text runs (design §6.2): shaped glyphs placed on a pen line, drawn from the atlases.
//!
//! The host shapes (HarfBuzz through the host editor's font driver on Linux, Core Text on macOS) and rounds each advance to whole
//! device px, so a run's width equals `string-pixel-width`. A run never draws outside its clip: when its glyphs pass
//! the clip's right edge it keeps those that end before the ellipsis's start, then draws the ellipsis.

use crate::atlas::{AtlasKind, GlyphId};
use crate::geom::Rect;
use crate::masks::Masks;
use std::borrow::Cow;

/// One shaped glyph: its key, its pen x from the run's origin (device px), its advance, its atlas, and the byte of the
/// run's text where its cluster starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlacedGlyph {
    pub key: GlyphId,
    pub x: i32,
    pub adv: i32,
    pub kind: AtlasKind,
    pub cluster: u32,
}

/// The ellipsis a run ends with when it does not fit: its glyph and advance (shaped in the run's font).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ellipsis {
    pub key: GlyphId,
    pub adv: i32,
    pub kind: AtlasKind,
}

/// A text run: glyphs on a baseline at (`x`, `baseline`), device px of the target, in `color` (premultiplied ARGB),
/// inside `clip`.
#[derive(Clone, Debug, PartialEq)]
pub struct TextRun {
    pub x: i32,
    pub baseline: i32,
    pub glyphs: Vec<PlacedGlyph>,
    pub color: u32,
    pub clip: Rect,
    pub ellipsis: Option<Ellipsis>,
    /// Where its masks are, when the layout looked them up; else the paint does.
    pub masks: Masks,
}

impl TextRun {
    /// The atlas and the key of each glyph, and then the ellipsis's: the order of [`Masks`].
    pub fn keys(&self) -> impl Iterator<Item = (AtlasKind, GlyphId)> {
        let end = self.ellipsis.map(|e| (e.kind, e.key));
        self.glyphs.iter().map(|g| (g.kind, g.key)).chain(end)
    }

    /// The run's width: the last glyph's end.
    pub fn width(&self) -> i32 {
        self.glyphs.last().map_or(0, |g| g.x + g.adv)
    }

    /// The glyphs drawn: the run's own list when it fits its clip (or has no ellipsis); else those that end before the
    /// ellipsis, then the ellipsis at the pen after the last one kept.
    pub fn visible(&self) -> Cow<'_, [PlacedGlyph]> {
        let right = self.clip.x + self.clip.w;
        if self.x + self.width() <= right {
            return Cow::Borrowed(&self.glyphs);
        }
        let Some(e) = self.ellipsis else {
            return Cow::Borrowed(&self.glyphs);
        };
        let room = right - e.adv;
        let mut out: Vec<PlacedGlyph> = self
            .glyphs
            .iter()
            .copied()
            .take_while(|g| self.x + g.x + g.adv <= room)
            .collect();
        let pen = out.last().map_or(0, |g| g.x + g.adv);
        out.push(PlacedGlyph {
            key: e.key,
            x: pen,
            adv: e.adv,
            kind: e.kind,
            cluster: 0,
        });
        Cow::Owned(out)
    }
}
