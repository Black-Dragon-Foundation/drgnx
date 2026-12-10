//! The render plan's oracle (spec §17, "oracle"): each frame of a mixed script is drawn on both units, and the unit the
//! plan chose is wrong when the other one was faster. Bar: wrong in ≤ 10 % of the frames. The plan starts from this
//! machine's calibration and learns from each frame it drew (`Plan::observe`), as the app's does. The device is
//! awake for the whole script, so the choice is the cost model's alone (a wake is `ui_gpu_effect`'s).

mod common;

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use glitnir::atlas::Atlases;
use glitnir::frames;
use glitnir::geom::Rect;
use glitnir::layer::LayerId;
use glitnir::plan::{Change, Device, Plan, Unit, calibrate::calibrate};
use glitnir::prim::{Prim, Target, compose};
use kvardi::{Px, Scale};
use logi::Gpu;
use mot::Theme;

const W: i32 = 1920;
const H: i32 = 1080;
const FRAME: Duration = Duration::from_micros(8_333);
const FRAMES: usize = 400;

/// Frame N's quads: a caret, a row of chips, a panel's fill, a page of rounded cards, or a full-window fill. glitnir
/// builds them (the primitives' owner, `docs/develop/standards/lists-views.md`): the fills are its window base at a
/// size, the chips and cards its cards' surfaces (their shadows and hairlines left out: the GPU path draws quads).
fn scene(n: usize, theme: &Theme, scale: &Scale) -> Vec<Prim> {
    let surfaces = |cards: Vec<(u64, Rect)>| -> Vec<Prim> {
        frames::build(&cards, None, theme, scale)
            .into_iter()
            .filter(|p| {
                let Prim::Quad { .. } = p else {
                    return false;
                };
                true
            })
            .collect()
    };
    match n % 5 {
        0 => vec![frames::background(1, (2, 20), theme)],
        1 => surfaces(
            (0..12)
                .map(|i| (i, Rect::new(Px(20 + i as i32 * 90), Px(40), Px(80), Px(24))))
                .collect(),
        ),
        2 => vec![frames::background(1, (480, H), theme)],
        3 => surfaces(
            (0..200)
                .map(|i| {
                    let (cx, cy) = ((i % 20) as i32, (i / 20) as i32);
                    (i, Rect::new(Px(cx * 96), Px(cy * 108), Px(88), Px(100)))
                })
                .collect(),
        ),
        _ => vec![frames::background(1, (W, H), theme)],
    }
}

/// The plan's view of QUADS: their area, the rounded ones' area as path pixels, and their count.
fn change(quads: &[Prim]) -> Change {
    let (mut px, mut path) = (0u64, 0u64);
    for p in quads {
        if let Prim::Quad { rect, radius, .. } = p {
            let a = (rect.w.max(0) as u64) * (rect.h.max(0) as u64);
            px += a;
            if *radius > 0.0 {
                path += a;
            }
        }
    }
    Change {
        layer: LayerId(1),
        props_only: false,
        damaged_px: px.min((W * H) as u64),
        glyphs: 0,
        path_px: path,
        prims: quads.len() as u32,
        effect: None,
        animated: false,
    }
}

/// The time F took, in ms (the real clock).
fn ms<R>(f: impl FnOnce() -> R) -> (R, f64) {
    let t = stund::real::Instant::now();
    let r = f();
    (r, t.elapsed().as_secs_f64() * 1_000.0)
}

/// The window's buffer PX as a target.
fn target(px: &mut [u32]) -> Target<'_> {
    Target {
        px,
        w: W,
        h: H,
        stride: W as usize,
        origin: (0, 0),
    }
}

fn main() -> ExitCode {
    // the bench's own thread, which no runtime owns: it takes the blocking token
    saman::entry(run).expect("main takes the blocking token")
}

fn run(tk: &saman::Blocking) -> ExitCode {
    let mut b = common::Bench::new("plan_oracle");
    let pool = Arc::new(saman::Executor::new(2).expect("the work pool"));
    let clock: Arc<dyn stund::Provider> = Arc::new(common::Real);
    let mut g = Gpu::new(
        pool.clone(),
        clock.clone(),
        Arc::new(tidindi::Notices::new()),
    );
    g.wake();
    if !g.wait_ready(tk, Duration::from_secs(60)) {
        b.bar("no_device", 1.0, 0.0);
        return b.finish(tk);
    }
    let mut plan = Plan::new(calibrate(&pool, Duration::from_millis(5)), clock);
    plan.set_device(Device {
        awake: true,
        available: true,
    });
    let full = Rect::new(Px(0), Px(0), Px(W), Px(H));
    let mut atlases = Atlases::default();
    let mut px = vec![0u32; (W * H) as usize];
    // one frame on each unit first: the first GPU run compiles and uploads, which no frame pays again
    let theme = Theme::builtin().remove(0);
    let scale = Scale::default();
    let warm = scene(4, &theme, &scale);
    if g.raster(tk, &warm, &mut target(&mut px)).is_err() {
        b.bar("gpu_failed", 1.0, 0.0);
        return b.finish(tk);
    }
    compose(&warm, &mut atlases, full, &mut target(&mut px));
    let (mut wrong, mut drawn) = (0usize, 0usize);
    let (mut on_gpu, mut failed) = (0usize, 0usize);
    for n in 0..FRAMES {
        let quads = scene(n, &theme, &scale);
        let unit = plan.decide(&change(&quads), FRAME);
        let (_, cpu) = ms(|| compose(&quads, &mut atlases, full, &mut target(&mut px)));
        let (r, gpu) = ms(|| g.raster(tk, &quads, &mut target(&mut px)));
        if r.is_err() {
            failed += 1;
            continue;
        }
        let best = if gpu < cpu { Unit::Gpu } else { Unit::Cpu };
        drawn += 1;
        if unit == Unit::Gpu {
            on_gpu += 1;
        }
        if unit != best {
            wrong += 1;
        }
        let took = if unit == Unit::Gpu { gpu } else { cpu };
        plan.observe(unit, Duration::from_secs_f64(took / 1_000.0));
    }
    b.metric("frames", drawn as f64);
    b.metric("on_gpu", on_gpu as f64);
    b.bar("gpu_failures", failed as f64, 0.0);
    b.bar("wrong_share", wrong as f64 / drawn.max(1) as f64, 0.10);
    b.finish(tk)
}
