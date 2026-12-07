//! COLRv1 colour glyphs: skrifa walks the paint graph, this module paints it into a premultiplied RGBA canvas (a small
//! scanline rasteriser over the glyph's outline: 8 sub-scanlines, exact horizontal coverage), then packs the canvas as a
//! colour mask for the atlas.
//!
//! Supported: transforms, glyph and box clips, solid, linear, radial and sweep fills, layers with the Porter-Duff modes
//! and multiply and screen. The other blend modes composite as source-over.

use glitnir::atlas::{Mask, MaskData};
use skrifa::color::{Brush, ColorPainter, ColorStop, CompositeMode, Extend, Transform};
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::raw::TableProvider;
use skrifa::raw::types::{BoundingBox, GlyphId};
use skrifa::{FontRef, MetadataProvider};
use std::rc::Rc;

/// Sub-scanlines per pixel row.
const SS: usize = 8;
/// A curve is cut into this many lines.
const CURVE_STEPS: usize = 8;

/// Whether the face has a colour glyph (COLRv1 or v0) for GID.
pub(crate) fn has_color_glyph(data: &[u8], index: u32, gid: u32) -> bool {
    FontRef::from_index(data, index)
        .ok()
        .is_some_and(|f| f.color_glyphs().get(GlyphId::new(gid)).is_some())
}

/// Whether the face has any colour table.
pub(crate) fn has_colr(data: &[u8], index: u32) -> bool {
    FontRef::from_index(data, index)
        .ok()
        .is_some_and(|f| f.colr().is_ok())
}

/// GID painted at SIZE device px (the em), as a colour mask whose bearings are from the pen on the baseline.
pub(crate) fn paint(data: &[u8], index: u32, gid: u32, size: f32) -> Option<Mask> {
    let font = FontRef::from_index(data, index).ok()?;
    let upem = f32::from(font.head().ok()?.units_per_em());
    let glyph = font.color_glyphs().get(GlyphId::new(gid))?;
    let s = size / upem;
    // the canvas: from half an em left of the pen to two ems right, one and a half ems above the baseline to 0.6 below
    let left = (0.5 * size).ceil() as i32;
    let above = (1.5 * size).ceil() as i32;
    let (w, h) = (
        ((2.5 * size).ceil() as usize).max(1),
        ((2.1 * size).ceil() as usize).max(1),
    );
    let mut p = Painter::new(&font, w, h, [s, 0.0, 0.0, -s, left as f32, above as f32]);
    glyph.paint(LocationRef::default(), &mut p).ok()?;
    let px = p.finish();
    // crop to what was painted
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for y in 0..h {
        for x in 0..w {
            if px[y * w + x] >> 24 != 0 {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x + 1);
                y1 = y1.max(y + 1);
            }
        }
    }
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let mut out = Vec::with_capacity((x1 - x0) * (y1 - y0));
    for y in y0..y1 {
        out.extend_from_slice(&px[y * w + x0..y * w + x1]);
    }
    Some(Mask {
        w: (x1 - x0) as u32,
        h: (y1 - y0) as u32,
        bearing_x: x0 as i32 - left,
        bearing_y: above - y0 as i32,
        data: MaskData::Bgra(out),
    })
}

/// [a, b, c, d, e, f]: x' = a x + c y + e, y' = b x + d y + f.
type Mat = [f32; 6];

fn mul(m: &Mat, t: &Mat) -> Mat {
    // t first, then m
    [
        m[0] * t[0] + m[2] * t[1],
        m[1] * t[0] + m[3] * t[1],
        m[0] * t[2] + m[2] * t[3],
        m[1] * t[2] + m[3] * t[3],
        m[0] * t[4] + m[2] * t[5] + m[4],
        m[1] * t[4] + m[3] * t[5] + m[5],
    ]
}

fn apply(m: &Mat, x: f32, y: f32) -> (f32, f32) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

fn invert(m: &Mat) -> Option<Mat> {
    let det = m[0] * m[3] - m[1] * m[2];
    if det.abs() < 1e-12 {
        return None;
    }
    let (a, b, c, d) = (m[3] / det, -m[1] / det, -m[2] / det, m[0] / det);
    Some([a, b, c, d, -(a * m[4] + c * m[5]), -(b * m[4] + d * m[5])])
}

fn mat_of(t: &Transform) -> Mat {
    [t.xx, t.yx, t.xy, t.yy, t.dx, t.dy]
}

type Px4 = [f32; 4];

struct Layer {
    px: Vec<Px4>,
    mode: CompositeMode,
}

struct Painter<'a> {
    font: &'a FontRef<'a>,
    w: usize,
    h: usize,
    ctm: Vec<Mat>,
    clips: Vec<Rc<Vec<f32>>>,
    layers: Vec<Layer>,
    palette: Vec<[f32; 4]>,
}

impl<'a> Painter<'a> {
    fn new(font: &'a FontRef<'a>, w: usize, h: usize, base: Mat) -> Painter<'a> {
        let palette = font
            .color_palettes()
            .get(0)
            .map(|p| {
                p.colors()
                    .iter()
                    .map(|c| {
                        [
                            f32::from(c.red) / 255.0,
                            f32::from(c.green) / 255.0,
                            f32::from(c.blue) / 255.0,
                            f32::from(c.alpha) / 255.0,
                        ]
                    })
                    .collect()
            })
            .unwrap_or_default();
        Painter {
            font,
            w,
            h,
            ctm: vec![base],
            clips: Vec::new(),
            layers: vec![Layer {
                px: vec![[0.0; 4]; w * h],
                mode: CompositeMode::SrcOver,
            }],
            palette,
        }
    }

    fn finish(mut self) -> Vec<u32> {
        while self.layers.len() > 1 {
            self.pop_layer();
        }
        let base = self.layers.pop().map(|l| l.px).unwrap_or_default();
        base.iter()
            .map(|p| {
                let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
                b(p[3]) << 24 | b(p[0]) << 16 | b(p[1]) << 8 | b(p[2])
            })
            .collect()
    }

    fn cur(&self) -> Mat {
        self.ctm
            .last()
            .copied()
            .unwrap_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0])
    }

    fn colour(&self, index: u16, alpha: f32) -> Px4 {
        // 0xFFFF is the text colour; a colour glyph draws it black
        let c = self
            .palette
            .get(usize::from(index))
            .copied()
            .unwrap_or([0.0, 0.0, 0.0, 1.0]);
        let a = c[3] * alpha;
        [c[0] * a, c[1] * a, c[2] * a, a]
    }

    /// Paint SRC (premultiplied) through the clip onto the top layer.
    fn put(&mut self, x: usize, y: usize, src: Px4, cover: f32) {
        let i = y * self.w + x;
        let mode = CompositeMode::SrcOver;
        let Some(top) = self.layers.last_mut() else {
            return;
        };
        let s = [
            src[0] * cover,
            src[1] * cover,
            src[2] * cover,
            src[3] * cover,
        ];
        top.px[i] = composite(&mode, top.px[i], s);
    }

    fn fill_with(&mut self, colour_at: impl Fn(f32, f32) -> Px4) {
        let clip = self.clips.last().cloned();
        let inv = invert(&self.cur());
        for y in 0..self.h {
            for x in 0..self.w {
                let cover = clip.as_ref().map_or(1.0, |c| c[y * self.w + x]);
                if cover <= 0.0 {
                    continue;
                }
                let (gx, gy) = match &inv {
                    Some(m) => apply(m, x as f32 + 0.5, y as f32 + 0.5),
                    None => continue,
                };
                let c = colour_at(gx, gy);
                if c[3] > 0.0 {
                    self.put(x, y, c, cover);
                }
            }
        }
    }

    fn push_mask(&mut self, polys: &[Vec<(f32, f32)>]) {
        let cov = coverage(polys, self.w, self.h);
        let merged = match self.clips.last() {
            Some(parent) => cov.iter().zip(parent.iter()).map(|(a, b)| a * b).collect(),
            None => cov,
        };
        self.clips.push(Rc::new(merged));
    }
}

/// A glyph's outline as closed polylines, in font units.
struct Flatten {
    polys: Vec<Vec<(f32, f32)>>,
    cur: Vec<(f32, f32)>,
}

impl OutlinePen for Flatten {
    fn move_to(&mut self, x: f32, y: f32) {
        self.close();
        self.cur.push((x, y));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.cur.push((x, y));
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        let (px, py) = self.cur.last().copied().unwrap_or((x, y));
        for i in 1..=CURVE_STEPS {
            let t = i as f32 / CURVE_STEPS as f32;
            let u = 1.0 - t;
            self.cur.push((
                u * u * px + 2.0 * u * t * cx0 + t * t * x,
                u * u * py + 2.0 * u * t * cy0 + t * t * y,
            ));
        }
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        let (px, py) = self.cur.last().copied().unwrap_or((x, y));
        for i in 1..=CURVE_STEPS {
            let t = i as f32 / CURVE_STEPS as f32;
            let u = 1.0 - t;
            self.cur.push((
                u * u * u * px + 3.0 * u * u * t * cx0 + 3.0 * u * t * t * cx1 + t * t * t * x,
                u * u * u * py + 3.0 * u * u * t * cy0 + 3.0 * u * t * t * cy1 + t * t * t * y,
            ));
        }
    }

    fn close(&mut self) {
        if self.cur.len() > 1 {
            self.polys.push(std::mem::take(&mut self.cur));
        } else {
            self.cur.clear();
        }
    }
}

/// Per-pixel coverage (0 to 1) of POLYS under the non-zero rule, in a W by H canvas.
fn coverage(polys: &[Vec<(f32, f32)>], w: usize, h: usize) -> Vec<f32> {
    let mut out = vec![0.0f32; w * h];
    let mut cross: Vec<(f32, i32)> = Vec::new();
    for y in 0..h {
        for s in 0..SS {
            let sy = y as f32 + (s as f32 + 0.5) / SS as f32;
            cross.clear();
            for poly in polys {
                let n = poly.len();
                for i in 0..n {
                    let (x0, y0) = poly[i];
                    let (x1, y1) = poly[(i + 1) % n];
                    if y0 == y1 {
                        continue;
                    }
                    let (lo, hi, dir) = if y0 < y1 { (y0, y1, 1) } else { (y1, y0, -1) };
                    if sy >= lo && sy < hi {
                        cross.push((x0 + (sy - y0) / (y1 - y0) * (x1 - x0), dir));
                    }
                }
            }
            cross.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut wind = 0;
            for k in 0..cross.len() {
                let before = wind;
                wind += cross[k].1;
                if before == 0 && wind != 0 {
                    // a span starts here and ends at the crossing that brings the winding back to 0
                    let mut j = k + 1;
                    let mut wd = wind;
                    while j < cross.len() {
                        wd += cross[j].1;
                        if wd == 0 {
                            break;
                        }
                        j += 1;
                    }
                    let (xa, xb) = (cross[k].0, cross.get(j).map_or(cross[k].0, |c| c.0));
                    span(&mut out[y * w..(y + 1) * w], xa, xb, 1.0 / SS as f32);
                }
            }
        }
    }
    for v in &mut out {
        *v = v.min(1.0);
    }
    out
}

/// Add WEIGHT times the horizontal overlap of [XA, XB] with each pixel of ROW.
fn span(row: &mut [f32], xa: f32, xb: f32, weight: f32) {
    let (xa, xb) = (xa.max(0.0), xb.min(row.len() as f32));
    if xb <= xa {
        return;
    }
    let (ia, ib) = (xa.floor() as usize, (xb.ceil() as usize).min(row.len()));
    for (i, v) in row.iter_mut().enumerate().take(ib).skip(ia) {
        let o = xb.min(i as f32 + 1.0) - xa.max(i as f32);
        if o > 0.0 {
            *v += o * weight;
        }
    }
}

fn composite(mode: &CompositeMode, d: Px4, s: Px4) -> Px4 {
    let (sa, da) = (s[3], d[3]);
    let mix = |f: &dyn Fn(f32, f32) -> f32| -> Px4 {
        [f(s[0], d[0]), f(s[1], d[1]), f(s[2], d[2]), f(sa, da)]
    };
    match mode {
        CompositeMode::Clear => [0.0; 4],
        CompositeMode::Src => s,
        CompositeMode::Dest => d,
        CompositeMode::DestOver => mix(&|c, e| e + c * (1.0 - da)),
        CompositeMode::SrcIn => mix(&|c, _| c * da),
        CompositeMode::DestIn => mix(&|_, e| e * sa),
        CompositeMode::SrcOut => mix(&|c, _| c * (1.0 - da)),
        CompositeMode::DestOut => mix(&|_, e| e * (1.0 - sa)),
        CompositeMode::SrcAtop => mix(&|c, e| c * da + e * (1.0 - sa)),
        CompositeMode::DestAtop => mix(&|c, e| e * sa + c * (1.0 - da)),
        CompositeMode::Xor => mix(&|c, e| c * (1.0 - da) + e * (1.0 - sa)),
        CompositeMode::Plus => mix(&|c, e| (c + e).min(1.0)),
        CompositeMode::Screen => mix(&|c, e| c + e - c * e),
        CompositeMode::Multiply => [
            s[0] * (1.0 - da) + d[0] * (1.0 - sa) + s[0] * d[0],
            s[1] * (1.0 - da) + d[1] * (1.0 - sa) + s[1] * d[1],
            s[2] * (1.0 - da) + d[2] * (1.0 - sa) + s[2] * d[2],
            sa + da - sa * da,
        ],
        _ => mix(&|c, e| c + e * (1.0 - sa)),
    }
}

impl ColorPainter for Painter<'_> {
    fn push_transform(&mut self, t: Transform) {
        let m = mul(&self.cur(), &mat_of(&t));
        self.ctm.push(m);
    }

    fn pop_transform(&mut self) {
        if self.ctm.len() > 1 {
            self.ctm.pop();
        }
    }

    fn push_clip_glyph(&mut self, gid: GlyphId) {
        let mut pen = Flatten {
            polys: Vec::new(),
            cur: Vec::new(),
        };
        if let Some(o) = self.font.outline_glyphs().get(gid) {
            let drawn = o.draw(
                DrawSettings::unhinted(Size::unscaled(), LocationRef::default()),
                &mut pen,
            );
            if drawn.is_err() {
                pen.polys.clear();
            }
        }
        pen.close();
        let m = self.cur();
        let polys: Vec<Vec<(f32, f32)>> = pen
            .polys
            .iter()
            .map(|p| p.iter().map(|&(x, y)| apply(&m, x, y)).collect())
            .collect();
        self.push_mask(&polys);
    }

    fn push_clip_box(&mut self, b: BoundingBox<f32>) {
        let m = self.cur();
        let quad = [
            (b.x_min, b.y_min),
            (b.x_max, b.y_min),
            (b.x_max, b.y_max),
            (b.x_min, b.y_max),
        ]
        .map(|(x, y)| apply(&m, x, y));
        self.push_mask(&[quad.to_vec()]);
    }

    fn pop_clip(&mut self) {
        self.clips.pop();
    }

    fn fill(&mut self, brush: Brush<'_>) {
        match brush {
            Brush::Solid {
                palette_index,
                alpha,
            } => {
                let c = self.colour(palette_index, alpha);
                self.fill_with(|_, _| c);
            }
            Brush::LinearGradient {
                p0,
                p1,
                color_stops,
                extend,
            } => {
                let stops = self.stops(color_stops);
                let (dx, dy) = (p1.x - p0.x, p1.y - p0.y);
                let len2 = dx * dx + dy * dy;
                self.fill_with(|x, y| {
                    if len2 <= 0.0 {
                        return ramp(&stops, 0.0, extend);
                    }
                    ramp(&stops, ((x - p0.x) * dx + (y - p0.y) * dy) / len2, extend)
                });
            }
            Brush::RadialGradient {
                c0,
                r0,
                c1,
                r1,
                color_stops,
                extend,
            } => {
                let stops = self.stops(color_stops);
                self.fill_with(|x, y| match radial_t(c0, r0, c1, r1, x, y) {
                    Some(t) => ramp(&stops, t, extend),
                    None => [0.0; 4],
                });
            }
            Brush::SweepGradient {
                c0,
                start_angle,
                end_angle,
                color_stops,
                extend,
            } => {
                let stops = self.stops(color_stops);
                self.fill_with(|x, y| {
                    // the angles run clockwise; the glyph space has y up
                    let a = (-(y - c0.y).atan2(x - c0.x)).to_degrees().rem_euclid(360.0);
                    let span = end_angle - start_angle;
                    let t = if span.abs() < 1e-6 {
                        0.0
                    } else {
                        (a - start_angle) / span
                    };
                    ramp(&stops, t, extend)
                });
            }
        }
    }

    fn push_layer(&mut self, mode: CompositeMode) {
        self.layers.push(Layer {
            px: vec![[0.0; 4]; self.w * self.h],
            mode,
        });
    }

    fn pop_layer(&mut self) {
        if self.layers.len() < 2 {
            return;
        }
        let Some(top) = self.layers.pop() else {
            return;
        };
        if let Some(below) = self.layers.last_mut() {
            for (d, s) in below.px.iter_mut().zip(&top.px) {
                *d = composite(&top.mode, *d, *s);
            }
        }
    }
}

impl Painter<'_> {
    /// A gradient's stops as premultiplied colours, sorted by offset.
    fn stops(&self, stops: &[ColorStop]) -> Vec<(f32, Px4)> {
        let mut v: Vec<(f32, Px4)> = stops
            .iter()
            .map(|s| (s.offset, self.colour(s.palette_index, s.alpha)))
            .collect();
        v.sort_by(|a, b| a.0.total_cmp(&b.0));
        v
    }
}

/// The colour at T on a colour line.
fn ramp(stops: &[(f32, Px4)], t: f32, extend: Extend) -> Px4 {
    let (Some(first), Some(last)) = (stops.first(), stops.last()) else {
        return [0.0; 4];
    };
    let span = last.0 - first.0;
    let t = if span <= 0.0 {
        t
    } else {
        let u = (t - first.0) / span;
        let u = match extend {
            Extend::Repeat => u.rem_euclid(1.0),
            Extend::Reflect => {
                let m = u.rem_euclid(2.0);
                if m > 1.0 { 2.0 - m } else { m }
            }
            _ => u.clamp(0.0, 1.0),
        };
        first.0 + u * span
    };
    if t <= first.0 {
        return first.1;
    }
    for pair in stops.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        if t <= b.0 {
            let k = if b.0 > a.0 {
                (t - a.0) / (b.0 - a.0)
            } else {
                1.0
            };
            return [
                a.1[0] + (b.1[0] - a.1[0]) * k,
                a.1[1] + (b.1[1] - a.1[1]) * k,
                a.1[2] + (b.1[2] - a.1[2]) * k,
                a.1[3] + (b.1[3] - a.1[3]) * k,
            ];
        }
    }
    last.1
}

/// The two-circle gradient's parameter at (X, Y): the larger root whose radius is not negative.
fn radial_t(
    c0: skrifa::raw::types::Point<f32>,
    r0: f32,
    c1: skrifa::raw::types::Point<f32>,
    r1: f32,
    x: f32,
    y: f32,
) -> Option<f32> {
    let (cdx, cdy) = (c1.x - c0.x, c1.y - c0.y);
    let (pdx, pdy) = (x - c0.x, y - c0.y);
    let dr = r1 - r0;
    let a = cdx * cdx + cdy * cdy - dr * dr;
    let b = pdx * cdx + pdy * cdy + r0 * dr;
    let c = pdx * pdx + pdy * pdy - r0 * r0;
    if a.abs() < 1e-9 {
        if b.abs() < 1e-9 {
            return None;
        }
        let t = c / (2.0 * b);
        return (r0 + t * dr >= 0.0).then_some(t);
    }
    let disc = b * b - a * c;
    if disc < 0.0 {
        return None;
    }
    let root = disc.sqrt();
    let (t1, t2) = ((b + root) / a, (b - root) / a);
    let (hi, lo) = if t1 > t2 { (t1, t2) } else { (t2, t1) };
    [hi, lo].into_iter().find(|t| r0 + t * dr >= 0.0)
}
