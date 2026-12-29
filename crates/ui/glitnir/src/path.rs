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

/// A pixel's whole share, as the sums of [`fill_coverage`] count it: whole numbers add up to the same in any order.
const WHOLE: f64 = (1u64 << 40) as f64;

/// PATH's coverage (0 to 255) of each pixel of AREA, row by row (`area.w * area.h` bytes). A pixel has the same coverage in
/// every area: each line is followed in the path's own coordinates, and its shares are added as whole numbers. So a path
/// that is cut into parts is the path.
pub fn fill_coverage(path: &Path, area: Rect) -> Vec<u8> {
    let (w, h) = (area.w.max(0) as usize, area.h.max(0) as usize);
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let mut acc = vec![0i64; w * h];
    for c in &path.contours {
        for (i, &a) in c.iter().enumerate() {
            let b = c[(i + 1) % c.len()];
            line(&mut acc, area, a, b);
        }
    }
    let mut out = Vec::with_capacity(w * h);
    for row in acc.chunks_exact(w) {
        let mut sum = 0i64;
        for v in row {
            sum += v;
            let share = (sum.unsigned_abs() as f64 / WHOLE).min(1.0);
            out.push((share * 255.0).round() as u8);
        }
    }
    out
}

/// Add the line from A to B to ACC, the pixels of AREA: each row that it crosses gets its signed share per pixel, as the
/// differences that the row's running sum adds up. What is left of the area counts in its first column, and what is right
/// of it nowhere.
fn line(acc: &mut [i64], area: Rect, a: (f32, f32), b: (f32, f32)) {
    let wide = |p: (f32, f32)| (f64::from(p.0), f64::from(p.1));
    let (a, b) = (wide(a), wide(b));
    if a.1 == b.1 {
        return;
    }
    let (dir, p0, p1) = if a.1 < b.1 { (1.0, a, b) } else { (-1.0, b, a) };
    let dxdy = (p1.0 - p0.0) / (p1.1 - p0.1);
    // where the line is at the height Y: from its start each time, so no row depends on the rows above it
    let at = |y: f64| p0.0 + (y - p0.1) * dxdy;
    let first = (p0.1.floor() as i32).max(area.y);
    let last = (p1.1.ceil() as i32).min(area.y + area.h);
    for y in first..last {
        let from = f64::from(y).max(p0.1);
        let to = f64::from(y + 1).min(p1.1);
        let row = (y - area.y) as usize * area.w as usize;
        let row = &mut acc[row..row + area.w as usize];
        span(row, area.x, at(from), at(to), (to - from) * dir);
    }
}

/// One row's part of a line from X to XNEXT over a height whose signed share is D: the area right of the line in each
/// pixel, as differences. ROW starts at the column LEFT.
fn span(row: &mut [i64], left: i32, x: f64, xnext: f64, d: f64) {
    let mut add = |column: i64, n: i64, share: f64| {
        // N columns from COLUMN on get the same share
        let share = (share * WHOLE).round() as i64;
        let from = column - i64::from(left);
        let to = (from + n).min(row.len() as i64);
        if to <= 0 {
            row[0] += share * n;
            return;
        }
        if from < 0 {
            row[0] += share * -from;
        }
        for v in &mut row[from.clamp(0, to) as usize..to as usize] {
            *v += share;
        }
    };
    let (x0, x1) = if x < xnext { (x, xnext) } else { (xnext, x) };
    let x0f = x0.floor();
    let first = x0f as i64;
    let x1c = x1.ceil();
    let end = x1c as i64;
    if end <= first + 1 {
        let xm = 0.5 * (x + xnext) - x0f;
        add(first, 1, d - d * xm);
        add(first + 1, 1, d * xm);
        return;
    }
    let s = 1.0 / (x1 - x0);
    let fx0 = x0 - x0f;
    let a0 = 0.5 * s * (1.0 - fx0) * (1.0 - fx0);
    let fx1 = x1 - x1c + 1.0;
    let am = 0.5 * s * fx1 * fx1;
    add(first, 1, d * a0);
    if end == first + 2 {
        add(first + 1, 1, d * (1.0 - a0 - am));
    } else {
        let a1 = s * (1.5 - fx0);
        add(first + 1, 1, d * (a1 - a0));
        add(first + 2, end - first - 3, d * s);
        let a2 = a1 + (end - first - 3) as f64 * s;
        add(end - 1, 1, d * (1.0 - a2 - am));
    }
    add(end, 1, d * am);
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
