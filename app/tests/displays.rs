//! Displays, scale and zoom: the shell's records in, the windows' scales out (`drgnx::displays`, `drgnx::zoom`).
//! test-pattern: a sequence of records on two outputs at 1.0 and 1.5, the scale after each step.

use drgnx::displays::{Displays, ScaleChange};
use drgnx::frame::{App, Changed};
use drgnx::zoom::{SETTING, Step, ZoomAction};
use glitnir::prim::Prim;
use kvardi::{Level, Lp};
use serde_json::json;
use skel::event::{ConfigureEv, OutputEv, Record, ScaleEv, ShellEvent};

use crate::common;

const W: u64 = 7;
const A: u64 = 1;
const B: u64 = 2;

fn output(id: u64, x: i32, scale120: u32) -> OutputEv {
    OutputEv {
        id,
        x,
        y: 0,
        w: 1920,
        h: 1080,
        scale120,
        ..OutputEv::default()
    }
}

fn rec(window: u64, event: ShellEvent) -> Record {
    Record::new(event, window, 0)
}

/// Two displays side by side: A at 1.0, B at 1.5.
fn two_outputs() -> Vec<Record> {
    vec![
        rec(0, ShellEvent::OutputAdd(output(A, 0, 120))),
        rec(0, ShellEvent::OutputAdd(output(B, 1920, 180))),
    ]
}

fn feed(d: &mut Displays, recs: &[Record]) -> Vec<ScaleChange> {
    recs.iter().flat_map(|r| d.on_event(r)).collect()
}

/// A window W on display A.
fn on_a() -> Displays {
    let mut d = Displays::new().unwrap();
    feed(&mut d, &two_outputs());
    d.add_window(W, 120);
    feed(
        &mut d,
        &[rec(
            W,
            ShellEvent::EnterOutput(OutputEv {
                id: A,
                ..OutputEv::default()
            }),
        )],
    );
    d
}

/// The records of a crossing from A to B: it enters B, the compositor prefers 1.5, it leaves A.
fn cross_to_b() -> Vec<Record> {
    vec![
        rec(
            W,
            ShellEvent::EnterOutput(OutputEv {
                id: B,
                ..OutputEv::default()
            }),
        ),
        rec(W, ShellEvent::Scale(ScaleEv { scale120: 180 })),
        rec(
            W,
            ShellEvent::LeaveOutput(OutputEv {
                id: A,
                ..OutputEv::default()
            }),
        ),
    ]
}

fn cross_to_a() -> Vec<Record> {
    vec![
        rec(
            W,
            ShellEvent::EnterOutput(OutputEv {
                id: A,
                ..OutputEv::default()
            }),
        ),
        rec(W, ShellEvent::Scale(ScaleEv { scale120: 120 })),
        rec(
            W,
            ShellEvent::LeaveOutput(OutputEv {
                id: B,
                ..OutputEv::default()
            }),
        ),
    ]
}

fn zoom(level: Level, step: Step) -> ZoomAction {
    ZoomAction { level, step }
}

#[test]
fn a_window_moved_to_the_1_5_display_draws_hairlines_at_2px() {
    let mut d = on_a();
    let s = d.scale(W).unwrap();
    assert_eq!(Lp(1.0).to_px(&s).0, 1, "a hairline on the 1.0 display");
    feed(&mut d, &cross_to_b());
    let s = d.scale(W).unwrap();
    assert_eq!(s.output, 1.5);
    assert_eq!(Lp(1.0).to_px(&s).0, 2, "a hairline on the 1.5 display");
}

/// Wayland gives a display's scale as an integer (1.25 is 2 there): the window's scale is the one that the compositor
/// prefers for it.
#[test]
fn the_windows_scale_is_the_compositors_not_the_displays_rounded_one() {
    let mut d = Displays::new().unwrap();
    feed(&mut d, &[rec(0, ShellEvent::OutputAdd(output(A, 0, 240)))]);
    d.add_window(W, 120);
    feed(
        &mut d,
        &[
            rec(
                W,
                ShellEvent::EnterOutput(OutputEv {
                    id: A,
                    ..OutputEv::default()
                }),
            ),
            rec(W, ShellEvent::Scale(ScaleEv { scale120: 150 })),
        ],
    );
    assert_eq!(d.scale(W).unwrap().output, 1.25);
}

#[test]
fn one_relayout_per_crossing() {
    let mut d = on_a();
    let before = d.layouts(W).unwrap();
    let changes = feed(&mut d, &cross_to_b());
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(d.layouts(W).unwrap(), before + 1);
    assert_eq!(changes[0].generation, d.generation(W));
}

#[test]
fn pane_zoom_survives_a_crossing() {
    let mut d = on_a();
    d.zoom(W, zoom(Level::Pane, Step::In));
    assert_eq!(d.scale(W).unwrap().pane, 1.1);
    feed(&mut d, &cross_to_b());
    assert_eq!(d.scale(W).unwrap().pane, 1.1);
}

#[test]
fn zoom_comes_back_when_the_window_returns_to_a_display() {
    let mut d = on_a();
    d.zoom(W, zoom(Level::Window, Step::In));
    assert_eq!(d.scale(W).unwrap().window, 1.1);
    feed(&mut d, &cross_to_b());
    assert_eq!(d.scale(W).unwrap().window, 1.0, "B has its own zoom");
    d.zoom(W, zoom(Level::Window, Step::Out));
    assert_eq!(d.scale(W).unwrap().window, 0.9);
    feed(&mut d, &cross_to_a());
    assert_eq!(d.scale(W).unwrap().window, 1.1, "A remembers its zoom");
}

#[test]
fn a_removed_display_moves_the_window_to_the_remaining_scale() {
    let mut d = on_a();
    // on both displays, the compositor prefers 1.5: B
    feed(&mut d, &cross_to_b()[..2]);
    assert_eq!(d.scale(W).unwrap().output, 1.5);
    feed(&mut d, &[rec(0, ShellEvent::OutputRemove(output(B, 0, 0)))]);
    // the scale stays until the compositor says the one of the remaining display
    assert_eq!(d.scale(W).unwrap().output, 1.5);
    feed(
        &mut d,
        &[rec(W, ShellEvent::Scale(ScaleEv { scale120: 120 }))],
    );
    assert_eq!(d.scale(W).unwrap().output, 1.0);
}

#[test]
fn a_window_spanning_two_displays_uses_the_one_holding_most_of_it() {
    let mut d = on_a();
    feed(&mut d, &cross_to_b()[..1]);
    // entered both: the compositor's preferred scale names the one that holds most of the window
    feed(
        &mut d,
        &[rec(W, ShellEvent::Scale(ScaleEv { scale120: 180 }))],
    );
    assert_eq!(d.scale(W).unwrap().output, 1.5);
    feed(
        &mut d,
        &[rec(W, ShellEvent::Scale(ScaleEv { scale120: 120 }))],
    );
    assert_eq!(d.scale(W).unwrap().output, 1.0);
    // a preferred scale no display has: the window's zoom is the one of the lowest id, and the scale is the compositor's
    d.zoom(W, zoom(Level::Window, Step::In));
    feed(
        &mut d,
        &[rec(W, ShellEvent::Scale(ScaleEv { scale120: 150 }))],
    );
    let s = d.scale(W).unwrap();
    assert_eq!((s.output, s.window), (1.25, 1.1));
}

#[test]
fn two_windows_keep_their_own_scale() {
    let mut d = on_a();
    let other = 9;
    d.add_window(other, 120);
    feed(
        &mut d,
        &[rec(
            other,
            ShellEvent::EnterOutput(OutputEv {
                id: A,
                ..OutputEv::default()
            }),
        )],
    );
    feed(&mut d, &cross_to_b());
    d.zoom(W, zoom(Level::Pane, Step::In));
    assert_eq!(d.scale(W).unwrap().output, 1.5);
    assert_eq!(d.scale(other).unwrap().output, 1.0);
    assert_eq!(d.scale(other).unwrap().pane, 1.0);
    // a closed window takes its state with it
    feed(&mut d, &[rec(other, ShellEvent::Close)]);
    assert!(d.scale(other).is_none());
    assert!(d.scale(W).is_some());
}

#[test]
fn levels_stay_inside_their_ranges() {
    let mut d = on_a();
    for _ in 0..40 {
        d.zoom(W, zoom(Level::Pane, Step::In));
        d.zoom(W, zoom(Level::App, Step::In));
    }
    let s = d.scale(W).unwrap();
    assert_eq!((s.pane, s.app), (3.0, 2.0));
    for _ in 0..40 {
        d.zoom(W, zoom(Level::Pane, Step::Out));
        d.zoom(W, zoom(Level::App, Step::Out));
    }
    let s = d.scale(W).unwrap();
    assert_eq!((s.pane, s.app), (0.5, 1.0));
}

#[test]
fn the_scale_cell_has_one_writer_and_survives_a_low_durability_flush() {
    let mut d = on_a();
    let cell = d.cell(W).unwrap();
    // a layout formula over the cell, and a low-durability state written beside it
    let (low, f) = {
        let e = d.engine_mut();
        let slab = e.slab(tafl::InstanceKey {
            doc: "test".into(),
            path: [0u32].as_slice().into(),
        });
        let low = e.state(slab, 0u32);
        let f = e.formula(slab, tafl::Stage::Formula, move |r| cell.get(r).effective());
        (low, f)
    };
    assert_eq!(d.engine_mut().pull(f), 1.0);
    let runs = d.engine_mut().stats().runs;
    for n in 1..10 {
        d.engine_mut().write(tafl::Origin::User, |w| low.set(w, n));
        assert_eq!(d.engine_mut().pull(f), 1.0);
    }
    assert_eq!(
        d.engine_mut().stats().runs,
        runs,
        "a keystroke re-ran the layout"
    );
    // the same scale again is no change: the cell's revision stays
    let same = feed(
        &mut d,
        &[rec(W, ShellEvent::Scale(ScaleEv { scale120: 120 }))],
    );
    assert!(same.is_empty());
    assert_eq!(d.engine_mut().pull(f), 1.0);
    assert_eq!(d.engine_mut().stats().runs, runs);
    // a change of the scale re-runs it once
    feed(&mut d, &cross_to_b());
    assert_eq!(d.engine_mut().pull(f), 1.5);
    assert_eq!(d.engine_mut().stats().runs, runs + 1);
}

fn configure(serial: u32) -> Record {
    rec(
        W,
        ShellEvent::Configure(ConfigureEv {
            w: 640,
            h: 480,
            states: 0,
            serial,
        }),
    )
}

/// Whether the frame that window W draws now paints a ground of exactly SIZE device px.
fn paints_a_ground_of(app: &mut App, b: &saman::Blocking, size: (i32, i32)) -> bool {
    app.uncommitted(W);
    let mut painted = false;
    while let Some(frame) = app.commit(b) {
        painted |= frame
            .layers
            .iter()
            .filter_map(|c| c.scene.as_ref())
            .flat_map(|s| s.layers.iter().flat_map(|l| l.prims.iter()))
            .any(|p| {
                matches!(p, Prim::Quad { rect, .. }
                    if (rect.x, rect.y, rect.w, rect.h) == (0, 0, size.0, size.1))
            });
        common::shown(app, frame.window);
    }
    painted
}

/// Both displays have the integer scale 2 in Wayland's words; the compositor prefers 1.25 on one and 1.75 on the other.
#[test]
fn a_window_that_moves_between_two_screens_is_drawn_at_the_size_of_the_preferred_scale() {
    saman::entry(|b| {
        let mut app = App::new(b).unwrap();
        app.add_window(W, (1024, 768), 120);
        for (id, x) in [(A, 0), (B, 1920)] {
            app.step(rec(0, ShellEvent::OutputAdd(output(id, x, 240))))
                .unwrap();
        }
        app.step(configure(1)).unwrap();
        let mut from = None;
        for (screen, scale120, size) in [
            (A, 150, (800, 600)),
            (B, 210, (1120, 840)),
            (A, 150, (800, 600)),
        ] {
            let at = |id| OutputEv {
                id,
                ..OutputEv::default()
            };
            app.step(rec(W, ShellEvent::EnterOutput(at(screen))))
                .unwrap();
            app.step(rec(W, ShellEvent::Scale(ScaleEv { scale120 })))
                .unwrap();
            if let Some(left) = from.replace(screen) {
                app.step(rec(W, ShellEvent::LeaveOutput(at(left)))).unwrap();
            }
            assert_eq!(app.size_px(W), Some(size), "on the screen {screen}");
            assert!(
                paints_a_ground_of(&mut app, b, size),
                "on the screen {screen}: no ground of {size:?}"
            );
        }
    })
    .unwrap();
}

#[test]
fn a_scale_change_mid_frame_drops_the_stale_frame() {
    saman::entry(|b| {
        let mut app = App::new(b).unwrap();
        app.add_window(W, (1024, 768), 120);
        assert!(app.step(configure(1)).unwrap().redraws());
        let frame = app.commit(b).unwrap();
        assert!(!frame.is_stale(app.displays().generation(W)));
        // the compositor changes the scale while that frame is on its way
        assert!(
            app.step(rec(W, ShellEvent::Scale(ScaleEv { scale120: 180 })))
                .unwrap()
                .redraws()
        );
        assert!(
            frame.is_stale(app.displays().generation(W)),
            "the old frame is still current"
        );
        // the window's size in pixels follows the new scale
        assert_eq!(app.size_px(W), Some((960, 720)));
    })
    .unwrap();
}

#[test]
fn a_zoom_setting_change_applies_at_once() {
    saman::entry(|b| {
        let mut app = App::new(b).unwrap();
        app.add_window(W, (1024, 768), 120);
        app.step(configure(1)).unwrap();
        app.commit(b).unwrap();
        assert_eq!(app.displays().scale(W).unwrap().app, 1.0);
        app.settings()
            .set_override(b, SETTING, json!(1.5), None, "test")
            .unwrap();
        let before = app.displays().generation(W);
        assert!(app.poll_settings().unwrap().redraws());
        assert_eq!(app.displays().scale(W).unwrap().app, 1.5);
        assert_eq!(
            app.displays().generation(W),
            before + 1,
            "one layout for the change"
        );
        // nothing changed since: nothing to do
        assert_eq!(app.poll_settings().unwrap(), Changed::Nothing);
    })
    .unwrap();
}

#[test]
fn the_zoom_commands_change_the_levels_and_the_setting() {
    saman::entry(|b| {
        let mut app = App::new(b).unwrap();
        app.add_window(W, (1024, 768), 120);
        // a window's zoom is remembered for the display it is on: put it on one
        for r in [
            rec(0, ShellEvent::OutputAdd(output(A, 0, 120))),
            rec(
                W,
                ShellEvent::EnterOutput(OutputEv {
                    id: A,
                    ..OutputEv::default()
                }),
            ),
        ] {
            app.step(r).unwrap();
        }
        app.command(b, W, "zoom.pane-in").unwrap();
        assert_eq!(app.displays().scale(W).unwrap().pane, 1.1);
        app.command(b, W, "zoom.window-out").unwrap();
        assert_eq!(app.displays().scale(W).unwrap().window, 0.9);
        assert!(app.command(b, W, "zoom.app-in").unwrap().redraws());
        assert_eq!(app.displays().scale(W).unwrap().app, 1.1);
        let z: f64 = app.settings().get(SETTING).unwrap();
        assert!((z - 1.1).abs() < 1e-6, "{z}");
        app.command(b, W, "zoom.app-reset").unwrap();
        app.command(b, W, "zoom.pane-reset").unwrap();
        app.command(b, W, "zoom.window-reset").unwrap();
        let s = app.displays().scale(W).unwrap();
        assert_eq!((s.app, s.window, s.pane), (1.0, 1.0, 1.0));
        assert!(app.command(b, W, "zoom.sideways").is_err());
    })
    .unwrap();
}

#[test]
fn every_zoom_command_has_a_doc() {
    let r = bod::Registry::linked().unwrap();
    let ids: Vec<String> = r
        .list()
        .filter(|c| c.id.0.starts_with("zoom."))
        .map(|c| {
            assert!(!c.doc.trim().is_empty(), "{} has no doc", c.id);
            c.id.0.clone()
        })
        .collect();
    assert_eq!(ids.len(), 9, "{ids:?}");
}
