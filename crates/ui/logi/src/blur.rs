//! The backdrop blur on the GPU, pass for pass as `glitnir::blur::Backdrop` runs it on the CPU: the 4x4 average,
//! three boxes across and three down at ¼ resolution (the edges repeat), then the bilinear lookup of the region. The
//! integer arithmetic is the same, so the pixels are too.

use crate::device::{Dev, Kernel, Params, Step, Words};
use glitnir::blur::{box_inverse, geometry};
use glitnir::geom::Rect;

/// REGION of SRC (`size`, rows of `stride` words) blurred at σ SIGMA device px, into OUT (the region's rows, packed).
pub(crate) fn blur(
    dev: &Dev,
    src: &[u32],
    stride: usize,
    size: (i32, i32),
    region: Rect,
    sigma: f32,
    out: &mut [u32],
) -> Result<(), String> {
    let Some(g) = geometry(size, region, sigma) else {
        out.fill(0);
        return Ok(());
    };
    let a = g.area;
    // the source pixels the area holds; past the source's right and bottom edges the kernel repeats the edge
    let have_w = a.w.min(size.0 - a.x) as usize;
    let have_h = a.h.min(size.1 - a.y) as usize;
    let mut up = Vec::with_capacity(have_w * have_h);
    for y in 0..have_h {
        up.extend_from_slice(&src[(a.y as usize + y) * stride + a.x as usize..][..have_w]);
    }
    let (wc, hc) = ((a.w / 4) as usize, (a.h / 4) as usize);
    let [r0, r1, r2] = g.radii;
    let reach = r0 + r1 + r2;
    let long = wc + 2 * (r1 + r2);
    let short = wc + 2 * r2;
    let tall = hc + 2 * (r1 + r2);
    let low = hc + 2 * r2;

    let source = dev.words(up.len(), Some(&up));
    let cells = dev.words(wc * hc, None);
    let h1 = dev.words(long * hc, None);
    let h2 = dev.words(short * hc, None);
    let h3 = dev.words(wc * hc, None);
    let v1 = dev.words(wc * tall, None);
    let v2 = dev.words(wc * low, None);
    let image = dev.words(wc * hc, None);
    let (rw, rh) = (region.w as usize, region.h as usize);
    let sampled = dev.words(rw * rh, None);

    let size_of = |w: usize, h: usize, ow: usize, oh: usize| Params {
        w_in: w as u32,
        h_in: h as u32,
        w_out: ow as u32,
        h_out: oh as u32,
        ..Params::default()
    };
    let steps = [
        Step {
            kernel: Kernel::Down,
            params: size_of(have_w, have_h, wc, hc),
            src: &source,
            dst: &cells,
            quads: None,
        },
        boxed(
            Kernel::BoxX,
            size_of(wc, hc, long, hc),
            reach,
            r0,
            &cells,
            &h1,
        ),
        boxed(Kernel::BoxX, size_of(long, hc, short, hc), 0, r1, &h1, &h2),
        boxed(Kernel::BoxX, size_of(short, hc, wc, hc), 0, r2, &h2, &h3),
        boxed(Kernel::BoxY, size_of(wc, hc, wc, tall), reach, r0, &h3, &v1),
        boxed(Kernel::BoxY, size_of(wc, tall, wc, low), 0, r1, &v1, &v2),
        boxed(Kernel::BoxY, size_of(wc, low, wc, hc), 0, r2, &v2, &image),
        Step {
            kernel: Kernel::Sample,
            params: Params {
                ox: region.x - a.x,
                oy: region.y - a.y,
                ..size_of(wc, hc, rw, rh)
            },
            src: &image,
            dst: &sampled,
            quads: None,
        },
    ];
    dev.run(&steps, &sampled, &mut out[..rw * rh])
}

/// A box pass of radius R from S into D, its output 0 reading input `-off` (the edge repeats before it).
fn boxed<'a>(
    kernel: Kernel,
    p: Params,
    off: usize,
    r: usize,
    s: &'a Words,
    d: &'a Words,
) -> Step<'a> {
    Step {
        kernel,
        params: Params {
            off: -(off as i32),
            r: r as u32,
            inv: if r == 0 { 0 } else { box_inverse(r) },
            ..p
        },
        src: s,
        dst: d,
        quads: None,
    }
}
