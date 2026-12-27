//! Requests of more than one window: a request names the window that asked, and its answer is that window's.
//! test-pattern: the `App` on a hub that is not there, two or more windows on it; a slow or hung open is a file call held
//! by `eitri::fs::disk`, released by a guard, so that a failing test ends too.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use drgnx::frame::App;
use drgnx::project::Recent;
use drgnx::run::{Parent, chooser_parent};
use drgnx::settings::Files;
use serde_json::json;

use crate::common::settle;

const A: u64 = 1;
const B: u64 = 2;

fn folder(b: &saman::Blocking, p: &Path) -> PathBuf {
    eitri::fs::create_dir_all(b, p).unwrap();
    eitri::fs::canonicalize(b, p).unwrap()
}

/// An app with the windows A and B, its files in D, its hub link on EX.
fn two_windows(b: &saman::Blocking, ex: &saman::Executor, d: &Path) -> App {
    let pool = ex.handle();
    let hub = erindi::Hub::open_at(d.join("none.sock"), erindi::Opts::default(), &pool);
    let mut app = App::open(b, &Files::in_dir(d), hub, pool).expect("the app");
    app.add_window(A, (1024, 768), 120);
    app.add_window(B, (1024, 768), 120);
    app
}

/// Lets the held calls of a gate go when it drops.
struct Release(Arc<eitri::fs::disk::Slow>);

impl Drop for Release {
    fn drop(&mut self) {
        self.0.release();
    }
}

/// Returns once a call waits on the held path; a call that never comes fails the test in seconds.
fn reached(gate: &Arc<eitri::fs::disk::Slow>) {
    let came = Arc::new(AtomicBool::new(false));
    let (at, seen) = (gate.clone(), came.clone());
    // the thread ends with its call, or with the gate's release
    drop(
        saman::spawn_thread("test:watch", move |_| {
            at.reached();
            seen.store(true, Ordering::SeqCst);
        })
        .expect("the watcher"),
    );
    let bound = stund::Instant::now() + std::time::Duration::from_secs(10);
    while !came.load(Ordering::SeqCst) {
        assert!(
            stund::Instant::now() < bound,
            "no call reached the held path"
        );
        std::thread::yield_now();
    }
}

/// Returns once the four threads of the looks are all busy.
fn all_threads_taken() {
    let bound = stund::Instant::now() + std::time::Duration::from_secs(10);
    while saman::blocking::calls()
        .iter()
        .filter(|c| c.class == "open")
        .count()
        < 4
    {
        assert!(
            stund::Instant::now() < bound,
            "the four looks did not start"
        );
        std::thread::yield_now();
    }
}

fn open(app: &mut App, window: u64, path: &Path) {
    app.open_command(window, "project.open", json!({ "path": path }))
        .unwrap();
}

fn root(app: &App) -> Option<PathBuf> {
    app.project().map(|p| p.root().to_path_buf())
}

/// Proves: the open that window B asks does not end the one that window A still waits for.
#[test]
fn the_open_of_one_window_does_not_cancel_the_open_of_another() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let (one, two) = (
            folder(b, &d.path().join("one")),
            folder(b, &d.path().join("two")),
        );
        let gate = Arc::new(eitri::fs::disk::slow(&one));
        let mut app = two_windows(b, &ex, d.path());
        let release = Release(gate.clone());
        open(&mut app, A, &one);
        reached(&gate);
        open(&mut app, B, &two);
        drop(release);
        settle(&mut app, b);
        settle(&mut app, b);
        let mut opened = Recent::at(Files::in_dir(d.path()).recent).list(b).unwrap();
        opened.sort();
        assert_eq!(opened, [one, two]);
    })
    .unwrap();
}

/// Proves: a dialog of window A does not refuse one of window B, and when A closes with its dialog open, B's answer still
/// arrives and A's changes nothing.
#[test]
fn each_window_has_its_own_dialog() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let (one, two) = (
            folder(b, &d.path().join("one")),
            folder(b, &d.path().join("two")),
        );
        let mut app = two_windows(b, &ex, d.path());
        app.press(A, "file.open-folder", None);
        let first = app.take_chooser().expect("A's dialog");
        app.press(B, "file.open-folder", None);
        let second = app.take_chooser().expect("B's dialog is not refused");
        assert_eq!((first.window, second.window), (A, B));
        assert_eq!(app.notices().len(), 0);
        app.window_closed(A);
        assert!(first.stop.is_cancelled() && !second.stop.is_cancelled());
        first.answer(skel::dialog::Answer::Chosen(one));
        second.answer(skel::dialog::Answer::Chosen(two.clone()));
        app.poll_hub(b).unwrap();
        settle(&mut app, b);
        assert_eq!(root(&app), Some(two));
        assert_eq!(app.notices().len(), 0);
    })
    .unwrap();
}

/// Proves: a dialog is asked over its window's handle, waits while the compositor has not answered, has no parent when
/// the compositor gives none, and asks nothing once its window closed while it waited.
#[test]
fn a_dialog_waits_for_its_windows_handle_and_ends_with_the_window() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let mut app = two_windows(b, &ex, d.path());
        let ask = |app: &mut App, window| {
            app.press(window, "file.open-folder", None);
            app.take_chooser().expect("a dialog")
        };
        let Parent::Waits(waiting) = chooser_parent(ask(&mut app, A), |_| Ok(None)) else {
            panic!("a dialog with no answer for its window yet does not wait");
        };
        app.window_closed(A);
        let gone = chooser_parent(waiting, |_| panic!("a closed window was exported"));
        assert!(matches!(gone, Parent::Gone));
        let none = |_| Err(skel::api::ShellError::Unsupported);
        let Parent::Is(parent, request) = chooser_parent(ask(&mut app, B), none) else {
            panic!("a window with no handle has a dialog with no parent");
        };
        assert_eq!(parent, "");
        let Parent::Is(parent, _) = chooser_parent(request, |_| Ok(Some("h1".to_owned()))) else {
            panic!("no dialog over the handle");
        };
        assert_eq!(parent, "wayland:h1");
    })
    .unwrap();
}

/// Proves: of two opens of one window the newest counts, and the older one says nothing, though it failed and its answer
/// was there before the newer one was asked.
#[test]
fn an_older_open_of_a_window_says_nothing() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let one = folder(b, &d.path().join("one"));
        let mut app = two_windows(b, &ex, d.path());
        open(&mut app, A, &d.path().join("not-there"));
        app.flush_io();
        open(&mut app, A, &one);
        settle(&mut app, b);
        assert_eq!(root(&app), Some(one));
        assert_eq!(app.notices().len(), 0, "the older open told its failure");
    })
    .unwrap();
}

/// Proves: the answer of an open whose window has closed changes nothing and tells nothing.
#[test]
fn an_answer_for_a_closed_window_is_dropped() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let one = folder(b, &d.path().join("one"));
        let mut app = two_windows(b, &ex, d.path());
        open(&mut app, B, &one);
        app.flush_io();
        app.window_closed(B);
        settle(&mut app, b);
        assert_eq!(root(&app), None);
        assert_eq!(app.notices().len(), 0);
    })
    .unwrap();
}

/// How many notices say that an open has not started.
fn waiting(app: &App) -> usize {
    app.notices()
        .window(0, 50)
        .entries
        .iter()
        .filter(|e| e.notice.title.ends_with("has not started"))
        .count()
}

/// Proves: a window that closed asks nothing any more: a recent row clicked in it in the same batch of events opens
/// nothing.
#[test]
fn a_closed_window_makes_no_request() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let one = folder(b, &d.path().join("one"));
        Recent::at(Files::in_dir(d.path()).recent)
            .remember(b, &one)
            .unwrap();
        let mut app = two_windows(b, &ex, d.path());
        let (row, _) = app.start_rows().remove(0);
        app.press(A, "welcome.open-recent", Some(row.erase()));
        app.window_closed(A);
        app.run_start().unwrap();
        settle(&mut app, b);
        assert_eq!(root(&app), None);
    })
    .unwrap();
}

/// Proves: two windows that ask for a second dialog each say it: one window's notice is not the other's.
#[test]
fn each_window_says_its_own_second_dialog() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let mut app = two_windows(b, &ex, d.path());
        for window in [A, B] {
            app.press(window, "file.open-folder", None);
            app.press(window, "file.open-folder", None);
        }
        assert_eq!(app.notices().len(), 2);
    })
    .unwrap();
}

/// Proves: a path whose open still hangs is not asked a second time, from any window; when every thread that opens is
/// taken, the next ask says that it waits.
#[test]
fn opens_that_hang_are_said_and_not_asked_twice() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let dir = folder(b, &d.path().join("dir"));
        let files: Vec<PathBuf> = (0..6).map(|i| dir.join(format!("f{i}"))).collect();
        for f in &files {
            eitri::fs::write(b, f, "x").unwrap();
        }
        // the open of a file looks for `.git` in its folder: every open of these files hangs there
        let gate = Arc::new(eitri::fs::disk::slow(&dir.join(".git")));
        let mut app = two_windows(b, &ex, d.path());
        let release = Release(gate.clone());
        // four windows, so that none takes the look of another one out
        for (window, f) in (10..).zip(&files[..4]) {
            app.add_window(window, (1024, 768), 120);
            open(&mut app, window, f);
        }
        reached(&gate);
        all_threads_taken();
        open(&mut app, B, &files[3]);
        assert_eq!(
            app.notices().len(),
            0,
            "a hung path was asked a second time"
        );
        open(&mut app, A, &files[4]);
        assert_eq!(waiting(&app), 1, "nothing says that the open waits");
        // another window's wait is a notice of its own
        open(&mut app, B, &files[5]);
        assert_eq!(waiting(&app), 2, "two windows share one notice");
        drop(release);
        settle(&mut app, b);
        assert_eq!(waiting(&app), 0, "the wait is said after it ended");
        assert_eq!(root(&app), Some(dir));
    })
    .unwrap();
}

/// Proves: a window that asks again does not stay a waiter of its older asks, so after "Cancel" it asks a new look; a
/// path has two looks at most, and the next ask joins the newer one.
#[test]
fn a_cancelled_look_is_not_joined_again_and_a_path_has_two_looks_at_most() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let p = folder(b, &d.path().join("p"));
        let gate = Arc::new(eitri::fs::disk::slow(&p));
        let mut app = two_windows(b, &ex, d.path());
        let release = Release(gate.clone());
        open(&mut app, A, &p);
        reached(&gate);
        open(&mut app, B, &p);
        open(&mut app, A, &p);
        assert_eq!(app.open_looks(&p), 1, "the same path is asked once");
        app.press(A, "open.cancel", None);
        open(&mut app, A, &p);
        assert_eq!(
            app.open_looks(&p),
            2,
            "A's new ask got B's look, which A cancelled"
        );
        app.press(A, "open.cancel", None);
        open(&mut app, A, &p);
        assert_eq!(app.open_looks(&p), 2, "a third look for one path");
        drop(release);
        settle(&mut app, b);
        assert_eq!(app.open_looks(&p), 0);
        assert_eq!(root(&app), Some(p));
    })
    .unwrap();
}

/// Proves: an ask of another path takes the window out of its older look: a new ask of that path looks again; and so
/// does an ask of another window after the window that waited closed.
#[test]
fn a_look_that_nobody_waits_for_is_not_joined() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let (p, q) = (
            folder(b, &d.path().join("p")),
            folder(b, &d.path().join("q")),
        );
        let gate = Arc::new(eitri::fs::disk::slow(&p));
        let mut app = two_windows(b, &ex, d.path());
        let release = Release(gate.clone());
        open(&mut app, A, &p);
        reached(&gate);
        open(&mut app, A, &q);
        open(&mut app, A, &p);
        assert_eq!(app.open_looks(&p), 2, "P, Q, P joined the first look");
        app.window_closed(A);
        open(&mut app, B, &p);
        assert_eq!(app.open_looks(&p), 2);
        drop(release);
        settle(&mut app, b);
        assert_eq!(root(&app), Some(p));
    })
    .unwrap();
}

/// Proves: a look that was cancelled before a thread took it gives its place back.
#[test]
fn a_cancelled_look_that_has_not_started_gives_its_place_back() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let dir = folder(b, &d.path().join("p"));
        let files: Vec<PathBuf> = (0..5).map(|i| dir.join(format!("f{i}"))).collect();
        for f in &files {
            eitri::fs::write(b, f, "x").unwrap();
        }
        // the open of a file looks for `.git` in its folder: every open of these files hangs there
        let gate = Arc::new(eitri::fs::disk::slow(&dir.join(".git")));
        let mut app = two_windows(b, &ex, d.path());
        let release = Release(gate.clone());
        // four windows, so that none takes the look of another one out
        for (window, f) in (10..).zip(&files[..4]) {
            app.add_window(window, (1024, 768), 120);
            open(&mut app, window, f);
        }
        reached(&gate);
        all_threads_taken();
        open(&mut app, B, &files[4]);
        assert_eq!(app.open_looks(&files[4]), 1);
        app.press(B, "open.cancel", None);
        assert_eq!(
            app.open_looks(&files[4]),
            0,
            "a look nobody waits for kept its place"
        );
        drop(release);
        settle(&mut app, b);
    })
    .unwrap();
}
