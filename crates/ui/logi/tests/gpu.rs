//! The transient GPU path on lavapipe (the check image's software Vulkan): no device until the plan promotes a layer,
//! none 2 s after the last work, the blur equal to the CPU kernel's, and a failure that turns the GPU off once.
//! test-pattern: real device (lavapipe); time is a `stund::Manual` the test moves.

use glitnir::blur::Backdrop;
use glitnir::geom::Rect;
use glitnir::layer::LayerId;
use glitnir::plan::{Change, CostModel, Device, Plan, Unit};
use glitnir::prim::{Prim, Target};
use kvardi::Px;
use logi::{Gpu, State};
use std::sync::Arc;
use std::time::Duration;

const FRAME: Duration = Duration::from_micros(8_333);

fn gpu() -> (Gpu, stund::Manual, Arc<tidindi::Notices>) {
    let clock = stund::Manual::default();
    let notices = Arc::new(tidindi::Notices::new());
    let g = Gpu::new(
        Arc::new(saman::Executor::new(1).unwrap()),
        Arc::new(clock.clone()),
        notices.clone(),
    );
    (g, clock, notices)
}

fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rect::new(Px(x), Px(y), Px(w), Px(h))
}

/// Quads to draw: the flash-damage tint's (glitnir builds them; no primitive is built outside the view layer).
fn quad() -> Vec<Prim> {
    glitnir::plan::flash::prims(&[rect(4, 4, 56, 24)], Unit::Gpu, &mot::Theme::builtin()[0])
}

fn draw(b: &saman::Blocking, g: &mut Gpu) -> villa::Result<Vec<u32>> {
    let mut px = vec![0u32; 64 * 32];
    let mut t = Target {
        px: &mut px,
        w: 64,
        h: 32,
        stride: 64,
        origin: (0, 0),
    };
    g.raster(b, &quad(), &mut t)?;
    Ok(px)
}

#[test]
fn no_device_until_the_first_promotion() {
    saman::entry(|b| {
        let (mut g, clock, _) = gpu();
        let model = CostModel {
            a: 0.5,
            b: 400.0,
            c: 2.0,
            d: 2_000.0,
            u: 0.05,
            wake_cost: 30_000_000.0,
        };
        let mut plan = Plan::new(model, Arc::new(clock.clone()));
        let change = Change {
            layer: LayerId(1),
            props_only: false,
            damaged_px: 400 * 300,
            glyphs: 0,
            path_px: 0,
            prims: 4,
            effect: None,
            animated: true,
        };
        let mut woke_at = None;
        for frame in 1..=4 {
            plan.set_device(Device {
                awake: g.ready(b),
                available: true,
            });
            let before = plan.wakes();
            let u = plan.decide(&change, FRAME);
            if plan.wakes() > before {
                g.wake();
                woke_at.get_or_insert(frame);
            }
            if frame < 3 {
                assert_eq!(*g.state(b), State::Asleep, "a device at frame {frame}");
                assert_ne!(u, Unit::Gpu);
            }
            g.tick(b);
            clock.advance(FRAME);
        }
        assert_eq!(
            woke_at,
            Some(3),
            "the device was not asked for at the promotion"
        );
        assert_ne!(*g.state(b), State::Asleep);
    })
    .unwrap();
}

#[test]
fn the_device_is_gone_2s_after_the_last_gpu_work() {
    saman::entry(|b| {
        let (mut g, clock, _) = gpu();
        g.wake();
        assert!(
            g.wait_ready(b, Duration::from_secs(30)),
            "no device: {:?}",
            g.state(b)
        );
        draw(b, &mut g).unwrap();
        clock.advance(Duration::from_millis(1_900));
        g.tick(b);
        assert_eq!(*g.state(b), State::Ready, "gone before 2 s");
        draw(b, &mut g).unwrap();
        clock.advance(Duration::from_millis(1_999));
        g.tick(b);
        assert_eq!(*g.state(b), State::Ready, "the last work did not count");
        clock.advance(Duration::from_millis(2));
        g.tick(b);
        assert_eq!(
            *g.state(b),
            State::Asleep,
            "still there 2 s after the last work"
        );
    })
    .unwrap();
}

#[test]
fn gpu_blur_matches_the_cpu_kernel_within_2_levels() {
    saman::entry(|b2| {
        // a page of text, 256 x 200, blurred under the palette (σ 12 device px)
        let (w, h) = (256i32, 200i32);
        let mut src = vec![0xffff_ffffu32; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                if y % 18 < 10 && (x / 3 + y / 18) % 7 < 4 {
                    src[(y * w + x) as usize] = 0xff20_2428;
                }
            }
        }
        let region = rect(40, 30, 176, 140);
        let mut cpu = Backdrop::new();
        cpu.update(&src, w as usize, (w, h), region, 12.0, 1.0, &[]);
        let mut want = vec![0u32; (region.w * region.h) as usize];
        for r in 0..region.h {
            let row = &mut want[(r * region.w) as usize..][..region.w as usize];
            cpu.sample_row(region.y + r, region.x, row);
        }
        let (mut g, _, _) = gpu();
        g.wake();
        assert!(
            g.wait_ready(b2, Duration::from_secs(30)),
            "no device: {:?}",
            g.state(b2)
        );
        let mut got = vec![0u32; want.len()];
        let image = logi::Image {
            px: &src,
            stride: w as usize,
            size: (w, h),
        };
        g.blur(b2, image, region, 12.0, &mut got).unwrap();
        let worst = want
            .iter()
            .zip(&got)
            .flat_map(|(a, b)| {
                (0..4).map(move |c| ((a >> (c * 8)) & 0xff).abs_diff((b >> (c * 8)) & 0xff))
            })
            .max()
            .unwrap();
        assert!(worst <= 2, "the GPU blur is {worst} levels off the CPU's");
    })
    .unwrap();
}

#[test]
fn a_device_failure_disables_the_gpu_with_one_notice() {
    saman::entry(|b| {
        let (mut g, _, notices) = gpu();
        g.wake();
        assert!(
            g.wait_ready(b, Duration::from_secs(30)),
            "no device: {:?}",
            g.state(b)
        );
        g.lose_device();
        assert!(draw(b, &mut g).is_err(), "a lost device drew");
        assert!(matches!(g.state(b), State::Off { .. }), "{:?}", g.state(b));
        // the GPU stays off: no new device, no second notice
        g.wake();
        assert!(draw(b, &mut g).is_err());
        assert!(matches!(g.state(b), State::Off { .. }));
        assert_eq!(notices.len(), 1);
        let rows = notices.window(0, tidindi::RING).entries;
        assert!(
            rows.iter().all(|r| r.count == 1),
            "the notice was posted again"
        );
    })
    .unwrap();
}

#[test]
fn the_first_frame_never_waits_for_the_device() {
    saman::entry(|b| {
        // The pool's one worker is held while `wake` runs, so the device cannot be made on the pool: a `wake` that made it
        // on the caller's thread is ready at once. No wall-clock bound: a loaded machine pauses a thread, it does not wait.
        let pool = Arc::new(saman::Executor::new(1).expect("the work pool"));
        let mut g = Gpu::new(
            pool.clone(),
            Arc::new(stund::Manual::default()),
            Arc::new(tidindi::Notices::new()),
        );
        let (started, on) = std::sync::mpsc::channel();
        // the pool's worker waits (with no token: it is held in sync work on purpose) until the test lets it go
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let _hold = pool.spawn("test:hold", async move {
            saman::delivered(started.send(()), "the test");
            saman::delivered(saman::recv_held(&gate), "the test lets the worker go");
        });
        saman::recv(b, &on).expect("the hold never started");
        g.wake();
        assert!(!g.ready(b), "a device was made inside wake");
        assert_eq!(*g.state(b), State::Waking);
        // until it is ready, a raster is refused and the CPU draws
        assert!(draw(b, &mut g).is_err());
        saman::delivered(release.send(()), "the worker is waiting");
        assert!(
            g.wait_ready(b, Duration::from_secs(30)),
            "no device once the pool was free: {:?}",
            g.state(b)
        );
    })
    .unwrap();
}
