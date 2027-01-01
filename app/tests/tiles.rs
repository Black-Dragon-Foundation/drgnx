//! The tiles of a window: a command acts on the window that asked, and a mode ends with a key.
//! test-pattern: the `App` on a hub that is not there, two windows on it, the user's door (a press and a key, then the
//! turn and the frame).

use std::path::Path;

use drgnx::frame::{App, WindowAct};
use drgnx::settings::Files;
use lykill::{KeyCode, KeyEvent, Named};
use skel::event::{DndEv, NHSHELL_BUTTON_PRESSED, PointerEv, Record, ShellEvent};

use crate::common::{self, acts, configure, draw, key, middle, turn};
use crate::cursor::{keys, start_of};
use crate::explorer::{pool, until};
use crate::moved::views_of;
use crate::pane::{read_done, started, until_app};

const A: u64 = 1;
const B: u64 = 2;

fn two_windows(b: &saman::Blocking, ex: &saman::Executor, d: &Path) -> App {
    let pool = ex.handle();
    let hub = erindi::Hub::open_at(d.join("none.sock"), erindi::Opts::default(), &pool);
    let mut app = App::open(b, &Files::in_dir(d), hub, pool).expect("the app");
    for id in [A, B] {
        app.add_window(id, (1400, 900), 120);
        // a window that no compositor configured is never drawn
        configure(&mut app, id, (1400, 900));
        draw(&mut app, b, id);
    }
    app
}

/// Window ID shows the file NAME of the folder D.
fn open(app: &mut App, b: &saman::Blocking, d: &Path, id: u64, name: &str) {
    let path = d.join(name);
    eitri::fs::write(b, &path, "text\n").unwrap();
    app.open_now(b, &path).unwrap();
    app.open_named_file(id).unwrap();
    turn(app, b, id);
}

/// The command ID in window AT, as the palette and a chord run it, then the turn.
fn command(app: &mut App, b: &saman::Blocking, at: u64, id: &str) {
    app.run_id(b, at, id, serde_json::Value::Null);
    turn(app, b, at);
}

/// The left button is at AT in window ID in STATE, or the pointer moves there with no state.
pub(crate) fn pointer(
    app: &mut App,
    b: &saman::Blocking,
    id: u64,
    at: (f32, f32),
    state: Option<u32>,
) {
    let ev = PointerEv {
        x: f64::from(at.0),
        y: f64::from(at.1),
        button: 0x110,
        state: state.unwrap_or(0),
    };
    let event = match state {
        Some(_) => ShellEvent::Button(ev),
        None => ShellEvent::PointerMotion(ev),
    };
    app.step(Record::new(event, id, 0)).expect("the pointer");
    turn(app, b, id);
}

/// The middle button goes down and up on AT in window A.
fn middle_click(app: &mut App, b: &saman::Blocking, at: (f32, f32)) {
    for state in [NHSHELL_BUTTON_PRESSED, 0] {
        let ev = PointerEv {
            x: f64::from(at.0),
            y: f64::from(at.1),
            button: 0x112,
            state,
        };
        app.step(Record::new(ShellEvent::Button(ev), A, 0))
            .expect("the button");
        turn(app, b, A);
    }
}

/// Proves: a middle click on a tab closes it; a split beside a page that is alone in its tile makes an empty tile that
/// says what it is for and takes the next file, and its button closes it.
#[test]
fn a_middle_click_closes_and_a_split_beside_a_page_makes_an_empty_tile() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let pool = ex.handle();
        let hub = erindi::Hub::open_at(d.path().join("none.sock"), erindi::Opts::default(), &pool);
        let mut app = App::open(b, &Files::in_dir(d.path()), hub, pool).expect("the app");
        app.add_window(A, (1400, 900), 120);
        configure(&mut app, A, (1400, 900));
        draw(&mut app, b, A);
        open(&mut app, b, d.path(), A, "one.txt");
        command(&mut app, b, A, "view.keep");
        open(&mut app, b, d.path(), A, "two.txt");
        draw(&mut app, b, A);
        let tab = middle(&mut app, A, "one.txt");
        middle_click(&mut app, b, tab);
        draw(&mut app, b, A);
        assert!(!app.window_text(A).contains("one.txt"));
        assert!(app.window_text(A).contains("two.txt"));

        command(&mut app, b, A, "settings.open");
        command(&mut app, b, A, "tile.split-right");
        draw(&mut app, b, A);
        command(&mut app, b, A, "tile.split-down");
        draw(&mut app, b, A);
        let says = "Open a file here, or close the tile.";
        assert!(app.window_text(A).contains(says), "{}", app.window_text(A));
        // the keys are on the button of the empty tile: Enter closes it
        key(
            &mut app,
            b,
            A,
            KeyEvent::plain(KeyCode::Named(Named::Enter)),
        );
        draw(&mut app, b, A);
        assert!(!app.window_text(A).contains(says), "{}", app.window_text(A));
        command(&mut app, b, A, "tile.split-down");
        draw(&mut app, b, A);
        assert!(app.window_text(A).contains(says), "{}", app.window_text(A));
        open(&mut app, b, d.path(), A, "three.txt");
        draw(&mut app, b, A);
        assert!(!app.window_text(A).contains(says));
        assert!(app.window_text(A).contains("three.txt"));

        command(&mut app, b, A, "tile.split-down");
        draw(&mut app, b, A);
        assert!(
            !app.window_text(A).contains(says),
            "a lone file shows in both"
        );
    })
    .unwrap();
}

/// Proves: the agents panel hides and shows by its key, by the button of the status bar and in one window only; with
/// the keys in it, hiding gives them to the text.
#[test]
fn the_agents_panel_hides_and_shows_by_key_and_by_button() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let mut app = two_windows(b, &ex, d.path());
        // wide enough that the panel stands in window A and does not fold
        configure(&mut app, A, (1600, 900));
        open(&mut app, b, d.path(), A, "one.txt");
        read_done(b, &ex, &mut app, &d.path().join("one.txt"));
        draw(&mut app, b, A);
        let (all, other) = (app.cards(A).len(), app.cards(B).len());
        command(&mut app, b, A, "agent.focus");
        keys(&mut app, b, &["ctrl+alt+b"]);
        draw(&mut app, b, A);
        draw(&mut app, b, B);
        assert_eq!(app.cards(A).len(), all - 1, "hidden");
        assert_eq!(app.cards(B).len(), other, "the other window keeps it");
        assert!(!app.agents_have_keys(A), "the keys left the panel");
        assert!(app.keys_in(A).is_some(), "the file has the keys");
        keys(&mut app, b, &["ctrl+home", "z"]);
        draw(&mut app, b, A);
        let shown = app.window_text(A);
        assert!(
            shown.contains("Not saved"),
            "the keys are in the file: {shown}"
        );

        let button = app
            .window_boxes(A)
            .into_iter()
            .find(|f| f.kind == "icon" && f.text == "panel-right")
            .expect("the button of the status bar");
        let at = (
            button.rect.x.0 + button.rect.w.0 / 2.0,
            button.rect.y.0 + button.rect.h.0 / 2.0,
        );
        for state in [NHSHELL_BUTTON_PRESSED, 0] {
            pointer(&mut app, b, A, at, Some(state));
        }
        draw(&mut app, b, A);
        assert_eq!(app.cards(A).len(), all, "shown again");
    })
    .unwrap();
}

/// Where each box of window A stands, by its kind and its words.
fn stands(app: &mut App) -> Vec<String> {
    let place = |f: mynd::BoxFact| format!("{} {} {} {}", f.kind, f.text, f.rect.x.0, f.rect.y.0);
    app.window_boxes(A).into_iter().map(place).collect()
}

/// Proves: a tab held over the edge of a tile has its mark there, and nothing under the mark moves; Escape takes it.
#[test]
fn the_mark_of_a_drop_moves_nothing() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let pool = ex.handle();
        let hub = erindi::Hub::open_at(d.path().join("none.sock"), erindi::Opts::default(), &pool);
        let mut app = App::open(b, &Files::in_dir(d.path()), hub, pool).expect("the app");
        app.add_window(A, (1400, 900), 120);
        configure(&mut app, A, (1400, 900));
        draw(&mut app, b, A);
        open(&mut app, b, d.path(), A, "one.txt");
        read_done(b, &ex, &mut app, &d.path().join("one.txt"));
        command(&mut app, b, A, "view.keep");
        open(&mut app, b, d.path(), A, "two.txt");
        read_done(b, &ex, &mut app, &d.path().join("two.txt"));
        draw(&mut app, b, A);
        let tab = middle(&mut app, A, "two.txt");
        let cards = app.cards(A);
        let card = cards
            .iter()
            .find(|c| {
                let (x, y) = (c.x.0, c.y.0);
                (x..x + c.w.0).contains(&tab.0) && (y..y + c.h.0).contains(&tab.1)
            })
            .expect("the tile of the tab");
        let edge = (card.x.0 + card.w.0 - 8.0, card.y.0 + card.h.0 / 2.0);
        let says = "Drop: a new tile at the right";
        let before = stands(&mut app);
        pointer(&mut app, b, A, tab, None);
        pointer(&mut app, b, A, tab, Some(NHSHELL_BUTTON_PRESSED));
        pointer(&mut app, b, A, (tab.0, tab.1 + 40.0), None);
        pointer(&mut app, b, A, edge, None);
        draw(&mut app, b, A);
        assert!(app.window_text(A).contains(says), "{}", app.window_text(A));
        let held = stands(&mut app);
        for was in &before {
            assert!(held.contains(was), "{was} moved: {held:?}");
        }
        key(
            &mut app,
            b,
            A,
            KeyEvent::plain(KeyCode::Named(Named::Escape)),
        );
        draw(&mut app, b, A);
        assert!(!app.window_text(A).contains(says));
    })
    .unwrap();
}

/// The tab of NAME in window A is held and moved past the window's lower edge.
fn carry_out(app: &mut App, b: &saman::Blocking, name: &str) {
    let tab = middle(app, A, name);
    pointer(app, b, A, tab, None);
    pointer(app, b, A, tab, Some(NHSHELL_BUTTON_PRESSED));
    pointer(app, b, A, (tab.0, tab.1 + 40.0), None);
    pointer(app, b, A, (tab.0, 2000.0), None);
}

/// Proves: with one window, a tab let go outside it gets a window of its own, and Escape takes it back.
#[test]
fn a_tab_let_go_outside_the_only_window_gets_its_own() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let pool = ex.handle();
        let hub = erindi::Hub::open_at(d.path().join("none.sock"), erindi::Opts::default(), &pool);
        let mut app = App::open(b, &Files::in_dir(d.path()), hub, pool).expect("the app");
        app.add_window(A, (1400, 900), 120);
        configure(&mut app, A, (1400, 900));
        draw(&mut app, b, A);
        open(&mut app, b, d.path(), A, "one.txt");
        carry_out(&mut app, b, "one.txt");
        key(
            &mut app,
            b,
            A,
            KeyEvent::plain(KeyCode::Named(Named::Escape)),
        );
        pointer(&mut app, b, A, (700.0, 2000.0), Some(0));
        assert_eq!(app.window_ids().len(), 1);
        carry_out(&mut app, b, "one.txt");
        pointer(&mut app, b, A, (700.0, 2000.0), Some(0));
        assert_eq!(app.window_ids().len(), 2);
    })
    .unwrap();
}

/// Proves: a tab that leaves its window is given to the desktop, and a drop in another window moves it there.
#[test]
fn a_tab_dropped_in_another_window_moves_there() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let mut app = two_windows(b, &ex, d.path());
        open(&mut app, b, d.path(), A, "one.txt");
        acts();
        carry_out(&mut app, b, "one.txt");
        assert!(acts().contains(&(A, WindowAct::DragTab)));
        let over = DndEv {
            x: 700.0,
            y: 450.0,
            own: 1,
            ..DndEv::default()
        };
        for event in [ShellEvent::DndEnter(over), ShellEvent::DndDrop(over)] {
            app.step(Record::new(event, B, 0)).expect("the drag");
        }
        turn(&mut app, b, B);
        draw(&mut app, b, A);
        assert!(acts().contains(&(B, WindowAct::DragFinish(true))));
        assert!(app.window_text(B).contains("one.txt"));
        assert!(!app.window_text(A).contains("one.txt"));
    })
    .unwrap();
}

/// The held tab comes over window B, and is dropped there or not.
fn over_b(app: &mut App, b: &saman::Blocking, events: &[ShellEvent]) {
    for event in events {
        app.step(Record::new(*event, B, 0)).expect("the drag");
    }
    turn(app, b, B);
    draw(app, b, A);
}

fn at_the_middle() -> DndEv {
    DndEv {
        x: 700.0,
        y: 450.0,
        own: 1,
        ..DndEv::default()
    }
}

/// Proves: a tab with text that is not saved moves with its text, and its undo works in the new window; the window it
/// left stays, with no tab.
#[test]
fn a_dragged_tab_keeps_its_unsaved_text_and_its_undo() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let mut app = two_windows(b, &ex, d.path());
        open(&mut app, b, d.path(), A, "one.txt");
        let file = d.path().join("one.txt");
        until_app(b, &ex, &mut app, |app| {
            app.pane_state(&file) == Some("ready")
        });
        draw(&mut app, b, A);
        let view = views_of(&mut app, A)[0];
        common::click(&mut app, b, A, start_of(view, 0));
        common::type_keys(&mut app, b, A, "x");
        assert_eq!(app.window_rows(A), ["xtext"]);
        carry_out(&mut app, b, "one.txt");
        let over = at_the_middle();
        over_b(
            &mut app,
            b,
            &[ShellEvent::DndEnter(over), ShellEvent::DndDrop(over)],
        );
        draw(&mut app, b, B);
        assert_eq!(app.window_rows(B), ["xtext"]);
        assert!(app.window_ids().contains(&A));
        assert!(!app.window_text(A).contains("one.txt"));
        command(&mut app, b, B, "edit.undo");
        assert_eq!(app.window_rows(B), ["text"]);
    })
    .unwrap();
}

/// Proves: a drag that ends with no drop (Escape, or a release beside all windows) leaves the tab where it was.
#[test]
fn a_drag_that_ends_with_no_drop_leaves_the_tab() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let mut app = two_windows(b, &ex, d.path());
        open(&mut app, b, d.path(), A, "one.txt");
        carry_out(&mut app, b, "one.txt");
        let over = at_the_middle();
        over_b(
            &mut app,
            b,
            &[ShellEvent::DndEnter(over), ShellEvent::DndLeave(over)],
        );
        app.step(Record::new(ShellEvent::DragDone(over), A, 0))
            .expect("the drag");
        turn(&mut app, b, A);
        assert!(app.window_text(A).contains("one.txt"));
        assert!(!app.window_text(B).contains("one.txt"));
        assert_eq!(app.window_ids().len(), 2);
    })
    .unwrap();
}

/// Proves: a window of another project accepts no tab and shows no mark.
#[test]
fn a_window_of_another_project_takes_no_tab() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let mut app = two_windows(b, &ex, d.path());
        open(&mut app, b, d.path(), A, "one.txt");
        app.show_project_in_for_test(b, B, other.path())
            .expect("the other project");
        turn(&mut app, b, B);
        carry_out(&mut app, b, "one.txt");
        acts();
        let over = at_the_middle();
        over_b(&mut app, b, &[ShellEvent::DndEnter(over)]);
        assert!(!acts().contains(&(B, WindowAct::DragAccept)));
        assert!(!app.window_text(B).contains("Drop here"));
        over_b(&mut app, b, &[ShellEvent::DndDrop(over)]);
        assert!(acts().contains(&(B, WindowAct::DragFinish(false))));
        assert!(app.window_text(A).contains("one.txt"));
    })
    .unwrap();
}

/// Proves: a terminal moves to another window of its project as a file does.
#[test]
fn a_terminal_is_dragged_to_another_window() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (mut stub, mut app, one) = started(b, &rt, dir.path(), ("a.txt", b"one\n", false));
        stub.answer("term/open", serde_json::json!({ "id": "t1" }));
        read_done(b, &rt, &mut app, &one);
        app.add_window(B, (1440, 900), 120);
        configure(&mut app, B, (1440, 900));
        draw(&mut app, b, B);
        app.open_path(B, one.parent().unwrap());
        until_app(b, &rt, &mut app, |app| app.project_at(B).is_some());
        command(&mut app, b, A, "term.new");
        rt.block_on(until(&mut stub, "term/open"));
        until_app(b, &rt, &mut app, |app| {
            draw(app, b, A);
            app.window_text(A).contains("Terminal")
        });
        let tab = middle(&mut app, A, "Terminal");
        pointer(&mut app, b, A, tab, None);
        pointer(&mut app, b, A, tab, Some(NHSHELL_BUTTON_PRESSED));
        pointer(&mut app, b, A, (tab.0, tab.1 + 40.0), None);
        pointer(&mut app, b, A, (tab.0, 2000.0), None);
        let over = at_the_middle();
        over_b(
            &mut app,
            b,
            &[ShellEvent::DndEnter(over), ShellEvent::DndDrop(over)],
        );
        draw(&mut app, b, B);
        assert!(app.window_text(B).contains("Terminal"));
        assert!(!app.window_text(A).contains("Terminal"));
        drop((stub, app, rt));
    })
    .unwrap();
}

/// Proves: a split makes a second tile in the window that asked, and none in the other window.
#[test]
fn a_split_is_of_its_own_window() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let mut app = two_windows(b, &ex, d.path());
        open(&mut app, b, d.path(), B, "one.txt");
        command(&mut app, b, B, "tile.split-right");
        assert_eq!(app.group_ids(B).len(), 2);
        assert_eq!(app.group_ids(A).len(), 1);
    })
    .unwrap();
}

/// A project with the file `a.rs` open and the keys in its text, in a window of SIZE.
fn with_panel(
    b: &saman::Blocking,
    rt: &saman::Executor,
    d: &Path,
    size: (i32, i32),
) -> (crate::explorer::Wire, App) {
    let root_is = crate::explorer::tree(&[], &["a.rs"]);
    let (stub, mut app, root) = crate::explorer::opened(b, rt, d, root_is);
    eitri::fs::write(b, root.join("a.rs"), "one\n").unwrap();
    app.pin_file_tab(1, &root.join("a.rs")).unwrap();
    draw(&mut app, b, 1);
    // the panel shows at the right, and the keys go back to the text
    command(&mut app, b, 1, "agent.focus");
    configure(&mut app, 1, size);
    draw(&mut app, b, 1);
    crate::pane::click_tab(&mut app, b, 1, "a.rs");
    assert!(app.keys_in(1).is_some(), "the text has the keys");
    (stub, app)
}

/// Proves: "Go to the tile at the right" into the Agents panel takes the keys there, the letters after it are not in the
/// file, and "at the left" goes back to the text; the Explorer at the left takes them the same way. In a narrow window the
/// panel is a drawer, and the same holds.
#[test]
fn the_keys_follow_into_the_side_panels_and_back() {
    saman::entry(|b| {
        for size in [(1440, 900), (700, 900)] {
            let d = tempfile::tempdir().unwrap();
            let ex = saman::Executor::new(1).unwrap();
            let (stub, mut app) = with_panel(b, &ex, d.path(), size);
            let rows = app.window_rows(1);
            command(&mut app, b, 1, "tile.focus-right");
            draw(&mut app, b, 1);
            assert!(app.agents_have_keys(1), "{size:?}: {}", app.window_text(1));
            crate::common::type_keys(&mut app, b, 1, "x");
            assert_eq!(app.window_rows(1), rows, "{size:?}");
            command(&mut app, b, 1, "tile.focus-left");
            draw(&mut app, b, 1);
            assert!(
                app.keys_in(1).is_some(),
                "{size:?}: the text has them again"
            );
            if size.0 > 1000 {
                command(&mut app, b, 1, "tile.focus-left");
                draw(&mut app, b, 1);
                assert_eq!(app.keys_in(1), None, "the Explorer has the keys");
                command(&mut app, b, 1, "tile.focus-right");
                draw(&mut app, b, 1);
                assert!(app.keys_in(1).is_some(), "the text has them again");
            }
            drop((app, stub));
        }
    })
    .unwrap();
}

/// Proves: `F6` goes from part to part, the Explorer, the tile and the Agents panel, and wraps; `Shift F6` goes back.
#[test]
fn f6_goes_from_part_to_part() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let (stub, mut app) = with_panel(b, &ex, d.path(), (1440, 900));
        let at = |app: &mut App, chord: &str| {
            crate::cursor::keys(app, b, &[chord]);
            draw(app, b, 1);
            (app.keys_in(1).is_some(), app.agents_have_keys(1))
        };
        let text = (true, false);
        let panel = (false, true);
        let explorer = (false, false);
        for want in [panel, explorer, text] {
            assert_eq!(at(&mut app, "f6"), want, "{}", app.window_text(1));
        }
        for want in [explorer, panel, text] {
            assert_eq!(at(&mut app, "shift+f6"), want, "{}", app.window_text(1));
        }
        drop((app, stub));
    })
    .unwrap();
}

/// Proves: "New window for this project" makes one more window, with one tile of its own.
#[test]
fn a_new_window_for_the_project_is_made() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let mut app = two_windows(b, &ex, d.path());
        command(&mut app, b, A, "window.new-for-project");
        assert_eq!(app.window_ids().len(), 3);
        assert_eq!(app.group_ids(100).len(), 1);
    })
    .unwrap();
}

/// Proves: in resize mode an arrow moves a border, and Escape ends the mode.
#[test]
fn an_arrow_in_resize_mode_moves_the_border() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let mut app = two_windows(b, &ex, d.path());
        open(&mut app, b, d.path(), A, "one.txt");
        command(&mut app, b, A, "tile.split-right");
        command(&mut app, b, A, "tile.resize");
        let widths = |app: &App| -> Vec<f32> { app.cards(A).iter().map(|r| r.w.0).collect() };
        let arrow = KeyEvent::plain(KeyCode::Named(Named::Left));
        let before = widths(&app);
        key(&mut app, b, A, arrow);
        let after = widths(&app);
        assert_ne!(before, after);
        key(
            &mut app,
            b,
            A,
            KeyEvent::plain(KeyCode::Named(Named::Escape)),
        );
        key(&mut app, b, A, arrow);
        assert_eq!(widths(&app), after, "the mode is over");
    })
    .unwrap();
}

/// Proves: a second Escape that has nothing to close shows the letters, and the next Escape closes them.
#[test]
fn two_escapes_show_the_letters() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let mut app = two_windows(b, &ex, d.path());
        open(&mut app, b, d.path(), A, "one.txt");
        command(&mut app, b, A, "tile.split-right");
        let tiles = app.group_ids(A);
        let escape = KeyEvent::plain(KeyCode::Named(Named::Escape));
        key(&mut app, b, A, escape);
        assert!(app.letters_text(A).is_empty(), "one Escape shows nothing");
        key(&mut app, b, A, escape);
        assert!(app.letters_text(A).contains("(current)"));
        key(&mut app, b, A, escape);
        assert!(app.letters_text(A).is_empty(), "Escape closes the letters");
        assert_eq!(app.group_ids(A), tiles);
    })
    .unwrap();
}
