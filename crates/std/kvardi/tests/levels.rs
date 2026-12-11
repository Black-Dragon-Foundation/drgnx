//! The per-level zoom ranges and steps (docs/develop/standards/scale-zoom.md, "Zoom levels"): the app 100 % to 200 %,
//! every other level 50 % to 300 %, one 10 % step at a time. test-pattern: table rows of (level, input, expected).

use kvardi::{Level, Scale, clamp_level, step_level};

#[test]
fn clamp_level_keeps_app_at_1_to_2_and_panes_at_0_5_to_3() {
    for (level, z, want) in [
        (Level::App, 0.5, 1.0),
        (Level::App, 1.5, 1.5),
        (Level::App, 3.0, 2.0),
        (Level::Window, 0.25, 0.5),
        (Level::Window, 5.0, 3.0),
        (Level::Pane, 0.4, 0.5),
        (Level::Pane, 2.9, 2.9),
        (Level::Pane, 3.1, 3.0),
        (Level::Panel, 0.1, 0.5),
        (Level::Panel, 4.0, 3.0),
    ] {
        assert_eq!(clamp_level(level, z), want, "{level:?} {z}");
    }
    assert_eq!(clamp_level(Level::Pane, f32::NAN), 1.0);
}

#[test]
fn zoom_clamps_to_50_and_300() {
    let mut z = 1.0;
    for _ in 0..40 {
        z = step_level(Level::Pane, z, 1);
    }
    assert_eq!(z, 3.0);
    for _ in 0..40 {
        z = step_level(Level::Pane, z, -1);
    }
    assert_eq!(z, 0.5);
}

#[test]
fn a_step_is_ten_percent_on_the_grid() {
    assert_eq!(step_level(Level::Pane, 1.0, 1), 1.1);
    assert_eq!(step_level(Level::Pane, 1.25, 1), 1.3);
    assert_eq!(step_level(Level::Pane, 1.25, -1), 1.2);
    assert_eq!(step_level(Level::Window, 1.2, -1), 1.1);
    assert_eq!(
        step_level(Level::App, 1.0, -1),
        1.0,
        "the app never goes under 100 %"
    );
}

#[test]
fn levels_multiply() {
    let s = Scale {
        app: 1.25,
        window: 1.2,
        pane: 1.5,
        ..Scale::default()
    };
    assert!((s.effective() - 2.25).abs() < 1e-6, "{}", s.effective());
}
