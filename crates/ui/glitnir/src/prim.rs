//! Chrome primitives (design §6.3; Task 15's approved case): the only things chrome is made of.
//!
//! Quads with a radius, a two-stop gradient quad (the tab strip's fade), rings, shadows, sprites (icon masks from the
//! A8 atlas, tinted), text runs, filled paths (a canvas's shapes, [`crate::path`]) and clips (a clip narrows what the
//! prims up to its end may draw: a stack, not a buffer). Every primitive carries a stable id per chrome element part, so a commit diffs by
//! id and a GPU presenter resubmits. There is no primitive that carries pixels: the one host raster is the glyph masks
//! in the atlases; icon masks are Glitnir's own raster ([`crate::icon`]). Colours are premultiplied ARGB, Cairo's order.
//!
//! [`compose`] draws a list in order, source-over, into a premultiplied ARGB buffer (the CPU presenter); each primitive
//! is clipped to the strip or band it belongs to, so nothing draws outside it. Naglfar draws the same list.

use crate::atlas::{AtlasKind, Atlases, GlyphId};
use crate::geom::Rect;
use crate::path::Path;
use crate::text::TextRun;
use kvardi::Px;
use std::sync::Arc;

/// A gradient's direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    /// Left to right.
    H,
    /// Top to bottom.
    V,
}

/// One chrome primitive. Rects are device px of the target; radii and widths device px.
#[derive(Clone, Debug, PartialEq)]
pub enum Prim {
    Quad {
        id: u64,
        rect: Rect,
        radius: f32,
        fill: u32,
    },
    /// Two stops at positions 0..1 along `axis`, interpolated premultiplied.
    GradQuad {
        id: u64,
        rect: Rect,
        radius: f32,
        axis: Axis,
        stops: [(f32, u32); 2],
    },
    /// A ring `width` px wide just inside `rect`'s rounded edge.
    Ring {
        id: u64,
        rect: Rect,
        radius: f32,
        width: u32,
        argb: u32,
    },
    /// A soft shadow of the rounded `rect`, grown by `spread`, blurred by `blur` (CSS: σ = blur / 2), offset.
    Shadow {
        id: u64,
        rect: Rect,
        radius: f32,
        blur: f32,
        offset: (f32, f32),
        spread: f32,
        argb: u32,
    },
    /// An icon mask (A8 atlas, `key.font` = [`crate::atlas::ICON_FONT`]) with its top-left at `at`, tinted.
    Sprite {
        id: u64,
        at: (i32, i32),
        key: GlyphId,
        tint: u32,
    },
    Text {
        id: u64,
        run: TextRun,
    },
    /// A filled path (a canvas's shape): each pixel covered by its share inside the outline.
    Path {
        id: u64,
        path: Arc<Path>,
        fill: u32,
    },
    /// The prims after it, up to its [`Prim::Unclip`], draw only inside `rect` (and inside every clip still open).
    Clip {
        id: u64,
        rect: Rect,
    },
    /// The end of the last open [`Prim::Clip`].
    Unclip {
        id: u64,
    },
}

/// The kinds a scene may hold: nothing else exists (§6.3 rule 1).
pub const KINDS: [&str; 9] = [
    "quad",
    "grad-quad",
    "ring",
    "shadow",
    "sprite",
    "text",
    "path",
    "clip",
    "unclip",
];

impl Prim {
    pub fn id(&self) -> u64 {
        match self {
            Prim::Quad { id, .. }
            | Prim::GradQuad { id, .. }
            | Prim::Ring { id, .. }
            | Prim::Shadow { id, .. }
            | Prim::Sprite { id, .. }
            | Prim::Text { id, .. }
            | Prim::Path { id, .. }
            | Prim::Clip { id, .. }
            | Prim::Unclip { id } => *id,
        }
    }

    /// Where the primitive may draw (device px): its rect, a shadow's reach, a sprite's square, a run's clip.
    pub fn bounds(&self) -> Rect {
        match self {
            Prim::Quad { rect, .. } | Prim::GradQuad { rect, .. } | Prim::Ring { rect, .. } => {
                *rect
            }
            Prim::Shadow {
                rect,
                blur,
                offset,
                spread,
                ..
            } => {
                let reach = (3.0 * (blur / 2.0).max(0.5)).ceil() as i32 + spread.ceil() as i32;
                let r = rect.translate(Px(offset.0.round() as i32), Px(offset.1.round() as i32));
                Rect::new(
                    Px(r.x - reach),
                    Px(r.y - reach),
                    Px(r.w + 2 * reach),
                    Px(r.h + 2 * reach),
                )
            }
            Prim::Sprite { at, key, .. } => Rect::new(
                Px(at.0),
                Px(at.1),
                Px(key.size_px as i32),
                Px(key.size_px as i32),
            ),
            Prim::Text { run, .. } => run.clip,
            Prim::Path { path, .. } => crate::path::bounds(path),
            // a clip draws nothing of its own
            Prim::Clip { .. } | Prim::Unclip { .. } => Rect::default(),
        }
    }

    /// The primitive moved by (DX, DY) device px (a floating layer's items in its own coordinates).
    pub fn translated(&self, dx: i32, dy: i32) -> Prim {
        let mv = |r: &Rect| r.translate(Px(dx), Px(dy));
        let mut p = self.clone();
        match &mut p {
            Prim::Quad { rect, .. }
            | Prim::GradQuad { rect, .. }
            | Prim::Ring { rect, .. }
            | Prim::Shadow { rect, .. }
            | Prim::Clip { rect, .. } => *rect = mv(rect),
            Prim::Sprite { at, .. } => *at = (at.0 + dx, at.1 + dy),
            Prim::Text { run, .. } => {
                run.x += dx;
                run.baseline += dy;
                run.clip = mv(&run.clip);
            }
            Prim::Path { path, .. } => *path = Arc::new(path.translated(dx as f32, dy as f32)),
            Prim::Unclip { .. } => {}
        }
        p
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Prim::Quad { .. } => KINDS[0],
            Prim::GradQuad { .. } => KINDS[1],
            Prim::Ring { .. } => KINDS[2],
            Prim::Shadow { .. } => KINDS[3],
            Prim::Sprite { .. } => KINDS[4],
            Prim::Text { .. } => KINDS[5],
            Prim::Path { .. } => KINDS[6],
            Prim::Clip { .. } => KINDS[7],
            Prim::Unclip { .. } => KINDS[8],
        }
    }
}

/// A target: premultiplied ARGB rows of `stride` words, its top-left at `origin` in the prims' coordinates.
pub struct Target<'a> {
    pub px: &'a mut [u32],
    pub w: i32,
    pub h: i32,
    pub stride: usize,
    pub origin: (i32, i32),
}

/// What a compose cost: counts, never times, so that a test can hold them on any machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Work {
    /// Pixels of the damage that were composed.
    pub composed_px: u64,
    /// Colours worked out for a shape (a coverage, a shadow's strength, a gradient's stop); a pixel that a row fill
    /// covers is none.
    pub shape_px: u64,
    /// Primitives that were drawn, each once per damaged rectangle.
    pub items: u64,
    /// Masks asked of the atlases: glyphs and icons.
    pub glyphs: u64,
    /// Bytes of the picture copied on its way to the screen.
    pub copied_bytes: u64,
}

impl std::ops::AddAssign for Work {
    fn add_assign(&mut self, o: Work) {
        self.composed_px += o.composed_px;
        self.shape_px += o.shape_px;
        self.items += o.items;
        self.glyphs += o.glyphs;
        self.copied_bytes += o.copied_bytes;
    }
}

/// Source-over of premultiplied SRC scaled by COV (0..=255) onto DST.
#[inline]
pub fn over(dst: u32, src: u32, cov: u32) -> u32 {
    if cov == 0 {
        return dst;
    }
    let s = |c: u32| ((src >> c) & 0xff) * cov / 255;
    let (sa, sr, sg, sb) = (s(24), s(16), s(8), s(0));
    let inv = 255 - sa;
    let d = |c: u32, sv: u32| (sv + ((dst >> c) & 0xff) * inv / 255).min(255);
    (d(24, sa) << 24) | (d(16, sr) << 16) | (d(8, sg) << 8) | d(0, sb)
}

/// Source-over of premultiplied SRC onto DST with a coverage per channel (an LCD texel, `0x00RRGGBB`): each colour
/// channel is covered by its own subpixel, the alpha by their mean.
#[inline]
pub fn over_lcd(dst: u32, src: u32, cov: u32) -> u32 {
    if cov == 0 {
        return dst;
    }
    let sa = (src >> 24) & 0xff;
    let ch = |c: u32| {
        let k = (cov >> c) & 0xff;
        let s = ((src >> c) & 0xff) * k / 255;
        let inv = 255 - sa * k / 255;
        (s + ((dst >> c) & 0xff) * inv / 255).min(255)
    };
    let k = (((cov >> 16) & 0xff) + ((cov >> 8) & 0xff) + (cov & 0xff)) / 3;
    let a = sa * k / 255;
    let alpha = (a + ((dst >> 24) & 0xff) * (255 - a) / 255).min(255);
    (alpha << 24) | (ch(16) << 16) | (ch(8) << 8) | ch(0)
}

/// Multiply premultiplied ARGB by an alpha (0..=255): a coverage-tinted colour.
#[inline]
fn tint(argb: u32, a: u32) -> u32 {
    let c = |s: u32| (((argb >> s) & 0xff) * a / 255) << s;
    c(24) | c(16) | c(8) | c(0)
}

/// The signed distance (negative inside) from (PX, PY) to the rounded rectangle R with radius RAD, grown by GROW.
fn rrect_dist(r: Rect, rad: f32, grow: f32, px: f32, py: f32) -> f32 {
    let (cx, cy) = (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0);
    let (hw, hh) = (r.w as f32 / 2.0 + grow, r.h as f32 / 2.0 + grow);
    let rad = (rad + grow).clamp(0.0, hw.min(hh).max(0.0));
    let qx = (px - cx).abs() - (hw - rad);
    let qy = (py - cy).abs() - (hh - rad);
    (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - rad
}

/// Coverage (0..=1) of the pixel centred at (PX, PY) by that shape, with one pixel of antialiasing.
fn rrect_cov(r: Rect, rad: f32, grow: f32, px: f32, py: f32) -> f32 {
    (0.5 - rrect_dist(r, rad, grow, px, py)).clamp(0.0, 1.0)
}

/// Compose PRIMS into T in order, every primitive clipped to CLIP (the strip's or band's rect) and to the clips open
/// around it (a [`Prim::Clip`] narrows the clip until its [`Prim::Unclip`]). The answer is what it cost.
pub fn compose(prims: &[Prim], atlases: &mut Atlases, clip: Rect, t: &mut Target) -> Work {
    let mut work = Work::default();
    let view = Rect::new(Px(t.origin.0), Px(t.origin.1), Px(t.w), Px(t.h));
    let base = clip.intersect(&view);
    if base.is_empty() {
        return work;
    }
    let mut stack: Vec<Rect> = Vec::new();
    let mut clip = base;
    for p in prims {
        match p {
            Prim::Clip { rect, .. } => {
                stack.push(clip);
                clip = clip.intersect(rect);
                continue;
            }
            Prim::Unclip { .. } => {
                clip = stack.pop().unwrap_or(base);
                continue;
            }
            _ if clip.is_empty() => continue,
            _ => {}
        }
        work.items += 1;
        match p {
            Prim::Quad {
                rect, radius, fill, ..
            } => fill_shape(t, clip, *rect, &mut work, |x, y| {
                let c = rrect_cov(*rect, *radius, 0.0, x, y);
                tint(*fill, (c * 255.0).round() as u32)
            }),
            Prim::GradQuad {
                rect,
                radius,
                axis,
                stops,
                ..
            } => fill_shape(t, clip, *rect, &mut work, |x, y| {
                let c = rrect_cov(*rect, *radius, 0.0, x, y);
                let f = match axis {
                    Axis::H => (x - rect.x as f32) / rect.w.max(1) as f32,
                    Axis::V => (y - rect.y as f32) / rect.h.max(1) as f32,
                };
                let (p0, c0) = stops[0];
                let (p1, c1) = stops[1];
                let k = ((f - p0) / (p1 - p0).max(1e-6)).clamp(0.0, 1.0);
                let lerp = |s: u32| {
                    let a = ((c0 >> s) & 0xff) as f32;
                    let b = ((c1 >> s) & 0xff) as f32;
                    ((a + (b - a) * k).round() as u32) << s
                };
                tint(
                    lerp(24) | lerp(16) | lerp(8) | lerp(0),
                    (c * 255.0).round() as u32,
                )
            }),
            Prim::Ring {
                rect,
                radius,
                width,
                argb,
                ..
            } => fill_shape(t, clip, *rect, &mut work, |x, y| {
                let outer = rrect_cov(*rect, *radius, 0.0, x, y);
                let inner = rrect_cov(*rect, *radius, -(*width as f32), x, y);
                tint(*argb, ((outer - inner).max(0.0) * 255.0).round() as u32)
            }),
            Prim::Shadow {
                rect,
                radius,
                blur,
                offset,
                spread,
                argb,
                ..
            } => {
                let sigma = (blur / 2.0).max(0.5);
                let reach = (3.0 * sigma).ceil() as i32 + spread.ceil() as i32;
                let r = rect.translate(Px(offset.0.round() as i32), Px(offset.1.round() as i32));
                let grown = Rect::new(
                    Px(r.x - reach),
                    Px(r.y - reach),
                    Px(r.w + 2 * reach),
                    Px(r.h + 2 * reach),
                );
                fill_shape(t, clip, grown, &mut work, |x, y| {
                    // a Gaussian's edge (σ) over the distance to the spread shape (logistic approximation of erfc)
                    let d = rrect_dist(r, *radius, *spread, x, y);
                    let v = 1.0 / (1.0 + (1.702 * d / sigma).exp());
                    tint(*argb, (v * 255.0).round() as u32)
                })
            }
            Prim::Sprite {
                at, key, tint: c, ..
            } => {
                // an icon's mask is Glitnir's own raster, made on its first use (`icon`)
                work.glyphs += 1;
                crate::icon::ensure(atlases, key);
                if let Some(s) = atlases.a8.get(key) {
                    let r = Rect::new(Px(at.0), Px(at.1), Px(s.w as i32), Px(s.h as i32));
                    each_px(t, clip, r, |t, i, x, y| {
                        let cov =
                            u32::from(atlases.a8.texel(&s, (x - at.0) as u32, (y - at.1) as u32));
                        t.px[i] = over(t.px[i], *c, cov);
                    });
                }
            }
            Prim::Text { run, .. } => draw_run(run, atlases, clip, t, &mut work),
            Prim::Path { path, fill, .. } => {
                let r = crate::path::bounds(path).intersect(&clip);
                if r.is_empty() {
                    continue;
                }
                let cov = crate::path::fill_coverage(path, r);
                each_px(t, clip, r, |t, i, x, y| {
                    let c = cov[((y - r.y) * r.w + (x - r.x)) as usize];
                    t.px[i] = over(t.px[i], *fill, u32::from(c));
                });
            }
            Prim::Clip { .. } | Prim::Unclip { .. } => {}
        }
    }
    work
}

/// Visit each pixel of R inside CLIP and the target: (target, index, x, y) in prim coordinates.
fn each_px(t: &mut Target, clip: Rect, r: Rect, mut f: impl FnMut(&mut Target, usize, i32, i32)) {
    let r = r.intersect(&clip);
    for y in r.y..r.y + r.h {
        for x in r.x..r.x + r.w {
            let i = (y - t.origin.1) as usize * t.stride + (x - t.origin.0) as usize;
            f(t, i, x, y);
        }
    }
}

/// Paint R (clipped) with the premultiplied colour SHADE gives each pixel centre.
fn fill_shape(
    t: &mut Target,
    clip: Rect,
    r: Rect,
    work: &mut Work,
    shade: impl Fn(f32, f32) -> u32,
) {
    work.shape_px += r.intersect(&clip).area();
    each_px(t, clip, r, |t, i, x, y| {
        let c = shade(x as f32 + 0.5, y as f32 + 0.5);
        t.px[i] = over(t.px[i], c, 255);
    });
}

fn draw_run(run: &TextRun, atlases: &mut Atlases, clip: Rect, t: &mut Target, work: &mut Work) {
    let clip = clip.intersect(&run.clip);
    for g in run.visible() {
        work.glyphs += 1;
        let slot = match g.kind {
            AtlasKind::A8 => atlases.a8.get(&g.key),
            AtlasKind::Bgra => atlases.bgra.get(&g.key),
            AtlasKind::Lcd => atlases.lcd.get(&g.key),
        };
        let Some(s) = slot else { continue };
        let (gx, gy) = (run.x + g.x + s.bearing_x, run.baseline - s.bearing_y);
        let r = Rect::new(Px(gx), Px(gy), Px(s.w as i32), Px(s.h as i32));
        match g.kind {
            AtlasKind::A8 => each_px(t, clip, r, |t, i, x, y| {
                let cov = u32::from(atlases.a8.texel(&s, (x - gx) as u32, (y - gy) as u32));
                t.px[i] = over(t.px[i], run.color, cov);
            }),
            // a colour glyph as it is: never tinted by the run's colour
            AtlasKind::Bgra => each_px(t, clip, r, |t, i, x, y| {
                let c = atlases.bgra.texel(&s, (x - gx) as u32, (y - gy) as u32);
                t.px[i] = over(t.px[i], c, 255);
            }),
            // coverage per subpixel, tinted by the run's colour (an opaque layer's text only: `stafr::lcd`)
            AtlasKind::Lcd => each_px(t, clip, r, |t, i, x, y| {
                let c = atlases.lcd.texel(&s, (x - gx) as u32, (y - gy) as u32);
                t.px[i] = over_lcd(t.px[i], run.color, c.0);
            }),
        }
    }
}
