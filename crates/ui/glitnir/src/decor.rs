//! Decorations: label placement and the sprite cache (the kit's name tags, such as other writers' cursors).
//!
//! An anchor says where a label goes: the glyph it names (layer-local device px), the clip the label is limited to,
//! and the key of the sprite (a name tag, rendered once) to put over it. [`place`] places the labels: above the anchor
//! glyph, below it on the window's first text row, shifted right past an earlier label on the same row, and one row
//! further from the text (up for a label above, down for one below) when the shift would take it out of the layer.
//!
//! Sprites are premultiplied ARGB at the layer's device scale, so a draw never resamples them. The cache keeps the
//! [`SPRITE_CAP`] most recently used.

use crate::geom::Rect;
use kvardi::Px;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// How many sprites the cache keeps.
pub const SPRITE_CAP: usize = 64;

/// The most rows or columns of stacking tried for one label.
const MAX_TRIES: usize = 16;

/// One anchor, in window-layer coordinates (device px).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Anchor {
    /// The anchor glyph's rectangle.
    pub glyph: Rect,
    /// The label is clipped to this (and to the layer).
    pub clip: Rect,
    /// The sprite's key.
    pub sprite: u64,
    /// The window's first text row's top; a glyph on that row (`glyph.y <= row_top`) gets its label below.
    pub row_top: i32,
}

/// A placed label in root device px.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Label {
    /// The window layer it belongs to.
    pub layer: u64,
    /// Where the sprite's first pixel goes.
    pub rect: Rect,
    /// The sprite is drawn only inside this (root px).
    pub clip: Rect,
    pub sprite: u64,
    /// The sprite's generation when placed; a replaced sprite no longer matches.
    pub generation: u64,
}

impl Label {
    /// The pixels the label touches.
    pub fn visible(&self) -> Rect {
        self.rect.intersect(&self.clip)
    }
}

/// A cached sprite. The pixels are shared by the copies a snapshot holds.
#[derive(Debug)]
pub struct Sprite {
    pub w: i32,
    pub h: i32,
    /// Premultiplied ARGB, `w` pixels a row.
    pub px: Arc<[u32]>,
    generation: u64,
    used: AtomicU64,
}

impl Sprite {
    pub fn generation(&self) -> u64 {
        self.generation
    }
}

impl Clone for Sprite {
    fn clone(&self) -> Sprite {
        Sprite {
            px: Arc::clone(&self.px),
            used: AtomicU64::new(self.used.load(Relaxed)),
            ..*self
        }
    }
}

/// Placed labels, in paint order within each window layer.
pub type Labels = Vec<Label>;

/// The sprite cache, least recently used out first. Uses are counted through `&self`, so a lookup never copies the
/// cache.
#[derive(Debug, Default)]
pub struct Sprites {
    map: BTreeMap<u64, Sprite>,
    clock: AtomicU64,
}

impl Clone for Sprites {
    fn clone(&self) -> Sprites {
        Sprites {
            map: self.map.clone(),
            clock: AtomicU64::new(self.clock.load(Relaxed)),
        }
    }
}

impl Sprites {
    pub const fn new() -> Sprites {
        Sprites {
            map: BTreeMap::new(),
            clock: AtomicU64::new(0),
        }
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Store KEY's pixels (W×H, `w` pixels a row), replacing an earlier sprite of that key, and evict the least
    /// recently used beyond [`SPRITE_CAP`].
    pub fn put(&mut self, key: u64, px: Vec<u32>, w: i32, h: i32) {
        let generation = *self.clock.get_mut() + 1;
        *self.clock.get_mut() = generation;
        self.map.insert(
            key,
            Sprite {
                w,
                h,
                px: px.into(),
                generation,
                used: AtomicU64::new(generation),
            },
        );
        while self.map.len() > SPRITE_CAP {
            let oldest = self
                .map
                .iter()
                .filter(|(k, _)| **k != key)
                .min_by_key(|(_, s)| s.used.load(Relaxed))
                .map(|(k, _)| *k);
            match oldest {
                Some(k) => self.map.remove(&k),
                None => break,
            };
        }
    }

    /// Whether KEY is cached; counts as a use.
    pub fn has(&self, key: u64) -> bool {
        self.get(key).is_some()
    }

    /// KEY's sprite; counts as a use.
    pub fn get(&self, key: u64) -> Option<&Sprite> {
        let c = self.clock.fetch_add(1, Relaxed) + 1;
        let s = self.map.get(&key)?;
        s.used.store(c, Relaxed);
        Some(s)
    }

    /// KEY's sprite, without counting a use (a draw reads a snapshot's sprites).
    pub fn lookup(&self, key: u64) -> Option<&Sprite> {
        self.map.get(&key)
    }

    /// KEY's size and generation, without counting a use.
    pub fn peek(&self, key: u64) -> Option<(i32, i32, u64)> {
        self.map.get(&key).map(|s| (s.w, s.h, s.generation))
    }
}

/// Place the labels of window layer LAYER, whose rectangle is LAYER_RECT (root px), from its ANCHORS; appended to
/// OUT. The result depends only on the set of anchors and the sprites (anchors are taken in reading order).
/// An anchor whose sprite is not cached gets no label.
pub fn place(
    layer: u64,
    layer_rect: Rect,
    anchors: &[Anchor],
    sprites: &Sprites,
    out: &mut Vec<Label>,
) {
    place_by(layer, layer_rect, anchors, &|k| sprites.peek(k), out);
}

/// [`place`] with each label's size (width, height, generation) from SIZE instead of a sprite cache: a label drawn as
/// primitives (a name tag's chip and text) has no sprite. A key SIZE gives nothing for gets no label.
pub fn place_by(
    layer: u64,
    layer_rect: Rect,
    anchors: &[Anchor],
    size: &dyn Fn(u64) -> Option<(i32, i32, u64)>,
    out: &mut Vec<Label>,
) {
    let extent = Rect::new(Px(0), Px(0), Px(layer_rect.w), Px(layer_rect.h));
    let mut order: Vec<&Anchor> = anchors.iter().collect();
    order.sort_by_key(|a| (a.glyph.y, a.glyph.x, a.sprite));
    let mut placed: Vec<Rect> = Vec::new();
    for a in order {
        let Some((sw, sh, generation)) = size(a.sprite) else {
            continue;
        };
        let below = a.glyph.y <= a.row_top;
        let (mut y, step) = if below {
            (a.glyph.y + a.glyph.h, sh)
        } else {
            (a.glyph.y - sh, -sh)
        };
        let mut x = a.glyph.x;
        for _ in 0..MAX_TRIES {
            x = a.glyph.x;
            // past every earlier label on this row that the label would overlap
            while let Some(r) = placed.iter().find(|r| {
                r.y == y && !r.is_empty() && x < r.x + r.w && r.x < x + sw && r.x + r.w > x
            }) {
                x = r.x + r.w;
            }
            if x > a.glyph.x && x + sw > extent.w {
                y += step;
                continue;
            }
            break;
        }
        let rect = Rect::new(Px(x), Px(y), Px(sw), Px(sh));
        placed.push(rect);
        let clip = a.clip.intersect(&extent);
        out.push(Label {
            layer,
            rect: rect.translate(Px(layer_rect.x), Px(layer_rect.y)),
            clip: clip.translate(Px(layer_rect.x), Px(layer_rect.y)),
            sprite: a.sprite,
            generation,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::XorShift;

    const WIN: u64 = 2;
    const CW: i32 = 8;
    const CH: i32 = 16;
    const COLS: i32 = 10;
    const ROWS: i32 = 8;

    fn anchor(glyph: Rect, sprite: u64) -> Anchor {
        Anchor {
            glyph,
            clip: Rect::new(Px(0), Px(0), Px(COLS * CW), Px(ROWS * CH)),
            sprite,
            row_top: 0,
        }
    }

    fn sprite_px(g: &mut XorShift, n: usize) -> Vec<u32> {
        (0..n)
            .map(|_| {
                let a = g.below(256);
                let c = |g: &mut XorShift| g.below(a + 1);
                a << 24 | c(g) << 16 | c(g) << 8 | c(g)
            })
            .collect()
    }

    fn sprites_of(sizes: &[(u64, i32, i32)]) -> Arc<Sprites> {
        let mut s = Sprites::new();
        let mut g = XorShift::new(5);
        for &(k, w, h) in sizes {
            s.put(k, sprite_px(&mut g, (w * h) as usize), w, h);
        }
        Arc::new(s)
    }

    fn labels(layer_rect: Rect, anchors: &[Anchor], sprites: &Sprites) -> Vec<Label> {
        let mut out = Vec::new();
        place(WIN, layer_rect, anchors, sprites, &mut out);
        out
    }

    #[test]
    fn label_goes_below_on_first_row() {
        let s = sprites_of(&[(1, 40, 12)]);
        let layer = Rect::new(Px(100), Px(50), Px(200), Px(160));
        let first = Anchor {
            glyph: Rect::new(Px(20), Px(0), Px(8), Px(16)),
            row_top: 0,
            ..anchor(Rect::default(), 1)
        };
        let later = Anchor {
            glyph: Rect::new(Px(20), Px(64), Px(8), Px(16)),
            row_top: 0,
            ..first
        };
        let l = labels(layer, &[first, later], &s);
        assert_eq!(
            l[0].rect,
            Rect::new(Px(120), Px(50 + 16), Px(40), Px(12)),
            "below the first row"
        );
        assert_eq!(
            l[1].rect,
            Rect::new(Px(120), Px(50 + 64 - 12), Px(40), Px(12)),
            "above the others"
        );
    }

    #[test]
    fn overlapping_labels_shift_right_then_stack_up() {
        let s = sprites_of(&[(1, 40, 12)]);
        let layer = Rect::new(Px(0), Px(0), Px(100), Px(160));
        let at = |x| Anchor {
            glyph: Rect::new(Px(x), Px(64), Px(8), Px(16)),
            row_top: 0,
            ..anchor(Rect::default(), 1)
        };
        // reading order, whatever the order given
        let l = labels(layer, &[at(30), at(10), at(20)], &s);
        assert_eq!(l[0].rect, Rect::new(Px(10), Px(52), Px(40), Px(12)));
        assert_eq!(
            l[1].rect,
            Rect::new(Px(50), Px(52), Px(40), Px(12)),
            "right past the first"
        );
        // 90 + 40 leaves the 100-wide layer: one row up, back at its own x
        assert_eq!(l[2].rect, Rect::new(Px(30), Px(40), Px(40), Px(12)));
        // a label on the first row stacks down instead
        let top = |x| Anchor {
            glyph: Rect::new(Px(x), Px(0), Px(8), Px(16)),
            row_top: 0,
            ..anchor(Rect::default(), 1)
        };
        let l = labels(layer, &[top(10), top(20), top(30)], &s);
        assert_eq!(l[2].rect, Rect::new(Px(30), Px(28), Px(40), Px(12)));
    }

    #[test]
    fn sprite_cache_is_bounded() {
        let mut s = Sprites::new();
        for k in 0..100u64 {
            s.put(k, vec![0; 4], 2, 2);
            // key 0 stays in use
            assert!(k == 0 || s.has(0));
            assert!(s.len() <= SPRITE_CAP);
        }
        assert_eq!(s.len(), SPRITE_CAP);
        assert!(s.has(0), "the used sprite stayed");
        assert!(s.has(99) && !s.has(1), "the least recently used went");
        // replacing a key bumps its generation
        let g = s.peek(99).unwrap().2;
        s.put(99, vec![0; 4], 2, 2);
        assert!(s.peek(99).unwrap().2 > g);
    }
}
