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

/// Turn the app until its project is ROOT: looks that hang are still on their threads, so nothing waits for every one.
fn opened(app: &mut App, b: &saman::Blocking, want: &Path) {
    let bound = stund::Instant::now() + std::time::Duration::from_secs(10);
    while root(app).as_deref() != Some(want) {
        assert!(stund::Instant::now() < bound, "the project never opened");
        app.poll_hub(b).unwrap();
        std::thread::yield_now();
    }
}

/// Proves: each ask starts a look of its own, also of a path that hangs, and a window waits for its newest one only; a
/// hung path never stops a good one.
#[test]
fn each_ask_starts_its_own_look() {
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
        open(&mut app, A, &p);
        open(&mut app, B, &p);
        assert_eq!(app.looks_now(), (3, 1, 0), "an ask joined another look");
        app.press(A, "open.cancel", None);
        assert_eq!(app.looks_now(), (3, 2, 0));
        app.press(B, "open.cancel", None);
        open(&mut app, B, &p);
        app.window_closed(B);
        assert_eq!(app.looks_now(), (4, 4, 0), "cancel and close abandon");
        open(&mut app, A, &q);
        opened(&mut app, b, &q);
        drop(release);
        settle(&mut app, b);
        assert_eq!(app.looks_now(), (0, 0, 0));
        assert_eq!(root(&app), Some(q), "an abandoned look changed the project");
    })
    .unwrap();
}

/// Proves: 32 abandoned looks may run; at that number a new ask waits with its notice until one ends, and a held ask
/// that its window cancels is forgotten.
#[test]
fn at_the_limit_of_abandoned_looks_an_ask_waits_and_says_it() {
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
        for _ in 0..32 {
            open(&mut app, A, &p);
            app.press(A, "open.cancel", None);
        }
        assert_eq!(app.looks_now(), (32, 32, 0));
        assert_eq!(waiting(&app), 0);
        open(&mut app, A, &q);
        assert_eq!(app.looks_now(), (32, 32, 1));
        assert_eq!(waiting(&app), 1, "nothing says that the open waits");
        app.press(A, "open.cancel", None);
        assert_eq!(app.looks_now(), (32, 32, 0), "a held ask was kept");
        assert_eq!(waiting(&app), 0);
        open(&mut app, A, &q);
        open(&mut app, B, &q);
        assert_eq!(waiting(&app), 2, "two windows share one notice");
        drop(release);
        opened(&mut app, b, &q);
        settle(&mut app, b);
        assert_eq!(app.looks_now(), (0, 0, 0));
        assert_eq!(waiting(&app), 0, "the wait is said after it ended");
    })
    .unwrap();
}

/// Proves: the notice of a wait is there exactly while the window has a look that waits for a place: an open that ends
/// does not take away a file read's notice, and a read that goes away takes its own.
#[test]
fn the_notice_of_a_wait_is_there_while_the_window_waits() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let (p, q, r) = (
            folder(b, &d.path().join("p")),
            folder(b, &d.path().join("q")),
            folder(b, &d.path().join("r")),
        );
        let (one, two) = (q.join("one.txt"), q.join("two.txt"));
        eitri::fs::write(b, &one, "1\n").unwrap();
        eitri::fs::write(b, &two, "2\n").unwrap();
        let (held, soon) = (
            Arc::new(eitri::fs::disk::slow(&p)),
            Arc::new(eitri::fs::disk::slow(&r)),
        );
        let mut app = two_windows(b, &ex, d.path());
        let release = Release(held.clone());
        let release_soon = Release(soon.clone());
        for path in std::iter::once(&r).chain(std::iter::repeat_n(&p, 31)) {
            open(&mut app, A, path);
            app.press(A, "open.cancel", None);
        }
        reached(&soon);
        assert_eq!(app.looks_now(), (32, 32, 0));

        // a held read that goes away with its tab takes its notice
        app.pin_file_tab(A, &one).unwrap();
        assert_eq!((app.looks_now().2, waiting(&app)), (1, 1));
        app.close_file_tab(A, &one).unwrap();
        assert_eq!((app.looks_now().2, waiting(&app)), (0, 0));
        // an open that is cancelled leaves the notice of the window's held read
        app.pin_file_tab(A, &one).unwrap();
        open(&mut app, A, &q);
        app.press(A, "open.cancel", None);
        assert_eq!((app.looks_now().2, waiting(&app)), (1, 1));
        // two held tabs, and both start when the number of abandoned looks goes below the limit
        app.pin_file_tab(B, &two).unwrap();
        assert_eq!((app.looks_now().2, waiting(&app)), (2, 2));
        drop(release_soon);
        let bound = stund::Instant::now() + std::time::Duration::from_secs(10);
        while app.looks_now().2 != 0 {
            assert!(stund::Instant::now() < bound, "no held read started");
            app.poll_hub(b).unwrap();
            std::thread::yield_now();
        }
        assert_eq!(
            waiting(&app),
            0,
            "a read that started still says that it waits"
        );
        drop(release);
        settle(&mut app, b);
    })
    .unwrap();
}

/// Proves: a window that closes abandons the reads of its files, and a new ask of a file reads it again.
#[test]
fn a_closed_window_abandons_its_reads() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let dir = folder(b, &d.path().join("dir"));
        let hung = dir.join("hung.txt");
        eitri::fs::write(b, &hung, "x\n").unwrap();
        let gate = Arc::new(eitri::fs::disk::slow(&hung));
        let mut app = two_windows(b, &ex, d.path());
        let release = Release(gate.clone());
        app.pin_file_tab(B, &hung).unwrap();
        reached(&gate);
        assert_eq!(app.looks_now(), (1, 0, 0));
        app.window_closed(B);
        assert_eq!(app.looks_now(), (1, 1, 0));
        app.pin_file_tab(A, &hung).unwrap();
        assert_eq!(app.looks_now(), (2, 1, 0), "the new tab has no read");
        drop(release);
        settle(&mut app, b);
    })
    .unwrap();
}

/// Proves: the editor ends while the look of an open still hangs.
#[test]
fn the_app_ends_while_an_open_hangs() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let p = folder(b, &d.path().join("p"));
        let gate = Arc::new(eitri::fs::disk::slow(&p));
        // made before the app: dropped after it, so the app ends while the look hangs
        let _release = Release(gate.clone());
        let mut app = two_windows(b, &ex, d.path());
        open(&mut app, A, &p);
        reached(&gate);
        app.window_closed(A);
        app.window_closed(B);
        drop(app);
    })
    .unwrap();
}

/// Proves: a look that ends with no answer does not leave its window waiting or the count up, and the window is told.
#[test]
fn a_look_that_ends_with_no_answer_is_told() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = saman::Executor::new(1).unwrap();
        let p = folder(b, &d.path().join("p"));
        let mut app = two_windows(b, &ex, d.path());
        app.lose_next_open();
        open(&mut app, A, &p);
        settle(&mut app, b);
        assert_eq!(app.looks_now(), (0, 0, 0));
        assert_eq!(app.notices().len(), 1);
    })
    .unwrap();
}
