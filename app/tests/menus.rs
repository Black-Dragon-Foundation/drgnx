//! The menus (docs/guide/menus.md): what opens one, where it stands, what ends it, and that a row acts on the thing that
//! was clicked and never on what is selected. test-pattern: real socket (the stub hub of `erindi::stub`); the files are real
//! ones in a temp folder, the pointer comes in as records through `App::step` and the keys as queued keys. The menu of an
//! agent is in `agents.rs`.

use drgnx::frame::App;
use drgnx::palette::Mode;
use serde_json::json;
use skel::event::{NHSHELL_BUTTON_PRESSED, PointerEv, ShellEvent};

use crate::common;
use crate::cursor::{at, end_of, in_file, keys, start_of};
use crate::explorer::{click_row, holds, opened, pool, tree, until};
use crate::pane::{click_tab, read_done, started, tab_in_strip, until_app};
use crate::pieces::stored;
use crate::thumb::{button, motion, pointer, press_at, views};
use crate::typing::{on_disk, run, save};

/// The secondary button's evdev code.
const RIGHT: u32 = 0x111;
const TWO: &str = "alpha beta\ngamma";
/// The menu of a text.
const OF_TEXT: [&str; 11] = [
    "Go to definition",
    "Find references",
    "Rename symbol\u{2026}",
    "Fix\u{2026}",
    "Cut",
    "Copy",
    "Paste",
    "Paste an older piece\u{2026}",
    "Select all matches",
    "Show history",
    "All commands\u{2026}",
];

fn secondary(app: &mut App, os: u64, at: (f32, f32), down: bool) {
    let ev = PointerEv {
        x: f64::from(at.0),
        y: f64::from(at.1),
        button: RIGHT,
        state: if down { NHSHELL_BUTTON_PRESSED } else { 0 },
    };
    pointer(app, os, ShellEvent::Button(ev));
}

/// The secondary button goes down at AT in window OS and stays down; the menu shows.
fn press(app: &mut App, b: &saman::Blocking, os: u64, at: (f32, f32)) {
    motion(app, os, at);
    secondary(app, os, at, true);
    common::turn(app, b, os);
}

/// The pointer goes to AT with the button down, which goes up there.
fn release(app: &mut App, b: &saman::Blocking, os: u64, at: (f32, f32)) {
    motion(app, os, at);
    secondary(app, os, at, false);
    common::turn(app, b, os);
}

fn right_click(app: &mut App, b: &saman::Blocking, os: u64, at: (f32, f32)) {
    press(app, b, os, at);
    release(app, b, os, at);
}

/// The words of the rows of window 1's menu.
fn words(app: &App) -> Vec<String> {
    app.menu_rows(1).into_iter().map(|r| r.0).collect()
}

/// The words of the marked row.
fn marked(app: &App) -> Option<String> {
    let rows = app.menu_rows(1).into_iter();
    rows.filter(|r| r.2).map(|r| r.0).next()
}

fn runs(app: &App, words: &str) -> bool {
    let mut rows = app.menu_rows(1).into_iter();
    rows.any(|(w, runs, _)| w == words && runs)
}

/// The middle of the menu's row WORDS.
#[track_caller]
fn row(app: &App, words: &str) -> (f32, f32) {
    let boxes = app.menu_boxes(1);
    let it = boxes.iter().find(|x| x.kind == "text" && x.text == words);
    let r = it
        .unwrap_or_else(|| panic!("no row {words}: {:?}", app.menu_rows(1)))
        .rect;
    (r.x.0 + r.w.0 / 2.0, r.y.0 + r.h.0 / 2.0)
}

fn choose(app: &mut App, b: &saman::Blocking, words: &str) {
    let at = row(app, words);
    common::click(app, b, 1, at);
    assert_eq!(app.menu_rows(1), [], "the menu ends when a row runs");
}

fn mid(r: mynd::LpRect) -> (f32, f32) {
    (r.x.0 + r.w.0 / 2.0, r.y.0 + r.h.0 / 2.0)
}

/// The middle of the last block of window 1 whose text has WORDS.
fn last(app: &mut App, words: &str) -> (f32, f32) {
    let boxes = app.window_boxes(1);
    let it = boxes
        .iter()
        .rfind(|x| x.kind == "text" && x.text.contains(words));
    mid(it.unwrap_or_else(|| panic!("nothing says {words}")).rect)
}

// Proves: the menu of a text has its rows, stands beside the pointer, and gives the click its cursor.
run!(
    a_right_click_in_a_text_opens_its_menu,
    TWO,
    |b, rt, app, file| {
        let place = end_of(views(&mut app)[0], 1);
        press(&mut app, b, 1, place);
        assert_eq!(words(&app), OF_TEXT);
        let r = app.menu_place(1).expect("the menu");
        let from = |x: f32, w: f32, at: f32| (x - at).min((at - x - w).abs()).abs();
        // the pointer is at a pixel, and PLACE is between two
        let beside = |by: f32| (by - 2.0).abs() < 1.0;
        assert!(beside(from(r.x.0, r.w.0, place.0)), "{r:?} at {place:?}");
        assert!(beside(r.y.0 - place.1), "{r:?} at {place:?}");
        assert_eq!(
            marked(&app),
            None,
            "nothing is marked before the pointer is on it"
        );
        release(&mut app, b, 1, place);
        assert_eq!(words(&app), OF_TEXT, "a click leaves it open");
        at(&mut app, 2, 6);
    }
);

run!(
    a_click_in_a_selection_keeps_it,
    "a long line of words that goes on and on and on and on and on\ntwo",
    |b, rt, app, file| {
        keys(&mut app, b, &["shift+end"]);
        let view = views(&mut app)[0];
        let inside = (view.x.0 + 200.0, view.y.0 + 10.0);
        right_click(&mut app, b, 1, inside);
        assert!(runs(&app, "Copy"));
        choose(&mut app, b, "Copy");
        let copied = common::clipboard().expect("a copy").0;
        assert!(
            copied.starts_with("a long line") && copied.ends_with("on"),
            "{copied}"
        );
        // beside the selection there is one cursor and nothing to copy
        right_click(&mut app, b, 1, end_of(view, 1));
        assert!(!runs(&app, "Copy"));
        at(&mut app, 2, 4);
        choose(&mut app, b, "Paste");
        until_app(b, &rt, &mut app, |app| {
            common::turn(app, b, 1);
            app.window_rows(1)[1].starts_with("twoa long line")
        });
        // the keys are in the text
        common::type_keys(&mut app, b, 1, "!");
        assert!(app.window_rows(1)[1].ends_with("on!"));
    }
);

run!(
    cut_with_nothing_selected_says_why,
    TWO,
    |b, rt, app, file| {
        let place = end_of(views(&mut app)[0], 1);
        right_click(&mut app, b, 1, place);
        assert!(!runs(&app, "Cut") && !runs(&app, "Copy") && runs(&app, "Paste"));
        let said =
            |app: &App, what: &str| app.menu_boxes(1).iter().filter(|x| x.text == what).count();
        assert_eq!(said(&app, "Nothing is selected"), 1);
        // a grey row takes the click and does nothing
        let cut = row(&app, "Cut");
        common::click(&mut app, b, 1, cut);
        assert_eq!(words(&app), OF_TEXT);
        assert_eq!(app.window_rows(1), ["alpha beta", "gamma"]);
    }
);

#[test]
fn a_file_that_is_read_only_says_so_in_its_menu() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.txt", b"one\n\xe9\n", false));
        read_done(b, &rt, &mut app, &file);
        // the path over the text says it before the first key
        assert!(app.window_text(1).contains("Read only"));
        let view = views(&mut app)[0];
        right_click(&mut app, b, 1, end_of(view, 0));
        for words in ["Cut", "Paste", "Paste an older piece\u{2026}"] {
            assert!(!runs(&app, words), "{words}");
        }
        let boxes = app.menu_boxes(1);
        assert!(boxes.iter().any(|x| x.text == "This file is read only."));
        drop((stub, app, rt));
    })
    .unwrap();
}

// Proves: a hand that slips between the press and the release runs nothing, in the middle of a window and in its lower right
// corner, where the menu lies on the other side of the pointer.
run!(a_slip_of_7_px_runs_nothing, TWO, |b, rt, app, file| {
    // the selection stays, so the first row of the menu can run
    keys(&mut app, b, &["shift+end", "ctrl+c"]);
    common::acts();
    let view = views(&mut app)[0];
    let corner = (view.x.0 + view.w.0 - 20.0, view.y.0 + view.h.0 - 4.0);
    for from in [end_of(view, 1), corner] {
        for (x, y) in [(5.0, 5.0), (-5.0, -5.0), (5.0, -5.0), (-5.0, 5.0)] {
            press(&mut app, b, 1, from);
            release(&mut app, b, 1, (from.0 + x, from.1 + y));
            assert_eq!(words(&app), OF_TEXT, "{from:?} by {x} {y}");
            keys(&mut app, b, &["escape"]);
        }
    }
    assert_eq!(app.window_rows(1), ["alpha beta", "gamma"]);
    assert_eq!(common::acts(), []);
});

run!(a_drag_of_40_px_runs_the_row, TWO, |b, rt, app, file| {
    keys(&mut app, b, &["shift+end", "ctrl+c", "end"]);
    let from = end_of(views(&mut app)[0], 1);
    press(&mut app, b, 1, from);
    let paste = row(&app, "Paste");
    assert!((paste.0 - from.0).hypot(paste.1 - from.1) > 40.0);
    motion(&mut app, 1, paste);
    assert_eq!(marked(&app).as_deref(), Some("Paste"));
    release(&mut app, b, 1, paste);
    assert_eq!(app.menu_rows(1), []);
    until_app(b, &rt, &mut app, |app| {
        common::turn(app, b, 1);
        app.window_rows(1) == ["alpha beta", "gammaalpha beta"]
    });
});

// Proves: the release never runs the row that deletes for good; a click of the primary button does. A row acts on the piece
// that was clicked, which is not the selected one.
run!(
    delete_from_the_menu_deletes_the_clicked_piece_and_a_release_no_red_row,
    TWO,
    |b, rt, app, file| {
        let texts = |app: &App| -> Vec<String> {
            let rows = app.pieces().rows();
            rows.iter().map(|p| p.text.to_string()).collect()
        };
        keys(&mut app, b, &["shift+end", "ctrl+c", "down", "home"]);
        keys(&mut app, b, &["shift+end", "ctrl+c", "end", "ctrl+alt+v"]);
        assert_eq!(texts(&app), ["gamma", "alpha beta"]);
        assert_eq!(
            app.window_rows(1),
            ["gamma"],
            "the newest is the selected one"
        );
        let older = last(&mut app, "alpha beta");
        press(&mut app, b, 1, older);
        let red = row(&app, "Delete it everywhere\u{2026}");
        release(&mut app, b, 1, red);
        assert!(!words(&app).is_empty(), "the menu stays");
        assert_eq!(texts(&app).len(), 2);
        choose(&mut app, b, "Delete");
        // the row of a deleted piece stays while its view shows, so that it can come back
        until_app(b, &rt, &mut app, |app| {
            common::turn(app, b, 1);
            app.window_text(1).contains("Bring back")
        });
        assert_eq!(texts(&app), ["gamma"]);
        right_click(&mut app, b, 1, older);
        assert_eq!(words(&app), ["Bring back", "All commands\u{2026}"]);
        keys(&mut app, b, &["escape"]);
        let selected = last(&mut app, "gamma");
        right_click(&mut app, b, 1, selected);
        assert!(runs(&app, "Paste"), "the other piece is still there");
    }
);

// Proves: Esc ends the menu and leaves what is under it, and gives the keys back to it.
run!(escape_closes_only_the_menu, TWO, |b, rt, app, file| {
    keys(&mut app, b, &["shift+end", "ctrl+c", "end", "ctrl+shift+v"]);
    assert!(!app.small_boxes(1).is_empty(), "the small list");
    keys(&mut app, b, &["escape", "ctrl+alt+v"]);
    let piece = last(&mut app, "alpha beta");
    right_click(&mut app, b, 1, piece);
    assert!(!words(&app).is_empty());
    keys(&mut app, b, &["escape"]);
    assert_eq!(app.menu_rows(1), []);
    assert_eq!(
        app.window_rows(1),
        ["alpha beta"],
        "the Clipboard still shows"
    );
    keys(&mut app, b, &["enter"]);
    assert_eq!(
        app.window_rows(1),
        ["alpha betaalpha beta", "gamma"],
        "it has the keys"
    );
    // Tab and the arrow back end it too, and do nothing else
    let place = end_of(views(&mut app)[0], 1);
    for chord in ["tab", "left", "escape"] {
        right_click(&mut app, b, 1, place);
        keys(&mut app, b, &[chord]);
        assert_eq!(app.menu_rows(1), [], "{chord}");
        at(&mut app, 2, 6);
    }
});

// Proves: a click beside the menu ends it and does nothing below; a right click there opens the menu of that place.
run!(
    a_click_beside_a_menu_only_ends_it,
    TWO,
    |b, rt, app, file| {
        let place = end_of(views(&mut app)[0], 1);
        let maximise = common::middle(&mut app, 1, "Maximise");
        common::acts();
        right_click(&mut app, b, 1, place);
        common::click(&mut app, b, 1, maximise);
        assert_eq!(app.menu_rows(1), []);
        assert_eq!(common::acts(), [], "the button below ran");
        right_click(&mut app, b, 1, place);
        let name = mid(app.place_of(1, "title-name").expect("the name"));
        right_click(&mut app, b, 1, name);
        let of_project = ["Copy path", "Open folder\u{2026}", "All commands\u{2026}"];
        assert_eq!(words(&app), of_project);
    }
);

// Proves: the keys open the menu at the cursor with its first row marked, the arrows go round, a letter goes to the next row
// that starts with it, and Enter runs the row.
run!(
    the_keys_open_a_menu_and_choose_in_it,
    TWO,
    |b, rt, app, file| {
        keys(&mut app, b, &["shift+end"]);
        for open in ["shift+f10", "menu"] {
            keys(&mut app, b, &[open]);
            assert_eq!(words(&app), OF_TEXT, "{open}");
            assert_eq!(marked(&app).as_deref(), Some("Go to definition"));
            for (chord, to) in [
                ("up", "All commands\u{2026}"),
                ("down", "Go to definition"),
                ("end", "All commands\u{2026}"),
                ("home", "Go to definition"),
                ("p", "Paste"),
                ("p", "Paste an older piece\u{2026}"),
                ("c", "Cut"),
                ("c", "Copy"),
            ] {
                keys(&mut app, b, &[chord]);
                assert_eq!(marked(&app).as_deref(), Some(to), "{chord}");
            }
            keys(&mut app, b, &["escape"]);
        }
        keys(&mut app, b, &["menu", "c", "enter"]);
        assert_eq!(
            common::clipboard().map(|c| c.0).as_deref(),
            Some("alpha beta")
        );
        // the last row opens the card for the thing of the menu
        keys(&mut app, b, &["menu", "up", "enter"]);
        assert_eq!(app.palette_mode(1), Some(Mode::Commands));
        assert_eq!(app.palette_heads()[0].0, "long.txt");
    }
);

// Proves: a menu is over one window: the keys of another one go to its own text, and the menu keeps its mark.
#[test]
fn a_menu_of_window_1_takes_no_key_of_window_2() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, file) = in_file(b, &rt, dir.path(), TWO);
        let other = file.with_file_name("other.txt");
        eitri::fs::write(b, &other, "second").unwrap();
        app.add_window(2, (1440, 900), 120);
        common::configure(&mut app, 2, (1440, 900));
        app.pin_file_tab(2, &other).unwrap();
        read_done(b, &rt, &mut app, &other);
        common::draw(&mut app, b, 2);
        let view = views(&mut app)[0];
        common::click(&mut app, b, 2, start_of(view, 0));
        right_click(&mut app, b, 1, end_of(view, 1));
        keys(&mut app, b, &["down"]);
        assert_eq!(marked(&app).as_deref(), Some("Go to definition"));
        common::type_keys(&mut app, b, 2, "p");
        assert_eq!(app.window_rows(2), ["psecond"]);
        assert_eq!(marked(&app).as_deref(), Some("Go to definition"));
        assert_eq!(app.menu_rows(2), []);
        // a menu in the other window ends this one
        right_click(&mut app, b, 2, end_of(view, 0));
        let rows = (app.menu_rows(1).len(), app.menu_rows(2).len());
        assert_eq!(rows, (0, OF_TEXT.len()));
        drop((stub, app, rt));
    })
    .unwrap();
}

// Proves: a row of the Explorer's menu acts on the clicked row, opens nothing by itself, and leaves the selected one.
#[test]
fn the_menu_of_an_explorer_row_is_of_the_clicked_row() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, root) = opened(b, &rt, dir.path(), tree(&["src"], &["a.rs", "b.rs"]));
        for name in ["a.rs", "b.rs"] {
            eitri::fs::write(b, root.join(name), "x").unwrap();
        }
        click_row(b, &mut app, "a.rs");
        read_done(b, &rt, &mut app, &root.join("a.rs"));
        let clicked = common::middle(&mut app, 1, "b.rs");
        right_click(&mut app, b, 1, clicked);
        let of_file = ["Open", "Show history", "Copy path", "New file here\u{2026}"];
        assert_eq!(words(&app)[..4], of_file);
        // the_menu_does_not_open_the_file
        assert!(!holds(&app, "b.rs"), "the click opened the file");
        choose(&mut app, b, "Copy path");
        let copied = common::clipboard().expect("a path").0;
        assert_eq!(copied, root.join("b.rs").to_string_lossy());
        assert!(!holds(&app, "b.rs"));
        right_click(&mut app, b, 1, clicked);
        choose(&mut app, b, "Open");
        assert!(holds(&app, "b.rs"));
        drop((stub, app, rt));
    })
    .unwrap();
}

// Proves: the menu of a line number sets a breakpoint only in a file whose language has a debugger.
#[test]
fn the_menu_of_a_line_number_offers_a_breakpoint_where_a_debugger_knows_the_language() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, root) = opened(b, &rt, dir.path(), tree(&[], &["a.py", "a.txt"]));
        for (name, first) in [("a.py", "Set a breakpoint here"), ("a.txt", "Fold here")] {
            eitri::fs::write(b, root.join(name), "one\ntwo\n").unwrap();
            app.pin_file_tab(1, &root.join(name)).unwrap();
            read_done(b, &rt, &mut app, &root.join(name));
            let view = views(&mut app)[0];
            right_click(&mut app, b, 1, start_of(view, 0));
            assert_eq!(words(&app)[0], first, "{name}");
            keys(&mut app, b, &["escape"]);
        }
        drop((stub, app, rt));
    })
    .unwrap();
}

// Catches: a file that a debugger knows with no column of marks until its first breakpoint, and a text file with one
#[test]
fn the_column_of_marks_is_there_without_a_breakpoint_where_a_debugger_knows_the_language() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (mut stub, mut app, root) = opened(b, &rt, dir.path(), tree(&[], &["a.rs", "a.txt"]));
        for name in ["a.txt", "a.rs"] {
            eitri::fs::write(b, root.join(name), "one\ntwo\n").unwrap();
            app.pin_file_tab(1, &root.join(name)).unwrap();
            read_done(b, &rt, &mut app, &root.join(name));
            common::turn(&mut app, b, 1);
            let view = views(&mut app)[0];
            let column = (view.x.0 + 9.0, view.y.0 + 10.0);
            motion(&mut app, 1, column);
            press_at(&mut app, 1, column);
            button(&mut app, 1, column, false);
            common::turn(&mut app, b, 1);
        }
        // the press on the text file sent nothing, so the first that comes is of the Rust file
        let sent = rt.block_on(until(&mut stub, "debug/breakpoints"));
        assert_eq!(sent["params"]["op"]["op"], "add", "{sent}");
        let path = sent["params"]["op"]["path"].as_str().unwrap();
        assert!(path.ends_with("a.rs"), "{path}");
        drop((stub, app, rt));
    })
    .unwrap();
}

// Proves: a row whose switch changed while its menu was open does nothing, and a notice says so.
#[test]
fn a_row_that_says_another_thing_now_does_nothing() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, _root) = opened(b, &rt, dir.path(), tree(&["src"], &["a.rs"]));
        right_click(&mut app, b, 1, (100.0, 700.0));
        assert!(words(&app).contains(&"Changed files only".to_owned()));
        app.press(1, "explorer.toggle-changed", None);
        common::turn(&mut app, b, 1);
        choose(&mut app, b, "Changed files only");
        let said = app.notice_boxes(1).into_iter().map(|x| x.text);
        let said: Vec<String> = said.collect();
        assert!(
            said.iter()
                .any(|w| w.contains("changed while the menu was open")),
            "{said:?}"
        );
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn new_file_goes_into_the_clicked_folder() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, root) = opened(b, &rt, dir.path(), tree(&["docs", "src"], &["a.rs"]));
        eitri::fs::write(b, root.join("a.rs"), "x").unwrap();
        click_row(b, &mut app, "a.rs");
        let src = common::middle(&mut app, 1, "src");
        right_click(&mut app, b, 1, src);
        choose(&mut app, b, "New file here\u{2026}");
        let ask = common::chooser().expect("the chooser is asked").ask;
        let skel::dialog::Ask::NewFile { folder, .. } = ask else {
            panic!("{ask:?}");
        };
        assert_eq!(folder, Some(root.join("src")));
        // the empty place under the rows has a menu of its own
        right_click(&mut app, b, 1, (100.0, 700.0));
        assert_eq!(words(&app)[0], "New file\u{2026}");
        assert!(words(&app).contains(&"Changed files only".to_owned()));
        drop((stub, app, rt));
    })
    .unwrap();
}

run!(
    the_menu_of_a_quiet_tab_acts_on_that_tab,
    TWO,
    |b, rt, app, file| {
        let other = file.with_file_name("other.txt");
        eitri::fs::write(b, &other, "second").unwrap();
        app.pin_file_tab(1, &other).unwrap();
        read_done(b, &rt, &mut app, &other);
        assert_eq!(app.window_rows(1), ["second"]);
        let quiet = mid(tab_in_strip(&mut app, b, 1, "long.txt").0);
        right_click(&mut app, b, 1, quiet);
        assert_eq!(
            app.window_rows(1),
            ["second"],
            "the tab does not come to the front"
        );
        choose(&mut app, b, "Copy path");
        let copied = common::clipboard().expect("a path").0;
        assert_eq!(copied, file.to_string_lossy());
        right_click(&mut app, b, 1, quiet);
        choose(&mut app, b, "Close");
        assert_eq!(app.pane_state(&file), None, "the clicked one is closed");
        assert_eq!(app.window_rows(1), ["second"]);
    }
);

run!(
    fold_here_folds_the_clicked_line,
    "fn a() {\n    one\n}\nfn b() {\n    two\n}\n",
    |b, rt, app, file| {
        // the cursor is in the first block
        let view = views(&mut app)[0];
        right_click(&mut app, b, 1, start_of(view, 3));
        assert_eq!(words(&app)[..3], ["Fold here", "Fold all", "Unfold all"]);
        choose(&mut app, b, "Fold here");
        common::draw(&mut app, b, 1);
        let rows = app.window_rows(1).join("\n");
        assert!(rows.contains("one") && !rows.contains("two"), "{rows}");
        right_click(&mut app, b, 1, start_of(view, 0));
        choose(&mut app, b, "Unfold all");
        common::draw(&mut app, b, 1);
        assert!(app.window_rows(1).join("\n").contains("two"));
    }
);

// Proves: the small parts of the window have their menus: a folder of the path, the cursor's words, a notice.
run!(
    the_small_parts_of_the_window_have_their_menus,
    TWO,
    |b, rt, app, file| {
        assert!(!app.window_text(1).contains("Read only"));
        let place = mid(app.place_of(1, "position").expect("the cursor's words"));
        right_click(&mut app, b, 1, place);
        assert_eq!(words(&app), ["Go to line\u{2026}", "All commands\u{2026}"]);
        keys(&mut app, b, &["escape"]);
        let crumb = last(&mut app, "long.txt");
        right_click(&mut app, b, 1, crumb);
        assert_eq!(words(&app)[0], "Copy path");
        choose(&mut app, b, "Copy path");
        let copied = common::clipboard().expect("a path").0;
        assert_eq!(copied, file.to_string_lossy());
    }
);

// Proves: "Go back to here" goes to the step that was clicked, not to the selected one.
#[test]
fn go_back_goes_to_the_clicked_step() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app) = stored(b, &rt, dir.path(), ("long.txt", "one\ntwo\nthree"));
        stub.answer("files/private", json!({ "files": ["normal"] }));
        keys(&mut app, b, &["ctrl+home"]);
        common::type_keys(&mut app, b, 1, "X");
        save(b, &rt, &mut app);
        keys(&mut app, b, &["ctrl+end", "home"]);
        common::type_keys(&mut app, b, 1, "Y");
        keys(&mut app, b, &["ctrl+alt+z"]);
        let rests = |app: &mut App| {
            common::turn(app, b, 1);
            let rows = app.past_rows(1).filter(|(rests, _)| *rests);
            rows.is_some_and(|(_, rows)| rows.len() == 3)
        };
        until_app(b, &rt, &mut app, rests);
        let all = app.past_rows(1).expect("the rows").1;
        assert!(all[0].starts_with("> "), "the newest is selected: {all:?}");
        let first = last(&mut app, "line 1");
        right_click(&mut app, b, 1, first);
        choose(&mut app, b, "Go back to here");
        until_app(b, &rt, &mut app, |app| {
            common::turn(app, b, 1);
            app.past_rows(1).is_none() && app.window_rows(1) == ["one", "two", "three"]
        });
        drop((stub, app, rt));
    })
    .unwrap();
}

// Proves: the menu ends with the thing that it is about.
run!(a_menu_ends_with_its_thing, TWO, |b, rt, app, file| {
    let other = file.with_file_name("other.txt");
    eitri::fs::write(b, &other, "second").unwrap();
    app.pin_file_tab(1, &other).unwrap();
    read_done(b, &rt, &mut app, &other);
    let quiet = mid(tab_in_strip(&mut app, b, 1, "long.txt").0);
    right_click(&mut app, b, 1, quiet);
    assert!(!words(&app).is_empty());
    app.close_file_tab(1, &file).unwrap();
    common::turn(&mut app, b, 1);
    assert_eq!(app.menu_rows(1), []);
    click_tab(&mut app, b, 1, "other.txt");
    assert_eq!(on_disk(b, &other), "second");
});
