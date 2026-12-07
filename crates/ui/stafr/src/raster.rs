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
use glitnir::atlas::{GlyphId, Mask, MaskData, scale_strike};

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
    outline_or_strike(face, gid, bin, size)
}

fn outline_or_strike(face: &Face, gid: u32, bin: u8, size: f32) -> Option<Mask> {
    let ft = &face.ft;
    let flags = if face.strike.is_some() {
        ft.select_size(0).ok()?;
        LoadFlag::COLOR
    } else {
        let mut m = freetype::Matrix {
            xx: 0x10000,
            xy: 0,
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
