//! Paths (Task 14): closed outlines of lines (curves are flattened when they are added), filled by the share of each
//! pixel inside them, as an SVG renderer draws a non-overlapping fill. The coverage is the exact signed area of each
//! pixel under the outline (the accumulation raster of font-rs): every line adds its area and its cover to a row, and a
//! running sum along the row gives each pixel's share.

use crate::geom::Rect;
use kvardi::Px;

/// A closed path in device px: one or more contours, each a list of points joined by lines.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Path {
    pub contours: Vec<Vec<(f32, f32)>>,
}

impl Path {
    /// The polygon through PTS, closed.
    pub fn polygon(pts: &[(f32, f32)]) -> Path {
        Path {
            contours: vec![pts.to_vec()],
        }
    }

    /// The circle at C of radius R, as a polygon whose sides stray at most a tenth of a pixel from the circle.
    pub fn circle(c: (f32, f32), r: f32) -> Path {
        let r = r.max(0.0);
        // a side of angle θ strays r·(1 − cos(θ/2)) from the circle
        let theta = 2.0 * (1.0 - 0.1 / r.max(0.1)).clamp(-1.0, 1.0).acos();
        let n = ((std::f32::consts::TAU / theta.max(1e-3)).ceil() as usize).clamp(8, 512);
        let pts: Vec<(f32, f32)> = (0..n)
            .map(|i| {
                let a = std::f32::consts::TAU * i as f32 / n as f32;
                (c.0 + r * a.cos(), c.1 + r * a.sin())
            })
            .collect();
        Path::polygon(&pts)
    }

    /// The line from A to B, WIDTH px wide (butt ends), as a closed outline.
    pub fn stroke_line(a: (f32, f32), b: (f32, f32), width: f32) -> Path {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len = (dx * dx + dy * dy).sqrt();
        if len == 0.0 {
            return Path::default();
        }
        let (nx, ny) = (-dy / len * width / 2.0, dx / len * width / 2.0);
        Path::polygon(&[
            (a.0 + nx, a.1 + ny),
            (b.0 + nx, b.1 + ny),
            (b.0 - nx, b.1 - ny),
            (a.0 - nx, a.1 - ny),
        ])
    }

    /// The line inside the edge of RECT, whose corners have RADIUS: SIDE px wide at the top and the sides, BELOW px at the
    /// bottom.
    pub fn frame(rect: Rect, radius: f32, side: f32, below: f32) -> Path {
        let (left, top) = (rect.x as f32, rect.y as f32);
        let (right, bottom) = (left + rect.w as f32, top + rect.h as f32);
        let outer = round_corners([left, top, right, bottom], radius, radius, radius);
        let (across, low) = ((radius - side).max(0.0), (radius - below).max(0.0));
        let hole = [left + side, top + side, right - side, bottom - below];
        let mut hole = round_corners(hole, across, across, low);
        // it goes the other way round, so its area is taken from the first
        hole.reverse();
        Path {
            contours: vec![outer, hole],
        }
    }

    /// The path moved by (DX, DY).
    pub fn translated(&self, dx: f32, dy: f32) -> Path {
        Path {
            contours: self
                .contours
                .iter()
                .map(|c| c.iter().map(|&(x, y)| (x + dx, y + dy)).collect())
                .collect(),
        }
    }
}

/// The points round the edges [left, top, right, bottom]; the corners are quarters of an ellipse, ACROSS wide, and ABOVE
/// high at the top and BELOW at the bottom.
fn round_corners(edges: [f32; 4], across: f32, above: f32, below: f32) -> Vec<(f32, f32)> {
    const STEPS: u8 = 8;
    let [left, top, right, bottom] = edges;
    let corners = [
        (right - across, bottom - below, below),
        (left + across, bottom - below, below),
        (left + across, top + above, above),
        (right - across, top + above, above),
    ];
    let mut out = Vec::new();
    let mut from = 0.0;
    for (x, y, high) in corners {
        for step in 0..=STEPS {
            let turn = from + std::f32::consts::FRAC_PI_2 * f32::from(step) / f32::from(STEPS);
            out.push((x + across * turn.cos(), y + high * turn.sin()));
        }
        from += std::f32::consts::FRAC_PI_2;
    }
    out
}

/// The rectangle PATH's pixels lie in (device px); empty for a path with no point.
pub fn bounds(path: &Path) -> Rect {
    let mut pts = path.contours.iter().flatten();
    let Some(&(x, y)) = pts.next() else {
        return Rect::default();
    };
    let (mut x0, mut y0, mut x1, mut y1) = (x, y, x, y);
    for &(x, y) in pts {
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x);
        y1 = y1.max(y);
    }
    let (l, t) = (x0.floor() as i32, y0.floor() as i32);
    Rect::new(
        Px(l),
        Px(t),
        Px(x1.ceil() as i32 - l),
        Px(y1.ceil() as i32 - t),
    )
}

/// PATH's coverage (0 to 255) of each pixel of AREA, row by row (`area.w * area.h` bytes).
pub fn fill_coverage(path: &Path, area: Rect) -> Vec<u8> {
    let (w, h) = (area.w.max(0) as usize, area.h.max(0) as usize);
    if w == 0 || h == 0 {
        return Vec::new();
    }
    // two columns more than the area: a line at its right edge adds to the column past it
    let stride = w + 2;
    let mut acc = vec![0f32; stride * h];
    let (ox, oy) = (area.x as f32, area.y as f32);
    for c in &path.contours {
        for (i, &a) in c.iter().enumerate() {
            let b = c[(i + 1) % c.len()];
            line(
                &mut acc,
                stride,
                h,
                (a.0 - ox, a.1 - oy),
                (b.0 - ox, b.1 - oy),
                w as f32,
            );
        }
    }
    let mut out = Vec::with_capacity(w * h);
    for row in acc.chunks_exact(stride) {
        let mut sum = 0f32;
        for v in &row[..w] {
            sum += v;
            out.push((sum.abs().min(1.0) * 255.0).round() as u8);
        }
    }
    out
}

/// Add the line from P0 to P1 (area coordinates) to ACC: each row it crosses gets its signed area per pixel. A part
/// left of the area counts at its left edge (all of its cover lands in column 0), a part right of it past the right.
fn line(acc: &mut [f32], stride: usize, h: usize, p0: (f32, f32), p1: (f32, f32), w: f32) {
    if p0.1 == p1.1 {
        return;
    }
    let (dir, p0, p1) = if p0.1 < p1.1 {
        (1.0, p0, p1)
    } else {
        (-1.0, p1, p0)
    };
    let dxdy = (p1.0 - p0.0) / (p1.1 - p0.1);
    let top = p0.1.max(0.0);
    let bottom = p1.1.min(h as f32);
    if top >= bottom {
        return;
    }
    let mut x = p0.0 + (top - p0.1) * dxdy;
    let mut y = top.floor() as usize;
    while (y as f32) < bottom {
        let y_end = ((y + 1) as f32).min(bottom);
        let dy = y_end - (y as f32).max(top);
        let xnext = x + dxdy * dy;
        let d = dy * dir;
        let row = &mut acc[y * stride..(y + 1) * stride];
        span(row, x.clamp(0.0, w), xnext.clamp(0.0, w), d);
        x = xnext;
        y += 1;
    }
}

/// One row's part of a line from X to XNEXT over a height whose signed share is D: the area right of the line in each
/// pixel, as differences the row's running sum adds up.
fn span(row: &mut [f32], x: f32, xnext: f32, d: f32) {
    let (x0, x1) = if x < xnext { (x, xnext) } else { (xnext, x) };
    let x0f = x0.floor();
    let x0i = x0f as usize;
    let x1c = x1.ceil();
    let x1i = x1c as usize;
    if x1i <= x0i + 1 {
        let xm = 0.5 * (x + xnext) - x0f;
        row[x0i] += d - d * xm;
        row[x0i + 1] += d * xm;
        return;
    }
    let s = 1.0 / (x1 - x0);
    let fx0 = x0 - x0f;
    let a0 = 0.5 * s * (1.0 - fx0) * (1.0 - fx0);
    let fx1 = x1 - x1c + 1.0;
    let am = 0.5 * s * fx1 * fx1;
    row[x0i] += d * a0;
    if x1i == x0i + 2 {
        row[x0i + 1] += d * (1.0 - a0 - am);
    } else {
        let a1 = s * (1.5 - fx0);
        row[x0i + 1] += d * (a1 - a0);
        for v in &mut row[x0i + 2..x1i - 1] {
            *v += d * s;
        }
        let a2 = a1 + (x1i - x0i - 3) as f32 * s;
        row[x1i - 1] += d * (1.0 - a2 - am);
    }
    row[x1i] += d * am;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_square_on_whole_pixels_covers_them_fully() {
        let p = Path::polygon(&[(2.0, 2.0), (6.0, 2.0), (6.0, 5.0), (2.0, 5.0)]);
        let cov = fill_coverage(&p, Rect::new(Px(0), Px(0), Px(8), Px(8)));
        let full: usize = cov.iter().filter(|c| **c == 255).count();
        let any: usize = cov.iter().filter(|c| **c > 0).count();
        assert_eq!((full, any), (12, 12));
    }

    #[test]
    fn a_part_left_of_the_area_still_covers_its_left_column() {
        let p = Path::polygon(&[(-5.0, 0.0), (1.5, 0.0), (1.5, 1.0), (-5.0, 1.0)]);
        let cov = fill_coverage(&p, Rect::new(Px(0), Px(0), Px(3), Px(1)));
        assert_eq!(cov, vec![255, 128, 0]);
    }
}
