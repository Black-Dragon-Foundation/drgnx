//! The shape of the pointer over a real layout (docs/develop/ui.md, "The shape of the pointer"): it follows from what the
//! last frame has at the pointer. test-pattern: real socket (the stub hub of `erindi::stub`); the files are real ones in a
//! temp folder, the pointer comes in as records through `App::step`, and `App::pointer_shape` is what the run loop sends.

use drgnx::frame::App;
use mynd::LpRect;
use skel::api::{
    NHSHELL_CURSOR_DEFAULT as DEFAULT, NHSHELL_CURSOR_RESIZE_EW as EAST_WEST,
    NHSHELL_CURSOR_RESIZE_NS as NORTH_SOUTH, NHSHELL_CURSOR_TEXT as TEXT,
};
use skel::event::{PointerEv, ShellEvent};

use crate::common;
use crate::explorer::{opened, pool, tree};
use crate::thumb::{button, file_of, motion, numbered_lines, pointer, press_at, views};

/// The shape over window 1 with the pointer moved to AT.
fn shape(app: &mut App, at: (f32, f32)) -> u32 {
    motion(app, 1, at);
    still(app)
}

/// The shape over window 1 with the pointer where it is.
fn still(app: &mut App) -> u32 {
    let (window, shape) = app.pointer_shape().expect("a window has the pointer");
    assert_eq!(window, 1);
    shape
}

fn mid(r: LpRect) -> (f32, f32) {
    (r.x.0 + r.w.0 / 2.0, r.y.0 + r.h.0 / 2.0)
}

/// The middle of the gap between A and the card B on its right.
fn beside(a: LpRect, b: LpRect) -> (f32, f32) {
    ((a.x.0 + a.w.0 + b.x.0) / 2.0, mid(a).1)
}

/// The highest place in CARD that says NAME: its tab.
fn tab(app: &mut App, card: LpRect, name: &str) -> (f32, f32) {
    app.window_boxes(1)
        .into_iter()
        .filter(|x| x.kind == "text" && x.text == name && card.contains((x.rect.x, x.rect.y)))
        .map(|x| mid(x.rect))
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .expect("the tab")
}

#[test]
fn each_place_of_a_window_has_its_shape() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, file) = file_of(b, &rt, dir.path(), &numbered_lines(2000));
        let view = views(&mut app)[0];
        let (_, y) = mid(view);
        let cards = app.cards(1);
        let strip = tab(&mut app, cards[1], "long.txt");
        let button = common::middle(&mut app, 1, "Maximise");
        let status = app
            .window_boxes(1)
            .into_iter()
            .find(|x| x.kind == "text" && x.text.starts_with("Ln "))
            .map(|x| mid(x.rect))
            .expect("the place in the status bar");
        for (what, at, want) in [
            ("the text", mid(view), TEXT),
            ("a line number", (view.x.0 + 6.0, y), DEFAULT),
            ("the scroll bar", (view.x.0 + view.w.0 - 6.0, y), DEFAULT),
            ("a tab", strip, DEFAULT),
            ("a button", button, DEFAULT),
            ("the status bar", status, DEFAULT),
            ("the Explorer", mid(cards[0]), DEFAULT),
            ("its divider", beside(cards[0], cards[1]), EAST_WEST),
        ] {
            assert_eq!(shape(&mut app, at), want, "{what} at {at:?}");
        }
        app.split_file_tab(1, &file).unwrap();
        common::draw(&mut app, b, 1);
        let cards = app.cards(1);
        let between = beside(cards[1], cards[2]);
        assert_eq!(shape(&mut app, between), EAST_WEST, "two groups in a row");
        // the right group's tab goes to the lower part of the left one
        let from = tab(&mut app, cards[2], "long.txt");
        let left = cards[1];
        let to = (left.x.0 + left.w.0 / 4.0, left.y.0 + left.h.0 * 0.9);
        common::drag(&mut app, b, 1, from, to);
        let cards = app.cards(1);
        let (top, low) = (cards[1], cards[2]);
        assert!(
            top.y.0 + top.h.0 < low.y.0,
            "one group is not over the other: {cards:?}"
        );
        let between = (mid(top).0, (top.y.0 + top.h.0 + low.y.0) / 2.0);
        assert_eq!(shape(&mut app, between), NORTH_SOUTH);
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn what_is_held_keeps_its_shape_until_the_release() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, _file) = file_of(b, &rt, dir.path(), &numbered_lines(2000));
        let view = views(&mut app)[0];
        let text = mid(view);
        let cards = app.cards(1);
        let explorer = mid(cards[0]);
        let strip = tab(&mut app, cards[1], "long.txt");
        let bar = (view.x.0 + view.w.0 - 6.0, view.y.0 + 10.0);
        // what is held, where the pointer goes with it, and the shape there after the release
        for (held, to, during, after) in [
            (text, explorer, TEXT, DEFAULT),
            (bar, text, DEFAULT, TEXT),
            (strip, text, DEFAULT, TEXT),
        ] {
            press_at(&mut app, 1, held);
            assert_eq!(shape(&mut app, to), during, "held from {held:?}");
            button(&mut app, 1, to, false);
            common::turn(&mut app, b, 1);
            assert_eq!(still(&mut app), after, "let go at {to:?}");
        }
        // a divider follows the pointer, and before its frame is drawn the pointer is over the text
        let from = beside(cards[0], cards[1]);
        press_at(&mut app, 1, from);
        let to = (from.0 + 100.0, from.1);
        assert_eq!(shape(&mut app, to), EAST_WEST);
        button(&mut app, 1, to, false);
        assert_eq!(shape(&mut app, text), TEXT);
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn a_pointer_that_stays_still_has_the_shape_of_what_comes_under_it() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, file) = file_of(b, &rt, dir.path(), &numbered_lines(2000));
        let text = mid(views(&mut app)[0]);
        assert_eq!(shape(&mut app, text), TEXT);
        common::wheel(&mut app, b, 1, text, 0.0, 120);
        assert_eq!(still(&mut app), TEXT, "the text scrolled");
        app.close_file_tab(1, &file).unwrap();
        common::draw(&mut app, b, 1);
        assert_eq!(still(&mut app), DEFAULT, "the file is closed");
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn the_palette_takes_the_shape_of_all_that_is_under_it() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, _root) = opened(b, &rt, dir.path(), tree(&["src"], &["a.rs"]));
        let row = common::middle(&mut app, 1, "src");
        assert_eq!(shape(&mut app, row), DEFAULT, "a row of the Explorer");
        let cards = app.cards(1);
        let divider = beside(cards[0], cards[1]);
        assert_eq!(shape(&mut app, divider), EAST_WEST);
        common::press(&mut app, b, 1, "palette.quick-open", None);
        assert_eq!(still(&mut app), DEFAULT, "the palette lies over the window");
        let field = app
            .palette_boxes(1)
            .into_iter()
            .find(|x| x.kind == "input")
            .expect("the palette's field")
            .rect;
        assert_eq!(shape(&mut app, mid(field)), TEXT, "the palette's field");
        motion(&mut app, 1, divider);
        app.palette_close(1);
        common::turn(&mut app, b, 1);
        assert_eq!(still(&mut app), EAST_WEST, "the palette is closed");
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn only_the_window_that_has_the_pointer_has_a_shape() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, _file) = file_of(b, &rt, dir.path(), &numbered_lines(20));
        app.add_window(2, (1024, 768), 120);
        common::configure(&mut app, 2, (1024, 768));
        common::draw(&mut app, b, 2);
        let leave = || ShellEvent::PointerLeave(PointerEv::default());
        let window = |app: &mut App| app.pointer_shape().map(|(os, _)| os);
        assert_eq!(window(&mut app), None, "no window has the pointer yet");
        motion(&mut app, 1, (300.0, 300.0));
        pointer(&mut app, 1, leave());
        assert_eq!(window(&mut app), None, "the pointer left");
        motion(&mut app, 1, (300.0, 300.0));
        motion(&mut app, 2, (300.0, 300.0));
        pointer(&mut app, 1, leave());
        assert_eq!(
            window(&mut app),
            Some(2),
            "a late leave of the other window"
        );
        common::step_close(&mut app, 2);
        assert_eq!(window(&mut app), None, "its window is closed");
        drop((stub, app, rt));
    })
    .unwrap();
}
