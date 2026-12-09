//! The window's chrome as the documents draw it (`app/chrome/*.luau`): the title row and what it leaves out when the
//! window is narrow.
//! test-pattern: the `App` is driven with records and read through the text its `window` document shows
//! (`App::window_text`); no hub, no real window.

use drgnx::frame::{App, Changed};
use skel::event::{ConfigureEv, FrameDoneEv, Record, ShellEvent};

const W: u64 = 7;
const SEARCH: &str = "Search files, commands, symbols";

fn configure(serial: u32, size: (i32, i32)) -> Record {
    Record::new(
        ShellEvent::Configure(ConfigureEv {
            w: size.0,
            h: size.1,
            states: 0,
            serial,
        }),
        W,
        0,
    )
}

fn frame_done() -> Record {
    Record::new(ShellEvent::FrameDone(FrameDoneEv::default()), W, 0)
}

/// An app with one window of SIZE (logical px, scale 1) that has drawn its first frame and seen it shown.
fn shown(size: (i32, i32)) -> App {
    let mut app = App::new().unwrap();
    app.add_window(W, size, 120);
    assert_eq!(app.step(configure(1, size)).unwrap(), Changed::Redraw);
    assert!(app.commit().is_some(), "the first frame");
    app.step(frame_done()).unwrap();
    app
}

#[test]
fn title_row_is_the_designs() {
    let mut app = shown((1440, 900));
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("orchard");
    std::fs::create_dir(&project).unwrap();
    app.open_path(&project).unwrap();
    app.commit().expect("a frame for the new title");
    let text = app.window_text(W);
    // the project's name, the search box with its key, and the window's three buttons
    for part in ["orchard", SEARCH, "Ctrl P"] {
        assert!(
            text.contains(part),
            "the title row lacks `{part}`: {text:?}"
        );
    }
}

#[test]
fn the_title_rows_search_box_is_centred_or_left_out() {
    let mut app = shown((1440, 900));
    assert!(
        app.window_text(W).contains(SEARCH),
        "a wide window has the search box"
    );
    // the box is 440 px wide and drops first when the window cannot hold it with the project and the buttons
    assert_eq!(app.step(configure(2, (420, 700))).unwrap(), Changed::Redraw);
    app.commit().expect("a frame for the new size");
    assert!(
        !app.window_text(W).contains(SEARCH),
        "the search box stayed in a window it does not fit"
    );
    assert_eq!(
        app.step(configure(3, (1440, 900))).unwrap(),
        Changed::Redraw
    );
    app.step(frame_done()).unwrap();
    app.commit().expect("a frame for the old size");
    assert!(
        app.window_text(W).contains(SEARCH),
        "the search box did not come back"
    );
}
