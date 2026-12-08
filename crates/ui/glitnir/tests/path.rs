//! Paths and the clip stack (Task 14): a path's fill covers each pixel by the share of the pixel inside it (what an SVG
//! renderer draws, within one level), and a clip bounds what the prims between it and its end draw.
//! test-pattern: pure; the reference is the exact area of the polygon in each pixel (Sutherland-Hodgman clipping).

use glitnir::atlas::Atlases;
use glitnir::geom::Rect;
use glitnir::path::{Path, fill_coverage};
use glitnir::prim::{Prim, Target, compose};
use kvardi::Px;

type Pt = (f64, f64);

/// The part of polygon POLY that INSIDE keeps; CROSS is where an edge crosses the cut line.
fn cut(poly: &[Pt], inside: impl Fn(Pt) -> bool, cross: impl Fn(Pt, Pt) -> Pt) -> Vec<Pt> {
    let mut out = Vec::new();
    for (i, &b) in poly.iter().enumerate() {
        let a = poly[(i + poly.len() - 1) % poly.len()];
        match (inside(a), inside(b)) {
            (true, true) => out.push(b),
            (true, false) => out.push(cross(a, b)),
            (false, true) => {
                out.push(cross(a, b));
                out.push(b);
            }
            (false, false) => {}
        }
    }
    out
}

/// The area of POLY inside the unit pixel at (X, Y).
fn area_in_pixel(poly: &[Pt], x: f64, y: f64) -> f64 {
    let at_x = |k: f64| {
        move |a: Pt, b: Pt| {
            let t = (k - a.0) / (b.0 - a.0);
            (k, a.1 + t * (b.1 - a.1))
        }
    };
    let at_y = |k: f64| {
        move |a: Pt, b: Pt| {
            let t = (k - a.1) / (b.1 - a.1);
            (a.0 + t * (b.0 - a.0), k)
        }
    };
    let mut p = poly.to_vec();
    p = cut(&p, |q| q.0 >= x, at_x(x));
    p = cut(&p, |q| q.0 <= x + 1.0, at_x(x + 1.0));
    p = cut(&p, |q| q.1 >= y, at_y(y));
    p = cut(&p, |q| q.1 <= y + 1.0, at_y(y + 1.0));
    if p.len() < 3 {
        return 0.0;
    }
    let mut s = 0.0;
    for (i, a) in p.iter().enumerate() {
        let b = p[(i + 1) % p.len()];
        s += a.0 * b.1 - b.0 * a.1;
    }
    (s / 2.0).abs()
}

#[test]
fn path_fill_matches_the_reference() {
    let poly: [Pt; 5] = [
        (10.3, 2.7),
        (30.6, 20.2),
        (22.5, 36.1),
        (12.1, 35.9),
        (3.4, 18.8),
    ];
    let pts: Vec<(f32, f32)> = poly.iter().map(|&(x, y)| (x as f32, y as f32)).collect();
    let path = Path::polygon(&pts);
    let area = Rect::new(Px(0), Px(0), Px(40), Px(40));
    let cov = fill_coverage(&path, area);
    assert_eq!(cov.len(), 40 * 40);
    let mut worst = 0i32;
    for y in 0..40 {
        for x in 0..40 {
            let want = (area_in_pixel(&poly, f64::from(x), f64::from(y)) * 255.0).round() as i32;
            let got = i32::from(cov[(y * 40 + x) as usize]);
            worst = worst.max((want - got).abs());
        }
    }
    assert!(worst <= 1, "the fill is {worst} levels off the reference");
}

#[test]
fn a_clip_bounds_the_prims_until_its_end() {
    let mut px = vec![0u32; 40 * 20];
    let full = Rect::new(Px(0), Px(0), Px(40), Px(20));
    let fill = 0xff10_2030;
    let prims = [
        Prim::Clip {
            id: 1,
            rect: Rect::new(Px(0), Px(0), Px(10), Px(20)),
            radius: 0.0,
        },
        Prim::Quad {
            id: 2,
            rect: full,
            radius: 0.0,
            fill,
        },
        Prim::Unclip { id: 3 },
        Prim::Quad {
            id: 4,
            rect: Rect::new(Px(30), Px(0), Px(10), Px(20)),
            radius: 0.0,
            fill,
        },
    ];
    let mut t = Target {
        px: &mut px,
        w: 40,
        h: 20,
        stride: 40,
        origin: (0, 0),
    };
    compose(&prims, &mut Atlases::default(), full, &mut t);
    let at = |x: usize| px[5 * 40 + x];
    assert_eq!(at(5), fill, "inside the clip");
    assert_eq!(at(20), 0, "the clip let a prim draw past it");
    assert_eq!(at(35), fill, "a prim after the clip's end was clipped");
}
