//! The palette and quick open (`drgnx::palette`): one overlay document, in the commands' mode (`ctrl+shift+p`, `f1`) and in
//! the files' mode (`ctrl+p`). With nothing typed the commands are in their groups, and the ones that ran last are on the
//! page "Here"; a query filters them; Enter runs the marked row; a command that asks for a file lights the files; Esc
//! closes. The groups and the order of what is typed are in `card.rs`.
//! test-pattern: the `App` is made on a hub that is not there (as in `start.rs`); a frame is `App::scene_frame`, and a
//! key is `App::key`, the step's own function. Files come from `App::palette_set_files` (the Explorer's listing needs the
//! hub), the commands from the registry or `App::palette_set_commands`.

use crate::common::{click, key, type_keys};
use drgnx::frame::{App, Changed, WindowAct};
use drgnx::palette::Mode;
use drgnx::project::Recent;
use drgnx::settings::Files;
use lykill::{KeyCode, KeyEvent, Named};
use skel::event::{PointerEv, Record, ShellEvent};
use std::path::Path;
use std::path::PathBuf;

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

tests! {
fn a_new_palette_and_a_new_query_start_at_the_first_row(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    let rows = |app: &mut App| {
        app.palette_set_commands(
            [("window.maximise", "Row aa"), ("window.minimise", "Row ab"), ("window.close", "Row ac")]
                .map(|(id, title)| (id.to_owned(), title.to_owned()))
                .to_vec(),
        );
        crate::common::draw(app, b, W);
    };
    // the first row by its title: the one that maximises
    let first = [(W, WindowAct::Maximise(true))];
    key(&mut app, b, W, named(Named::F(1)));
    rows(&mut app);
    key(&mut app, b, W, named(Named::Down));
    key(&mut app, b, W, named(Named::Down));
    key(&mut app, b, W, named(Named::Escape));
    key(&mut app, b, W, named(Named::F(1)));
    rows(&mut app);
    crate::common::acts();
    key(&mut app, b, W, named(Named::Enter));
    assert_eq!(crate::common::acts(), first, "a new palette");
    key(&mut app, b, W, named(Named::F(1)));
    rows(&mut app);
    key(&mut app, b, W, named(Named::Down));
    type_keys(&mut app, b, W, "a");
    key(&mut app, b, W, named(Named::Enter));
    assert_eq!(crate::common::acts(), first, "a new query");
    (app, rt)
}

fn typing_in_the_palette_looks_at_each_row_once(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    key(&mut app, b, W, named(Named::F(1)));
    let files: Vec<PathBuf> = (0..500).map(|i| PathBuf::from(format!("/p/f{i:04}"))).collect();
    app.palette_set_files(files.clone());
    let at = app.palette_work();
    app.palette_set_files(files);
    assert!(app.palette_work() - at <= 1_000, "each row is made and written once: {}", app.palette_work() - at);
    crate::common::draw(&mut app, b, W);
    let at = app.palette_work();
    type_keys(&mut app, b, W, "f00");
    // for each of the three keys: the files, the commands, and the rows that show (fewer than there are to look at)
    let once = 2 * (500 + app.palette_rows().len() as u64);
    assert!(app.palette_work() - at <= 3 * once, "{} for {once} a key", app.palette_work() - at);
    (app, rt)
}

fn a_press_on_one_button_and_a_release_on_another_run_nothing(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    crate::common::acts();
    let button = |x: f64, state: u32| PointerEv {
        x,
        y: 19.0,
        button: 0x110,
        state,
    };
    for (kind, x, state) in [(0, 1359.0, 1), (1, 1419.0, 1), (2, 1419.0, 0)] {
        let ev = button(x, state);
        let event = if kind == 1 {
            ShellEvent::PointerMotion(ev)
        } else {
            ShellEvent::Button(ev)
        };
        app.step(Record::new(event, W, 0)).expect("the step");
    }
    crate::common::turn(&mut app, b, W);
    assert_eq!(crate::common::acts(), []);
    (app, rt)
}

fn the_wheel_scrolls_the_palettes_list_with_pixels_and_with_steps(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    for (dy, v120) in [(120.0, 0), (0.0, 240)] {
        key(&mut app, b, W, named(Named::F(1)));
        app.palette_set_commands(
            (0..60)
                .map(|i| (format!("x.{i}"), format!("Row {i:02}")))
                .collect(),
        );
        crate::common::draw(&mut app, b, W);
        let y = |app: &mut App| {
            app.palette_boxes(W)
                .iter()
                .find(|x| x.text == "Row 05")
                .map(|x| x.rect.y.0)
        };
        let before = y(&mut app).expect("the sixth row is built");
        let at = (720.0, before);
        crate::common::wheel(&mut app, b, W, at, dy, v120);
        let after = y(&mut app);
        assert!(after.is_none_or(|a| a < before - 20.0), "{dy} {v120}: {before} then {after:?}");
        key(&mut app, b, W, named(Named::Escape));
    }
    (app, rt)
}

fn the_commands_are_by_name_and_the_last_ones_that_ran_are_on_the_page_here(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    key(&mut app, b, W, ctrl_shift('p'));
    crate::common::draw(&mut app, b, W);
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
    type_keys(&mut app, b, W, &title.to_lowercase());
    key(&mut app, b, W, named(Named::Enter));
    assert_eq!(app.palette_mode(W), None, "the palette stays open after a command ran");
    // the next time it is the first row of the page that shows; the list of all keeps its order
    key(&mut app, b, W, ctrl_shift('p'));
    crate::common::draw(&mut app, b, W);
    assert_eq!(app.palette_heads(), [("Used last".to_owned(), String::new())]);
    let registry = bod::Registry::linked().unwrap();
    let short = registry.get(&id).unwrap().short_title();
    assert_eq!(app.palette_lines()[0].0, short);
    assert_eq!(titles(&mut app), sorted);
    (app, rt)
}

fn the_palette_is_there_after_the_chrome_is_made_again(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    app.start_chrome(b, drgnx::chrome::Mode::Shipped).unwrap();
    crate::common::draw(&mut app, b, W);
    key(&mut app, b, W, ctrl_shift('p'));
    crate::common::draw(&mut app, b, W);
    type_keys(&mut app, b, W, "zoom");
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
    key(&mut app, b, W, KeyEvent::ctrl('p'));
    assert_eq!(app.palette_mode(W), Some(Mode::Files));
    app.palette_set_files(vec![root.join("src/main.rs"), root.join("README.md")]);
    crate::common::draw(&mut app, b, W);
    let text = app.palette_text(W);
    assert!(text.contains("main.rs") && text.contains("README.md"), "{text}");
    // a query keeps the files whose name has its letters, in order
    type_keys(&mut app, b, W, "read");
    let text = app.palette_text(W);
    assert!(text.contains("README.md") && !text.contains("main.rs"), "{text}");
    // Enter opens the file in a tab; no project is made of its folder
    key(&mut app, b, W, named(Named::Enter));
    assert_eq!(app.palette_mode(W), None);
    assert!(app.window_text(W).contains("README.md"), "{}", app.window_text(W));
    assert!(app.project().is_none());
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
    assert_eq!(crate::common::chooser().map(|r| r.ask), Some(skel::dialog::Ask::File));
    (app, rt)
}
fn the_palette_filters_10k_commands_natively(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    key(&mut app, b, W, ctrl_shift('p'));
    app.palette_set_commands(
        (0..10_000)
            .map(|i| (format!("test.cmd-{i}"), format!("Command {i:05}")))
            .collect(),
    );
    crate::common::draw(&mut app, b, W);
    assert_eq!(app.palette_rows().len(), 10_000);
    type_keys(&mut app, b, W, "command 09999");
    let text = app.palette_text(W);
    assert!(text.contains("Command 09999"), "{text}");
    assert!(!text.contains("Command 00001"), "{text}");
    (app, rt)
}

fn escape_closes_the_palette_and_a_second_open_toggles_nothing_twice(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    key(&mut app, b, W, named(Named::F(1)));
    assert_eq!(app.palette_mode(W), Some(Mode::Commands));
    // the same key again: still one palette
    key(&mut app, b, W, named(Named::F(1)));
    assert_eq!(app.palette_mode(W), Some(Mode::Commands));
    key(&mut app, b, W, named(Named::Escape));
    assert_eq!(app.palette_mode(W), None);
    (app, rt)
}

fn the_start_pages_all_commands_row_opens_the_palette(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    crate::common::press(&mut app, b, W, "palette.open", None);
    assert_eq!(app.palette_mode(W), Some(Mode::Commands));
    (app, rt)
}

// Proves: an input method's committed text comes into the palette's field through `App::step` and the turn, its preedit
// does not, and the app lets an input method compose exactly while the field has the focus.
fn an_input_methods_text_comes_into_the_palettes_field(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    key(&mut app, b, W, ctrl_shift('p'));
    app.palette_set_commands(vec![
        ("test.alpha".into(), "Alpha".into()),
        ("test.beta".into(), "Beta".into()),
    ]);
    crate::common::draw(&mut app, b, W);
    crate::common::turn(&mut app, b, W);
    let both = app.palette_text(W);
    assert!(both.contains("Alpha") && both.contains("Beta"), "{both}");

    crate::common::compose(&mut app, b, W, false, "bet");
    assert_eq!(app.palette_text(W), both, "the preedit is not the field's value");
    crate::common::compose(&mut app, b, W, true, "bet");
    let text = app.palette_text(W);
    assert!(text.contains("Beta") && !text.contains("Alpha"), "{text}");
    assert_eq!(crate::common::text_inputs(), [(W, true)]);

    key(&mut app, b, W, named(Named::Escape));
    crate::common::turn(&mut app, b, W);
    assert_eq!(crate::common::text_inputs(), [(W, false)]);
    (app, rt)
}

// Proves: the input method hears the field's text and its caret before it may compose, then each change and only a
// change; a delete counts bytes of UTF-8 (the text has characters of 2 and 3 bytes); the caret is in surface pixels,
// which scale 2 does not change.
fn an_input_method_is_told_the_text_and_the_caret_of_the_palettes_field(b) {
    use crate::common::Told;
    use skel::ime::Cause;
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    crate::common::told();
    key(&mut app, b, W, ctrl_shift('p'));
    crate::common::turn(&mut app, b, W);
    let told = crate::common::told();
    let [Told::Text(W, empty, Cause::Other), Told::Caret(W, first), Told::On(W, true)] = told.as_slice() else {
        panic!("{told:?}");
    };
    assert_eq!(empty, "");
    let first = *first;
    crate::common::turn(&mut app, b, W);
    assert_eq!(crate::common::told(), [], "nothing changed");

    crate::common::compose(&mut app, b, W, true, "b\u{e9}\u{597d}");
    crate::common::turn(&mut app, b, W);
    let told = crate::common::told();
    assert!(told.contains(&Told::Text(W, "b\u{e9}\u{597d}".into(), Cause::InputMethod)), "{told:?}");
    let mut caret = first;
    for t in &told {
        if let Told::Caret(_, r) = t {
            caret = *r;
        }
    }
    assert!(caret[0] > first[0], "the caret did not move: {told:?}");

    crate::common::delete_surrounding(&mut app, b, W, 3, 0);
    crate::common::turn(&mut app, b, W);
    let told = crate::common::told();
    assert!(told.contains(&Told::Text(W, "b\u{e9}".into(), Cause::InputMethod)), "{told:?}");
    crate::common::delete_surrounding(&mut app, b, W, 2, 5);
    crate::common::turn(&mut app, b, W);
    let told = crate::common::told();
    assert!(told.contains(&Told::Text(W, "b".into(), Cause::InputMethod)), "{told:?}");
    for t in &told {
        if let Told::Caret(_, r) = t {
            caret = *r;
        }
    }

    type_keys(&mut app, b, W, "z");
    let told = crate::common::told();
    assert!(told.contains(&Told::Text(W, "bz".into(), Cause::Other)), "{told:?}");
    crate::common::turn(&mut app, b, W);
    for t in crate::common::told() {
        if let Told::Caret(_, r) = t {
            caret = r;
        }
    }

    let scale = skel::event::ScaleEv { scale120: 240 };
    app.step(skel::event::Record::new(skel::event::ShellEvent::Scale(scale), W, 0))
        .unwrap();
    crate::common::draw(&mut app, b, W);
    crate::common::turn(&mut app, b, W);
    for t in crate::common::told() {
        if let Told::Caret(_, r) = t {
            let off = (0..4).map(|i| (r[i] - caret[i]).abs()).max();
            assert!(off <= Some(3), "not surface pixels at scale 2: {r:?} after {caret:?}");
        }
    }
    (app, rt)
}

// Proves: a window that closes leaves no composition behind.
fn a_closed_window_keeps_no_composition(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    app.add_window(2, (800, 600), 120);
    key(&mut app, b, W, ctrl_shift('p'));
    crate::common::turn(&mut app, b, W);
    crate::common::compose(&mut app, b, W, false, "ka");
    assert_eq!(app.held_preedits(), 1);
    app.window_closed(W);
    assert_eq!(app.held_preedits(), 0);
    (app, rt)
}

fn digits_typed_in_the_palette_are_text_not_recent_project_keys(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    key(&mut app, b, W, ctrl_shift('p'));
    crate::common::draw(&mut app, b, W);
    type_keys(&mut app, b, W, "1");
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
    // all that a command of the palette can change with no project: what the desktop was asked, a notice, a pick, the
    // palette, or a block of the window
    let seen = |app: &mut App| {
        format!(
            "{:?} {:?} {} {:?} {:?} {:?}",
            app.window_boxes(W),
            app.small_boxes(W),
            app.notices().len(),
            app.picking(),
            app.palette_mode(W),
            app.project().map(|p| p.root().to_path_buf()),
        )
    };
    let registry = bod::Registry::linked().unwrap();
    let mut nothing = Vec::new();
    let mut grey = 0;
    for (id, title) in rows {
        // closing the only window ends the editor: it has a test of its own
        // a window on no display has no zoom (`tests/displays.rs` proves the zoom)
        // a move of the focus is none of these (`tests/many_lines.rs` proves it)
        if id == "window.close" || id.starts_with("zoom.window-") || id.starts_with("focus.") {
            continue;
        }
        key(&mut app, b, W, named(Named::F(1)));
        type_keys(&mut app, b, W, &title.to_lowercase());
        // a grey row says why it cannot run, and does nothing (with no project, all of a file's)
        let short = registry.get(&id).unwrap().short_title();
        let mut lines = app.palette_lines().into_iter();
        if lines.any(|(words, runs, _)| !runs && (words == title || words == short)) {
            grey += 1;
            key(&mut app, b, W, named(Named::Escape));
            continue;
        }
        crate::common::acts();
        while crate::common::chooser().is_some() {}
        app.palette_close(W);
        let before = seen(&mut app);
        key(&mut app, b, W, named(Named::F(1)));
        type_keys(&mut app, b, W, &title.to_lowercase());
        key(&mut app, b, W, named(Named::Enter));
        let acted = !crate::common::acts().is_empty();
        let asked = crate::common::chooser();
        let changed = acted || asked.is_some() || seen(&mut app) != before;
        // a reset of what is as it shipped changes nothing
        if !changed && !id.ends_with("reset") {
            nothing.push((id.clone(), title.clone()));
        }
        let said = app.notices().window(0, 200).entries;
        assert!(
            !said.iter().any(|n| n.notice.text.contains("cannot do this yet")),
            "`{id}` is in the palette and nothing runs it"
        );
        if let Some(r) = asked {
            r.answer(skel::dialog::Answer::Cancelled);
            app.poll_hub(b).unwrap();
        }
        // a pick or a palette that the command left ends
        key(&mut app, b, W, named(Named::Escape));
    }
    // a page that an earlier command opened can take the keys: each one is run again in a window of its own
    nothing.retain(|(_, title)| {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_in(b, &rt, dir.path());
        key(&mut app, b, W, named(Named::F(1)));
        type_keys(&mut app, b, W, &title.to_lowercase());
        app.palette_close(W);
        let before = seen(&mut app);
        key(&mut app, b, W, named(Named::F(1)));
        type_keys(&mut app, b, W, &title.to_lowercase());
        key(&mut app, b, W, named(Named::Enter));
        crate::common::turn(&mut app, b, W);
        seen(&mut app) == before
    });
    assert!(nothing.is_empty(), "these commands did nothing: {nothing:?}");
    assert!(grey > 10, "the commands of a file are grey with none: {grey}");
    (app, rt)
}

// Proves: each command that the editor registers for a user is one that the app's one door of commands runs. The
// list names those that only a click on their object runs; a command that is neither
// handled nor listed fails here, and so does a listed one that is handled now.
fn every_registered_command_is_one_the_app_handles(b) {
    const NOT_BY_NAME: [&str; 16] = [
        "file.copy-path",
        "file.find-moved",
        "file.move",
        "file.preview",
        "file.read-again",
        "file.rename",
        "file.reveal",
        "file.show-all",
        "file.stop-wait",
        "menu.choose",
        "notices.act",
        "notices.dismiss",
        "places.open-all",
        "tab.activate",
        "tab.close",
        "tab.open-held",
    ];
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    let registry = bod::Registry::linked().unwrap();
    let mut unhandled = Vec::new();
    for command in registry.list() {
        // an agent's command is run by `App::agent_ui`, with its grants
        if command.exposure == bod::Exposure::Agent {
            continue;
        }
        let id = command.id.0.as_str();
        app.run_id(b, W, id, serde_json::Value::Null);
        let of_command = format!("command:{id}");
        let said = app.notices().window(0, 200).entries;
        if said.iter().any(|n| {
            n.notice.key.as_ref().is_some_and(|k| k.0 == of_command)
                && n.notice.text.contains("cannot do this yet")
        }) {
            unhandled.push(id.to_owned());
        }
        crate::common::acts();
        while crate::common::chooser().is_some() {}
        key(&mut app, b, W, named(Named::Escape));
    }
    assert_eq!(unhandled, NOT_BY_NAME);
    (app, rt)
}

fn the_palette_in_high_contrast_has_the_modal_ring(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    let theme = mot::Theme::builtin()
        .into_iter()
        .find(|t| t.name() == "high-contrast")
        .unwrap();
    key(&mut app, b, W, named(Named::F(1)));
    let ring = theme.colour(mot::Token::ShModalRing).to_argb();
    let rings: Vec<(u32, u32)> = app
        .scene_frame(b, W, &theme)
        .unwrap()
        .iter()
        .filter_map(|l| l.scene.as_ref())
        .flat_map(|s| s.layers.iter())
        .flat_map(|p| p.prims.iter())
        .filter_map(|p| match p {
            glitnir::prim::Prim::Ring { argb, width, .. } => Some((*argb, *width)),
            _ => None,
        })
        .collect();
    assert!(rings.contains(&(ring, 2)), "{ring:#x}: {rings:x?}");
    (app, rt)
}

fn the_windows_commands_of_the_palette_are_done_in_their_own_turn(b) {
    let rt = saman::Executor::new(1).unwrap();
    for (title, act) in [
        ("minimise the window", WindowAct::Minimise),
        ("maximise the window", WindowAct::Maximise(true)),
        ("close the window", WindowAct::Close),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_in(b, &rt, dir.path());
        crate::common::acts();
        key(&mut app, b, W, named(Named::F(1)));
        type_keys(&mut app, b, W, title);
        key(&mut app, b, W, named(Named::Enter));
        assert_eq!(crate::common::acts(), [(W, act)], "{title}");
    }
    let dir = tempfile::tempdir().unwrap();
    ((), dir, rt)
}

fn tab_and_enter_on_a_window_button_is_done_in_its_own_turn(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    crate::common::acts();
    let mut done = Vec::new();
    // the title row's buttons are among the first stops of Tab; Enter on the search icon opens the palette
    for n in 1..12 {
        for _ in 0..n {
            key(&mut app, b, W, named(Named::Tab));
        }
        key(&mut app, b, W, named(Named::Enter));
        done = crate::common::acts();
        if !done.is_empty() {
            break;
        }
        // the dialog is answered, as a real one always is: an open one makes a later Enter on a button that asks for a
        // path post a notice, whose toast can change the order of Tab
        while let Some(r) = crate::common::chooser() {
            r.answer(skel::dialog::Answer::Cancelled);
            app.poll_hub(b).unwrap();
        }
        key(&mut app, b, W, named(Named::Escape));
    }
    assert!(matches!(done.as_slice(), [(W, WindowAct::Minimise | WindowAct::Maximise(_) | WindowAct::Close)]), "{done:?}");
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
            .map(|(id, t)| (id.to_owned(), t.to_owned()))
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
    assert!(crate::common::acts().is_empty());
    // the next click runs it
    assert_eq!(click(&mut app, b, W, (1419.0, 19.0)), Changed::Shell);
    (app, rt)
}

fn the_title_rows_search_icon_opens_quick_open(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    let icon = app.place_of(W, "title-search").expect("the search icon");
    click(&mut app, b, W, (icon.x.0 + 13.0, icon.y.0 + 13.0));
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
    let request = crate::common::chooser().expect("the chooser is asked");
    assert_eq!(request.ask, skel::dialog::Ask::Folder);
    ask(&mut app);
    // the second ask came while the first one was open: no second dialog
    assert!(crate::common::chooser().is_none());
    request.answer(skel::dialog::Answer::Chosen(target.clone()));
    app.poll_hub(b).unwrap();
    crate::common::settle(&mut app, b);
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
    let request = crate::common::chooser().expect("the chooser is asked");
    request.answer(skel::dialog::Answer::Unavailable(
        skel::dialog::NO_PORTAL.to_owned(),
    ));
    app.poll_hub(b).unwrap();
    assert_eq!(app.notices().len(), before + 1);
    let said = app.notices().window(0, 10).entries;
    assert!(said.iter().any(|n| n.notice.text.contains("drgnx PATH")), "{said:?}");
    (app, rt)
}

fn a_letter_and_enter_in_one_turn_run_the_row_of_the_new_text(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(b, &rt, dir.path());
    key(&mut app, b, W, named(Named::F(1)));
    crate::common::acts();
    for c in "minimise".chars() {
        app.queue_key(W, KeyEvent::ch(c));
    }
    app.queue_key(W, named(Named::Enter));
    crate::common::turn(&mut app, b, W);
    assert_eq!(crate::common::acts(), [(W, WindowAct::Minimise)]);
    (app, rt)
}
}
