//! Quads on the GPU: each pixel's coverage of each rounded rectangle, source-over in order, as `glitnir::prim`'s
//! compose gives it.

use crate::device::{Dev, Kernel, Params, QuadIn, Step};
use glitnir::prim::{Prim, Target};

/// PRIMS as the `quad` kernel reads them; `None` when one is not a quad (the caller draws the change on the CPU).
pub(crate) fn quads(prims: &[Prim]) -> Option<Vec<QuadIn>> {
    prims
        .iter()
        .map(|p| match p {
            Prim::Quad {
                rect, radius, fill, ..
            } => Some(QuadIn {
                x: rect.x,
                y: rect.y,
                w: rect.w,
                h: rect.h,
                radius: *radius,
                fill: *fill,
            }),
            _ => None,
        })
        .collect()
}

/// Draw Q over T: the target goes up, the kernel runs, and the pixels come back.
pub(crate) fn draw(dev: &Dev, q: &[QuadIn], t: &mut Target) -> Result<(), String> {
    let (w, h) = (t.w.max(0) as usize, t.h.max(0) as usize);
    if w == 0 || h == 0 || q.is_empty() {
        return Ok(());
    }
    let mut packed = vec![0u32; w * h];
    for (row, out) in packed.chunks_exact_mut(w).enumerate() {
        out.copy_from_slice(&t.px[row * t.stride..][..w]);
    }
    let src = dev.words(1, None);
    let dst = dev.words(w * h, Some(&packed));
    let qs = dev.quads(q);
    let step = Step {
        kernel: Kernel::Quad,
        params: Params {
            w_out: w as u32,
            h_out: h as u32,
            ox: t.origin.0,
            oy: t.origin.1,
            count: q.len() as u32,
            ..Params::default()
        },
        src: &src,
        dst: &dst,
        quads: Some(&qs),
    };
    dev.run(&[step], &dst, &mut packed)?;
    for (row, from) in packed.chunks_exact(w).enumerate() {
        t.px[row * t.stride..][..w].copy_from_slice(from);
    }
    Ok(())
}
