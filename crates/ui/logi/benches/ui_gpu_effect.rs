//! The GPU effect (spec §17, "GPU"): the palette's 300 ms blur-in with `ui.motion = smooth`, at 120 Hz, over a page of
//! text. The plan asks for the device at the effect's first frame (the CPU draws until it is ready), the blur runs on
//! the GPU, the layer is demoted once the effect has ended, and the device is gone 2 s after the last GPU work. Bars:
//! GPU frames ≥ 1 (counted as frames short of one), no layer still promoted, the device gone ≤ 2 s after its last
//! work. Time is a `stund::Manual` the bench moves a frame at a time; the device's work is real.

mod common;

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use glitnir::geom::Rect;
use glitnir::layer::LayerId;
use glitnir::plan::{Change, CostModel, Device, Effect, Plan, Unit};
use kvardi::Px;
use logi::{Gpu, State};
use stund::Provider;

const FRAME: Duration = Duration::from_micros(8_333);
/// The blur-in: 300 ms.
const EFFECT: Duration = Duration::from_millis(300);
const LAYER: LayerId = LayerId(7);
const W: i32 = 960;
const H: i32 = 600;

fn main() -> ExitCode {
    // the bench's own thread, which no runtime owns: it takes the blocking token
    saman::entry(run).expect("main takes the blocking token")
}

fn run(tk: &saman::Blocking) -> ExitCode {
    let mut b = common::Bench::new("ui_gpu_effect");
    let clock = stund::Manual::default();
    let pool = Arc::new(saman::Executor::new(2).expect("the work pool"));
    let mut g = Gpu::new(
        pool,
        Arc::new(clock.clone()),
        Arc::new(tidindi::Notices::new()),
    );
    let mut plan = Plan::new(CostModel::default(), Arc::new(clock.clone()));
    // a page of text under the palette
    let mut page = vec![0xffff_ffffu32; (W * H) as usize];
    for y in 0..H {
        for x in 0..W {
            if y % 18 < 10 && (x / 3 + y / 18) % 7 < 4 {
                page[(y * W + x) as usize] = 0xff20_2428;
            }
        }
    }
    let region = Rect::new(Px(160), Px(80), Px(640), Px(400));
    let mut out = vec![0u32; (region.w * region.h) as usize];
    let frames = (EFFECT.as_nanos() / FRAME.as_nanos()) as usize;
    let (mut on_gpu, mut failed) = (0usize, 0usize);
    let mut last_gpu = None;
    for n in 0..frames {
        plan.set_device(Device {
            awake: g.ready(tk),
            available: !matches!(g.state(tk), State::Off { .. }),
        });
        let t = (n + 1) as f32 / frames as f32;
        let change = Change {
            layer: LAYER,
            props_only: false,
            damaged_px: (region.w * region.h) as u64,
            glyphs: 0,
            path_px: 0,
            prims: 1,
            effect: Some(Effect {
                radius: 12.0 * t,
                area: 0.45,
            }),
            animated: true,
        };
        let before = plan.wakes();
        let unit = plan.decide(&change, FRAME);
        if plan.wakes() > before {
            g.wake();
            // the frames go on while the device is made; the measured gate waits for it here, as a real frame loop
            // would see it ready a few frames later
            if !g.wait_ready(tk, Duration::from_secs(60)) {
                b.bar("no_device", 1.0, 0.0);
                return b.finish(tk);
            }
        }
        if unit == Unit::Gpu {
            let image = logi::Image {
                px: &page,
                stride: W as usize,
                size: (W, H),
            };
            match g.blur(tk, image, region, 12.0 * t, &mut out) {
                Ok(()) => {
                    on_gpu += 1;
                    last_gpu = Some(clock.now());
                }
                Err(_) => failed += 1,
            }
        }
        g.tick(tk);
        clock.advance(FRAME);
    }
    // the effect is over: the palette stands still; only its caret changes now and then
    let mut gone_after = None;
    let mut promoted = true;
    for _ in 0..(3 * 120) {
        plan.set_device(Device {
            awake: g.ready(tk),
            available: true,
        });
        let change = Change {
            layer: LAYER,
            props_only: false,
            damaged_px: 2 * 20,
            glyphs: 0,
            path_px: 0,
            prims: 1,
            effect: None,
            animated: false,
        };
        plan.decide(&change, FRAME);
        promoted = plan.promoted(LAYER);
        g.tick(tk);
        if gone_after.is_none()
            && *g.state(tk) == State::Asleep
            && let Some(at) = last_gpu
        {
            gone_after = Some(clock.now().saturating_sub(at));
        }
        clock.advance(FRAME);
    }
    b.metric("frames", frames as f64);
    b.metric("gpu_frames", on_gpu as f64);
    b.bar("gpu_failures", failed as f64, 0.0);
    b.bar(
        "gpu_frames_short",
        1usize.saturating_sub(on_gpu) as f64,
        0.0,
    );
    b.bar("promoted_after", if promoted { 1.0 } else { 0.0 }, 0.0);
    b.bar(
        "device_gone_s",
        gone_after.map_or(f64::INFINITY, |d| d.as_secs_f64()),
        2.0 + FRAME.as_secs_f64(),
    );
    b.finish(tk)
}
