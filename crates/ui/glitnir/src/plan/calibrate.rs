//! The first start's calibration: a few small CPU rasters on the work pool, timed, within a budget.
//!
//! Three probes, each given a sixth of the budget and repeated while it lasts; the fastest repeat counts (the others
//! met a cold cache or a preemption):
//! - `a`: a 64 x 64 opaque quad composed (row fills), per pixel;
//! - `b`: a glyph's blend, a 12 x 14 coverage block over a row of text, per glyph;
//! - `c`: a disc of the same size, all of it corner (anti-aliased edge coverage, as a path's), per pixel.
//!
//! The GPU's terms keep the defaults until the device has run ([`super::Plan::observe`] corrects them).

use super::CostModel;
use crate::atlas::Atlases;
use crate::geom::Rect;
use crate::prim::{Prim, Target, compose, over};
use kvardi::Px;
use std::time::Duration;

/// The probes' canvas side.
const SIDE: i32 = 64;

/// The cost model of this machine, measured on POOL within BUDGET (5 ms at the first start).
pub fn calibrate(pool: &saman::Executor, budget: Duration) -> CostModel {
    let task = pool.spawn("glitnir:calibrate", async move { measure(budget) });
    pool.block_on(task).unwrap_or_default()
}

/// The probes on this thread.
fn measure(budget: Duration) -> CostModel {
    // three probes in half the budget: the spawn, the wait and the caller's write keep the rest
    let share = budget / 6;
    let mut px = vec![0u32; (SIDE * SIDE) as usize];
    let mut atlases = Atlases::default();
    let fill = 0xff20_2428;
    let full = Rect::new(Px(0), Px(0), Px(SIDE), Px(SIDE));
    let mut quad = |radius: f32| {
        let prims = [Prim::Quad {
            id: 1,
            rect: full,
            radius,
            fill,
        }];
        let mut t = Target {
            px: &mut px,
            w: SIDE,
            h: SIDE,
            stride: SIDE as usize,
            origin: (0, 0),
        };
        compose(&prims, &mut atlases, full, &mut t);
    };
    let n = f64::from(SIDE * SIDE);
    let a = fastest(share, || quad(0.0)) / n;
    // the four corners cover the canvas: no pixel is a row fill's
    let c = fastest(share, || quad(SIDE as f32 / 2.0)) / n;
    let mut row = vec![0xffff_ffffu32; 12 * 14];
    let b = fastest(share, || {
        for (i, p) in row.iter_mut().enumerate() {
            *p = over(*p, fill, (i as u32 * 37) & 0xff);
        }
    });
    CostModel {
        a: a.max(f64::MIN_POSITIVE),
        b: b.max(f64::MIN_POSITIVE),
        c: c.max(f64::MIN_POSITIVE),
        ..CostModel::default()
    }
}

/// The fastest run of F, in ns, of as many as SHARE allows (one at least).
fn fastest(share: Duration, mut f: impl FnMut()) -> f64 {
    let start = stund::Instant::now();
    let mut best = f64::MAX;
    loop {
        let t = stund::Instant::now();
        f();
        best = best.min(t.elapsed().as_nanos() as f64);
        if start.elapsed() >= share {
            return best;
        }
    }
}
