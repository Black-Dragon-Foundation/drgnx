//! The UI thread's file IO goes to the engine's work pool: a call that needs the disk returns while the pool's one worker
//! is held, and its effect lands once the worker is free.
//! test-pattern: the pool's one worker is held by a job that waits for the test (no wall-clock bound); the app is made
//! the way a run makes it, with a temp folder for its files and a hub link nobody answers.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier};

use drgnx::frame::{App, Changed};
use drgnx::settings::Files;
use tidindi::Level;

/// An app that reads and writes its files in D, and the pool its jobs run on.
fn app_in(d: &Path) -> (App, Arc<saman::Executor>) {
    let pool = saman::Handle::current().expect("the test's runtime");
    let hub = erindi::Hub::open_at(d.join("none.sock"), erindi::Opts::default(), &pool);
    let mut app = App::open(&Files::in_dir(d), hub, pool).expect("the app");
    let work = app.models().engine.pool();
    (app, work)
}

/// The work pool's one worker is held until the returned sender is used.
fn hold(work: &saman::Executor) -> Arc<Barrier> {
    let (started, release) = (Arc::new(Barrier::new(2)), Arc::new(Barrier::new(2)));
    let (job_started, job_release) = (started.clone(), release.clone());
    work.spawn("test:hold", async move {
        job_started.wait();
        // the worker's thread stays here until the test lets it go
        job_release.wait();
    })
    .detach("the test's hold ends when it is released");
    started.wait();
    release
}

fn folder(p: &Path) -> PathBuf {
    std::fs::create_dir_all(p).unwrap();
    std::fs::canonicalize(p).unwrap()
}

/// Each test is an async body run to its end on a current-thread runtime; the app is handed back and dropped after it.
macro_rules! tests {
    ($(async fn $name:ident() $body:block)*) => {
        $(
            #[test]
            fn $name() {
                let _app = saman::block_on_current(async $body);
            }
        )*
    };
}

tests! {
async fn opening_a_project_does_not_wait_for_the_disk() {
    let d = tempfile::tempdir().unwrap();
    let (mut app, work) = app_in(d.path());
    app.add_window(1, (1024, 768), 120);
    let repo = folder(&d.path().join("repo"));
    let release = hold(&work);
    // the worker is held: the open returns, and the recent list has not been written yet
    assert_eq!(app.open_path(&repo).unwrap(), Changed::Redraw);
    assert_eq!(app.title(), "repo");
    assert!(app.recent().unwrap().is_empty(), "the list was written on the caller's thread");
    release.wait();
    app.flush_io();
    assert_eq!(app.recent().unwrap(), vec![repo]);
    app
}

async fn the_first_render_does_not_wait_for_its_cost_model() {
    let d = tempfile::tempdir().unwrap();
    let (mut app, work) = app_in(d.path());
    let release = hold(&work);
    // the cost model is read or calibrated on its own thread, using the pool: with the pool held, the call still returns
    let thread = app
        .start_render_model(d.path().join("state"), work.clone())
        .expect("the model's thread");
    assert!(app.take_cost_model().is_none(), "a model before the pool was free");
    release.wait();
    thread.join().expect("the model's thread ended");
    app.poll_hub().unwrap();
    assert!(app.take_cost_model().is_some(), "the model never arrived as a message");
    app
}

async fn a_run_start_does_not_wait_for_its_file_read() {
    let d = tempfile::tempdir().unwrap();
    let (app, work) = app_in(d.path());
    let data = folder(&d.path().join("data"));
    eitri::fs::write(
        data.join("last-update.toml"),
        "schema = 1\nversion = \"abc\"\nresult = \"rolled-back\"\nstep = \"rollback\"\nwhy = \"it failed\"\n",
    )
    .unwrap();
    let release = hold(&work);
    let before = app.notices().len();
    app.say_last_update(data);
    assert_eq!(app.notices().len(), before, "the file was read on the caller's thread");
    release.wait();
    app.flush_io();
    let said = app.notices().window(0, 10).entries;
    assert!(
        said.iter().any(|e| e.notice.level == Level::Warning && e.notice.text.contains("abc")),
        "the rolled-back update was not said: {said:?}"
    );
    app
}
}
