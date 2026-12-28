//! How the CPU draws the shapes ([`crate::prim::compose`]): the inside of a shape is filled by rows, and a colour is
//! worked out only where it changes from pixel to pixel, at the corners and the edges. The pixels are those of a
//! calculation of each pixel, bit for bit (`tests/shapes.rs` holds that calculation and compares).
//!
//! Why the inside needs no calculation: a pixel's centre there is half a pixel or more from the outline, and from that
//! distance on the coverage is full. [`corner`] says how far from its corners a rectangle has pixels nearer than that.

use crate::geom::Rect;
use crate::prim::{Axis, Target, Work, over};

/// Past these lengths (device px) a float's step is no longer small beside a coverage's 1/255, so every pixel of the
/// shape is calculated: a side, a radius, a place.
const LONG: i32 = 1 << 14;
const ROUND: i32 = 1 << 10;
const FAR: i32 = 1 << 20;

/// Multiply premultiplied ARGB by an alpha (0..=255): a coverage-tinted colour.
#[inline]
fn tint(argb: u32, a: u32) -> u32 {
    let c = |s: u32| (((argb >> s) & 0xff) * a / 255) << s;
    c(24) | c(16) | c(8) | c(0)
}

/// A rounded rectangle as its distance needs it: the centre, half the straight part of each side, the radius.
struct Rounded {
    cx: f32,
    cy: f32,
    ix: f32,
    iy: f32,
    rad: f32,
}

impl Rounded {
    /// R with radius RAD, grown by GROW.
    fn new(r: Rect, rad: f32, grow: f32) -> Rounded {
        let (cx, cy) = (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0);
        let (hw, hh) = (r.w as f32 / 2.0 + grow, r.h as f32 / 2.0 + grow);
        let rad = (rad + grow).clamp(0.0, hw.min(hh).max(0.0));
        Rounded {
            cx,
            cy,
            ix: hw - rad,
            iy: hh - rad,
            rad,
        }
    }

    /// How far column X's centre is past the straight part of the top and bottom sides (negative: beside it).
    #[inline]
    fn qx(&self, x: i32) -> f32 {
        (x as f32 + 0.5 - self.cx).abs() - self.ix
    }

    /// [`Rounded::qx`] for row Y and the left and right sides.
    #[inline]
    fn qy(&self, y: i32) -> f32 {
        (y as f32 + 0.5 - self.cy).abs() - self.iy
    }

    /// The signed distance (negative inside) to the outline of the pixel centre at QX and QY.
    #[inline]
    fn dist(&self, qx: f32, qy: f32) -> f32 {
        (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - self.rad
    }

    /// The coverage (0..=1) of pixel (X, Y), with one pixel of antialiasing.
    #[inline]
    fn cov(&self, x: i32, y: i32) -> f32 {
        (0.5 - self.dist(self.qx(x), self.qy(y))).clamp(0.0, 1.0)
    }
}

/// The side of the squares at R's four corners outside which a pixel of R is wholly covered by R with radius RAD. A
/// rectangle with lengths past [`LONG`], [`ROUND`] or [`FAR`] is all corner.
pub(crate) fn corner(r: Rect, rad: f32) -> i32 {
    let side = r.w.max(r.h);
    let k = rad.clamp(0.0, (r.w.min(r.h) as f32 / 2.0).max(0.0)).ceil() as i32;
    let far = r.x.unsigned_abs().max(r.y.unsigned_abs()) > FAR.unsigned_abs();
    if side > LONG || k > ROUND || far {
        side
    } else {
        k
    }
}

/// [`corner`] for a ring of R with radius RADIUS, WIDTH px wide: the corners of its outline and of its hole, whichever
/// reach further in. `None` when no hole is left.
pub(crate) fn ring_corner(r: Rect, radius: f32, width: u32) -> Option<i32> {
    let w = i32::try_from(width).unwrap_or(i32::MAX);
    if i64::from(r.w.min(r.h)) <= 2 * i64::from(w) {
        return None;
    }
    let hole = Rect {
        x: r.x + w,
        y: r.y + w,
        w: r.w - 2 * w,
        h: r.h - 2 * w,
    };
    Some(corner(r, radius).max(w + corner(hole, radius - width as f32)))
}

/// Row Y is one of the K rows at R's top or bottom.
fn in_corner_rows(r: Rect, k: i32, y: i32) -> bool {
    y < r.y.saturating_add(k) || y >= (r.y + r.h).saturating_sub(k)
}

/// The columns of row Y (from, to) that lie in R and in none of its K x K corners; from = to when there are none.
fn between_corners(r: Rect, k: i32, y: i32) -> (i32, i32) {
    let (left, right) = (r.x, r.x + r.w);
    if y < r.y || y >= r.y + r.h {
        (left, left)
    } else if in_corner_rows(r, k, y) {
        let from = left.saturating_add(k).min(right);
        (from, right.saturating_sub(k).max(from))
    } else {
        (left, right)
    }
}

/// The pixels of T in row Y of AREA (inside T).
fn line<'t>(t: &'t mut Target, area: Rect, y: i32) -> &'t mut [u32] {
    let from = (y - t.origin.1) as usize * t.stride + (area.x - t.origin.0) as usize;
    &mut t.px[from..from + area.w as usize]
}

/// (FROM, TO) cut to AREA's columns and counted from its left edge: a part of [`line`].
fn cut(area: Rect, (from, to): (i32, i32)) -> (usize, usize) {
    let at = |x: i32| (x.clamp(area.x, area.x + area.w) - area.x) as usize;
    (at(from), at(to))
}

/// COLOUR (premultiplied) over all of ROW.
fn lay(row: &mut [u32], colour: u32) {
    match colour {
        0 => {}
        c if c >> 24 == 0xff => row.fill(c),
        c => {
            for p in row {
                *p = over(*p, c, 255);
            }
        }
    }
}

/// The colours of one row of a shape's fill.
enum Fill<'a> {
    One(u32),
    /// One for each column of the area.
    Columns(&'a [u32]),
}

/// R with radius RADIUS in AREA (a part of R in T), each row in the colours FILL gives it.
fn rounded<'a>(
    t: &mut Target,
    area: Rect,
    r: Rect,
    radius: f32,
    work: &mut Work,
    fill: impl Fn(i32) -> Fill<'a>,
) {
    let shape = Rounded::new(r, radius, 0.0);
    let k = corner(r, radius);
    for y in area.y..area.y + area.h {
        let colours = fill(y);
        let row = line(t, area, y);
        let (from, to) = cut(area, between_corners(r, k, y));
        for i in (0..from).chain(to..row.len()) {
            let c = match colours {
                Fill::One(c) => c,
                Fill::Columns(all) => all[i],
            };
            let cov = (shape.cov(area.x + i as i32, y) * 255.0).round() as u32;
            row[i] = over(row[i], tint(c, cov), 255);
        }
        work.shape_px += (from + row.len() - to) as u64;
        match colours {
            Fill::One(c) => lay(&mut row[from..to], c),
            Fill::Columns(all) => {
                for (p, c) in row[from..to].iter_mut().zip(&all[from..to]) {
                    *p = over(*p, *c, 255);
                }
            }
        }
    }
}

/// A quad of one colour, FILL.
pub(crate) fn quad(t: &mut Target, area: Rect, r: Rect, radius: f32, fill: u32, work: &mut Work) {
    rounded(t, area, r, radius, work, |_| Fill::One(fill));
}

/// A quad with two STOPS along AXIS: one colour for each row, or for each column.
pub(crate) fn gradient(
    t: &mut Target,
    area: Rect,
    r: Rect,
    radius: f32,
    axis: Axis,
    stops: [(f32, u32); 2],
    work: &mut Work,
) {
    let [(p0, c0), (p1, c1)] = stops;
    let colour = |f: f32| {
        let k = ((f - p0) / (p1 - p0).max(1e-6)).clamp(0.0, 1.0);
        let lerp = |s: u32| {
            let a = ((c0 >> s) & 0xff) as f32;
            let b = ((c1 >> s) & 0xff) as f32;
            ((a + (b - a) * k).round() as u32) << s
        };
        lerp(24) | lerp(16) | lerp(8) | lerp(0)
    };
    match axis {
        Axis::H => {
            let columns: Vec<u32> = (area.x..area.x + area.w)
                .map(|x| colour((x as f32 + 0.5 - r.x as f32) / r.w.max(1) as f32))
                .collect();
            work.shape_px += columns.len() as u64;
            rounded(t, area, r, radius, work, |_| Fill::Columns(&columns));
        }
        Axis::V => {
            work.shape_px += area.h as u64;
            rounded(t, area, r, radius, work, |y| {
                Fill::One(colour((y as f32 + 0.5 - r.y as f32) / r.h.max(1) as f32))
            });
        }
    }
}

/// A ring of ARGB, WIDTH px wide, just inside R's rounded edge: only its four sides and its corners are visited.
pub(crate) fn ring(
    t: &mut Target,
    area: Rect,
    r: Rect,
    radius: f32,
    width: u32,
    argb: u32,
    work: &mut Work,
) {
    let side = r.w.max(r.h);
    let w = i32::try_from(width).unwrap_or(i32::MAX);
    let k = match ring_corner(r, radius, width) {
        Some(k) => k,
        // no hole is left: the whole shape
        None if corner(r, radius) < side => return quad(t, area, r, radius, argb, work),
        None => side,
    };
    let outer = Rounded::new(r, radius, 0.0);
    let inner = Rounded::new(r, radius, -(width as f32));
    for y in area.y..area.y + area.h {
        let row = line(t, area, y);
        if in_corner_rows(r, k, y) {
            let (from, to) = cut(area, between_corners(r, k, y));
            for i in (0..from).chain(to..row.len()) {
                let x = area.x + i as i32;
                let c = (outer.cov(x, y) - inner.cov(x, y)).max(0.0);
                row[i] = over(row[i], tint(argb, (c * 255.0).round() as u32), 255);
            }
            work.shape_px += (from + row.len() - to) as u64;
            // between the corners, the row is all ring or all hole
            if in_corner_rows(r, w, y) {
                lay(&mut row[from..to], argb);
            }
        } else {
            for edge in [(r.x, r.x + w), (r.x + r.w - w, r.x + r.w)] {
                let (from, to) = cut(area, edge);
                lay(&mut row[from..to], argb);
            }
        }
    }
}

/// A soft shadow: the rounded `rect` (offset already) grown by `spread`, its edge a Gaussian's of SIGMA.
pub(crate) struct Shadow {
    pub rect: Rect,
    pub radius: f32,
    pub spread: f32,
    pub sigma: f32,
    pub argb: u32,
}

/// SHADOW in AREA. COVER is the opaque card that is drawn over it next (its rectangle and radius): below its inside
/// nothing is drawn. Beside a straight side the strength depends on the distance to that side only, so it is worked out
/// once for each column and each row, and for each pixel only at the corners.
pub(crate) fn shadow(
    t: &mut Target,
    area: Rect,
    s: &Shadow,
    cover: Option<(Rect, f32)>,
    work: &mut Work,
) {
    let shape = Rounded::new(s.rect, s.radius, s.spread);
    let cover = cover.map(|(r, radius)| (r, corner(r, radius)));
    // a Gaussian's edge (σ) over the distance to the spread shape (logistic approximation of erfc)
    let mut strength = |qx: f32, qy: f32| {
        work.shape_px += 1;
        let v = 1.0 / (1.0 + (1.702 * shape.dist(qx, qy) / s.sigma).exp());
        tint(s.argb, (v * 255.0).round() as u32)
    };
    let mut columns: Vec<Option<u32>> = vec![None; area.w as usize];
    for y in area.y..area.y + area.h {
        let (from, to) = cover.map_or((0, 0), |(r, k)| cut(area, between_corners(r, k, y)));
        let qy = shape.qy(y);
        let mut across = None;
        let row = line(t, area, y);
        for i in (0..from).chain(to..row.len()) {
            let qx = shape.qx(area.x + i as i32);
            // off the corners only the larger of the two counts: the other one's place is taken by what changes nothing
            let c = if qx > 0.0 && qy > 0.0 {
                strength(qx, qy)
            } else if qx > qy {
                *columns[i].get_or_insert_with(|| strength(qx, qx.min(0.0)))
            } else {
                *across.get_or_insert_with(|| strength(qy.min(0.0), qy))
            };
            row[i] = over(row[i], c, 255);
        }
    }
}
