//! The place of a tab (`drgnx::pane`): a file's text with line numbers, or why there is none. test-pattern: real socket
//! (the stub hub of `erindi::stub`); the files are real ones in a temp folder.

use drgnx::frame::{App, Changed};

use crate::common;
use crate::explorer::{Wire, app_at, pool, woken};
use std::path::{Path, PathBuf};

/// Waits (one bound) until the table has an answer for PATH, each message handled and drawn as the run loop does it,
/// then draws.
pub(crate) async fn read_done(b: &saman::Blocking, app: &mut App, path: &Path) {
    stund::timeout(std::time::Duration::from_secs(10), async {
        while matches!(app.pane_state(path), None | Some("loading")) {
            woken(app).await;
            let (changed, _) = app.poll_hub_told(b).unwrap();
            if changed != Changed::Nothing {
                common::draw(app, b, 1);
            }
        }
    })
    .await
    .expect("the file was never read");
    common::draw(app, b, 1);
}

/// An editor that was started with the file NAME of bytes TEXT, drawn once; the file's path. GONE: the file is deleted
/// after the editor knows its project and before its tab opens.
fn started(
    b: &saman::Blocking,
    rt: &saman::Executor,
    dir: &Path,
    (name, text, gone): (&str, &[u8], bool),
) -> (Wire, App, PathBuf) {
    let stub = Wire::start(rt);
    stub.hold("explorer/list");
    let root = dir.join("proj");
    eitri::fs::create_dir_all(b, &root).unwrap();
    let root = eitri::fs::canonicalize(b, root).unwrap();
    let file = root.join(name);
    eitri::fs::write(b, &file, text).unwrap();
    let mut app = app_at(b, rt, dir, stub.socket());
    common::configure(&mut app, 1, (1440, 900));
    app.open_path(b, &file).unwrap();
    if gone {
        eitri::fs::remove_file(b, &file).unwrap();
    }
    app.open_named_file(1).unwrap();
    common::draw(&mut app, b, 1);
    (stub, app, file)
}

macro_rules! tests {
    ($(fn $name:ident($b:ident) $body:block)*) => {
        $(
            #[test]
            fn $name() {
                saman::entry(|$b: &saman::Blocking| {
                    let made = $body;
                    drop(made);
                })
                .unwrap();
            }
        )*
    };
}

tests! {

fn a_file_that_the_editor_is_started_with_opens_in_a_tab_and_shows_its_text(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let text = b"fn main() {\n    let x = 1;\n}\n";
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("main.rs", text, false));
    rt.block_on(read_done(b, &mut app, &file));
    assert_eq!(app.pane_state(&file), Some("ready"));
    // the empty place after the last newline is not a line
    assert_eq!(app.window_rows(1), ["fn main() {", "    let x = 1;", "}"]);
    (stub, app, rt)
}

fn a_file_that_cannot_be_read_says_why(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("gone.rs", b"x", true));
    rt.block_on(read_done(b, &mut app, &file));
    assert_eq!(app.pane_state(&file), Some("failed"));
    assert!(app.window_rows(1).is_empty());
    assert!(app.window_text(1).contains("No such file"), "{}", app.window_text(1));
    (stub, app, rt)
}

fn a_file_that_is_not_text_says_so_and_shows_no_text(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.bin", b"a\0b", false));
    rt.block_on(read_done(b, &mut app, &file));
    assert_eq!(app.pane_state(&file), Some("failed"));
    assert!(app.window_rows(1).is_empty());
    assert!(app.window_text(1).contains("This file is not text."), "{}", app.window_text(1));
    (stub, app, rt)
}

fn the_keys_scroll_the_file_and_the_status_bar_says_its_words(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let text: String = (0..200).map(|i| format!("    let x{i} = {i};\n")).collect();
    let (stub, mut app, file) =
        started(b, &rt, dir.path(), ("long.rs", text.as_bytes(), false));
    rt.block_on(read_done(b, &mut app, &file));
    let said = app.window_text(1);
    for word in ["Ln 1, Col 1", "Spaces 4", "UTF-8", "LF", "Rust"] {
        assert!(said.contains(word), "no {word}: {said}");
    }
    let press = |app: &mut App, name, ctrl| {
        let ev = lykill::KeyEvent {
            ctrl,
            ..lykill::KeyEvent::plain(lykill::KeyCode::Named(name))
        };
        common::key(app, b, 1, ev);
        common::draw(app, b, 1);
        app.window_rows(1)
    };
    assert_eq!(press(&mut app, lykill::Named::Down, false)[0], "    let x1 = 1;");
    assert_eq!(press(&mut app, lykill::Named::Up, false)[0], "    let x0 = 0;");
    assert_ne!(press(&mut app, lykill::Named::PageDown, false)[0], "    let x1 = 1;");
    let end = press(&mut app, lykill::Named::End, true);
    assert_eq!(end.last().map(String::as_str), Some("    let x199 = 199;"));
    app.run_id(b, 1, "view.goto-line", serde_json::json!({ "line": 100 }));
    common::draw(&mut app, b, 1);
    assert!(app.window_text(1).contains("Ln 100, Col 1"), "{}", app.window_text(1));
    assert!(app.window_rows(1).contains(&"    let x99 = 99;".to_owned()));
    (stub, app, rt)
}

fn an_edit_key_in_a_view_says_that_the_file_is_read_only_once(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.rs", b"fn a() {}\n", false));
    rt.block_on(read_done(b, &mut app, &file));
    common::click(&mut app, b, 1, (700.0, 300.0));
    common::draw(&mut app, b, 1);
    common::type_keys(&mut app, b, 1, "xy");
    common::draw(&mut app, b, 1);
    let said = app.window_text(1);
    assert_eq!(said.matches("This file is read only").count(), 1, "{said}");
    assert_eq!(app.window_rows(1), ["fn a() {}"]);
    (stub, app, rt)
}

fn ctrl_g_asks_for_a_line_and_enter_goes_to_it(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let text: String = (0..200).map(|i| format!("line {i}\n")).collect();
    let (stub, mut app, file) =
        started(b, &rt, dir.path(), ("long.txt", text.as_bytes(), false));
    rt.block_on(read_done(b, &mut app, &file));
    let ask = |app: &mut App| {
        let ev = lykill::KeyEvent {
            ctrl: true,
            ..lykill::KeyEvent::ch('g')
        };
        common::key(app, b, 1, ev);
        common::draw(app, b, 1);
    };
    let enter = lykill::KeyEvent::plain(lykill::KeyCode::Named(lykill::Named::Enter));
    ask(&mut app);
    let asked = app.palette_text(1);
    assert!(asked.contains("Type the number of a line."), "{asked}");
    common::type_keys(&mut app, b, 1, "150");
    common::draw(&mut app, b, 1);
    assert!(app.palette_text(1).contains("Go to line 150"), "{}", app.palette_text(1));
    common::key(&mut app, b, 1, enter);
    common::draw(&mut app, b, 1);
    assert!(app.window_text(1).contains("Ln 150, Col 1"), "{}", app.window_text(1));
    // past the end it is the last line
    ask(&mut app);
    common::type_keys(&mut app, b, 1, "9999");
    common::draw(&mut app, b, 1);
    common::key(&mut app, b, 1, enter);
    common::draw(&mut app, b, 1);
    assert!(app.window_text(1).contains("Ln 200, Col 1"), "{}", app.window_text(1));
    // no number, no row
    ask(&mut app);
    common::type_keys(&mut app, b, 1, "0");
    common::draw(&mut app, b, 1);
    assert!(!app.palette_text(1).contains("Go to line"), "{}", app.palette_text(1));
    (stub, app, rt)
}

fn a_click_in_the_text_draws_on_a_thread_with_no_runtime(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.rs", b"fn a() {}\n", false));
    rt.drive(read_done(b, &mut app, &file));
    // as the run loop does it: the thread that draws is in no runtime
    assert!(saman::Handle::current().is_err(), "this thread has a runtime");
    common::click(&mut app, b, 1, (700.0, 300.0));
    common::draw(&mut app, b, 1);
    assert!(app.view_has_focus(1), "the click did not reach the view");
    (stub, app, rt)
}

fn a_file_changed_on_disk_is_read_again_and_a_deleted_one_keeps_its_text(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.txt", b"one\n", false));
    rt.block_on(read_done(b, &mut app, &file));
    eitri::fs::write(b, &file, "two\n").unwrap();
    rt.block_on(rows_are(b, &mut app, &["two"]));
    eitri::fs::remove_file(b, &file).unwrap();
    rt.block_on(said(b, &mut app, "The file was deleted. The last text stays."));
    assert_eq!(app.window_rows(1), ["two"]);
    eitri::fs::write(b, &file, "three\n").unwrap();
    rt.block_on(rows_are(b, &mut app, &["three"]));
    (stub, app, rt)
}

fn a_file_cut_short_under_the_view_is_read_again_with_a_notice(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let text = "line\n".repeat(20_000);
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.txt", text.as_bytes(), false));
    rt.block_on(read_done(b, &mut app, &file));
    eitri::fs::write_in_place(b, &file, b"short\n").unwrap();
    rt.block_on(rows_are(b, &mut app, &["short"]));
    assert!(app.window_text(1).contains("The file is shorter now."), "{}", app.window_text(1));
    (stub, app, rt)
}

}

/// Turn the app until its window's rows are WANT.
async fn rows_are(b: &saman::Blocking, app: &mut App, want: &[&str]) {
    until_app(b, app, |app| app.window_rows(1) == want).await;
}

/// Turn the app until its window says TEXT.
async fn said(b: &saman::Blocking, app: &mut App, text: &str) {
    until_app(b, app, |app| app.window_text(1).contains(text)).await;
}

/// Turn the app at each of its wakes until DONE says so, for ten seconds at most.
async fn until_app(b: &saman::Blocking, app: &mut App, done: impl Fn(&mut App) -> bool) {
    stund::timeout(std::time::Duration::from_secs(10), async {
        while !done(app) {
            woken(app).await;
            let (changed, _) = app.poll_hub_told(b).unwrap();
            if changed != Changed::Nothing {
                common::draw(app, b, 1);
            }
        }
    })
    .await
    .expect("the change never showed");
}
