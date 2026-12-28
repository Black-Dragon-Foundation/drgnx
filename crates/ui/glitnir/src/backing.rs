//! Backings: each window's last composed picture, the damage since, and the scroll that moves it. A frame's layer is
//! composed into its window's backing only where it is damaged; a scroll shifts the picture's pixels and leaves only
//! the band it exposed to compose (the shift-and-band path, which stays the fallback where the compositor cannot move
//! a layer itself). Ported from the classic glue's backings (`backing.rs`), without its host's layer tags.

use crate::committed::Committed;
use crate::geom::{Rect, disjoint};
use crate::layer::Move;
use crate::prim::{Prim, Target, Work};
use kvardi::Px;
use std::collections::BTreeMap;
use std::sync::Arc;

/// What draws a damaged part of a list on the GPU: its prims into the target of that part; false when it did not.
pub type GpuDraw<'a> = dyn FnMut(&[Prim], &mut Target) -> bool + 'a;

/// One window's picture: premultiplied ARGB, `w` x `h` device pixels, rows packed.
#[derive(Debug, Clone, Default)]
pub struct Backing {
    w: i32,
    h: i32,
    px: Vec<u32>,
    damage: Vec<Rect>,
    /// The last copy that [`Backing::picture`] gave out.
    out: Arc<Vec<u32>>,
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
            out: Arc::default(),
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

    /// The content of BAND moved by DY rows (negative: up): its pixels move now, and the rows the move exposed are
    /// damaged. Damage that waits goes with the content of the band. A move of the band's height or more damages all of
    /// it. The answer is how many pixels moved.
    pub fn scroll(&mut self, dy: Px, band: Rect) -> u64 {
        let band = band.intersect(&self.all());
        if band.is_empty() || dy.0 == 0 {
            return 0;
        }
        let m = Move { band, dy };
        let (kept, dy) = (m.kept(), dy.0);
        let (x0, x1) = (band.x as usize, (band.x + band.w) as usize);
        let stride = self.w as usize;
        for i in 0..kept.h {
            // a row is read before the move writes over it: from the side that the content goes to
            let y = if dy < 0 {
                kept.y + i
            } else {
                kept.y + kept.h - 1 - i
            };
            let from = (y - dy) as usize * stride;
            let to = y as usize * stride;
            self.px.copy_within(from + x0..from + x1, to + x0);
        }
        let mut waits = std::mem::take(&mut self.damage);
        m.carry(&mut waits);
        for d in waits {
            self.damage(d);
        }
        kept.area()
    }

    /// The damage since the last compose.
    pub fn pending(&self) -> &[Rect] {
        &self.damage
    }

    /// Compose SCENE's layers over BG into the damage, which is then gone; the area composed.
    pub fn compose(&mut self, scene: Option<&Committed>, bg: u32) -> u64 {
        self.compose_layers(scene.as_slice(), bg, None).composed_px
    }

    /// Compose SCENES (bottom first) over BG into the damage, which is then gone; what it cost. A part in which a glyph
    /// was missing stays damaged: the next picture paints it again, and a scroll before that takes the damage along.
    /// GPU, when given, draws each damaged part of a list first (its prims, and a target of that part, the composed
    /// pixels under it in place); where it answers false the CPU draws the part. The GPU's parts count in the pixels
    /// composed only. A pixel that several damages hold is painted once: a translucent colour would show twice.
    pub fn compose_layers(
        &mut self,
        scenes: &[&Committed],
        bg: u32,
        mut gpu: Option<&mut GpuDraw<'_>>,
    ) -> Work {
        let clips = disjoint(std::mem::take(&mut self.damage));
        let area = clips.iter().map(Rect::area).sum();
        let mut work = Work {
            composed_px: area,
            laid_px: area,
            ..Work::default()
        };
        let stride = self.w as usize;
        for c in &clips {
            for y in c.y..c.y + c.h {
                let row = y as usize * stride;
                self.px[row + c.x as usize..row + (c.x + c.w) as usize].fill(bg);
            }
        }
        let mut again: Vec<Rect> = Vec::new();
        let lists = scenes
            .iter()
            .flat_map(|s| s.layers.iter())
            .filter(|p| !p.prims.is_empty());
        for p in lists {
            for c in &clips {
                let part = c.intersect(&p.rect);
                if part.is_empty() {
                    continue;
                }
                if let Some(g) = gpu.as_mut() {
                    let start = part.y as usize * stride + part.x as usize;
                    let mut t = Target {
                        px: &mut self.px[start..],
                        w: part.w,
                        h: part.h,
                        stride,
                        origin: (part.x, part.y),
                    };
                    if g(&p.prims, &mut t) {
                        continue;
                    }
                }
                let mut t = Target {
                    px: &mut self.px,
                    w: self.w,
                    h: self.h,
                    stride,
                    origin: (0, 0),
                };
                let cost =
                    crate::atlas::with_shared(|a| crate::prim::compose(&p.prims, a, part, &mut t));
                if cost.missing > 0 {
                    again.push(part);
                }
                work += cost;
            }
        }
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

    /// A copy of the picture for another thread. It goes into the memory of the last copy when nobody holds that one any
    /// more: a window's picture is larger than what the allocator keeps (33 MB at 4K), so a new one each time would come
    /// from the system page by page, which costs more than to paint it.
    pub fn picture(&mut self) -> Arc<Vec<u32>> {
        match Arc::get_mut(&mut self.out) {
            Some(out) if out.len() == self.px.len() => out.copy_from_slice(&self.px),
            _ => self.out = Arc::new(self.px.clone()),
        }
        Arc::clone(&self.out)
    }
}

/// Every window's backing, by window.
#[derive(Debug, Default)]
pub struct Backings {
    windows: BTreeMap<u64, Backing>,
}

impl Backings {
    /// WINDOW's backing at `w` x `h`: a new one (all damaged) when it had none or another size.
    pub fn ensure(&mut self, window: u64, w: i32, h: i32) -> &mut Backing {
        let b = self
            .windows
            .entry(window)
            .or_insert_with(|| Backing::new(w, h));
        if b.size() != (w.max(1), h.max(1)) {
            *b = Backing::new(w, h);
        }
        b
    }

    pub fn get(&self, window: u64) -> Option<&Backing> {
        self.windows.get(&window)
    }

    /// WINDOW is gone.
    pub fn forget(&mut self, window: u64) {
        self.windows.remove(&window);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prim::Prim;
    use std::sync::Arc;

    const BG: u32 = 0xff20_2020;
    const WHITE: u32 = 0xffff_ffff;

    /// A picture at scale S whose one list is clipped to BAND, holding stripes of quads shifted down by `dy` device
    /// pixels (rounded corners included, so the edges are blended).
    fn scene(s: i32, band: Rect, dy: i32) -> Arc<Committed> {
        let prims: Vec<Prim> = (0..12)
            .map(|i| Prim::Quad {
                id: i,
                rect: Rect::new(
                    Px(band.x + (i as i32 % 3) * 5 * s),
                    Px(band.y + i as i32 * 3 * s + dy),
                    Px(9 * s),
                    Px(4 * s),
                ),
                radius: 1.5 * s as f32,
                fill: 0xff00_0000 | (i as u32 * 0x0015_0b07),
            })
            .collect();
        Committed::one(band, prims)
    }

    fn band(s: i32) -> Rect {
        Rect::new(Px(4 * s), Px(6 * s), Px(50 * s), Px(36 * s))
    }

    #[test]
    fn a_scroll_composes_only_the_band() {
        let s = 1;
        let mut b = Backing::new(64, 48);
        b.compose(Some(&scene(s, band(s), 0)), BG);
        b.scroll(Px(-5), band(s));
        let area = b.compose(Some(&scene(s, band(s), -5)), BG);
        assert_eq!(area, Rect::new(Px(0), Px(0), Px(50), Px(5)).area());
    }

    #[test]
    fn the_composed_pixels_equal_a_full_redraw() {
        for s in [1, 2] {
            for dy in [-7 * s, -1, 3 * s, 11 * s] {
                let mut b = Backing::new(64 * s, 48 * s);
                b.compose(Some(&scene(s, band(s), 0)), BG);
                b.scroll(Px(dy), band(s));
                let after = scene(s, band(s), dy);
                b.compose(Some(&after), BG);
                let mut full = Backing::new(64 * s, 48 * s);
                full.compose(Some(&after), BG);
                assert!(
                    b.snapshot() == full.snapshot(),
                    "scale {s}, scroll {dy}: the shifted picture differs from a full redraw"
                );
            }
        }
    }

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
        let text = |baseline| {
            let run = TextRun {
                x: 4,
                baseline,
                glyphs: vec![placed(1, 0), placed(2, 8)],
                color: WHITE,
                clip: all,
                ellipsis: None,
            };
            Committed::one(all, vec![Prim::Text { id: 1, run }])
        };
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
        b.compose(Some(&text(30)), BG);
        with_shared(|a| assert!(a.a8.get_or_insert(key(1), || Some(block)).is_some()));
        b.scroll(Px(-5), all);
        let next = text(25);
        b.compose(Some(&next), BG);
        let mut full = Backing::new(64, 48);
        full.compose(Some(&next), BG);
        assert!(
            b.snapshot() == full.snapshot(),
            "the gap of the glyph went with the text and stayed"
        );
        // a glyph that has no mask at all is no gap: its text is not painted for ever
        assert!(b.pending().is_empty());
        assert_eq!(b.compose(Some(&next), BG), 0);
    }

    /// Damage that was not painted before the scroll and that is only partly in the band: the part in the band goes with
    /// the content, the other part stays.
    #[test]
    fn damage_over_the_edge_of_the_band_is_painted_in_both_places() {
        let band = Rect::new(Px(0), Px(10), Px(64), Px(30));
        let mut b = Backing::new(64, 48);
        b.compose(Some(&glass()), BG);
        // these rows are not right yet: they wait for the next compose
        b.px[4 * 64..16 * 64].fill(0xffff_0000);
        b.damage(Rect::new(Px(0), Px(4), Px(64), Px(12)));
        b.scroll(Px(8), band);
        b.compose(Some(&glass()), BG);
        let mut full = Backing::new(64, 48);
        full.compose(Some(&glass()), BG);
        assert!(
            b.snapshot() == full.snapshot(),
            "rows that were damaged before the scroll stayed as they were"
        );
    }
}
