//! The cursor and the selection in a file that is read only (docs/develop/text-pane.md).
//! test-pattern: real socket (the stub hub of `erindi::stub`); the files are real ones in a temp folder, the keys and
//! the pointer come in as records and queued keys, and what the user sees is read from the app's window and frame.

use drgnx::frame::{App, WindowAct};
use skel::event::{NHSHELL_BUTTON_PRESSED, PointerEv, Record, ShellEvent};
use std::path::PathBuf;

use crate::common;
use crate::explorer::{Wire, pool};
use crate::pane::rows_are;
use crate::thumb::{button, file_of, motion, numbered_lines, pointer, press_at, views};
use crate::wrap::no_wrap;

/// The height of a line of code.
const LINE: f32 = 21.0;
const TEXT: &str = "alpha beta\nsecond line here\nthird\n\nlast";

/// A point near the start of row ROW of VIEW: in the gutter, so it is column 1.
pub(crate) fn start_of(view: mynd::LpRect, row: usize) -> (f32, f32) {
    (view.x.0 + 2.0, view.y.0 + LINE * row as f32 + 10.0)
}

/// A point past the end of a short row ROW of VIEW.
pub(crate) fn end_of(view: mynd::LpRect, row: usize) -> (f32, f32) {
    (
        view.x.0 + view.w.0 - 30.0,
        view.y.0 + LINE * row as f32 + 10.0,
    )
}

fn click(app: &mut App, b: &saman::Blocking, at: (f32, f32)) {
    press_at(app, 1, at);
    button(app, 1, at, false);
    common::draw(app, b, 1);
}

/// An editor with TEXT, the view focused, the cursor at its start.
pub(crate) fn in_file(
    b: &saman::Blocking,
    rt: &saman::Executor,
    dir: &std::path::Path,
    text: &str,
) -> (Wire, App, PathBuf) {
    let (stub, mut app, file) = file_of(b, rt, dir, text);
    let view = views(&mut app)[0];
    click(&mut app, b, start_of(view, 0));
    (stub, app, file)
}

pub(crate) fn keys(app: &mut App, b: &saman::Blocking, chords: &[&str]) {
    for chord in chords {
        let ev = lykill::parse_chord(chord).expect("a chord")[0];
        common::key(app, b, 1, ev);
    }
}

#[track_caller]
pub(crate) fn at(app: &mut App, line: usize, col: usize) {
    let want = format!("Ln {line}, Col {col}");
    let text = app.window_text(1);
    let got = text
        .split("Ln ")
        .nth(1)
        .map(|s| format!("Ln {}", s.chars().take(20).collect::<String>()));
    assert!(
        got.as_deref().is_some_and(|g| g
            .strip_prefix(&want)
            .is_some_and(|r| !r.starts_with(|c: char| c.is_ascii_digit()))),
        "the cursor is at {got:?}, not {want}"
    );
}

/// What the key CHORD puts on the clipboard.
pub(crate) fn copied(app: &mut App, b: &saman::Blocking, chord: &str) -> Vec<String> {
    common::acts();
    keys(app, b, &[chord]);
    common::acts()
        .into_iter()
        .filter_map(|(_, act)| match act {
            WindowAct::CopyText { text, .. } => Some(text.to_string()),
            _ => None,
        })
        .collect()
}

pub(crate) fn copy(app: &mut App, b: &saman::Blocking) -> Vec<String> {
    copied(app, b, "ctrl+c")
}

/// The number of the line at the top of the view.
fn top(app: &mut App) -> usize {
    let row = app.window_rows(1)[0].clone();
    row.strip_prefix("line ")
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("not a numbered row: {row}"))
}

macro_rules! run {
    ($name:ident, $text:expr, |$b:ident, $app:ident| $body:block) => {
        #[test]
        fn $name() {
            saman::entry(|$b| {
                let rt = pool();
                let dir = tempfile::tempdir().unwrap();
                let (stub, mut $app, file) = in_file($b, &rt, dir.path(), $text);
                $body
                drop((stub, $app, rt, file));
            })
            .unwrap();
        }
    };
}

run!(
    left_and_right_move_by_a_character_and_cross_lines,
    "ab\ncd\n",
    |b, app| {
        at(&mut app, 1, 1);
        keys(&mut app, b, &["right"]);
        at(&mut app, 1, 2);
        keys(&mut app, b, &["right", "right"]);
        at(&mut app, 2, 1);
        keys(&mut app, b, &["left"]);
        at(&mut app, 1, 3);
        keys(&mut app, b, &["left", "left", "left"]);
        at(&mut app, 1, 1);
    }
);

run!(
    up_and_down_keep_the_wanted_column,
    "abcdefghij\nab\nabcdefghij\n",
    |b, app| {
        keys(&mut app, b, &["end"]);
        at(&mut app, 1, 11);
        keys(&mut app, b, &["down"]);
        at(&mut app, 2, 3);
        keys(&mut app, b, &["down"]);
        at(&mut app, 3, 11);
        keys(&mut app, b, &["up", "up"]);
        at(&mut app, 1, 11);
        keys(&mut app, b, &["up"]);
        at(&mut app, 1, 1);
    }
);

run!(
    word_left_and_word_right,
    "alpha  beta_1 + gamma\nnext",
    |b, app| {
        keys(&mut app, b, &["ctrl+right"]);
        at(&mut app, 1, 6);
        keys(&mut app, b, &["ctrl+right"]);
        at(&mut app, 1, 14);
        keys(&mut app, b, &["ctrl+right"]);
        at(&mut app, 1, 16);
        keys(&mut app, b, &["ctrl+left"]);
        at(&mut app, 1, 15);
        keys(&mut app, b, &["end", "ctrl+right"]);
        at(&mut app, 2, 5);
        keys(&mut app, b, &["ctrl+left", "ctrl+left"]);
        at(&mut app, 1, 17);
    }
);

run!(home_end_and_the_ends_of_the_file, TEXT, |b, app| {
    keys(&mut app, b, &["end"]);
    at(&mut app, 1, 11);
    keys(&mut app, b, &["home"]);
    at(&mut app, 1, 1);
    keys(&mut app, b, &["ctrl+end"]);
    at(&mut app, 5, 5);
    keys(&mut app, b, &["right", "down"]);
    at(&mut app, 5, 5);
    keys(&mut app, b, &["ctrl+home"]);
    at(&mut app, 1, 1);
});

run!(
    page_keys_move_the_cursor_and_the_text,
    &numbered_lines(500),
    |b, app| {
        keys(&mut app, b, &["down", "down", "pagedown"]);
        let first = top(&mut app);
        assert!(first > 10, "the text did not move by a page: {first}");
        at(&mut app, first + 3, 1);
        keys(&mut app, b, &["pageup"]);
        assert_eq!(top(&mut app), 0);
        at(&mut app, 3, 1);
    }
);

run!(
    the_view_follows_the_cursor,
    &numbered_lines(500),
    |b, app| {
        keys(&mut app, b, &["ctrl+end"]);
        assert_eq!(
            app.window_rows(1).last().map(String::as_str),
            Some("line 499")
        );
        keys(&mut app, b, &["ctrl+home"]);
        assert_eq!(top(&mut app), 0);
        // the thumb moves the text and not the cursor; the next key brings the cursor back
        let view = views(&mut app)[0];
        let bar = (view.x.0 + view.w.0 - 6.0, view.y.0 + view.h.0 - 20.0);
        click(&mut app, b, bar);
        assert!(top(&mut app) > 100);
        at(&mut app, 1, 1);
        keys(&mut app, b, &["down"]);
        assert_eq!(top(&mut app), 1);
        at(&mut app, 2, 1);
    }
);

run!(
    the_view_follows_the_cursor_along_a_long_line,
    &"a".repeat(600),
    |b, app| {
        no_wrap(&mut app, b);
        keys(&mut app, b, &["end"]);
        at(&mut app, 1, 601);
        // the left edge of the view is not the start of the line now
        let view = views(&mut app)[0];
        click(&mut app, b, start_of(view, 0));
        let text = app.window_text(1);
        let col = text
            .split("Ln 1, Col ")
            .nth(1)
            .map(|s| {
                s.chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
            })
            .and_then(|d| d.parse::<usize>().ok());
        assert!(col.is_some_and(|c| c > 100), "the click is at {col:?}");
        keys(&mut app, b, &["home"]);
        at(&mut app, 1, 1);
    }
);

run!(
    a_step_is_one_grapheme,
    "e\u{301}x\n\u{1F468}\u{200D}\u{1F469}y\n",
    |b, app| {
        keys(&mut app, b, &["right"]);
        at(&mut app, 1, 3);
        keys(&mut app, b, &["left"]);
        at(&mut app, 1, 1);
        keys(&mut app, b, &["down", "right"]);
        at(&mut app, 2, 4);
    }
);

run!(
    up_and_down_go_by_the_columns_the_user_sees_of_wide_characters,
    "\u{6F22}\u{5B57}x\nabcdef\n",
    |b, app| {
        keys(&mut app, b, &["right"]);
        at(&mut app, 1, 2);
        keys(&mut app, b, &["down"]);
        at(&mut app, 2, 3);
        keys(&mut app, b, &["up"]);
        at(&mut app, 1, 2);
    }
);

run!(
    up_and_down_go_by_the_columns_of_a_tab,
    "\tx\nabcdefgh\n",
    |b, app| {
        keys(&mut app, b, &["right"]);
        at(&mut app, 1, 2);
        keys(&mut app, b, &["down"]);
        at(&mut app, 2, 5);
        keys(&mut app, b, &["up"]);
        at(&mut app, 1, 2);
    }
);

run!(
    a_line_end_of_a_crlf_file_is_before_the_return,
    "ab\r\ncd\r\n",
    |b, app| {
        keys(&mut app, b, &["end"]);
        at(&mut app, 1, 3);
        keys(&mut app, b, &["right"]);
        at(&mut app, 2, 1);
        keys(&mut app, b, &["left"]);
        at(&mut app, 1, 3);
    }
);

run!(an_empty_file_takes_every_key, "", |b, app| {
    keys(
        &mut app,
        b,
        &[
            "right",
            "down",
            "pagedown",
            "ctrl+end",
            "ctrl+right",
            "shift+down",
            "ctrl+a",
        ],
    );
    at(&mut app, 1, 1);
    assert!(copy(&mut app, b).is_empty());
});

run!(
    a_very_long_line_moves_by_one_character_too,
    &"a".repeat(100_000),
    |b, app| {
        no_wrap(&mut app, b);
        keys(&mut app, b, &["end"]);
        at(&mut app, 1, 100_001);
        keys(&mut app, b, &["left"]);
        at(&mut app, 1, 100_000);
        keys(&mut app, b, &["ctrl+left"]);
        at(&mut app, 1, 1);
    }
);

run!(copy_gives_the_selection_to_the_clipboard, TEXT, |b, app| {
    assert!(copy(&mut app, b).is_empty(), "nothing is selected");
    keys(&mut app, b, &["shift+right", "shift+right", "shift+right"]);
    assert_eq!(copy(&mut app, b), ["alp"]);
    keys(&mut app, b, &["shift+left"]);
    assert_eq!(copy(&mut app, b), ["al"]);
    keys(&mut app, b, &["home", "shift+end"]);
    assert_eq!(copy(&mut app, b), ["alpha beta"]);
    keys(&mut app, b, &["home", "shift+down"]);
    assert_eq!(copy(&mut app, b), ["alpha beta\n"]);
    keys(&mut app, b, &["ctrl+home", "ctrl+shift+right"]);
    assert_eq!(copy(&mut app, b), ["alpha"]);
    keys(&mut app, b, &["ctrl+home", "ctrl+shift+end"]);
    assert_eq!(copy(&mut app, b), [TEXT]);
    keys(&mut app, b, &["shift+home"]);
    assert_eq!(
        copy(&mut app, b),
        ["alpha beta\nsecond line here\nthird\n\n"]
    );
    keys(&mut app, b, &["ctrl+home", "ctrl+a"]);
    assert_eq!(copy(&mut app, b), [TEXT]);
    keys(&mut app, b, &["ctrl+home", "shift+pagedown"]);
    assert_eq!(
        copy(&mut app, b),
        ["alpha beta\nsecond line here\nthird\n\n"]
    );
});

/// The title and the text of each notice, the newest first.
fn said(app: &App) -> Vec<(String, String)> {
    app.notices()
        .window(0, 50)
        .entries
        .into_iter()
        .map(|e| (e.notice.title, e.notice.text))
        .collect()
}

run!(a_copy_that_fails_has_the_name_of_copy, TEXT, |b, app| {
    keys(&mut app, b, &["shift+right"]);
    common::break_clipboard();
    keys(&mut app, b, &["ctrl+c"]);
    assert_eq!(said(&app)[0].0, "Copy did not run");
});

run!(
    a_copy_past_the_limit_is_refused_with_its_size,
    &"a line of a big file\n".repeat(500_000),
    |b, app| {
        keys(&mut app, b, &["ctrl+a"]);
        assert!(copy(&mut app, b).is_empty());
        assert_eq!(
            said(&app),
            [(
                "Copy did not run".to_owned(),
                "The selection is 11 MiB. A copy takes at most 8 MiB (editor.copy-limit)."
                    .to_owned()
            )]
        );
        // a selection under the limit goes to the clipboard
        keys(&mut app, b, &["ctrl+home", "shift+end"]);
        assert_eq!(copy(&mut app, b), ["a line of a big file"]);
    }
);

run!(
    a_move_without_shift_ends_the_selection_at_its_side,
    TEXT,
    |b, app| {
        keys(
            &mut app,
            b,
            &["shift+right", "shift+right", "shift+right", "left"],
        );
        at(&mut app, 1, 1);
        assert!(copy(&mut app, b).is_empty());
        keys(&mut app, b, &["shift+right", "shift+right", "right"]);
        at(&mut app, 1, 3);
        assert!(copy(&mut app, b).is_empty());
    }
);

run!(the_emacs_keys_move_and_mark, TEXT, |b, app| {
    app.use_profile("emacs").unwrap();
    keys(&mut app, b, &["C-f", "C-n"]);
    at(&mut app, 2, 2);
    keys(&mut app, b, &["C-a", "C-SPC", "C-f", "C-f", "C-f"]);
    assert_eq!(copied(&mut app, b, "M-w"), ["sec"]);
    // the copy ended the mark
    keys(&mut app, b, &["C-e"]);
    assert!(copied(&mut app, b, "M-w").is_empty());
});

run!(the_press_puts_the_cursor, TEXT, |b, app| {
    let view = views(&mut app)[0];
    press_at(&mut app, 1, end_of(view, 2));
    common::draw(&mut app, b, 1);
    at(&mut app, 3, 6);
});

run!(a_drag_selects_by_character, TEXT, |b, app| {
    let view = views(&mut app)[0];
    press_at(&mut app, 1, start_of(view, 0));
    motion(&mut app, 1, end_of(view, 1));
    button(&mut app, 1, end_of(view, 1), false);
    common::draw(&mut app, b, 1);
    at(&mut app, 2, 17);
    assert_eq!(copy(&mut app, b), ["alpha beta\nsecond line here"]);
    // the release ended the drag
    motion(&mut app, 1, start_of(view, 2));
    assert_eq!(copy(&mut app, b), ["alpha beta\nsecond line here"]);
});

fn timed(app: &mut App, b: &saman::Blocking, at: (f32, f32), time_ms: u64) {
    motion(app, 1, at);
    for state in [NHSHELL_BUTTON_PRESSED, 0] {
        let ev = PointerEv {
            x: f64::from(at.0),
            y: f64::from(at.1),
            button: 0x110,
            state,
        };
        app.step(Record::new(ShellEvent::Button(ev), 1, time_ms * 1_000_000))
            .expect("the press");
    }
    common::draw(app, b, 1);
}

run!(
    a_double_press_selects_a_word_and_a_triple_press_a_line,
    TEXT,
    |b, app| {
        let view = views(&mut app)[0];
        let word = start_of(view, 1);
        timed(&mut app, b, word, 5_000);
        timed(&mut app, b, word, 5_100);
        assert_eq!(copy(&mut app, b), ["second"]);
        timed(&mut app, b, word, 5_200);
        assert_eq!(copy(&mut app, b), ["second line here\n"]);
        // a late press is a single one
        timed(&mut app, b, word, 9_000);
        assert!(copy(&mut app, b).is_empty());
    }
);

run!(
    a_drag_after_a_double_press_selects_whole_words,
    TEXT,
    |b, app| {
        let view = views(&mut app)[0];
        timed(&mut app, b, start_of(view, 1), 5_000);
        motion(&mut app, 1, start_of(view, 1));
        let spot = start_of(view, 1);
        let ev = PointerEv {
            x: f64::from(spot.0),
            y: f64::from(spot.1),
            button: 0x110,
            state: NHSHELL_BUTTON_PRESSED,
        };
        app.step(Record::new(ShellEvent::Button(ev), 1, 5_100_000_000))
            .expect("the second press");
        motion(&mut app, 1, start_of(view, 0));
        common::draw(&mut app, b, 1);
        assert_eq!(copy(&mut app, b), ["alpha beta\nsecond"]);
    }
);

/// One frame callback: the frame that is due is drawn and shown.
fn frame(app: &mut App, b: &saman::Blocking) -> bool {
    let Some(frame) = app.commit(b) else {
        return false;
    };
    common::shown(app, frame.window);
    true
}

run!(
    a_drag_beyond_the_edge_scrolls_one_line_for_each_frame,
    &numbered_lines(500),
    |b, app| {
        let view = views(&mut app)[0];
        press_at(&mut app, 1, start_of(view, 0));
        let below = (view.x.0 + 2.0, view.y.0 + view.h.0 + 60.0);
        for _ in 0..50 {
            motion(&mut app, 1, below);
        }
        assert!(frame(&mut app, b));
        let first = top(&mut app);
        assert!(first <= 2, "the moves scrolled more than one time: {first}");
        for n in 1..=4 {
            assert!(frame(&mut app, b), "no next frame");
            assert_eq!(top(&mut app), first + n);
        }
        button(&mut app, 1, below, false);
        common::draw(&mut app, b, 1);
        let stopped = top(&mut app);
        assert!(stopped <= first + 6, "the scroll went on: {stopped}");
        assert!(copy(&mut app, b)[0].starts_with("line 0\nline 1\n"));
    }
);

run!(a_drag_ends_when_the_pointer_leaves, TEXT, |b, app| {
    let view = views(&mut app)[0];
    press_at(&mut app, 1, start_of(view, 0));
    pointer(&mut app, 1, ShellEvent::PointerLeave(PointerEv::default()));
    motion(&mut app, 1, end_of(view, 1));
    common::draw(&mut app, b, 1);
    at(&mut app, 1, 1);
    assert!(copy(&mut app, b).is_empty());
});

#[test]
fn a_new_text_on_disk_ends_the_selection() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, file) = in_file(b, &rt, dir.path(), TEXT);
        keys(&mut app, b, &["down", "shift+end"]);
        assert_eq!(copy(&mut app, b), ["second line here"]);
        eitri::fs::write(b, &file, "one\ntwo\n").unwrap();
        rows_are(b, &rt, &mut app, &["one", "two"]);
        assert!(copy(&mut app, b).is_empty());
        keys(&mut app, b, &["home", "shift+end"]);
        assert_eq!(copy(&mut app, b), ["two"]);
        drop((stub, app, rt));
    })
    .unwrap();
}

/// The damage of every frame that is due, each shown.
fn damage(app: &mut App, b: &saman::Blocking) -> Vec<(u64, glitnir::geom::Rect)> {
    let mut out = Vec::new();
    while let Some(frame) = app.commit(b) {
        let window = frame.window;
        out.extend(
            frame
                .layers
                .iter()
                .flat_map(|l| l.damage.iter().map(move |r| (window, *r))),
        );
        common::shown(app, window);
    }
    out
}

run!(
    a_cursor_step_damages_two_rows_and_the_status,
    TEXT,
    |b, app| {
        let view = views(&mut app)[0];
        common::draw(&mut app, b, 1);
        let ev = lykill::parse_chord("down").unwrap()[0];
        app.queue_key(1, ev);
        common::turn_only(&mut app, b);
        let got = damage(&mut app, b);
        assert!(!got.is_empty(), "nothing was drawn");
        let rows = view.y.0 as i32 - 1..=(view.y.0 + 2.0 * LINE) as i32 + 1;
        for (_, r) in got {
            let in_rows = rows.contains(&r.y) && rows.contains(&(r.y + r.h));
            let in_status = r.y >= 900 - 40;
            assert!(in_rows || in_status, "damage outside the two rows: {r:?}");
        }
        at(&mut app, 2, 1);
    }
);

run!(a_cursor_step_changes_one_window_only, TEXT, |b, app| {
    app.add_window(2, (900, 600), 120);
    common::configure(&mut app, 2, (900, 600));
    common::draw(&mut app, b, 2);
    common::draw(&mut app, b, 1);
    let ev = lykill::parse_chord("down").unwrap()[0];
    app.queue_key(1, ev);
    common::turn_only(&mut app, b);
    let got = damage(&mut app, b);
    assert!(!got.is_empty(), "nothing was drawn");
    assert!(got.iter().all(|(w, _)| *w == 1), "{got:?}");
    at(&mut app, 2, 1);
});

#[test]
fn two_panes_on_one_file_keep_two_cursors() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, file) = in_file(b, &rt, dir.path(), &numbered_lines(2000));
        keys(&mut app, b, &["down", "down"]);
        app.split_file_tab(1, &file).unwrap();
        common::draw(&mut app, b, 1);
        let both = views(&mut app);
        assert_eq!(both.len(), 2);
        click(&mut app, b, start_of(both[1], 0));
        keys(&mut app, b, &["right", "shift+right"]);
        at(&mut app, 1, 3);
        // the thumb of the left pane: its group is worked in, and no cursor moves
        let bar = (both[0].x.0 + both[0].w.0 - 6.0, both[0].y.0 + 5.0);
        click(&mut app, b, bar);
        at(&mut app, 3, 1);
        assert!(copy(&mut app, b).is_empty());
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn both_profiles_bind_every_cursor_command() {
    let vscode = include_str!("../../crates/std/lykill/keys/vscode.toml");
    let emacs = include_str!("../../crates/std/lykill/keys/emacs.toml");
    let motions = [
        "up",
        "down",
        "left",
        "right",
        "word-left",
        "word-right",
        "line-start",
        "line-end",
        "doc-start",
        "doc-end",
        "page-up",
        "page-down",
    ];
    let mut ids: Vec<String> = motions
        .iter()
        .flat_map(|m| [format!("cursor.{m}"), format!("select.{m}")])
        .collect();
    ids.push("edit.copy".to_owned());
    for id in &ids {
        let row = format!("command = \"{id}\"");
        // Home of the VS Code keys goes to the first letter, and from there to the start
        let home = row.replace("line-start", "line-home");
        assert!(vscode.contains(&home), "the vscode keys have no {id}");
        assert!(emacs.contains(&row), "the emacs keys have no {id}");
    }
    assert!(vscode.contains("command = \"select.all\""));
    assert!(emacs.contains("command = \"select.set-mark\""));
}
