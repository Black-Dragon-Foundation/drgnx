//! The UI thread's file IO goes to the engine's work pool: a call that needs the disk returns while the pool's one worker
//! is held, and its effect lands once the worker is free.
//! test-pattern: the pool's one worker is held by a job that waits for the test (a latch with a bound of seconds that
//! fails the test); the app is made the way a run makes it, with a temp folder for its files and a hub link nobody
//! answers.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use drgnx::frame::App;
use drgnx::link::Msg;
use drgnx::project::Recent;
use drgnx::settings::Files;
use serde_json::json;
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
        assert!(app.open_path(b, &repo).unwrap().redraws());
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

/// The open and the forget that were asked are done, and their answers are taken as the run loop takes them.
fn settle(b: &saman::Blocking, app: &mut App) {
    app.flush_io();
    app.poll_hub(b).expect("the answers");
    // an answer may start a job of its own (the recent list's write)
    app.flush_io();
}

/// Runs STEP with the file calls on PATH held, and says whether this thread, which draws, made such a call (the first one
/// or the last one). A watcher lets a held call go, so a STEP that reads here ends too, and fails the assertion.
fn reads_here(b: &saman::Blocking, path: &Path, step: impl FnOnce()) -> bool {
    let gate = Arc::new(eitri::fs::disk::slow(path));
    let here = std::thread::current().id();
    let at = gate.clone();
    let watcher = saman::spawn_thread("test:watch", move |_| {
        at.reached();
        let first = at.waits_on(here);
        at.release();
        first
    })
    .expect("the watcher");
    step();
    // ends the watcher's wait when STEP made no call on PATH at all
    gate.release();
    let first = saman::join(b, watcher).expect("the watcher ended");
    first || gate.waits_on(here)
}

/// Proves: an open (by the command, by the start page and by the file chooser) and a forget read no file on the thread
/// that draws. Each door runs with its file held: the folder that opens, then the recent list.
#[test]
fn an_open_and_a_forget_read_no_file_on_the_frame_thread() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = link_pool();
        let [one, two, three] = ["one", "two", "three"].map(|n| folder(b, &d.path().join(n)));
        let file = Files::in_dir(d.path()).recent;
        let list = Recent::at(file.clone());
        list.remember(b, &one).unwrap();
        list.remember(b, &two).unwrap();
        let (mut app, _work) = app_in(b, d.path(), &ex);
        app.add_window(1, (1024, 768), 120);

        let here = reads_here(b, &three, || {
            app.open_command(b, "project.open", json!({ "path": three }))
                .unwrap();
            settle(b, &mut app);
        });
        assert!(!here, "project.open read the folder on the frame thread");
        assert_eq!(app.project().expect("a project").root(), three);

        let row = app
            .start_rows()
            .into_iter()
            .find(|(_, r)| r.name == "one")
            .expect("the row")
            .0;
        let here = reads_here(b, &one, || {
            app.press(1, "welcome.open-recent", Some(row.erase()));
            app.run_start(b).unwrap();
            settle(b, &mut app);
        });
        assert!(!here, "a recent row read the folder on the frame thread");
        assert_eq!(app.project().expect("a project").root(), one);

        app.press(1, "file.open-folder", None);
        let request = app.take_chooser().expect("the chooser was asked for");
        request.answer(skel::dialog::Answer::Chosen(two.clone()));
        let here = reads_here(b, &two, || {
            app.poll_hub(b).unwrap();
            settle(b, &mut app);
        });
        assert!(!here, "a chosen folder was read on the frame thread");
        assert_eq!(app.project().expect("a project").root(), two);

        let here = reads_here(b, &file, || {
            app.open_command(b, "project.forget-recent", json!({ "path": three }))
                .unwrap();
            settle(b, &mut app);
        });
        assert!(!here, "a forget read the recent list on the frame thread");
        assert_eq!(app.recent(b).unwrap(), vec![two, one]);
    })
    .unwrap();
}

/// Takes what the app was told, as the run loop does on each wake, until DONE holds; fails the test with WHAT after
/// [`BOUND`].
fn until(
    b: &saman::Blocking,
    ex: &saman::Executor,
    app: &mut App,
    what: &str,
    done: impl Fn(&App, &[Msg]) -> bool,
) {
    ex.drive(async {
        stund::timeout(BOUND, async {
            loop {
                let (_, told) = app.poll_hub_told(b).unwrap();
                if done(app, &told) {
                    return;
                }
                crate::explorer::woken(app).await;
            }
        })
        .await
        .expect(what);
    });
}

/// Lets the held calls of a gate go when it drops.
struct Release(Arc<eitri::fs::disk::Slow>);

impl Drop for Release {
    fn drop(&mut self) {
        self.0.release();
    }
}

/// Proves: while the look at a recent folder never returns (a hung mount), "New file" makes its file and the recent list
/// is still written. The look is held in the file call itself; the test fails after [`BOUND`] if the jobs wait for it.
#[test]
fn a_recent_folder_whose_look_never_returns_holds_no_other_file_job() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let ex = link_pool();
        let stuck = folder(b, &d.path().join("stuck"));
        let other = folder(b, &d.path().join("other"));
        Recent::at(Files::in_dir(d.path()).recent)
            .remember(b, &stuck)
            .unwrap();
        // from here on no file call on `stuck` returns until the gate is released
        let gate = Arc::new(eitri::fs::disk::slow(&stuck));
        let looking = Arc::new(Latch::default());
        let (at, reached) = (gate.clone(), looking.clone());
        saman::spawn_thread("test:watch", move |_| {
            at.reached();
            reached.open();
        })
        .expect("the watcher");
        let (mut app, _work) = app_in(b, d.path(), &ex);
        // declared after the app: dropped before it, on a failure too, so the app's pool can end
        let _release = Release(gate);
        app.add_window(1, (1024, 768), 120);
        // the look at the recent folders is in the held call
        looking.wait();

        app.press(1, "file.new", None);
        let request = app.take_chooser().expect("the chooser was asked for");
        let new = d.path().join("new.txt");
        request.answer(skel::dialog::Answer::Chosen(new.clone()));
        until(
            b,
            &ex,
            &mut app,
            "\"New file\" waited for the look",
            |_, told| told.iter().any(|m| matches!(m, Msg::Created { .. })),
        );
        assert!(eitri::fs::present(b, &new));

        app.open_command(b, "project.open", json!({ "path": other }))
            .unwrap();
        until(b, &ex, &mut app, "the project never opened", |app, _| {
            app.project().is_some()
        });
        app.flush_io();
        assert_eq!(app.recent(b).unwrap(), vec![other, stuck]);

        // a turn ends while the look is still held
        crate::common::turn(&mut app, b, 1);
    })
    .unwrap();
}
