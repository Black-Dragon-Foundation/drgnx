//! The scroll bar of a file's view follows the pointer while its thumb is held (docs/develop/text-pane.md).
//! test-pattern: real socket (the stub hub of `erindi::stub`); the files are real ones in a temp folder, the pointer
//! comes in as records through `App::step`, and the thumb is read from the frame the app draws.

use drgnx::frame::App;
use glitnir::geom::Rect;
use glitnir::prim::Prim;
use skel::event::{NHSHELL_BUTTON_PRESSED, PointerEv, Record, ShellEvent};
use std::path::{Path, PathBuf};

use crate::common;
use crate::explorer::{Wire, pool};
use crate::pane::{read_done, started};

/// The left button's evdev code.
const LEFT: u32 = 0x110;

/// An editor with one file of LINES lines, drawn.
pub(crate) fn file_of(
    b: &saman::Blocking,
    rt: &saman::Executor,
    dir: &Path,
    text: &str,
) -> (Wire, App, PathBuf) {
    let (stub, mut app, file) = started(b, rt, dir, ("long.txt", text.as_bytes(), false));
    read_done(b, rt, &mut app, &file);
    crate::common::jumping_wheel(&app, b);
    (stub, app, file)
}

pub(crate) fn numbered_lines(n: usize) -> String {
    (0..n).map(|i| format!("line {i}\n")).collect()
}

/// The rectangles of the files' views of window 1, left to right.
pub(crate) fn views(app: &mut App) -> Vec<mynd::LpRect> {
    let mut out: Vec<_> = app
        .window_boxes(1)
        .into_iter()
        .filter(|x| x.kind == "view")
        .map(|x| x.rect)
        .collect();
    out.sort_by(|a, b| a.x.0.total_cmp(&b.x.0));
    out
}

pub(crate) fn pointer(app: &mut App, window: u64, event: ShellEvent) {
    app.step(Record::new(event, window, 0))
        .expect("the pointer");
}

pub(crate) fn motion(app: &mut App, window: u64, at: (f32, f32)) {
    let ev = PointerEv {
        x: f64::from(at.0),
        y: f64::from(at.1),
        ..PointerEv::default()
    };
    pointer(app, window, ShellEvent::PointerMotion(ev));
}

pub(crate) fn button(app: &mut App, window: u64, at: (f32, f32), pressed: bool) {
    let ev = PointerEv {
        x: f64::from(at.0),
        y: f64::from(at.1),
        button: LEFT,
        state: if pressed { NHSHELL_BUTTON_PRESSED } else { 0 },
    };
    pointer(app, window, ShellEvent::Button(ev));
}

/// The pointer comes to AT and the button goes down there.
pub(crate) fn press_at(app: &mut App, window: u64, at: (f32, f32)) {
    motion(app, window, at);
    button(app, window, at, true);
}

/// The thumb of the view VIEW in the frame that window 1 draws now: its rectangle in device px.
fn thumb(app: &mut App, b: &saman::Blocking, view: mynd::LpRect) -> Rect {
    let x = (view.x.0 + view.w.0).round() as i32 - 9;
    let mut found = None;
    while let Some(frame) = app.commit(b) {
        for prim in frame
            .layers
            .iter()
            .filter_map(|c| c.scene.as_ref())
            .flat_map(|s| s.layers.iter().flat_map(|l| l.prims.iter()))
        {
            if let Prim::Quad { rect, .. } = prim
                && rect.w == 6
                && rect.x == x
            {
                found = Some(*rect);
            }
        }
        common::shown(app, frame.window);
    }
    found.expect("a frame with the thumb")
}

/// A point of the bar's strip of VIEW, DOWN px under the view's top.
fn on_bar(view: mynd::LpRect, down: f32) -> (f32, f32) {
    (view.x.0 + view.w.0 - 6.0, view.y.0 + down)
}

fn top_row(app: &mut App) -> String {
    app.window_rows(1)[0].clone()
}

#[test]
fn the_text_moves_while_the_thumb_is_held() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, _file) = file_of(b, &rt, dir.path(), &numbered_lines(2000));
        let view = views(&mut app)[0];
        press_at(&mut app, 1, on_bar(view, 10.0));
        common::draw(&mut app, b, 1);
        assert_eq!(
            top_row(&mut app),
            "line 0",
            "a press on the thumb moved the text"
        );
        motion(&mut app, 1, on_bar(view, 310.0));
        common::draw(&mut app, b, 1);
        assert_ne!(top_row(&mut app), "line 0", "the text did not follow");
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn the_thumb_keeps_its_place_under_the_pointer() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, _file) = file_of(b, &rt, dir.path(), &numbered_lines(2000));
        let view = views(&mut app)[0];
        press_at(&mut app, 1, on_bar(view, 10.0));
        for down in [60.0, 310.0, 200.0] {
            motion(&mut app, 1, on_bar(view, down));
            let got = thumb(&mut app, b, view);
            let want = view.y.0 + down - 10.0;
            assert!(
                (got.y as f32 - want).abs() <= 2.0,
                "the thumb is at {}, the pointer holds it at {want}",
                got.y
            );
        }
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn a_press_beside_the_thumb_moves_before_the_release() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, _file) = file_of(b, &rt, dir.path(), &numbered_lines(2000));
        let view = views(&mut app)[0];
        let half = view.h.0 / 2.0;
        press_at(&mut app, 1, on_bar(view, half));
        let got = thumb(&mut app, b, view);
        let middle = got.y as f32 + got.h as f32 / 2.0;
        assert!(
            (middle - (view.y.0 + half)).abs() <= 2.0,
            "the thumb did not come to the pointer: its middle is at {middle}"
        );
        assert_ne!(top_row(&mut app), "line 0");
        // and it is held from there
        motion(&mut app, 1, on_bar(view, half + 100.0));
        let after = thumb(&mut app, b, view);
        assert!(
            (after.y - got.y - 100).abs() <= 2,
            "{} then {}",
            got.y,
            after.y
        );
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn hundred_moves_before_one_frame_make_one_picture() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, _file) = file_of(b, &rt, dir.path(), &numbered_lines(2000));
        let view = views(&mut app)[0];
        press_at(&mut app, 1, on_bar(view, 10.0));
        common::draw(&mut app, b, 1);
        for i in 0..100 {
            motion(&mut app, 1, on_bar(view, 20.0 + i as f32 * 3.0));
        }
        let frame = app.commit(b).expect("one picture");
        common::shown(&mut app, frame.window);
        assert!(app.commit(b).is_none(), "a second picture");
        assert_ne!(top_row(&mut app), "line 0");
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn a_closed_tab_ends_the_drag() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, file) = file_of(b, &rt, dir.path(), &numbered_lines(2000));
        let view = views(&mut app)[0];
        press_at(&mut app, 1, on_bar(view, 10.0));
        motion(&mut app, 1, on_bar(view, 200.0));
        common::draw(&mut app, b, 1);
        assert_ne!(top_row(&mut app), "line 0", "no drag");
        app.close_file_tab(1, &file).unwrap();
        common::draw(&mut app, b, 1);
        motion(&mut app, 1, on_bar(view, 300.0));
        app.pin_file_tab(1, &file).unwrap();
        read_done(b, &rt, &mut app, &file);
        motion(&mut app, 1, on_bar(view, 400.0));
        common::draw(&mut app, b, 1);
        assert_eq!(top_row(&mut app), "line 0", "the drag moved the new view");
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn the_drag_goes_on_outside_the_window() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, _file) = file_of(b, &rt, dir.path(), &numbered_lines(2000));
        let view = views(&mut app)[0];
        press_at(&mut app, 1, on_bar(view, 10.0));
        motion(&mut app, 1, (-40.0, 3000.0));
        common::draw(&mut app, b, 1);
        let rows = app.window_rows(1);
        assert_eq!(
            rows.last().map(String::as_str),
            Some("line 1999"),
            "{rows:?}"
        );
        motion(&mut app, 1, (3000.0, -500.0));
        common::draw(&mut app, b, 1);
        assert_eq!(top_row(&mut app), "line 0");
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn the_release_or_the_leave_of_the_pointer_ends_the_drag() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, _file) = file_of(b, &rt, dir.path(), &numbered_lines(2000));
        let view = views(&mut app)[0];
        press_at(&mut app, 1, on_bar(view, 10.0));
        motion(&mut app, 1, on_bar(view, 300.0));
        button(&mut app, 1, on_bar(view, 300.0), false);
        common::draw(&mut app, b, 1);
        let released = top_row(&mut app);
        assert_ne!(released, "line 0", "no drag");
        motion(&mut app, 1, on_bar(view, 500.0));
        common::draw(&mut app, b, 1);
        assert_eq!(
            top_row(&mut app),
            released,
            "the drag went on after the release"
        );

        press_at(&mut app, 1, on_bar(view, 300.0));
        motion(&mut app, 1, on_bar(view, 400.0));
        common::draw(&mut app, b, 1);
        let left = top_row(&mut app);
        assert_ne!(left, released, "no second drag");
        pointer(&mut app, 1, ShellEvent::PointerLeave(PointerEv::default()));
        motion(&mut app, 1, on_bar(view, 100.0));
        common::draw(&mut app, b, 1);
        assert_eq!(top_row(&mut app), left, "the drag went on after the leave");
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn a_thumb_drag_moves_one_pane_of_one_file_only() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, file) = file_of(b, &rt, dir.path(), &numbered_lines(2000));
        app.split_file_tab(1, &file).unwrap();
        common::draw(&mut app, b, 1);
        let both = views(&mut app);
        assert_eq!(both.len(), 2);
        press_at(&mut app, 1, on_bar(both[1], 10.0));
        motion(&mut app, 1, on_bar(both[1], 300.0));
        common::draw(&mut app, b, 1);
        let rows = app.window_rows(1);
        let firsts = rows.iter().filter(|r| *r == "line 0").count();
        assert_eq!(firsts, 1, "both panes moved, or none: {rows:?}");
        drop((stub, app, rt));
    })
    .unwrap();
}
