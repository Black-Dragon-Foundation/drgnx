//! The UI thread's file IO goes to the engine's work pool: a call that needs the disk returns while the pool's one worker
//! is held, and its effect lands once the worker is free.
//! test-pattern: the pool's one worker is held by a job that waits for the test (a latch with a bound of seconds that
//! fails the test); the app is made the way a run makes it, with a temp folder for its files and a hub link nobody
//! answers.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use drgnx::frame::{App, Changed};
use drgnx::settings::Files;
use tidindi::Level;

/// An app that reads and writes its files in D, and the pool its jobs run on. The hub link runs on EX, a pool the test
/// itself is not inside of: `flush_io` waits on the engine's pool, which a thread of a runtime may not do.
fn app_in(b: &saman::Blocking, d: &Path, ex: &saman::Executor) -> (App, Arc<saman::Executor>) {
    let pool = ex.handle();
    let hub = erindi::Hub::open_at(d.join("none.sock"), erindi::Opts::default(), &pool);
    let mut app = App::open(b, &Files::in_dir(d), hub, pool).expect("the app");
    let work = app.models().engine.pool();
    (app, work)
}

/// How long a wait of a test may last: a hold that never ends fails the test in seconds.
const BOUND: Duration = Duration::from_secs(10);

/// A latch: `wait` returns once `open` was called, and fails the test when that takes longer than [`BOUND`].
#[derive(Default)]
struct Latch {
    open: Mutex<bool>,
    changed: Condvar,
}

impl Latch {
    fn open(&self) {
        *saman::lock(&self.open) = true;
        self.changed.notify_all();
    }

    fn wait(&self) {
        let g = saman::lock(&self.open);
        let (_g, r) = self
            .changed
            .wait_timeout_while(g, BOUND, |open| !*open)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(!r.timed_out(), "a latch stayed shut for {BOUND:?}");
    }
}

/// The work pool's one worker is held until the returned latch is opened.
fn hold(work: &saman::Executor) -> Arc<Latch> {
    let (started, release) = (Arc::new(Latch::default()), Arc::new(Latch::default()));
    let (job_started, job_release) = (started.clone(), release.clone());
    work.spawn("test:hold", async move {
        job_started.open();
        // the worker's thread stays here until the test lets it go
        job_release.wait();
    })
    .detach("the test's hold ends when it is released");
    started.wait();
    release
}

fn folder(b: &saman::Blocking, p: &Path) -> PathBuf {
    eitri::fs::create_dir_all(b, p).unwrap();
    eitri::fs::canonicalize(b, p).unwrap()
}

/// The pool of the hub link: one worker, outside the test's thread.
fn link_pool() -> saman::Executor {
    saman::Executor::new(1).expect("the link's pool")
}

#[test]
fn opening_a_project_does_not_wait_for_the_disk() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = link_pool();
        let (mut app, work) = app_in(b, d.path(), &ex);
        app.add_window(1, (1024, 768), 120);
        let repo = folder(b, &d.path().join("repo"));
        let release = hold(&work);
        // the worker is held: the open returns, and the recent list has not been written yet
        assert_eq!(app.open_path(b, &repo).unwrap(), Changed::Redraw);
        assert_eq!(app.title(), "repo");
        assert!(
            app.recent(b).unwrap().is_empty(),
            "the list was written on the caller's thread"
        );
        release.open();
        app.flush_io();
        assert_eq!(app.recent(b).unwrap(), vec![repo]);
    })
    .unwrap();
}

#[test]
fn the_first_render_does_not_wait_for_its_cost_model() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = link_pool();
        let (mut app, work) = app_in(b, d.path(), &ex);
        let release = hold(&work);
        // the cost model is read or calibrated on its own thread, using the pool: with the pool held, the call still returns
        let thread = app
            .start_render_model(d.path().join("state"), work.clone())
            .expect("the model's thread");
        assert!(
            app.take_cost_model().is_none(),
            "a model before the pool was free"
        );
        release.open();
        saman::join(b, thread).expect("the model's thread ended");
        app.poll_hub(b).unwrap();
        assert!(
            app.take_cost_model().is_some(),
            "the model never arrived as a message"
        );
    })
    .unwrap();
}

#[test]
fn a_run_start_does_not_wait_for_its_file_read() {
    saman::entry(|b| {
    let d = tempfile::tempdir().unwrap();
    let ex = link_pool();
    let (app, work) = app_in(b, d.path(), &ex);
    let data = folder(b, &d.path().join("data"));
    eitri::fs::write(b,
        data.join("last-update.toml"),
        "schema = 1\nversion = \"abc\"\nresult = \"rolled-back\"\nstep = \"rollback\"\nwhy = \"it failed\"\n",
    )
    .unwrap();
    let release = hold(&work);
    let before = app.notices().len();
    app.say_last_update(data);
    assert_eq!(
        app.notices().len(),
        before,
        "the file was read on the caller's thread"
    );
    release.open();
    app.flush_io();
    let said = app.notices().window(0, 10).entries;
    assert!(
        said.iter()
            .any(|e| e.notice.level == Level::Warning && e.notice.text.contains("abc")),
        "the rolled-back update was not said: {said:?}"
    );
}).unwrap();
}
