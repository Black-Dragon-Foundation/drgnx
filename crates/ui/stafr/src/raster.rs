//! Rasterising: a glyph key to a mask. Outlines go through FreeType's light auto-hinter (Fedora's `hintslight`: vertical
//! only) at one of 4 subpixel x offsets; a colour bitmap strike is scaled once to the run's size; a COLRv1 glyph is
//! painted by `colr`.
//!
//! The key's `glyph` holds the font's glyph id in its low 16 bits and the subpixel bin (0 to 3) above them; `size_px` is
//! the size in 1/64 device px.

use crate::colr;
use crate::fallback::{Face, Faces};
use freetype::RenderMode;
use freetype::bitmap::PixelMode;
use freetype::face::LoadFlag;
use glitnir::atlas::{GlyphId, Lcd, Mask, MaskData, scale_strike};

/// The glyph key's font glyph id and subpixel bin.
pub(crate) fn split(g: u32) -> (u32, u8) {
    (g & 0xFFFF, ((g >> 16) & 3) as u8)
}

/// The key's size in device px.
pub(crate) fn size_of(key: &GlyphId) -> f32 {
    key.size_px as f32 / 64.0
}

pub(crate) fn mask(faces: &Faces, key: &GlyphId) -> Option<Mask> {
    let face = faces.by_id(key.font)?;
    let (gid, bin) = split(key.glyph);
    let size = size_of(key);
    if face.has_colr
        && colr::has_color_glyph(&face.data, face.index, gid)
        && let Some(m) = colr::paint(&face.data, face.index, gid, size)
    {
        return Some(m);
    }
    if key.glyph & crate::lcd::LCD != 0 && face.strike.is_none() {
        return outline_lcd(face, gid, bin, size, key.glyph & crate::lcd::BGR != 0);
    }
    outline_or_strike(face, gid, bin, size)
}

/// How far a slanted letter leans, of 65,536: 12 degrees, as FreeType's own oblique (`FT_GlyphSlot_Oblique`).
const SLANT: i64 = 0x0366A;

/// The lean of FACE's letters.
fn lean(face: &Face) -> i64 {
    if face.slant { SLANT } else { 0 }
}

/// FreeType's default LCD filter (`FT_LCD_FILTER_DEFAULT`): five taps over the subpixels, of 256.
const LCD_FILTER: [u32; 5] = [8, 77, 86, 77, 8];

/// An outline's LCD mask: rendered grey at three times the width (one coverage per subpixel, hinted vertically only, as
/// the grey mask is), filtered with [`LCD_FILTER`] so no colour fringe is wider than a pixel, and packed three
/// subpixels to a texel in the panel's order (BGR swaps red and blue).
fn outline_lcd(face: &Face, gid: u32, bin: u8, size: f32, bgr: bool) -> Option<Mask> {
    let ft = &face.ft;
    let mut m = freetype::Matrix {
        xx: 3 * 0x10000,
        xy: 3 * lean(face),
        yx: 0,
        yy: 0x10000,
    };
    let mut d = freetype::Vector {
        x: i64::from(bin) * 16 * 3,
        y: 0,
    };
    ft.set_char_size((size * 64.0).round() as isize, 0, 72, 72)
        .ok()?;
    ft.set_transform(&mut m, &mut d);
    // the face's transform is the face's state: the grey path sets its own before each load too
    ft.load_glyph(gid, LoadFlag::TARGET_LIGHT).ok()?;
    let slot = ft.glyph();
    slot.render_glyph(RenderMode::Normal).ok()?;
    let bm = slot.bitmap();
    let (w3, h, pitch) = (
        bm.width() as usize,
        bm.rows() as usize,
        bm.pitch().unsigned_abs() as usize,
    );
    let buf = bm.buffer();
    // the filtered row has two subpixels more on each side; subpixel i of it sits at x3 = left3 - 2 + i
    let left3 = slot.bitmap_left() - 2;
    let base = left3.div_euclid(3);
    let off = left3.rem_euclid(3) as usize;
    let n = w3 + 4;
    let w = (off + n).div_ceil(3);
    let mut data = Vec::with_capacity(w * h);
    let mut filtered = vec![0u32; n];
    for r in 0..h {
        let row = &buf[r * pitch..r * pitch + w3];
        let src = |i: isize| -> u32 {
            usize::try_from(i)
                .ok()
                .and_then(|i| row.get(i))
                .map_or(0, |&v| u32::from(v))
        };
        for (i, f) in filtered.iter_mut().enumerate() {
            let at = i as isize - 2;
            *f = LCD_FILTER
                .iter()
                .enumerate()
                .map(|(k, wk)| wk * src(at + k as isize - 2))
                .sum::<u32>()
                / 256;
        }
        for p in 0..w {
            let sub = |c: usize| {
                (3 * p + c)
                    .checked_sub(off)
                    .and_then(|i| filtered.get(i))
                    .map_or(0, |&v| v.min(255))
            };
            let (r_, g_, b_) = (sub(0), sub(1), sub(2));
            let (r_, b_) = if bgr { (b_, r_) } else { (r_, b_) };
            data.push(Lcd(r_ << 16 | g_ << 8 | b_));
        }
    }
    Some(Mask {
        w: w as u32,
        h: h as u32,
        bearing_x: base,
        bearing_y: slot.bitmap_top(),
        data: MaskData::Lcd(data),
    })
}

fn outline_or_strike(face: &Face, gid: u32, bin: u8, size: f32) -> Option<Mask> {
    let ft = &face.ft;
    let flags = if face.strike.is_some() {
        ft.select_size(0).ok()?;
        LoadFlag::COLOR
    } else {
        let mut m = freetype::Matrix {
            xx: 0x10000,
            xy: lean(face),
            yx: 0,
            yy: 0x10000,
        };
        let mut d = freetype::Vector {
            x: i64::from(bin) * 16,
            y: 0,
        };
        ft.set_char_size((size * 64.0).round() as isize, 0, 72, 72)
            .ok()?;
        ft.set_transform(&mut m, &mut d);
        LoadFlag::TARGET_LIGHT | LoadFlag::COLOR
    };
    ft.load_glyph(gid, flags).ok()?;
    let slot = ft.glyph();
    slot.render_glyph(RenderMode::Normal).ok()?;
    let bm = slot.bitmap();
    let (w, h, pitch) = (
        bm.width() as usize,
        bm.rows() as usize,
        bm.pitch().unsigned_abs() as usize,
    );
    let buf = bm.buffer();
    let data = if matches!(bm.pixel_mode().ok()?, PixelMode::Bgra) {
        let mut v = Vec::with_capacity(w * h);
        for r in 0..h {
            for c in 0..w {
                let p = &buf[r * pitch + c * 4..r * pitch + c * 4 + 4];
                v.push(
                    u32::from(p[3]) << 24
                        | u32::from(p[2]) << 16
                        | u32::from(p[1]) << 8
                        | u32::from(p[0]),
                );
            }
        }
        MaskData::Bgra(v)
    } else {
        let mut v = Vec::with_capacity(w * h);
        for r in 0..h {
            v.extend_from_slice(&buf[r * pitch..r * pitch + w]);
        }
        MaskData::A8(v)
    };
    let m = Mask {
        w: w as u32,
        h: h as u32,
        bearing_x: slot.bitmap_left(),
        bearing_y: slot.bitmap_top(),
        data,
    };
    Some(match face.strike {
        Some(ppem) => scale_strike(&m, ppem.round() as u32, size.round() as u32),
        None => m,
    })
}
