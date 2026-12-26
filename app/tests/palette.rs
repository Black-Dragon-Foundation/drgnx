//! The palette and quick open (`drgnx::palette`): one overlay document, in the commands' mode (`ctrl+shift+p`, `f1`) and in
//! the files' mode (`ctrl+p`). With nothing typed the commands are the recent ones first (what ran since the editor
//! started), then by name; a query filters natively (`ui.match`); Enter runs the selected row; a command that asks for a
//! file lights the files; Esc closes.
//! test-pattern: the `App` is made on a hub that is not there (as in `start.rs`); a frame is `App::scene_frame`, and a
//! key is `App::key`, the step's own function. Files come from `App::palette_set_files` (the Explorer's listing needs the
//! hub), the commands from the registry or `App::palette_set_commands`.

use crate::common::{click, key, type_keys};
use drgnx::frame::{App, Changed};
use drgnx::palette::Mode;
use drgnx::project::Recent;
use drgnx::settings::Files;
use lykill::{KeyCode, KeyEvent, Named};
use std::path::Path;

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

fn app_in(b: &saman::Blocking, rt: &saman::Executor, dir: &Path) -> App {
    let files = Files::in_dir(dir);
    let list = Recent::at(files.recent.clone());
    list.remember(b, dir).unwrap();
    let pool = rt.handle();
    let hub = erindi::Hub::open_at(dir.join("none.sock"), erindi::Opts::default(), &pool);
    let mut app = App::open(b, &files, hub, pool).unwrap();
    app.add_window(W, (1440, 900), 120);
    // a window that no compositor configured draws nothing after a key, so the palette would never be built
    crate::common::configure(&mut app, W, (1440, 900));
    assert!(crate::common::draw(&mut app, b, W), "the first frame");
    app
}

fn frame(b: &saman::Blocking, app: &mut App) {
    app.scene_frame(b, W, &mot::Theme::builtin()[0]).unwrap();
}

fn ctrl_shift(c: char) -> KeyEvent {
    KeyEvent {
        key: KeyCode::Char(c),
        ctrl: true,
        alt: false,
        shift: true,
        sup: false,
    }
}

fn named(n: Named) -> KeyEvent {
    KeyEvent::plain(KeyCode::Named(n))
}

/// Type TEXT into the palette's field, one key at a time, with a frame between (the field is focused by a frame).
fn type_text(b: &saman::Blocking, app: &mut App, text: &str) {
    for c in text.chars() {
        app.key(b, W, KeyEvent::ch(c));
    }
    frame(b, app);
}

tests! {
fn with_nothing_typed_recent_first_then_by_name(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    app.key(b, W, ctrl_shift('p'));
    frame(b, &mut app);
    assert_eq!(app.palette_mode(W), Some(Mode::Commands));
    let titles = |app: &mut App| -> Vec<String> { app.palette_rows().into_iter().map(|r| r.1).collect() };
    // nothing ran yet: by name, as the registry has them (no case, no accent: the order of a menu)
    let by_name = titles(&mut app);
    let mut sorted = by_name.clone();
    sorted.sort_by_key(|t| t.to_lowercase());
    assert_eq!(by_name, sorted);
    assert!(by_name.len() > 20, "the registry's commands are listed: {}", by_name.len());
    // run one: its title is typed, Enter runs the first row
    let (id, title) = app
        .palette_rows()
        .into_iter()
        .find(|r| r.0 == "zoom.pane-reset")
        .expect("the zoom command is in the palette");
    type_text(b, &mut app, &title.to_lowercase());
    assert!(app.key(b, W, named(Named::Enter)).redraws());
    assert_eq!(app.palette_mode(W), None, "the palette stays open after a command ran");
    // the next time it is the first row, and the rest keep their order by name
    app.key(b, W, ctrl_shift('p'));
    frame(b, &mut app);
    let rows = app.palette_rows();
    assert_eq!(rows[0].0, id);
    let rest: Vec<String> = rows[1..].iter().map(|r| r.1.clone()).collect();
    let mut sorted = rest.clone();
    sorted.sort_by_key(|t| t.to_lowercase());
    assert_eq!(rest, sorted);
    (app, rt)
}

fn the_palette_is_there_after_the_chrome_is_made_again(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    app.start_chrome(b, drgnx::chrome::Mode::Shipped).unwrap();
    frame(b, &mut app);
    app.key(b, W, ctrl_shift('p'));
    frame(b, &mut app);
    type_text(b, &mut app, "zoom");
    let text = app.palette_text(W);
    assert!(text.contains("Zoom"), "the palette shows no command: {text:?}");
    (app, rt)
}

fn quick_open_is_the_palettes_files_mode(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let root = eitri::fs::canonicalize(b, dir.path()).unwrap();
    eitri::fs::create_dir_all(b, root.join("src")).unwrap();
    for f in ["src/main.rs", "README.md"] {
        eitri::replace_file(b, &root.join(f), b"x").unwrap();
    }
    let mut app = app_in(b, &rt, &root);
    app.key(b, W, KeyEvent::ctrl('p'));
    assert_eq!(app.palette_mode(W), Some(Mode::Files));
    app.palette_set_files(vec![root.join("src/main.rs"), root.join("README.md")]);
    frame(b, &mut app);
    let text = app.palette_text(W);
    assert!(text.contains("main.rs") && text.contains("README.md"), "{text}");
    // a query keeps the files whose name has its letters, in order
    type_text(b, &mut app, "read");
    let text = app.palette_text(W);
    assert!(text.contains("README.md") && !text.contains("main.rs"), "{text}");
    // Enter opens the file: its folder is the project
    app.key(b, W, named(Named::Enter));
    app.run_start(b).unwrap();
    assert_eq!(app.palette_mode(W), None);
    assert_eq!(app.project().unwrap().root(), root);
    (app, rt)
}

fn a_command_asking_for_a_file_with_none_to_click_starts_no_pick(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    key(&mut app, b, W, named(Named::F(1)));
    // `file.open` has a required `path` and no project is open: no file is shown to click, so the desktop's chooser
    // asks for one
    type_keys(&mut app, b, W, "open a file");
    key(&mut app, b, W, named(Named::Enter));
    assert_eq!(app.palette_mode(W), None);
    assert_eq!(app.picking(), None);
    assert_eq!(app.take_chooser().map(|r| r.ask), Some(skel::dialog::Ask::File));
    (app, rt)
}
fn the_palette_filters_10k_commands_natively(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    app.key(b, W, ctrl_shift('p'));
    app.palette_set_commands(
        (0..10_000)
            .map(|i| (format!("test.cmd-{i}"), format!("Command {i:05}"), String::new()))
            .collect(),
    );
    frame(b, &mut app);
    assert_eq!(app.palette_rows().len(), 10_000);
    type_text(b, &mut app, "command 09999");
    let text = app.palette_text(W);
    assert!(text.contains("Command 09999"), "{text}");
    assert!(!text.contains("Command 00001"), "{text}");
    (app, rt)
}

fn escape_closes_the_palette_and_a_second_open_toggles_nothing_twice(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    app.key(b, W, named(Named::F(1)));
    assert_eq!(app.palette_mode(W), Some(Mode::Commands));
    // the same key again: still one palette
    app.key(b, W, named(Named::F(1)));
    assert_eq!(app.palette_mode(W), Some(Mode::Commands));
    assert!(app.key(b, W, named(Named::Escape)).redraws());
    assert_eq!(app.palette_mode(W), None);
    (app, rt)
}

fn the_start_pages_all_commands_row_opens_the_palette(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    assert!(app.press(W, "palette.open", None).redraws());
    assert_eq!(app.palette_mode(W), Some(Mode::Commands));
    (app, rt)
}

fn digits_typed_in_the_palette_are_text_not_recent_project_keys(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    app.key(b, W, ctrl_shift('p'));
    frame(b, &mut app);
    type_text(b, &mut app, "1");
    assert_eq!(app.run_start(b).unwrap(), Changed::Nothing);
    assert!(app.project().is_none());
    (app, rt)
}

// ---- review round 2: the user's door (a key or a click through `App::step`, then the turn)

fn a_click_on_a_palette_row_that_fails_is_one_notice_and_the_editor_goes_on(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    key(&mut app, b, W, ctrl_shift('p'));
    type_keys(&mut app, b, W, "pause the index");
    assert!(app.palette_text(W).contains("Pause the index"), "no row to click");
    let before = app.notices().len();
    // no project is open: the command fails. Click down the palette's column until the row takes it (a click outside
    // the palette closes it and runs nothing, so it is opened again)
    let mut y = 60.0;
    while app.notices().len() == before && y < 600.0 {
        if app.palette_mode(W).is_none() {
            key(&mut app, b, W, ctrl_shift('p'));
            type_keys(&mut app, b, W, "pause the index");
        }
        click(&mut app, b, W, (720.0, y));
        y += 6.0;
    }
    assert_eq!(app.palette_mode(W), None, "a click on the row chose it");
    assert_eq!(app.notices().len(), before + 1, "one notice says that it did not run");
    // the editor goes on: the palette opens again
    key(&mut app, b, W, named(Named::F(1)));
    assert_eq!(app.palette_mode(W), Some(Mode::Commands));
    (app, rt)
}

fn every_command_of_the_palette_is_one_the_editor_runs(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    key(&mut app, b, W, named(Named::F(1)));
    let rows = app.palette_rows();
    key(&mut app, b, W, named(Named::Escape));
    for (id, title) in rows {
        key(&mut app, b, W, named(Named::F(1)));
        type_keys(&mut app, b, W, &title.to_lowercase());
        key(&mut app, b, W, named(Named::Enter));
        let said = app.notices().window(0, 200).entries;
        assert!(
            !said.iter().any(|n| n.notice.text.contains("cannot do this yet")),
            "`{id}` is in the palette and nothing runs it"
        );
        // a pick or a palette that the command left ends
        key(&mut app, b, W, named(Named::Escape));
    }
    (app, rt)
}

fn a_title_that_starts_with_what_is_typed_ranks_first(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    key(&mut app, b, W, named(Named::F(1)));
    app.palette_set_commands(
        [("t.a", "Close the dock"), ("t.b", "Dock to the left")]
            .into_iter()
            .map(|(id, t)| (id.to_owned(), t.to_owned(), String::new()))
            .collect(),
    );
    type_keys(&mut app, b, W, "dock");
    let text = app.palette_text(W);
    let at = |title: &str| text.find(title).unwrap_or_else(|| panic!("no {title} in {text:?}"));
    assert!(at("Dock to the left") < at("Close the dock"), "{text}");
    (app, rt)
}

fn a_click_outside_the_palette_closes_it_and_runs_nothing_below(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    key(&mut app, b, W, named(Named::F(1)));
    // the close button of the title row lies under the palette's window: it does not run
    let got = click(&mut app, b, W, (1419.0, 19.0));
    assert_eq!(app.palette_mode(W), None);
    assert_ne!(got, Changed::Shell);
    assert!(app.take_shell_acts().is_empty());
    // the next click runs it
    assert_eq!(click(&mut app, b, W, (1419.0, 19.0)), Changed::Shell);
    (app, rt)
}

fn the_title_rows_search_box_opens_quick_open(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    // the box is in the middle of the title row
    click(&mut app, b, W, (720.0, 19.0));
    assert!(app.palette_mode(W).is_some(), "{}", app.window_text(W));
    (app, rt)
}

fn open_folder_asks_the_desktops_chooser_once_and_opens_what_it_answers(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("picked");
    eitri::fs::create_dir_all(b, &target).unwrap();
    let target = eitri::fs::canonicalize(b, target).unwrap();
    let mut app = app_in(b, &rt, dir.path());
    let ask = |app: &mut App| {
        key(app, b, W, named(Named::F(1)));
        type_keys(app, b, W, "open folder");
        key(app, b, W, named(Named::Enter));
    };
    ask(&mut app);
    // the run loop takes the request after each turn, so the second ask comes after it was taken
    let request = app.take_chooser().expect("the chooser is asked");
    assert_eq!(request.ask, skel::dialog::Ask::Folder);
    ask(&mut app);
    // the second ask came while the first one was open: no second dialog
    assert!(app.take_chooser().is_none());
    request.answer(skel::dialog::Answer::Chosen(target.clone()));
    app.poll_hub(b).unwrap();
    assert_eq!(app.project().unwrap().root(), target);
    (app, rt)
}

fn a_chooser_that_does_not_answer_is_one_notice_that_says_what_to_do(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    key(&mut app, b, W, named(Named::F(1)));
    type_keys(&mut app, b, W, "open folder");
    key(&mut app, b, W, named(Named::Enter));
    let before = app.notices().len();
    let request = app.take_chooser().expect("the chooser is asked");
    request.answer(skel::dialog::Answer::Unavailable(
        skel::dialog::NO_PORTAL.to_owned(),
    ));
    app.poll_hub(b).unwrap();
    assert_eq!(app.notices().len(), before + 1);
    let said = app.notices().window(0, 10).entries;
    assert!(said.iter().any(|n| n.notice.text.contains("drgnx PATH")), "{said:?}");
    (app, rt)
}
}
