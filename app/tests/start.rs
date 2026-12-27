//! The start page on the app (`drgnx::start`): the recent projects from the file (a folder that is gone stays listed), the
//! page shown only with no project, and opening a recent project with no hub. test-pattern: the `App` is made on a hub that is not there (a socket nobody listens at), with
//! the recent list and the user's settings file in a temporary folder; a click is `App::press`, and the run loop's step after
//! it is `App::run_start`; an open or a forget is asked there, and `common::settle` takes its answer.

use drgnx::frame::{App, Changed};
use drgnx::project::Recent;
use drgnx::settings::Files;
use skel::event::{FrameDoneEv, Record, ShellEvent};
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt as _;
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

/// An app whose hub is not there, with the recent projects ROOTS (the newest last given: each is remembered in turn).
fn app_with(
    b: &saman::Blocking,
    rt: &saman::Executor,
    dir: &Path,
    roots: &[&PathBuf],
    removed: &[&PathBuf],
) -> App {
    let files = Files::in_dir(dir);
    let list = Recent::at(files.recent.clone());
    for r in roots {
        list.remember(b, r).unwrap();
    }
    // folders that are gone before the editor starts
    for r in removed {
        eitri::fs::remove_dir_all(b, r).unwrap();
    }
    started_on(b, rt, dir)
}

/// The app of [`app_with`], over the files that DIR holds now.
fn started_on(b: &saman::Blocking, rt: &saman::Executor, dir: &Path) -> App {
    let files = Files::in_dir(dir);
    let pool = rt.handle();
    let hub = erindi::Hub::open_at(dir.join("none.sock"), erindi::Opts::default(), &pool);
    let mut app = App::open(b, &files, hub, pool).unwrap();
    app.add_window(W, (1440, 900), 120);
    app
}
/// How many threads look at a recent folder now.
fn looking() -> usize {
    saman::live_threads()
        .iter()
        .filter(|name| name.as_str() == "app:recent-folder")
        .count()
}

/// Waits, with a bound, until AT_MOST threads or fewer look at a recent folder.
fn looks_end(at_most: usize) {
    let begun = stund::Instant::now();
    while looking() > at_most {
        assert!(
            begun.elapsed() < std::time::Duration::from_secs(10),
            "{} looks run",
            looking()
        );
        std::thread::yield_now();
    }
}

/// The check of the recent folders answered: a row is gone on the page.
fn checked(b: &saman::Blocking, rt: &saman::Executor, app: &mut App) {
    rt.drive(async {
        stund::timeout(std::time::Duration::from_secs(10), async {
            loop {
                app.poll_hub_told(b).unwrap();
                if app.start_rows().iter().any(|(_, r)| r.missing) {
                    return;
                }
                let fd = app.inbox_fd().as_fd().try_clone_to_owned().unwrap();
                tokio::net::UnixStream::from_std(std::os::unix::net::UnixStream::from(fd))
                    .unwrap()
                    .readable()
                    .await
                    .unwrap();
            }
        })
        .await
        .expect("the folders were never looked at");
    });
}
/// The texts of window WINDOW as it is drawn now.
fn words(app: &mut App, b: &saman::Blocking, window: u64) -> Vec<String> {
    crate::common::draw(app, b, window);
    app.window_boxes(window)
        .into_iter()
        .filter(|x| x.kind == "text")
        .map(|x| x.text)
        .collect()
}

/// Whether window WINDOW says that an open of NAME is on its way, with the word that cancels it.
fn says_opening(app: &mut App, b: &saman::Blocking, window: u64, name: &str) -> bool {
    let said = words(app, b, window);
    let opening = format!("Opening {name}\u{2026}");
    let row = said.iter().any(|t| t == "Opening\u{2026}");
    let yes = row || said.contains(&opening);
    assert_eq!(yes, said.iter().any(|t| t == "Cancel"), "{said:?}");
    yes
}

tests! {
fn with_no_hub_the_start_page_still_opens_a_folder(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (one, two) = (folder(b, dir.path(), "one"), folder(b, dir.path(), "two"));
    let mut app = app_with(b, &rt, dir.path(), &[&one, &two], &[]);
    // the page shows the recent projects the file holds, the newest first, and no project is open
    assert!(app.project().is_none());
    assert!(app.start_state().shown);
    let rows: Vec<String> = app.start_rows().into_iter().map(|(_, r)| r.name).collect();
    assert_eq!(rows, ["two", "one"]);
    // a click on the second row opens that folder: it waits for nothing of the hub
    let (obj, _) = app.start_rows().remove(1);
    assert_eq!(app.press(W, "welcome.open-recent", Some(obj.erase())), Changed::Nothing);
    app.run_start().unwrap();
    assert!(crate::common::settle(&mut app, b).redraws());
    assert_eq!(app.project().unwrap().root(), one);
    // the page is gone with a project open
    assert!(!app.start_state().shown);
    // and it is the newest now, first on the page
    let rows: Vec<String> = app.start_rows().into_iter().map(|(_, r)| r.name).collect();
    assert_eq!(rows, ["one", "two"]);
    (app, rt)
}

// Proves: a pressed row is the folder it showed when it was pressed, also when a forget or an open is taken between the
// press and the turn and the list has another order by then.
fn a_pressed_row_opens_its_folder_whatever_the_list_does_before_the_turn(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (one, two) = (folder(b, dir.path(), "one"), folder(b, dir.path(), "two"));
    let mut app = app_with(b, &rt, dir.path(), &[&one, &two], &[]);
    // forget `two`, then click `one`; the forget's answer is taken between
    app.open_command(W, "project.forget-recent", serde_json::json!({ "path": two }))
        .unwrap();
    app.flush_io();
    let (row, _) = app.start_rows().remove(1);
    app.press(W, "welcome.open-recent", Some(row.erase()));
    app.poll_hub(b).unwrap();
    app.run_start().unwrap();
    crate::common::settle(&mut app, b);
    assert_eq!(app.project().map(|p| p.root().to_path_buf()), Some(one.clone()));

    // the same with an open: `two` is asked, the user clicks `one` before its answer is taken
    let dir = tempfile::tempdir().unwrap();
    let (one, two) = (folder(b, dir.path(), "one"), folder(b, dir.path(), "two"));
    let mut app2 = app_with(b, &rt, dir.path(), &[&two, &one], &[]);
    app2.open_command(W, "project.open", serde_json::json!({ "path": two }))
        .unwrap();
    app2.flush_io();
    let (row, shown) = app2.start_rows().remove(0);
    assert_eq!(shown.name, "one");
    app2.press(W, "welcome.open-recent", Some(row.erase()));
    app2.poll_hub(b).unwrap();
    app2.run_start().unwrap();
    crate::common::settle(&mut app2, b);
    assert_eq!(app2.project().map(|p| p.root().to_path_buf()), Some(one));
    (app, app2, rt)
}

// Proves: the page's list and the file's say the same after a forget and an open of one root, in both orders.
fn a_forget_and_an_open_of_one_root_leave_the_page_as_the_file_is(b) {
    let rt = saman::Executor::new(1).unwrap();
    let mut made = Vec::new();
    for forget_first in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let (one, two) = (folder(b, dir.path(), "one"), folder(b, dir.path(), "two"));
        let mut app = app_with(b, &rt, dir.path(), &[&one, &two], &[]);
        let forget = |app: &mut App| {
            app.open_command(W, "project.forget-recent", serde_json::json!({ "path": one }))
                .unwrap();
        };
        if forget_first {
            forget(&mut app);
            app.open_now(b, &one).unwrap();
        } else {
            app.open_now(b, &one).unwrap();
            forget(&mut app);
        }
        crate::common::settle(&mut app, b);
        crate::common::settle(&mut app, b);
        let kept = Recent::at(Files::in_dir(dir.path()).recent.clone())
            .list(b)
            .unwrap();
        let names: Vec<String> = kept
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        let rows: Vec<String> = app.start_rows().into_iter().map(|(_, r)| r.name).collect();
        assert_eq!(rows, names, "forget first: {forget_first}");
        made.push((app, dir));
    }
    (made, rt)
}

fn a_gone_folder_stays_listed_and_opening_the_start_action_asks_for_a_folder(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (one, two) = (folder(b, dir.path(), "one"), folder(b, dir.path(), "two"));
    // `two` is the newest; its folder is removed before the editor starts
    let mut app = app_with(b, &rt, dir.path(), &[&one, &two], &[&two]);
    // the folders are looked at off the UI thread; the answer is a message
    checked(b, &rt, &mut app);
    let rows: Vec<(String, bool)> = app
        .start_rows()
        .into_iter()
        .map(|(_, r)| (r.name, r.missing))
        .collect();
    assert_eq!(rows, [("two".to_owned(), true), ("one".to_owned(), false)]);
    // a click on a row that is gone opens nothing and the page stays
    let (gone, _) = app.start_rows().remove(0);
    let before = app.notices().len();
    app.press(W, "welcome.open-recent", Some(gone.erase()));
    app.run_start().unwrap();
    assert!(crate::common::settle(&mut app, b).redraws());
    assert!(app.project().is_none() && app.start_state().shown);
    assert_eq!(app.notices().len(), before + 1, "one notice says that it did not open");
    // its X takes it out of the list: the page and the file both
    app.press(W, "welcome.forget", Some(gone.erase()));
    app.run_start().unwrap();
    assert!(crate::common::settle(&mut app, b).redraws());
    let rows: Vec<String> = app.start_rows().into_iter().map(|(_, r)| r.name).collect();
    assert_eq!(rows, ["one"]);
    let kept = Recent::at(Files::in_dir(dir.path()).recent.clone()).list(b).unwrap();
    assert_eq!(kept, vec![one.clone()]);
    // the Start column's action asks for a folder, though no Explorer is made yet
    app.press(W, "file.open-folder", None);
    assert_eq!(app.take_chooser().map(|r| r.ask), Some(skel::dialog::Ask::Folder));
    (app, rt)
}

// Proves: an Enter that is held while the given focus moves from a row to the next one (the check of the folders finds
// the first gone) opens nothing; the next press does.
fn a_held_enter_does_not_open_the_row_that_the_focus_moves_to(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (one, two) = (folder(b, dir.path(), "one"), folder(b, dir.path(), "two"));
    let mut app = app_with(b, &rt, dir.path(), &[&one, &two], &[&two]);
    crate::common::configure(&mut app, W, (1440, 900));
    crate::common::draw(&mut app, b, W);
    checked(b, &rt, &mut app);
    crate::common::draw(&mut app, b, W);
    app.step(Record::new(
        ShellEvent::Key(skel::event::KeyEv {
            keysym: 0xff0d,
            pressed: 1,
            repeat: 1,
            ..Default::default()
        }),
        W,
        0,
    ))
    .expect("the held key");
    crate::common::turn(&mut app, b, W);
    crate::common::settle(&mut app, b);
    assert!(app.project().is_none(), "a held Enter opened a project");
    let enter = lykill::KeyEvent::plain(lykill::KeyCode::Named(lykill::Named::Enter));
    crate::common::key(&mut app, b, W, enter);
    crate::common::settle(&mut app, b);
    assert_eq!(app.project().expect("a project is open").root(), one);
    (app, rt)
}

// Proves: a given focus looks first in the part that was built again under it: after the open of the third row fails,
// the keys are on that row and Enter asks it again, not the first one.
fn a_failed_open_leaves_the_keys_on_the_row_that_asked(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (one, two, three) = (
        folder(b, dir.path(), "one"),
        folder(b, dir.path(), "two"),
        folder(b, dir.path(), "three"),
    );
    // `one` is the oldest, so it stands third; its folder is gone, so its open fails
    let mut app = app_with(b, &rt, dir.path(), &[&one, &two, &three], &[&one]);
    crate::common::configure(&mut app, W, (1440, 900));
    crate::common::draw(&mut app, b, W);
    let at = crate::common::middle(&mut app, W, "one");
    crate::common::click(&mut app, b, W, at);
    app.run_start().unwrap();
    assert!(says_opening(&mut app, b, W, "one"), "{:?}", words(&mut app, b, W));
    crate::common::settle(&mut app, b);
    assert!(!says_opening(&mut app, b, W, "one"), "after the failure");
    let enter = lykill::KeyEvent::plain(lykill::KeyCode::Named(lykill::Named::Enter));
    crate::common::key(&mut app, b, W, enter);
    app.run_start().unwrap();
    assert!(says_opening(&mut app, b, W, "one"), "{:?}", words(&mut app, b, W));
    (app, rt)
}

// Proves: the same for "Open folder…": after the open of its folder fails, Enter asks for a folder again.
fn a_failed_open_of_a_chosen_folder_leaves_the_keys_on_open_folder(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (one, two) = (folder(b, dir.path(), "one"), folder(b, dir.path(), "two"));
    let mut app = app_with(b, &rt, dir.path(), &[&one, &two], &[]);
    crate::common::configure(&mut app, W, (1440, 900));
    crate::common::draw(&mut app, b, W);
    let at = crate::common::middle(&mut app, W, "Open folder\u{2026}");
    crate::common::click(&mut app, b, W, at);
    app.take_chooser()
        .expect("a dialog")
        .answer(skel::dialog::Answer::Cancelled);
    app.poll_hub(b).unwrap();
    let gone = dir.path().join("gone");
    let path = gone.to_str().unwrap();
    app.open_command(W, "project.open", serde_json::json!({ "path": path }))
        .unwrap();
    assert!(says_opening(&mut app, b, W, "gone"), "{:?}", words(&mut app, b, W));
    crate::common::settle(&mut app, b);
    assert!(!says_opening(&mut app, b, W, "gone"), "after the failure");
    let enter = lykill::KeyEvent::plain(lykill::KeyCode::Named(lykill::Named::Enter));
    crate::common::key(&mut app, b, W, enter);
    assert_eq!(app.take_chooser().map(|r| r.ask), Some(skel::dialog::Ask::Folder));
    (app, rt)
}

// Proves: Enter acts only on what was on the screen: a second press that comes before the frame with the wait is shown
// cancels nothing.
fn a_second_enter_before_the_wait_is_shown_cancels_nothing(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (one, two) = (folder(b, dir.path(), "one"), folder(b, dir.path(), "two"));
    let mut app = app_with(b, &rt, dir.path(), &[&one, &two], &[]);
    crate::common::configure(&mut app, W, (1440, 900));
    crate::common::draw(&mut app, b, W);
    let press = |app: &mut App| {
        let enter = lykill::KeyEvent::plain(lykill::KeyCode::Named(lykill::Named::Enter));
        app.queue_key(W, enter);
        app.run_keys(b).unwrap();
        app.run_start().unwrap();
    };
    let shown = |app: &mut App| {
        let done = ShellEvent::FrameDone(FrameDoneEv::default());
        app.step(Record::new(done, W, 0)).expect("the frame done");
    };
    press(&mut app);
    app.commit(b).expect("the frame after the ask");
    shown(&mut app);
    app.commit(b).expect("the frame with the wait");
    press(&mut app);
    shown(&mut app);
    assert!(says_opening(&mut app, b, W, "two"), "a press cancelled a wait that was not shown");
    press(&mut app);
    assert!(!says_opening(&mut app, b, W, "two"), "Enter on the shown wait cancels");
    (app, rt)
}

// Proves: a recent folder that hangs does not keep the app from ending.
fn the_app_ends_while_a_recent_folder_hangs(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let one = folder(b, dir.path(), "one");
    let files = Files::in_dir(dir.path());
    Recent::at(files.recent.clone()).remember(b, &one).unwrap();
    let waited = crate::common::calls_here(b, &one, || {
        let pool = rt.handle();
        let hub = erindi::Hub::open_at(dir.path().join("none.sock"), erindi::Opts::default(), &pool);
        drop(App::open(b, &files, hub, pool).unwrap());
    });
    assert!(!waited, "the end of the app waited for a folder that hangs");
    rt
}

// Proves: each recent folder has an answer of its own: one that hangs keeps back nothing about one that is gone.
fn a_folder_that_hangs_hides_nothing_about_the_others(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (one, two) = (folder(b, dir.path(), "one"), folder(b, dir.path(), "two"));
    let list = Recent::at(Files::in_dir(dir.path()).recent.clone());
    list.remember(b, &one).unwrap();
    list.remember(b, &two).unwrap();
    eitri::fs::remove_dir_all(b, &two).unwrap();
    let gate = eitri::fs::disk::slow(&one);
    let mut app = started_on(b, &rt, dir.path());
    checked(b, &rt, &mut app);
    let missing: Vec<String> = app
        .start_rows()
        .into_iter()
        .filter_map(|(_, r)| r.missing.then_some(r.name))
        .collect();
    assert_eq!(missing, ["two"]);
    drop(gate);
    (app, rt)
}

// Proves: a folder has at most one look under way, however often a check is asked while it hangs.
fn two_checks_during_a_hang_give_one_look(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (one, other) = (folder(b, dir.path(), "one"), folder(b, dir.path(), "other"));
    let list = Recent::at(Files::in_dir(dir.path()).recent.clone());
    list.remember(b, &one).unwrap();
    let gate = eitri::fs::disk::slow(&one);
    let mut app = started_on(b, &rt, dir.path());
    gate.reached();
    // a project that opens asks for a check of the list again
    app.open_now(b, &other).unwrap();
    looks_end(1);
    assert_eq!(looking(), 1);
    drop(gate);
    (app, rt)
}

// Proves: a check that is asked while a folder's look is under way is not lost: a folder that went after the look read
// it is told as gone in the end.
fn a_folder_that_goes_during_its_look_is_told_as_gone(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (one, other) = (folder(b, dir.path(), "one"), folder(b, dir.path(), "other"));
    let mut app = app_with(b, &rt, dir.path(), &[&one], &[]);
    // the look has read the folder; its answer waits for the next turn
    looks_end(0);
    eitri::fs::remove_dir_all(b, &one).unwrap();
    app.open_now(b, &other).unwrap();
    checked(b, &rt, &mut app);
    (app, rt)
}

// Proves: the keys go back to the folder that asked, not to its place: the list of the page changes in another window.
fn a_failed_open_keeps_the_keys_on_its_folder_when_the_list_changes(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (one, two, three) = (
        folder(b, dir.path(), "one"),
        folder(b, dir.path(), "two"),
        folder(b, dir.path(), "three"),
    );
    // `three` is the newest; `two` stands second, and its folder is gone, so its open fails
    let mut app = app_with(b, &rt, dir.path(), &[&one, &two, &three], &[&two]);
    crate::common::configure(&mut app, W, (1440, 900));
    app.add_window(2, (1440, 900), 120);
    crate::common::configure(&mut app, 2, (1440, 900));
    crate::common::draw(&mut app, b, W);
    let at = crate::common::middle(&mut app, W, "two");
    crate::common::click(&mut app, b, W, at);
    app.run_start().unwrap();
    assert!(says_opening(&mut app, b, W, "two"), "{:?}", words(&mut app, b, W));
    crate::common::settle(&mut app, b);
    assert!(!says_opening(&mut app, b, W, "two"), "after the failure");
    let (first, _) = app.start_rows().remove(0);
    app.press(2, "welcome.forget", Some(first.erase()));
    app.run_start().unwrap();
    crate::common::settle(&mut app, b);
    assert_eq!(app.start_rows().len(), 2);
    let enter = lykill::KeyEvent::plain(lykill::KeyCode::Named(lykill::Named::Enter));
    crate::common::key(&mut app, b, W, enter);
    app.run_start().unwrap();
    assert!(says_opening(&mut app, b, W, "two"), "{:?}", words(&mut app, b, W));
    (app, rt)
}

// Proves: a number opens only the row that a shown frame has at that place.
fn a_number_opens_nothing_before_the_changed_list_is_shown(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (one, two) = (folder(b, dir.path(), "one"), folder(b, dir.path(), "two"));
    let mut app = app_with(b, &rt, dir.path(), &[&one, &two], &[]);
    crate::common::configure(&mut app, W, (1440, 900));
    crate::common::draw(&mut app, b, W);
    // the first row leaves the list, and no frame has shown that yet
    let (first, _) = app.start_rows().remove(0);
    app.press(W, "welcome.forget", Some(first.erase()));
    app.run_start().unwrap();
    crate::common::settle(&mut app, b);
    assert_eq!(app.start_rows().len(), 1);
    app.queue_key(W, lykill::KeyEvent::ch('1'));
    app.run_keys(b).unwrap();
    app.run_start().unwrap();
    crate::common::settle(&mut app, b);
    assert!(app.project().is_none(), "a number opened a row that was not shown at its place");
    crate::common::key(&mut app, b, W, lykill::KeyEvent::ch('1'));
    app.run_start().unwrap();
    crate::common::settle(&mut app, b);
    assert_eq!(app.project().map(|p| p.root()), Some(one.as_path()));
    (app, rt)
}

// Proves: a root whose name is not UTF-8 opens from its row and from a command's path text, and its X takes it out.
fn a_root_whose_name_is_not_utf8_opens_and_is_forgotten_from_the_start_page(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let odd = dir.path().join(std::ffi::OsStr::from_bytes(b"p\xe9"));
    eitri::fs::create_dir_all(b, &odd).unwrap();
    let odd = eitri::fs::canonicalize(b, odd).unwrap();
    let listed = |b: &saman::Blocking| {
        Recent::at(Files::in_dir(dir.path()).recent.clone())
            .list(b)
            .unwrap()
    };

    let mut app = app_with(b, &rt, dir.path(), &[&odd], &[]);
    assert_eq!(listed(b), std::slice::from_ref(&odd));
    let (row, _) = app.start_rows().remove(0);
    app.press(W, "welcome.forget", Some(row.erase()));
    app.run_start().unwrap();
    crate::common::settle(&mut app, b);
    assert!(app.start_rows().is_empty());
    assert!(listed(b).is_empty());
    let first = app;

    let mut app = app_with(b, &rt, dir.path(), &[&odd], &[]);
    let (row, _) = app.start_rows().remove(0);
    app.press(W, "welcome.open-recent", Some(row.erase()));
    app.run_start().unwrap();
    crate::common::settle(&mut app, b);
    assert_eq!(app.project().map(|p| p.root()), Some(odd.as_path()));

    let mut typed = first;
    let path = runstav::path_text::encode(&odd);
    typed
        .open_command(W, "project.open", serde_json::json!({ "path": path }))
        .unwrap();
    crate::common::settle(&mut typed, b);
    assert_eq!(typed.project().map(|p| p.root()), Some(odd.as_path()));
    (typed, app, rt)
}

fn enter_opens_the_first_recent_project_that_is_there(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (one, two) = (folder(b, dir.path(), "one"), folder(b, dir.path(), "two"));
    // `two` is the newest and its folder is gone
    let mut app = app_with(b, &rt, dir.path(), &[&one, &two], &[&two]);
    crate::common::configure(&mut app, W, (1440, 900));
    crate::common::draw(&mut app, b, W);
    checked(b, &rt, &mut app);
    crate::common::draw(&mut app, b, W);
    let enter = lykill::KeyEvent::plain(lykill::KeyCode::Named(lykill::Named::Enter));
    crate::common::key(&mut app, b, W, enter);
    crate::common::settle(&mut app, b);
    assert_eq!(app.project().expect("a project is open").root(), one);
    (app, rt)
}

// Proves: an open that has no answer yet shows in the window that asked, on the start page in the row or the action that
// asked, with "Cancel"; another window shows nothing; after "Cancel" the answer opens nothing.
fn the_start_page_of_the_window_that_asked_says_that_it_opens_and_cancel_ends_it(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (one, two) = (folder(b, dir.path(), "one"), folder(b, dir.path(), "two"));
    let other = folder(b, dir.path(), "notes");
    let mut app = app_with(b, &rt, dir.path(), &[&one, &two], &[]);
    crate::common::configure(&mut app, W, (1440, 900));
    app.add_window(2, (1440, 900), 120);
    crate::common::configure(&mut app, 2, (1440, 900));

    let (row, _) = app.start_rows().remove(1);
    app.press(W, "welcome.open-recent", Some(row.erase()));
    app.run_start().unwrap();
    assert!(says_opening(&mut app, b, W, "one"), "{:?}", words(&mut app, b, W));
    assert!(!says_opening(&mut app, b, 2, "one"), "another window says it");
    crate::common::press(&mut app, b, W, "open.cancel", None);
    assert!(!says_opening(&mut app, b, W, "one"), "after Cancel");
    crate::common::settle(&mut app, b);
    assert!(app.project().is_none(), "a cancelled open opened");

    // a folder that is not in the list stands at "Open folder…"
    let path = other.to_str().unwrap();
    app.open_command(W, "project.open", serde_json::json!({ "path": path }))
        .unwrap();
    assert!(says_opening(&mut app, b, W, "notes"), "{:?}", words(&mut app, b, W));
    crate::common::settle(&mut app, b);
    assert_eq!(app.project().map(|p| p.root()), Some(other.as_path()));
    assert!(!says_opening(&mut app, b, W, "notes"), "after the answer");
    (app, rt)
}

// Proves: the start page and the status bar say what a window opens only after a frame drawn after the ask was shown,
// and a frame is asked for that answer even when nothing else changed.
fn an_open_is_said_after_the_first_frame_of_the_ask_is_shown(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (one, two) = (folder(b, dir.path(), "one"), folder(b, dir.path(), "billing"));
    let mut app = app_with(b, &rt, dir.path(), &[&one], &[]);
    crate::common::configure(&mut app, W, (1440, 900));
    app.add_window(2, (1440, 900), 120);
    crate::common::configure(&mut app, 2, (1440, 900));
    crate::common::draw(&mut app, b, W);
    crate::common::draw(&mut app, b, 2);
    let says = |app: &mut App, window: u64| {
        app.window_boxes(window)
            .iter()
            .any(|x| x.kind == "text" && x.text == "Cancel")
    };
    // every frame is shown, until no window draws one
    let shown = |app: &mut App, b: &saman::Blocking| loop {
        let mut windows = Vec::new();
        while let Some(frame) = app.commit(b) {
            windows.push(frame.window);
        }
        if windows.is_empty() {
            break;
        }
        for window in windows {
            app.step(Record::new(
                ShellEvent::FrameDone(FrameDoneEv::default()),
                window,
                0,
            ))
            .expect("the frame done");
        }
    };
    // on the start page, the row of the recent folder
    let (row, _) = app.start_rows().remove(0);
    app.press(W, "welcome.open-recent", Some(row.erase()));
    app.run_start().unwrap();
    let frame = app.commit(b).expect("a frame for the ask");
    assert!(
        frame.layers.iter().any(|c| !c.damage.is_empty()),
        "no damage: the compositor sends no FrameDone for this frame"
    );
    assert!(!says(&mut app, W), "said before the first frame of the ask was shown");
    app.step(Record::new(
        ShellEvent::FrameDone(FrameDoneEv::default()),
        frame.window,
        0,
    ))
    .expect("the frame done");
    shown(&mut app, b);
    assert!(says(&mut app, W), "not said after the frame");
    crate::common::press(&mut app, b, W, "open.cancel", None);
    crate::common::settle(&mut app, b);

    // in a project's status bar
    app.open_now(b, &one).unwrap();
    crate::common::draw(&mut app, b, W);
    crate::common::draw(&mut app, b, 2);
    let path = two.to_str().unwrap();
    app.open_command(2, "project.open", serde_json::json!({ "path": path }))
        .unwrap();
    // the other window draws first: its frame is not the ask's
    let frame = loop {
        let frame = app.commit(b).expect("a frame for the ask");
        if frame.window == 2 {
            break frame;
        }
        app.step(Record::new(
            ShellEvent::FrameDone(FrameDoneEv::default()),
            frame.window,
            0,
        ))
        .expect("the frame done");
    };
    assert!(
        frame.layers.iter().any(|c| !c.damage.is_empty()),
        "no damage: the compositor sends no FrameDone for this frame"
    );
    assert!(!says(&mut app, 2), "said before the first frame of the ask was shown");
    app.step(Record::new(
        ShellEvent::FrameDone(FrameDoneEv::default()),
        frame.window,
        0,
    ))
    .expect("the frame done");
    shown(&mut app, b);
    assert!(says(&mut app, 2), "not said after the frame");
    (app, rt)
}

// Proves: a wait for a recent project holds its folder, not its place in the list, which another open changes.
fn an_open_by_its_place_in_the_list_waits_for_the_folder_that_was_there(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (one, two) = (folder(b, dir.path(), "one"), folder(b, dir.path(), "two"));
    let three = folder(b, dir.path(), "three");
    let mut app = app_with(b, &rt, dir.path(), &[&one, &two], &[]);
    crate::common::configure(&mut app, W, (1440, 900));
    // the list is ["two", "one"]: place 1 is "one"
    app.open_command(W, "project.open-recent", serde_json::json!({ "index": 1 }))
        .unwrap();
    // another folder opens, and every place moves down by one
    app.open_now(b, &three).unwrap();
    assert!(says_opening(&mut app, b, W, "one"), "{:?}", words(&mut app, b, W));
    crate::common::settle(&mut app, b);
    assert_eq!(app.project().map(|p| p.root()), Some(one.as_path()));
    (app, rt)
}

// Proves: the row that asked keeps the focus while it waits and after "Cancel": Enter on the waiting row cancels it,
// and a second Enter asks the same row again, never the first one.
fn enter_two_times_on_a_waiting_row_never_opens_another_row(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (one, two) = (folder(b, dir.path(), "one"), folder(b, dir.path(), "two"));
    let mut app = app_with(b, &rt, dir.path(), &[&one, &two], &[]);
    crate::common::configure(&mut app, W, (1440, 900));
    crate::common::draw(&mut app, b, W);
    // the second row is "one": "two" is newer and has the focus when the page opens
    let at = crate::common::middle(&mut app, W, "one");
    crate::common::click(&mut app, b, W, at);
    app.run_start().unwrap();
    assert!(says_opening(&mut app, b, W, "one"), "{:?}", words(&mut app, b, W));
    let enter = || lykill::KeyEvent::plain(lykill::KeyCode::Named(lykill::Named::Enter));
    // a key that repeats because it is held runs nothing
    app.step(Record::new(
        ShellEvent::Key(skel::event::KeyEv {
            keysym: 0xff0d,
            pressed: 1,
            repeat: 1,
            ..Default::default()
        }),
        W,
        0,
    ))
    .expect("the held key");
    crate::common::turn(&mut app, b, W);
    app.run_start().unwrap();
    assert!(says_opening(&mut app, b, W, "one"), "a held Enter cancelled the open");
    crate::common::key(&mut app, b, W, enter());
    app.run_start().unwrap();
    assert!(!says_opening(&mut app, b, W, "one"), "Enter on the waiting row cancels");
    crate::common::key(&mut app, b, W, enter());
    app.run_start().unwrap();
    assert!(says_opening(&mut app, b, W, "one"), "{:?}", words(&mut app, b, W));
    crate::common::settle(&mut app, b);
    assert_eq!(app.project().map(|p| p.root()), Some(one.as_path()));
    (app, rt)
}

// Proves: when the recent list is built again, Enter in each window runs the row that window's keys are on.
fn enter_on_a_list_that_is_built_again_runs_the_row_of_its_window(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (one, two, three) = (
        folder(b, dir.path(), "one"),
        folder(b, dir.path(), "two"),
        folder(b, dir.path(), "three"),
    );
    let mut app = app_with(b, &rt, dir.path(), &[&one, &two, &three], &[]);
    crate::common::configure(&mut app, W, (1440, 900));
    app.add_window(2, (1440, 900), 120);
    crate::common::configure(&mut app, 2, (1440, 900));
    let enter = || lykill::KeyEvent::plain(lykill::KeyCode::Named(lykill::Named::Enter));
    // each window: a click asks its row, and Enter cancels; the keys stay on the row
    for (window, name) in [(W, "one"), (2, "two")] {
        crate::common::draw(&mut app, b, window);
        let at = crate::common::middle(&mut app, window, name);
        crate::common::click(&mut app, b, window, at);
        app.run_start().unwrap();
        assert!(says_opening(&mut app, b, window, name));
        crate::common::key(&mut app, b, window, enter());
        app.run_start().unwrap();
        assert!(!says_opening(&mut app, b, window, name));
    }
    // an event builds the list again: a row leaves it
    app.open_command(W, "project.forget-recent", serde_json::json!({ "path": three }))
        .unwrap();
    crate::common::settle(&mut app, b);
    for (window, name) in [(W, "one"), (2, "two")] {
        crate::common::key(&mut app, b, window, enter());
        app.run_start().unwrap();
        assert!(says_opening(&mut app, b, window, name), "window {window}");
        app.press(window, "open.cancel", None);
    }
    (app, rt)
}

// Proves: a window with a project says in its status bar which folder it opens, and no other window does; after
// "Cancel" the project stays.
fn the_status_bar_of_the_window_that_asked_says_what_it_opens(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (one, two) = (folder(b, dir.path(), "one"), folder(b, dir.path(), "billing"));
    let mut app = app_with(b, &rt, dir.path(), &[], &[]);
    crate::common::configure(&mut app, W, (1440, 900));
    app.add_window(2, (1440, 900), 120);
    crate::common::configure(&mut app, 2, (1440, 900));
    app.open_now(b, &one).unwrap();

    let path = two.to_str().unwrap();
    app.open_command(2, "project.open", serde_json::json!({ "path": path }))
        .unwrap();
    assert!(says_opening(&mut app, b, 2, "billing"), "{:?}", words(&mut app, b, 2));
    assert!(!says_opening(&mut app, b, W, "billing"), "another window says it");
    crate::common::press(&mut app, b, 2, "open.cancel", None);
    assert!(!says_opening(&mut app, b, 2, "billing"), "after Cancel");
    crate::common::settle(&mut app, b);
    assert_eq!(app.project().map(|p| p.root()), Some(one.as_path()));
    (app, rt)
}
}
