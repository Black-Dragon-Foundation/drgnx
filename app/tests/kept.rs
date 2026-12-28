//! What the user sees when a save, a journal or a restart does not go as usual: the text is never lost, and he hears what
//! happens to it (docs/develop/text-pane.md). test-pattern: real socket (the stub hub of `erindi::stub`); the files and the
//! journals are real ones in a temp folder, a full disk is `skra::refuse_writes_under`, and a save that is on its way is
//! one whose work pool has no free thread.

use drgnx::frame::{App, WindowAct};
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt as _;
use std::sync::{Arc, Barrier};

use crate::common;
use crate::cursor::{at, end_of, in_file, keys, start_of};
use crate::explorer::{app_at, pool};
use crate::pane::{notices, rows_are, until_app};
use crate::thumb::{file_of, views};
use crate::typing::{on_disk, run, save, titled};

const NOT_SAVED: &str = "The file was not saved.";
const NOT_KEPT: &str = "Your unsaved text is not protected";
const CLOSES: &str = "The editor closes when the save ends";

/// The one thread of the app's work pool is taken until the test waits on the barrier: a save stays on its way.
fn hold_saves(app: &mut App) -> Arc<Barrier> {
    let gate = Arc::new(Barrier::new(2));
    let held = gate.clone();
    app.models()
        .engine
        .pool()
        .spawn("hold-saves", async move {
            held.wait();
        })
        .detach("the test lets it go");
    gate
}

/// The app has taken the result of each save.
fn saves_end(b: &saman::Blocking, rt: &saman::Executor, app: &mut App) {
    until_app(b, rt, app, |app| app.saves_pending() == 0);
}

/// The windows that the desktop was told to close.
fn closed() -> Vec<u64> {
    common::acts()
        .into_iter()
        .filter(|(_, act)| *act == WindowAct::Close)
        .map(|(window, _)| window)
        .collect()
}

run!(
    a_save_during_a_save_writes_the_text_of_now_and_says_nothing,
    "one",
    |b, rt, app, file| {
        common::type_keys(&mut app, b, 1, "a");
        let gate = hold_saves(&mut app);
        keys(&mut app, b, &["ctrl+s"]);
        common::type_keys(&mut app, b, 1, "b");
        keys(&mut app, b, &["ctrl+s", "ctrl+s"]);
        assert_eq!(app.saves_pending(), 1, "the second one waits");
        assert_eq!(on_disk(b, &file), "one");
        gate.wait();
        saves_end(b, &rt, &mut app);
        assert_eq!(on_disk(b, &file), "abone");
        assert!(app.unsaved_tabs().is_empty());
        assert!(notices(&app).is_empty(), "{:?}", notices(&app));
    }
);

run!(
    a_save_that_fails_says_so_and_the_next_one_can_go,
    "one",
    |b, rt, app, file| {
        let folder = file.parent().unwrap();
        let mode = |m| std::fs::Permissions::from_mode(m);
        common::type_keys(&mut app, b, 1, "my ");
        eitri::fs::set_permissions(b, folder, mode(0o500)).unwrap();
        keys(&mut app, b, &["ctrl+s"]);
        saves_end(b, &rt, &mut app);
        eitri::fs::set_permissions(b, folder, mode(0o700)).unwrap();
        assert_eq!(titled(&app, NOT_SAVED).len(), 1, "{:?}", notices(&app));
        assert_eq!(on_disk(b, &file), "one");
        assert_eq!(app.window_rows(1), ["my one"]);
        assert_eq!(app.unsaved_tabs(), ["long.txt"]);
        common::type_keys(&mut app, b, 1, "new ");
        save(b, &rt, &mut app);
        assert_eq!(on_disk(b, &file), "my new one");
    }
);

run!(
    agents_get_the_text_that_is_not_saved_from_the_folder_of_the_editor,
    "one",
    |b, rt, app, file| {
        let streams = file.ancestors().map(|a| a.join("streams"));
        let streams = streams.into_iter().find(|at| eitri::fs::is_dir(b, at));
        let project = file.parent().unwrap();
        let bus = straumr::Bus::new(straumr::Limits::default());
        let hub = laekr::streams::Service::open(b, &streams.unwrap(), bus).unwrap();
        rt.block_on(hub.open_project(project, "main")).unwrap();
        let unsaved = || {
            let got = rt.block_on(hub.unsaved_texts(project)).unwrap();
            assert!(got.unplaced.is_empty() && got.unknown.is_empty());
            let text = |t: &[u8]| String::from_utf8(t.to_vec()).unwrap();
            got.texts
                .iter()
                .map(|(path, t)| (path.clone(), text(t)))
                .collect::<Vec<_>>()
        };
        assert_eq!(unsaved(), []);
        common::type_keys(&mut app, b, 1, "my ");
        app.keep_unsaved(b).unwrap();
        let name = "long.txt".to_owned();
        assert_eq!(unsaved(), [(name, "my one".to_owned())]);
        save(b, &rt, &mut app);
        assert_eq!(unsaved(), [], "the file has it");
        hub.stop(b);
    }
);

#[test]
fn text_that_no_journal_takes_is_said_while_it_lasts_and_a_save_still_goes() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, file) = in_file(b, &rt, dir.path(), "one");
        let streams = dir.path().join("streams");
        let bar = "Your unsaved text is not protected";
        skra::refuse_writes_under(&streams, Some(ErrorKind::StorageFull));
        common::type_keys(&mut app, b, 1, "a");
        until_app(b, &rt, &mut app, |app| app.window_text(1).contains(bar));
        assert_eq!(
            titled(&app, NOT_KEPT),
            [(
                NOT_KEPT.to_owned(),
                "The disk is full. A crash would lose it.".to_owned()
            )]
        );
        common::type_keys(&mut app, b, 1, "b");
        assert_eq!(app.window_rows(1), ["abone"]);
        assert_eq!(titled(&app, NOT_KEPT).len(), 1, "said once");
        // what is saved needs no journal
        save(b, &rt, &mut app);
        assert_eq!(on_disk(b, &file), "abone");
        common::draw(&mut app, b, 1);
        assert!(!app.window_text(1).contains(bar));
        assert!(titled(&app, NOT_KEPT).is_empty());
        assert!(titled(&app, NOT_SAVED).is_empty());
        // and it comes again with the next text, until there is space
        common::type_keys(&mut app, b, 1, "c");
        until_app(b, &rt, &mut app, |app| app.window_text(1).contains(bar));
        skra::refuse_writes_under(&streams, None);
        common::type_keys(&mut app, b, 1, "d");
        app.keep_unsaved(b).unwrap();
        until_app(b, &rt, &mut app, |app| !app.window_text(1).contains(bar));
        assert!(titled(&app, NOT_KEPT).is_empty());
        drop(app);
        let mut app = app_at(b, &rt, dir.path(), stub.socket());
        common::configure(&mut app, 1, (1440, 900));
        app.open_now(b, file.parent().unwrap()).unwrap();
        rows_are(b, &rt, &mut app, &["abcdone"]);
        drop((stub, app, rt));
    })
    .unwrap();
}

run!(
    the_last_window_waits_for_the_save_and_closes_when_it_ends,
    "one",
    |b, rt, app, file| {
        common::type_keys(&mut app, b, 1, "a");
        let gate = hold_saves(&mut app);
        keys(&mut app, b, &["ctrl+s"]);
        common::acts();
        common::press(&mut app, b, 1, "window.close", None);
        assert!(closed().is_empty(), "the window stays");
        assert_eq!(
            titled(&app, CLOSES),
            [(
                CLOSES.to_owned(),
                "If you close it now, your text is kept.".to_owned()
            )]
        );
        gate.wait();
        saves_end(b, &rt, &mut app);
        common::turn_only(&mut app, b);
        assert_eq!(closed(), [1]);
        assert_eq!(on_disk(b, &file), "aone");
    }
);

run!(
    a_second_close_waits_for_no_save,
    "one",
    |b, rt, app, file| {
        common::type_keys(&mut app, b, 1, "a");
        let gate = hold_saves(&mut app);
        keys(&mut app, b, &["ctrl+s"]);
        common::press(&mut app, b, 1, "window.close", None);
        common::acts();
        common::press(&mut app, b, 1, "window.close", None);
        assert_eq!(closed(), [1]);
        gate.wait();
        saves_end(b, &rt, &mut app);
    }
);

run!(
    a_window_that_waits_stays_when_the_save_fails,
    "one",
    |b, rt, app, file| {
        let folder = file.parent().unwrap();
        let mode = |m| std::fs::Permissions::from_mode(m);
        common::type_keys(&mut app, b, 1, "a");
        eitri::fs::set_permissions(b, folder, mode(0o500)).unwrap();
        let gate = hold_saves(&mut app);
        keys(&mut app, b, &["ctrl+s"]);
        common::press(&mut app, b, 1, "window.close", None);
        common::acts();
        gate.wait();
        saves_end(b, &rt, &mut app);
        eitri::fs::set_permissions(b, folder, mode(0o700)).unwrap();
        common::turn_only(&mut app, b);
        assert!(closed().is_empty(), "the user must see why");
        assert!(titled(&app, CLOSES).is_empty());
        assert_eq!(titled(&app, NOT_SAVED).len(), 1);
    }
);

run!(
    a_click_ends_the_composed_text_and_the_next_goes_in_where_the_click_was,
    "one\ntwo",
    |b, rt, app, file| {
        // the turn that tells the input method of the view
        common::turn(&mut app, b, 1);
        common::compose(&mut app, b, 1, false, "\u{304B}");
        assert_eq!(app.composed_text(1).as_deref(), Some("\u{304B}"));
        let view = views(&mut app)[0];
        common::click(&mut app, b, 1, end_of(view, 1));
        assert_eq!(app.composed_text(1), None);
        assert!(app.unsaved_tabs().is_empty());
        at(&mut app, 2, 4);
        common::compose(&mut app, b, 1, true, "!");
        assert_eq!(app.window_rows(1), ["one", "two!"]);
    }
);

#[test]
fn a_restart_with_the_file_gone_has_the_text() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, file) = in_file(b, &rt, dir.path(), "one");
        common::type_keys(&mut app, b, 1, "my ");
        app.keep_unsaved(b).unwrap();
        drop(app);
        eitri::fs::remove_file(b, &file).unwrap();
        let mut app = app_at(b, &rt, dir.path(), stub.socket());
        common::configure(&mut app, 1, (1440, 900));
        app.open_now(b, file.parent().unwrap()).unwrap();
        rows_are(b, &rt, &mut app, &["my one"]);
        assert_eq!(app.unsaved_tabs(), ["long.txt"]);
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn a_restart_with_another_text_in_the_file_has_the_text_and_no_save_goes_over_it() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, file) = in_file(b, &rt, dir.path(), "one");
        common::type_keys(&mut app, b, 1, "my ");
        app.keep_unsaved(b).unwrap();
        drop(app);
        eitri::fs::write(b, &file, "theirs").unwrap();
        let mut app = app_at(b, &rt, dir.path(), stub.socket());
        common::configure(&mut app, 1, (1440, 900));
        app.open_now(b, file.parent().unwrap()).unwrap();
        rows_are(b, &rt, &mut app, &["my one"]);
        let view = views(&mut app)[0];
        common::click(&mut app, b, 1, start_of(view, 0));
        keys(&mut app, b, &["ctrl+s"]);
        until_app(b, &rt, &mut app, |app| !titled(app, NOT_SAVED).is_empty());
        assert_eq!(on_disk(b, &file), "theirs");
        assert_eq!(app.window_rows(1), ["my one"]);
        drop((stub, app, rt));
    })
    .unwrap();
}

/// One file has one journal, whatever project the window has.
#[test]
fn another_project_shows_the_unsaved_text_of_the_file_that_it_opens() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, file) = in_file(b, &rt, dir.path(), "one");
        common::type_keys(&mut app, b, 1, "my ");
        app.keep_unsaved(b).unwrap();
        drop(app);
        let other = file.parent().unwrap().with_file_name("other");
        eitri::fs::create_dir_all(b, &other).unwrap();
        let mut app = app_at(b, &rt, dir.path(), stub.socket());
        common::configure(&mut app, 1, (1440, 900));
        app.open_now(b, &other).unwrap();
        app.pin_file_tab(1, &file).unwrap();
        rows_are(b, &rt, &mut app, &["my one"]);
        assert_eq!(app.unsaved_tabs(), ["long.txt"]);
        assert!(
            titled(&app, "1 file is not saved").is_empty(),
            "it is not a file of this project"
        );
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn typing_goes_on_at_the_end_of_a_very_long_line() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let long = "abcdefghi ".repeat(20_000);
        let (stub, mut app, file) = in_file(b, &rt, dir.path(), &format!("{long}\ntwo"));
        keys(&mut app, b, &["end"]);
        at(&mut app, 1, 200_001);
        common::type_keys(&mut app, b, 1, "xyz");
        keys(&mut app, b, &["backspace"]);
        at(&mut app, 1, 200_003);
        save(b, &rt, &mut app);
        assert_eq!(on_disk(b, &file), format!("{long}xy\ntwo"));
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn the_title_row_says_the_number_of_the_window_when_there_are_two() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, _file) = file_of(b, &rt, dir.path(), "one");
        let title = |app: &mut App, os| -> Vec<String> {
            let boxes = app.window_boxes(os);
            let from = boxes
                .iter()
                .position(|x| x.text == "proj")
                .expect("the name");
            boxes[from..]
                .iter()
                .filter(|x| x.kind == "text" && x.rect.y.0 < 40.0)
                .take(2)
                .map(|x| x.text.clone())
                .collect()
        };
        assert_ne!(title(&mut app, 1).get(1).map(String::as_str), Some("1"));
        app.add_window(2, (1440, 900), 120);
        common::configure(&mut app, 2, (1440, 900));
        common::draw(&mut app, b, 1);
        common::draw(&mut app, b, 2);
        assert_eq!(title(&mut app, 1), ["proj", "1"]);
        assert_eq!(title(&mut app, 2), ["proj", "2"]);
        common::press(&mut app, b, 2, "window.close", None);
        common::step_close(&mut app, 2);
        common::draw(&mut app, b, 1);
        assert_ne!(title(&mut app, 1).get(1).map(String::as_str), Some("1"));
        drop((stub, app, rt));
    })
    .unwrap();
}
