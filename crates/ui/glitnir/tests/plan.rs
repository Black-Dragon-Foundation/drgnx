//! The render plan (`glitnir::plan`): which unit brings each change to the screen, promotion and demotion on a virtual
//! clock, and the layers' legs sampled on the presented clock.
//! test-pattern: pure; time is a `stund::Manual` the test moves.

use glitnir::ease::Curve;
use glitnir::geom::Rect;
use glitnir::layer::LayerId;
use glitnir::motion::{CrossFade, Item, Kind, Layers, Leg, MotionMode, MotionSpec};
use glitnir::plan::{Change, CostModel, Device, Effect, GpuMode, Plan, Unit};
use kvardi::Px;
use std::sync::Arc;
use std::time::Duration;

const L: LayerId = LayerId(3);
/// A 120 Hz frame.
const FRAME: Duration = Duration::from_micros(8_333);

/// A model like a laptop's: 0.5 ns a pixel, 400 ns a glyph, 2 ns a path pixel; the GPU 2 µs a primitive, 0.05 ns an
/// uploaded byte, 30 ms to wake.
fn model() -> CostModel {
    CostModel {
        a: 0.5,
        b: 400.0,
        c: 2.0,
        d: 2_000.0,
        u: 0.05,
        wake_cost: 30_000_000.0,
    }
}

fn plan() -> (Plan, stund::Manual) {
    let clock = stund::Manual::default();
    let p = Plan::new(model(), Arc::new(clock.clone()));
    (p, clock)
}

fn change(damaged_px: u64, glyphs: u32) -> Change {
    Change {
        layer: L,
        props_only: false,
        damaged_px,
        glyphs,
        path_px: 0,
        prims: 4,
        effect: None,
        animated: false,
    }
}

#[test]
fn props_only_changes_compose() {
    let (mut p, _clock) = plan();
    p.set_compositor_moves(true);
    let scroll = Change {
        props_only: true,
        ..change(0, 0)
    };
    assert_eq!(p.decide(&scroll, FRAME), Unit::Compose);
    // no OS compositor and no device awake: a CPU shift, not a raster of the layer
    p.set_compositor_moves(false);
    assert_eq!(p.decide(&scroll, FRAME), Unit::Compose);
    assert_eq!(p.redraw_px(L), 0, "a scroll rastered");
}

#[test]
fn small_text_damage_stays_on_the_cpu() {
    let (mut p, _clock) = plan();
    p.set_device(Device {
        awake: true,
        available: true,
    });
    // one edited line: 1,200 x 20 px and 40 glyphs is about 28 µs on the CPU, far under half a frame
    assert_eq!(p.decide(&change(1_200 * 20, 40), FRAME), Unit::Cpu);
    assert_eq!(p.wakes(), 0);
}

#[test]
fn a_costly_change_never_wakes_the_device() {
    // spec §14.4: the device is made on the first promotion only. A change that the awake GPU would draw faster
    // (a whole 4K window at 40 ns a pixel, more than the wake) is the CPU's while the device sleeps.
    let mut p = Plan::new(
        CostModel { a: 40.0, ..model() },
        Arc::new(stund::Manual::default()),
    );
    p.set_device(Device {
        awake: false,
        available: true,
    });
    let whole = change(3_840 * 2_160, 0);
    assert_eq!(p.decide(&whole, FRAME), Unit::Cpu);
    assert_eq!(p.wakes(), 0, "a one-off change woke the device");
    // an awake device takes it on the cost path
    p.set_device(Device {
        awake: true,
        available: true,
    });
    assert_eq!(p.decide(&whole, FRAME), Unit::Gpu);
}

#[test]
fn promotion_after_three_frames_demotion_after_500ms() {
    let (mut p, clock) = plan();
    p.set_device(Device {
        awake: true,
        available: true,
    });
    let anim = Change {
        animated: true,
        ..change(400 * 300, 0)
    };
    for n in 1..=2 {
        assert_eq!(p.decide(&anim, FRAME), Unit::Cpu, "frame {n}");
        assert!(!p.promoted(L), "promoted after {n} frames");
        clock.advance(FRAME);
    }
    assert_eq!(p.decide(&anim, FRAME), Unit::Gpu, "frame 3");
    assert!(p.promoted(L));
    assert!(
        p.next_due().is_some(),
        "a promoted layer waits for its demotion"
    );
    clock.advance(Duration::from_millis(499));
    assert_eq!(p.decide(&change(100, 0), FRAME), Unit::Gpu);
    // 500 ms without a change from the last one
    clock.advance(Duration::from_millis(500));
    assert_eq!(p.decide(&change(100, 0), FRAME), Unit::Cpu);
    assert!(!p.promoted(L), "still promoted after 500 ms");
    assert_eq!(p.next_due(), None, "a timer runs with nothing promoted");
}

#[test]
fn a_demotion_costs_no_redraw() {
    let (mut p, clock) = plan();
    p.set_device(Device {
        awake: true,
        available: true,
    });
    let anim = Change {
        animated: true,
        ..change(400 * 300, 0)
    };
    for _ in 0..5 {
        p.decide(&anim, FRAME);
        clock.advance(FRAME);
    }
    assert!(p.promoted(L));
    clock.advance(Duration::from_millis(600));
    assert_eq!(p.decide(&change(64, 0), FRAME), Unit::Cpu);
    assert_eq!(
        p.redraw_px(L),
        0,
        "the demotion rastered more than its damage"
    );
}

#[test]
fn an_effect_that_cannot_hold_the_rate_lands_at_once() {
    let (mut p, _clock) = plan();
    // no device: a blur of 24 px over the whole layer would take 4 frames on the CPU
    p.set_device(Device {
        awake: false,
        available: false,
    });
    let blur = Change {
        effect: Some(Effect {
            radius: 24.0,
            area: 1.0,
        }),
        animated: true,
        ..change(1_600 * 1_000, 0)
    };
    assert_eq!(p.decide(&blur, FRAME), Unit::Cpu);
    assert_eq!(p.effects_dropped(), 1, "the effect ran anyway");
    // with a device, the effect runs on the GPU
    p.set_device(Device {
        awake: true,
        available: true,
    });
    assert_eq!(p.decide(&blur, FRAME), Unit::Gpu);
    assert_eq!(p.effects_dropped(), 1);
}

#[test]
fn render_gpu_never_never_wakes_the_device() {
    let (mut p, clock) = plan();
    p.set_mode(GpuMode::Never);
    p.set_device(Device {
        awake: false,
        available: true,
    });
    let blur = Change {
        effect: Some(Effect {
            radius: 24.0,
            area: 1.0,
        }),
        animated: true,
        ..change(800 * 600, 0)
    };
    for _ in 0..10 {
        assert_ne!(p.decide(&blur, FRAME), Unit::Gpu);
        clock.advance(FRAME);
    }
    assert_eq!(p.wakes(), 0);
    assert!(!p.promoted(L));
    // auto wakes it for the same change
    p.set_mode(GpuMode::Auto);
    p.decide(&blur, FRAME);
    assert_eq!(p.wakes(), 1, "auto did not ask for the device");
}

#[test]
fn the_cost_model_reads_back_its_stored_form() {
    let m = model();
    assert_eq!(CostModel::from_text(&m.to_text()), Some(m));
    assert_eq!(CostModel::from_text("a = 1\n"), None, "a partial model");
    assert!(m.cpu(1_000, 10, 0) > 0.0 && m.gpu(4_000, 2, true) > m.gpu(4_000, 2, false));
}

fn spec(ms: u64) -> MotionSpec {
    let leg = Leg {
        kind: Kind::Fade,
        duration_ns: ms * 1_000_000,
        curve: Curve::LINEAR,
    };
    MotionSpec {
        show: leg,
        hide: leg,
    }
}

#[test]
fn a_leg_is_sampled_on_the_presented_clock() {
    // one window draws a frame every 1 ms, the other every 7 ms; at the same presented times they agree
    let ms = 1_000_000u64;
    let (mut fast, mut slow) = (Layers::default(), Layers::default());
    for l in [&mut fast, &mut slow] {
        l.request(1, spec(100), true);
        l.commit(10 * ms);
    }
    let mut seen = Vec::new();
    for t in (10..130).step_by(1) {
        let fs = fast.sample(1, t * ms);
        if t % 7 == 0 {
            let ss = slow.sample(1, t * ms);
            assert_eq!(fs, ss, "at {t} ms");
        }
        seen.push(fs.map(|s| s.opacity));
    }
    assert_eq!(fast.sample(1, 60 * ms).map(|s| s.opacity), Some(0.5));
    assert!(seen.iter().all(Option::is_some));
}

#[test]
fn a_hidden_floating_layer_stays_until_its_leg_ends() {
    let ms = 1_000_000u64;
    let mut l = Layers::default();
    l.request(4, spec(80), true);
    l.commit(0);
    l.request(4, spec(80), false);
    l.commit(200 * ms);
    assert!(l.running(250 * ms));
    assert!(
        l.sample(4, 250 * ms).is_some(),
        "the ghost went before its leg ended"
    );
    assert!(l.reap(250 * ms).is_empty());
    assert_eq!(l.reap(281 * ms), vec![4]);
    assert_eq!(l.sample(4, 281 * ms), None);
    assert!(!l.running(281 * ms));
}

fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rect::new(Px(x), Px(y), Px(w), Px(h))
}

#[test]
fn a_layout_change_cross_fades_moved_entering_and_exiting_items() {
    let ms = 1_000_000u64;
    let old = [
        Item {
            id: 1,
            rect: rect(0, 0, 100, 20),
        },
        Item {
            id: 2,
            rect: rect(0, 20, 100, 20),
        },
    ];
    let new = [
        Item {
            id: 1,
            rect: rect(0, 40, 100, 20),
        },
        Item {
            id: 3,
            rect: rect(0, 0, 100, 40),
        },
    ];
    let f = CrossFade::new(&old, &new, 0, 100 * ms, Curve::LINEAR, MotionMode::Smooth);
    let mid = f.at(50 * ms);
    let get = |id| mid.iter().find(|(i, _, _)| *i == id).copied();
    assert_eq!(
        get(1).map(|(_, r, o)| (r.y, o)),
        Some((20, 1.0)),
        "the moved item"
    );
    assert_eq!(get(3).map(|(_, _, o)| o), Some(0.5), "the entering item");
    assert_eq!(
        get(2).map(|(_, r, o)| (r.y, o)),
        Some((20, 0.5)),
        "the exiting item"
    );
    assert!(!f.done(50 * ms) && f.done(100 * ms));
    let end = f.at(100 * ms);
    assert_eq!(
        end.iter()
            .map(|(i, r, o)| (*i, r.y, *o))
            .collect::<Vec<_>>(),
        vec![(1, 40, 1.0), (3, 0, 1.0)]
    );
    // reduced: the new layout at once
    let r = CrossFade::new(&old, &new, 0, 100 * ms, Curve::LINEAR, MotionMode::Reduced);
    assert!(r.done(0));
    assert_eq!(r.at(0).len(), 2);
}
