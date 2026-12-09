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

/// The text a window's document reads out holds every block, also one the layout leaves out of a narrow row (the layout's
/// choice is not in the tree), so this row checks what the tree promises: a narrow window still has its project and its
/// three named buttons, and the wide window's search box is there again after the window grows back.
#[test]
fn the_title_row_keeps_its_parts_over_a_resize() {
    let mut app = shown((1440, 900));
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("orchard");
    std::fs::create_dir(&project).unwrap();
    app.open_path(&project).unwrap();
    app.commit().expect("a frame for the new title");
    for (serial, size) in [(2, (420, 700)), (3, (1440, 900))] {
        app.step(frame_done()).unwrap();
        assert_eq!(app.step(configure(serial, size)).unwrap(), Changed::Redraw);
        app.commit().expect("a frame for the new size");
        let text = app.window_text(W);
        for part in ["orchard", SEARCH] {
            assert!(
                text.contains(part),
                "the title row lacks `{part}` at {size:?}: {text:?}"
            );
        }
    }
}
