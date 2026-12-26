//! Support for the app's tests: drawing a frame the way the run loop does, and the user's door (a key or a pointer
//! event in through `App::step`, then what the run loop does after a step).

use drgnx::frame::{App, Changed};
use lykill::KeyEvent;
use skel::event::{
    ConfigureEv, FrameDoneEv, NHSHELL_BUTTON_PRESSED, PointerEv, Record, ShellEvent,
};

/// Window ID is configured to SIZE (logical px), as the compositor does at its first configure: it asks for a frame.
pub fn configure(app: &mut App, id: u64, size: (i32, i32)) {
    let ev = ConfigureEv {
        w: size.0,
        h: size.1,
        states: 0,
        serial: 1,
    };
    let changed = app
        .step(Record::new(ShellEvent::Configure(ev), id, 0))
        .expect("the configure");
    assert_eq!(changed, Changed::Redraw, "a configure asks for a frame");
}

/// The frame of window ID now, shown at once (`FrameDone` steps in the same call, as the compositor answers). The window
/// must not wait for an earlier frame: [`App::commit`] draws nothing then, and a test that built on that would read a
/// window that was never built again. It fails here, in words, instead.
pub fn draw(app: &mut App, b: &saman::Blocking, id: u64) -> bool {
    assert!(
        !app.frame_in_flight(id),
        "window {id} still waits for its last frame: step a FrameDone (use `draw` for every frame of the test)"
    );
    let drawn = app.commit(b).is_some();
    if drawn {
        app.step(Record::new(
            ShellEvent::FrameDone(FrameDoneEv::default()),
            id,
            0,
        ))
        .expect("the frame done");
    }
    drawn
}

/// What the run loop does after the events of one turn, the frame included.
pub fn turn(app: &mut App, b: &saman::Blocking, id: u64) {
    app.run_keys(b).expect("the keys");
    app.run_palette(b);
    app.run_start(b).expect("the start page");
    draw(app, b, id);
}

/// The user presses EV in window ID, and the turn runs. The key waits for the turn as `App::step` makes it wait (the
/// shell's raw key is read by lykill only).
pub fn key(app: &mut App, b: &saman::Blocking, id: u64, ev: KeyEvent) {
    app.queue_key(id, ev);
    turn(app, b, id);
}

/// The user types TEXT, one key at a time.
pub fn type_keys(app: &mut App, b: &saman::Blocking, id: u64, text: &str) {
    for c in text.chars() {
        key(app, b, id, KeyEvent::ch(c));
    }
}

/// The user clicks the left button at AT (window px) in window ID, and the turn runs. The answer is the release's.
pub fn click(app: &mut App, b: &saman::Blocking, id: u64, at: (f32, f32)) -> Changed {
    let mut got = Changed::Nothing;
    let mut ev = PointerEv {
        x: f64::from(at.0),
        y: f64::from(at.1),
        button: 0x110,
        state: NHSHELL_BUTTON_PRESSED,
    };
    app.step(Record::new(ShellEvent::PointerMotion(ev), id, 0))
        .expect("the move");
    for state in [NHSHELL_BUTTON_PRESSED, 0] {
        ev.state = state;
        got = app
            .step(Record::new(ShellEvent::Button(ev), id, 0))
            .expect("the button");
    }
    turn(app, b, id);
    got
}
