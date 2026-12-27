//! Keys on the app (`drgnx::keys`): the app's key dispatch. A key reaches the documents first (Tab, a list's or a field's
//! keys), then the chords of the keymap (`ctrl+o`), then Enter runs what has the focus; `1` to `9` open the start page's
//! recent projects while the page shows and no field has the focus.
//! test-pattern: the `App` is made on a hub that is not there (as in `start.rs`), the first frame is `App::scene_frame`
//! (it places the blocks, so Tab and the autofocus have a layout), and a key is `App::key`, the step's own function.

use drgnx::frame::App;
use drgnx::project::Recent;
use drgnx::settings::Files;
use lykill::{KeyCode, KeyEvent, Named};
use std::path::{Path, PathBuf};

const W: u64 = 1;

/// Each test is a sync body on the test's own thread, which holds the blocking token B (`saman::entry`), as the editor's
/// UI thread does. The body ends with what it made, the app before its pool.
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

fn folder(b: &saman::Blocking, dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    eitri::fs::create_dir_all(b, &p).unwrap();
    eitri::fs::canonicalize(b, p).unwrap()
}

/// An app whose hub is not there, with the recent projects ROOTS, and its first frame drawn.
fn app_with(b: &saman::Blocking, rt: &saman::Executor, dir: &Path, roots: &[&PathBuf]) -> App {
    let files = Files::in_dir(dir);
    let list = Recent::at(files.recent.clone());
    for r in roots {
        list.remember(b, r).unwrap();
    }
    let pool = rt.handle();
    let hub = erindi::Hub::open_at(dir.join("none.sock"), erindi::Opts::default(), &pool);
    let mut app = App::open(b, &files, hub, pool).unwrap();
    app.add_window(W, (1440, 900), 120);
    crate::common::configure(&mut app, W, (1440, 900));
    assert!(crate::common::draw(&mut app, b, W), "the first frame");
    app
}

fn enter() -> KeyEvent {
    KeyEvent::plain(KeyCode::Named(Named::Enter))
}

tests! {
fn each_run_of_the_editor_is_a_writer_of_its_own(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut first = app_with(b, &rt, dir.path(), &[]);
    let mut second = app_with(b, &rt, dir.path(), &[]);
    assert_ne!(first.writer(), skra::WriterId::default());
    assert_ne!(first.writer(), second.writer());
    (first, second, rt)
}

fn the_digits_open_the_start_pages_recent_rows(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (one, two) = (folder(b, dir.path(), "one"), folder(b, dir.path(), "two"));
    let mut app = app_with(b, &rt, dir.path(), &[&one, &two]);
    // the page lists `two` (key 1) and `one` (key 2)
    assert_eq!(app.start_rows().len(), 2);
    crate::common::key(&mut app, b, W, KeyEvent::ch('2'));
    crate::common::settle(&mut app, b);
    assert_eq!(app.project().unwrap().root(), one);
    // with a project open the page is gone, and a digit opens nothing
    crate::common::key(&mut app, b, W, KeyEvent::ch('1'));
    crate::common::settle(&mut app, b);
    assert_eq!(app.project().unwrap().root(), one);
    (app, rt)
}

fn a_digit_past_the_last_row_opens_nothing(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let one = folder(b, dir.path(), "one");
    let mut app = app_with(b, &rt, dir.path(), &[&one]);
    crate::common::key(&mut app, b, W, KeyEvent::ch('5'));
    assert!(app.project().is_none());
    (app, rt)
}

fn the_chord_ctrl_o_asks_for_a_folder(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_with(b, &rt, dir.path(), &[]);
    crate::common::key(&mut app, b, W, KeyEvent::ctrl('o'));
    assert_eq!(crate::common::chooser().map(|r| r.ask), Some(skel::dialog::Ask::Folder));
    (app, rt)
}

// Proves: a second ask for a folder while a dialog is open asks the desktop for nothing and says one notice that a
// dialog is open already; once the first is answered, the next ask opens a dialog again.
fn a_second_ask_while_a_dialog_is_open_is_one_notice(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_with(b, &rt, dir.path(), &[]);
    crate::common::key(&mut app, b, W, KeyEvent::ctrl('o'));
    let first = crate::common::chooser().expect("the chooser is asked");
    let before = app.notices().len();
    crate::common::key(&mut app, b, W, KeyEvent::ctrl('o'));
    assert!(crate::common::chooser().is_none(), "a second dialog was asked for");
    assert_eq!(app.notices().len(), before + 1, "nothing says that a dialog is open");
    let said = app.notices().window(0, 10).entries;
    assert!(
        said.iter().any(|n| n.notice.text.contains("open already")),
        "{said:?}"
    );
    first.answer(skel::dialog::Answer::Cancelled);
    app.poll_hub(b).unwrap();
    crate::common::key(&mut app, b, W, KeyEvent::ctrl('o'));
    assert!(crate::common::chooser().is_some());
    (app, rt)
}

fn enter_runs_the_row_that_has_the_focus_and_the_first_action_has_it_at_the_first_frame(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_with(b, &rt, dir.path(), &[]);
    // no Tab: the page's first action took the focus when the page was first drawn
    crate::common::key(&mut app, b, W, enter());
    assert_eq!(crate::common::chooser().map(|r| r.ask), Some(skel::dialog::Ask::Folder));
    (app, rt)
}

fn a_key_that_nothing_takes_changes_nothing(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_with(b, &rt, dir.path(), &[]);
    crate::common::key(&mut app, b, W, KeyEvent::ch('x'));
    assert!(crate::common::chooser().is_none() && crate::common::acts().is_empty());
    assert!(app.project().is_none() && app.notices().window(0, 1).entries.is_empty());
    (app, rt)
}
}
