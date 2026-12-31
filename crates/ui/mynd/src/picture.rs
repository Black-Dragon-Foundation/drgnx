//! A decoded picture as a block. It is drawn only where it is in view, as tiles in the colour atlas's picture pages, and
//! each frame says which pictures it drew and how wide: the host decodes those and drops the pixels of the rest. When no
//! window draws a picture, the atlas gives their memory back.

use std::sync::Arc;

use glitnir::atlas::{AtlasKind, Atlases, GlyphId, Mask, MaskData, PICTURE_FONT, PICTURE_TILE};
use glitnir::geom::{Px, Rect};
use glitnir::masks::Masks;
use glitnir::text::{PlacedGlyph, TextRun};

/// The height of the box of a picture whose size is not known yet (logical px).
pub(crate) const UNKNOWN: f32 = 20.0;

/// The pixels of a picture as they are drawn: premultiplied ARGB, one pixel of the screen for each.
#[derive(Debug)]
pub struct Pixels {
    /// A number that no other pixels of the process have: what the atlas knows the tiles by.
    pub serial: u32,
    pub width: u32,
    pub height: u32,
    pub argb: Vec<u32>,
}

/// What a picture block shows now.
#[derive(Clone, Debug, Default)]
pub struct Shown {
    /// The host's name for the picture.
    pub key: u64,
    /// The width and height of the file's picture, which is its size in logical px at most; (0, 0): not known.
    pub natural: (u32, u32),
    pub pixels: Option<Arc<Pixels>>,
}

impl PartialEq for Shown {
    fn eq(&self, other: &Shown) -> bool {
        let serial = |s: &Shown| s.pixels.as_ref().map(|p| p.serial);
        (self.key, self.natural, serial(self)) == (other.key, other.natural, serial(other))
    }
}

impl Shown {
    /// The box of the picture (logical px) in a place of the width ROOM: never wider than the room or the file's picture.
    pub(crate) fn sized(&self, room: Option<f32>) -> (f32, f32) {
        let (w, h) = (self.natural.0 as f32, self.natural.1 as f32);
        if w == 0.0 || h == 0.0 {
            return (room.unwrap_or(0.0), UNKNOWN);
        }
        let wide = room.map_or(w, |room| w.min(room));
        (wide, h * wide / w)
    }
}

/// A picture that a frame drew: the host's name for it, and the width it was drawn at (device px).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Drawn {
    pub key: u64,
    pub width: u32,
}

/// The runs that draw what of PIXELS shows: one for each row of tiles that meets CLIP, the picture's top left at (R.x,
/// R.y).
pub(crate) fn runs(atlases: &mut Atlases, pixels: &Pixels, r: Rect, clip: Rect) -> Vec<TextRun> {
    let clip = r.intersect(&clip);
    let (tile, w, h) = (PICTURE_TILE, pixels.width, pixels.height);
    if clip.is_empty() || w == 0 || h == 0 || pixels.argb.len() != (w * h) as usize {
        return Vec::new();
    }
    let cols = w.div_ceil(tile);
    let mut out = Vec::new();
    for row in 0..h.div_ceil(tile) {
        let top = r.y + (row * tile) as i32;
        let tall = tile.min(h - row * tile);
        let line = Rect::new(Px(r.x), Px(top), Px(w as i32), Px(tall as i32));
        if line.intersect(&clip).is_empty() {
            continue;
        }
        let mut masks = Masks::new(atlases);
        let mut glyphs = Vec::new();
        for col in 0..cols {
            let wide = tile.min(w - col * tile);
            let key = GlyphId {
                font: PICTURE_FONT,
                glyph: pixels.serial,
                size_px: row * cols + col,
                scale120: w,
            };
            atlases.bgra.get_or_insert(key, || {
                let mut data = Vec::with_capacity((wide * tall) as usize);
                for y in row * tile..row * tile + tall {
                    let from = (y * w + col * tile) as usize;
                    data.extend_from_slice(&pixels.argb[from..from + wide as usize]);
                }
                Some(Mask {
                    w: wide,
                    h: tall,
                    bearing_x: 0,
                    bearing_y: 0,
                    data: MaskData::Bgra(data),
                })
            });
            masks.push(atlases.bgra.place(&key));
            glyphs.push(PlacedGlyph {
                key,
                x: (col * tile) as i32,
                adv: wide as i32,
                kind: AtlasKind::Bgra,
                cluster: 0,
            });
        }
        out.push(TextRun {
            x: r.x,
            baseline: top,
            glyphs,
            // a Bgra mask brings its own colours
            color: u32::MAX,
            clip,
            ellipsis: None,
            masks,
        });
    }
    out
}
