//! The start page on the app (`drgnx::start`): the recent projects from the file, the dismissal as a setting, and opening a
//! recent project with no hub. test-pattern: the `App` is made on a hub that is not there (a socket nobody listens at), with
//! the recent list and the user's settings file in a temporary folder; a click is `App::press`, and the run loop's step after
//! it is `App::run_start`.

use drgnx::frame::{App, Changed};
use drgnx::project::Recent;
use drgnx::settings::Files;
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
    app
}

tests! {
fn with_no_hub_the_start_page_still_opens_a_folder(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (one, two) = (folder(b, dir.path(), "one"), folder(b, dir.path(), "two"));
    let mut app = app_with(b, &rt, dir.path(), &[&one, &two]);
    // the page shows the recent projects the file holds, the newest first, and no project is open
    assert!(app.project().is_none());
    let s = app.start_state();
    assert!(s.shown && !s.dismissed, "{s:?}");
    let rows: Vec<String> = app.start_rows().into_iter().map(|(_, r)| r.name).collect();
    assert_eq!(rows, ["two", "one"]);
    // a click on the second row opens that folder: it waits for nothing of the hub
    let (obj, _) = app.start_rows().remove(1);
    assert_eq!(app.press(W, "welcome.open-recent", Some(obj.erase())), Changed::Nothing);
    assert_eq!(app.run_start(b).unwrap(), Changed::Redraw);
    assert_eq!(app.project().unwrap().root(), one);
    // and it is the newest now, first on the page
    let rows: Vec<String> = app.start_rows().into_iter().map(|(_, r)| r.name).collect();
    assert_eq!(rows, ["one", "two"]);
    (app, rt)
}

fn dismissed_stays_dismissed(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let one = folder(b, dir.path(), "one");
    // the setting is in the user's file: the page does not show on the next start
    eitri::fs::write(b, dir.path().join("settings.toml"), "welcome.dismissed = true\n").unwrap();
    let mut app = app_with(b, &rt, dir.path(), &[&one]);
    let s = app.start_state();
    assert!(s.dismissed && !s.shown, "a dismissal the file holds: {s:?}");
    drop(app);
    // no file says it: the page shows, a click on its button sets the setting, and the page follows it at once
    let other = tempfile::tempdir().unwrap();
    let mut app = app_with(b, &rt, other.path(), &[&one]);
    assert!(app.start_state().shown);
    let start = app.start_object().erase();
    assert_eq!(app.press(W, "welcome.dismiss", Some(start)), Changed::Nothing);
    assert!(app.start_state().shown, "nothing is set until the run loop's step");
    assert_eq!(app.run_start(b).unwrap(), Changed::Redraw);
    let s = app.start_state();
    assert!(s.dismissed && !s.shown, "{s:?}");
    (app, rt)
}
}
