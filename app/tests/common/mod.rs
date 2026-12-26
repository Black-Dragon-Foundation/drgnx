//! Support for the app's tests: drawing a frame the way the run loop does.

use drgnx::frame::{App, Changed};
use skel::event::{ConfigureEv, FrameDoneEv, Record, ShellEvent};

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
