//! A picture in memory of its own: for a picture that no compositor reads (`scene` files, tests), and for macOS, whose
//! shell copies it into an IOSurface. The live windows on Wayland have none: they are painted straight into the
//! compositor's memory ([`crate::pool`], [`crate::paint`]).
//!
//! It is composed only where it is damaged. Ported from the classic glue's backings (`backing.rs`), without its host's layer
//! tags.

use crate::committed::Committed;
use crate::geom::{Rect, disjoint};
use crate::paint::GpuDraw;
use crate::prim::{Target, Work};
use kvardi::Px;

/// One picture: premultiplied ARGB, `w` x `h` device pixels, rows packed.
#[derive(Debug, Clone, Default)]
pub struct Backing {
    w: i32,
    h: i32,
    px: Vec<u32>,
    damage: Vec<Rect>,
}

impl Backing {
    /// A backing of `w` x `h` device pixels, all of it damaged.
    pub fn new(w: i32, h: i32) -> Backing {
        let (w, h) = (w.max(1), h.max(1));
        Backing {
            w,
            h,
            px: vec![0; w as usize * h as usize],
            damage: vec![Rect::new(Px(0), Px(0), Px(w), Px(h))],
        }
    }

    pub fn size(&self) -> (i32, i32) {
        (self.w, self.h)
    }

    fn all(&self) -> Rect {
        Rect::new(Px(0), Px(0), Px(self.w), Px(self.h))
    }

    /// R changed (clipped to the backing).
    pub fn damage(&mut self, r: Rect) {
        let r = r.intersect(&self.all());
        if !r.is_empty() && !self.damage.iter().any(|d| d.intersect(&r) == r) {
            self.damage.push(r);
        }
    }

    /// The damage since the last compose.
    pub fn pending(&self) -> &[Rect] {
        &self.damage
    }

    /// Compose SCENE's layers over BG into the damage, which is then gone; the area composed.
    pub fn compose(&mut self, scene: Option<&Committed>, bg: u32) -> u64 {
        self.compose_layers(scene.as_slice(), bg, None).composed_px
    }

    /// Compose SCENES (bottom first) over BG into the damage, which is then gone; what it cost ([`crate::paint::rects`]).
    /// A part in which a glyph was missing stays damaged: the next picture paints it again. A pixel that several damages
    /// hold is painted once: a translucent colour would show twice.
    pub fn compose_layers(
        &mut self,
        scenes: &[&Committed],
        bg: u32,
        gpu: Option<&mut GpuDraw<'_>>,
    ) -> Work {
        let parts = disjoint(std::mem::take(&mut self.damage));
        let mut t = Target {
            px: &mut self.px,
            w: self.w,
            h: self.h,
            stride: self.w as usize,
            origin: (0, 0),
        };
        let (work, again) = crate::paint::rects(&parts, scenes, bg, &mut t, gpu);
        for r in again {
            self.damage(r);
        }
        work
    }

    /// The picture's pixels, premultiplied ARGB in memory order (little-endian `u32`s).
    pub fn snapshot(&self) -> &[u8] {
        // SAFETY: a `u32` slice is a valid `u8` slice four times as long, with no stricter alignment.
        unsafe { std::slice::from_raw_parts(self.px.as_ptr().cast::<u8>(), self.px.len() * 4) }
    }

    /// The pixels as `u32`s.
    pub fn pixels(&self) -> &[u32] {
        &self.px
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prim::Prim;
    use std::sync::Arc;

    const BG: u32 = 0xff20_2020;
    const WHITE: u32 = 0xffff_ffff;

    /// A scene of one translucent quad over the whole of a 64 x 48 window.
    fn glass() -> Arc<Committed> {
        let all = Rect::new(Px(0), Px(0), Px(64), Px(48));
        Committed::one(
            all,
            vec![Prim::Quad {
                id: 1,
                rect: all,
                radius: 0.0,
                fill: 0x8040_2010,
            }],
        )
    }

    #[test]
    fn a_pixel_that_two_damages_hold_is_painted_once() {
        let mut full = Backing::new(64, 48);
        full.compose(Some(&glass()), BG);
        let mut b = Backing::new(64, 48);
        b.compose(Some(&glass()), BG);
        b.damage(Rect::new(Px(0), Px(0), Px(20), Px(20)));
        b.damage(Rect::new(Px(10), Px(10), Px(20), Px(20)));
        let area = b.compose(Some(&glass()), BG);
        assert!(
            b.snapshot() == full.snapshot(),
            "a translucent quad was laid twice"
        );
        assert_eq!(area, 2 * 20 * 20 - 10 * 10);
    }

    /// The mask of a glyph was not in the atlas when the raster came to its text, and it is there for the next picture.
    #[test]
    fn a_missing_glyph_is_painted_with_the_next_picture() {
        use crate::atlas::{AtlasKind, GlyphId, Mask, MaskData, with_shared};
        use crate::text::{PlacedGlyph, TextRun};
        let key = |glyph| GlyphId {
            font: 9,
            glyph,
            size_px: 10,
            scale120: 120,
        };
        let placed = |glyph, x| PlacedGlyph {
            key: key(glyph),
            x,
            adv: 8,
            kind: AtlasKind::A8,
            cluster: 0,
        };
        let all = Rect::new(Px(0), Px(0), Px(64), Px(48));
        // glyph 1 has a mask, glyph 2 is a blank
        let run = TextRun {
            x: 4,
            baseline: 30,
            glyphs: vec![placed(1, 0), placed(2, 8)],
            color: WHITE,
            clip: all,
            ellipsis: None,
            masks: Default::default(),
        };
        let text = Committed::one(all, vec![Prim::Text { id: 1, run }]);
        let block = Mask {
            w: 6,
            h: 6,
            bearing_x: 0,
            bearing_y: 6,
            data: MaskData::A8(vec![255; 36]),
        };
        with_shared(|a| assert!(a.a8.get_or_insert(key(2), || None).is_none()));
        // the raster is here before the mask of glyph 1
        let mut b = Backing::new(64, 48);
        b.compose(Some(&text), BG);
        with_shared(|a| assert!(a.a8.get_or_insert(key(1), || Some(block)).is_some()));
        b.compose(Some(&text), BG);
        let mut full = Backing::new(64, 48);
        full.compose(Some(&text), BG);
        assert!(
            b.snapshot() == full.snapshot(),
            "the gap of the glyph stayed"
        );
        // a glyph that has no mask at all is no gap: its text is not painted for ever
        assert!(b.pending().is_empty());
        assert_eq!(b.compose(Some(&text), BG), 0);
    }
}
