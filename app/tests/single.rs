//! One editor for each profile (`drgnx::single`): a second start gives its path to the one that runs.
//! test-pattern: real locks and sockets in a temp folder; the starts are threads of this process (a lock belongs to the open
//! file, so two starts in one process are two starts), and each wait is on an event, with a bound.

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::Duration;

use skel::event::{ConfigureEv, NHSHELL_STATE_ACTIVATED, Record, ShellEvent};

use drgnx::args::Args;
use drgnx::frame::{App, WindowAct};
use drgnx::single::{First, Start, start, start_within};
use runstav::editor::{CALL, CLOSED, Call, REFUSED, TAKEN};
use runstav::paths;

use crate::common;
use crate::explorer::app_at;
use crate::pane::until_app;

/// The bound of a wait for another thread: a passing run never reaches it.
const HANG: Duration = Duration::from_secs(20);

fn env_in(b: &saman::Blocking, dir: &Path) -> paths::Env {
    paths::rooted(b, dir, &paths::Env::new(&[], 1000)).expect("the folders of the test")
}

fn opens(path: &Path) -> Args {
    Args {
        path: Some(path.to_path_buf()),
        ..Args::default()
    }
}

fn first(b: &saman::Blocking, env: &paths::Env) -> First {
    match start(b, env, &Args::default()).expect("a start") {
        Start::First(first) => first,
        Start::Second(_) => panic!("no editor runs, and this start is a second one"),
    }
}

/// The project `proj` in DIR with the files NAMES, and their paths.
fn project(b: &saman::Blocking, dir: &Path, names: &[&str]) -> (PathBuf, Vec<PathBuf>) {
    let root = dir.join("proj");
    eitri::fs::create_dir_all(b, &root).unwrap();
    let root = eitri::fs::canonicalize(b, &root).unwrap();
    let files = names.iter().map(|n| root.join(n)).collect::<Vec<_>>();
    for f in &files {
        eitri::fs::write(b, f, "one\ntwo\n").unwrap();
    }
    (root, files)
}

fn app(b: &saman::Blocking, rt: &saman::Executor, dir: &Path) -> App {
    let mut app = app_at(b, rt, dir, dir.join("none.sock"));
    common::configure(&mut app, 1, (1440, 900));
    common::draw(&mut app, b, 1);
    app
}

fn has(app: &App, path: &Path) -> bool {
    app.pane_state(path).is_some()
}

/// A call as a start of this version, or of another one, writes it.
fn call(b: &saman::Blocking, env: &paths::Env, line: &str) -> BufReader<UnixStream> {
    let mut s = eitri::socket::connect_unix(b, paths::editor_socket(b, env)).expect("the editor");
    writeln!(s, "{line}").unwrap();
    s.set_read_timeout(Some(HANG)).unwrap();
    BufReader::new(s)
}

fn line(s: &mut BufReader<UnixStream>) -> String {
    let mut text = String::new();
    s.read_line(&mut text).expect("an answer");
    text.trim_end().to_owned()
}

/// The caller got nothing more since its last line.
fn silent(s: &mut BufReader<UnixStream>) -> bool {
    s.get_ref().set_nonblocking(true).unwrap();
    let got = s.read(&mut [0u8; 1]);
    s.get_ref().set_nonblocking(false).unwrap();
    matches!(got, Err(e) if e.kind() == ErrorKind::WouldBlock)
}

// Proves: of two starts at the same moment one is the editor, and the paths of both open in it.
#[test]
fn two_starts_at_once_are_one_editor_and_both_paths_open() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let env = env_in(b, d.path());
        let (_, files) = project(b, d.path(), &["one.txt", "two.txt"]);
        let (tx, rx) = mpsc::channel();
        for f in &files {
            let (tx, env, f) = (tx.clone(), env.clone(), f.clone());
            drop(
                saman::spawn_thread("test:start", move |b| {
                    let is = start_within(b, &env, &opens(&f), HANG);
                    saman::delivered(tx.send((f, is)), "a start");
                })
                .unwrap(),
            );
        }
        let (own, is) = saman::recv_timeout(b, &rx, HANG).expect("one start is the editor");
        let Start::First(mut one) = is.expect("the first start") else {
            panic!("the first answer is of a second start");
        };
        let rt = saman::Executor::new(1).unwrap();
        let mut app = app(b, &rt, d.path());
        app.open_now(b, &own).unwrap();
        app.open_named_file(1).unwrap();
        app.take_calls_of(&mut one).unwrap();
        until_app(b, &rt, &mut app, |app| {
            common::turn_only(app, b);
            files.iter().all(|f| has(app, f))
        });
        let (_, is) = saman::recv_timeout(b, &rx, HANG).expect("the other start ends");
        let Start::Second(second) = is.expect("the second start") else {
            panic!("two editors run");
        };
        assert_eq!(second.finish().unwrap(), ExitCode::SUCCESS);
        assert!(
            common::acts().contains(&(1, WindowAct::Activate(None))),
            "the window did not come to the front"
        );
        drop(app);
    })
    .unwrap();
}

// Proves: two calls that each need the project open one after the other, and neither path is lost.
#[test]
fn two_calls_on_the_start_page_both_open() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let env = env_in(b, d.path());
        let (root, files) = project(b, d.path(), &["one.txt", "two.txt"]);
        let mut one = first(b, &env);
        let rt = saman::Executor::new(1).unwrap();
        let mut app = app(b, &rt, d.path());
        app.take_calls_of(&mut one).unwrap();
        let text = |p: &Path| {
            let call = Call {
                call: CALL,
                path: Some(runstav::path_text::encode(p)),
                ..Call::default()
            };
            serde_json::to_string(&call).unwrap()
        };
        let mut lines: Vec<_> = files.iter().map(|f| call(b, &env, &text(f))).collect();
        until_app(b, &rt, &mut app, |app| {
            common::turn_only(app, b);
            files.iter().all(|f| has(app, f))
        });
        assert!(lines.iter_mut().all(|l| line(l) == TAKEN));
        assert_eq!(app.project().map(|p| p.root()), Some(&*root));
        drop(app);
    })
    .unwrap();
}

// Proves: a start that waits hears nothing while the tab of its file is open, and hears of its end.
#[test]
fn a_start_that_waits_ends_when_its_tab_closes() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let env = env_in(b, d.path());
        let (root, files) = project(b, d.path(), &["one.txt", "two.txt"]);
        let mut one = first(b, &env);
        let rt = saman::Executor::new(1).unwrap();
        let mut app = app(b, &rt, d.path());
        app.open_now(b, &root).unwrap();
        app.take_calls_of(&mut one).unwrap();
        let text = serde_json::to_string(&Call {
            call: CALL,
            path: Some(runstav::path_text::encode(&files[0])),
            wait: true,
            ..Call::default()
        })
        .unwrap();
        let mut caller = call(b, &env, &text);
        until_app(b, &rt, &mut app, |app| {
            common::turn_only(app, b);
            has(app, &files[0])
        });
        assert_eq!(line(&mut caller), TAKEN);
        // another tab comes and goes: that is not the end of this one
        app.pin_file_tab(1, &files[1]).unwrap();
        common::turn(&mut app, b, 1);
        app.close_file_tab(1, &files[1]).unwrap();
        common::turn(&mut app, b, 1);
        assert!(silent(&mut caller), "it ended while its tab is open");
        app.close_file_tab(1, &files[0]).unwrap();
        common::turn(&mut app, b, 1);
        assert_eq!(line(&mut caller), CLOSED);
        drop(app);
    })
    .unwrap();
}

// Proves: a start whose editor hangs says so after its limit, and starts no second editor.
#[test]
fn an_editor_that_does_not_answer_is_an_error() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let env = env_in(b, d.path());
        // it has the lock and the socket, and nothing takes the calls
        let one = first(b, &env);
        let said = start_within(b, &env, &Args::default(), Duration::from_millis(50));
        let Err(e) = said else {
            panic!("a start went on beside an editor that hangs");
        };
        assert!(
            e.to_string().contains("drgnx runs, but it does not answer"),
            "{e}"
        );
        drop(one);
    })
    .unwrap();
}

// Proves: a start that finds an editor which ends with no answer is the next editor.
#[test]
fn a_start_after_an_editor_that_ended_is_the_editor() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let env = env_in(b, d.path());
        let one = first(b, &env);
        let (tx, rx) = mpsc::channel();
        let at = env.clone();
        drop(
            saman::spawn_thread("test:start", move |b| {
                let is = start_within(b, &at, &Args::default(), HANG);
                saman::delivered(tx.send(is), "a start");
            })
            .unwrap(),
        );
        drop(one);
        let is = saman::recv_timeout(b, &rx, HANG).expect("the next start");
        assert!(matches!(is.expect("a start"), Start::First(_)));
    })
    .unwrap();
}

// Proves: a path that is not there is an error of the start that named it, and the editor hears nothing of it.
#[test]
fn a_path_that_is_not_there_is_the_second_starts_error() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let env = env_in(b, d.path());
        let one = first(b, &env);
        let Err(e) = start(b, &env, &opens(&d.path().join("gone.txt"))) else {
            panic!("a path that is not there was taken");
        };
        assert!(e.to_string().contains("There is no file or folder"), "{e}");
        drop(one);
    })
    .unwrap();
}

/// A folder NAME in DIR that holds the file FILE.
fn folder_with(b: &saman::Blocking, dir: &Path, name: &str, file: &str) -> PathBuf {
    let root = dir.join(name);
    eitri::fs::create_dir_all(b, &root).unwrap();
    let root = eitri::fs::canonicalize(b, &root).unwrap();
    eitri::fs::write(b, root.join(file), "one\n").unwrap();
    root
}

/// The call of a start that was given the folder PATH.
fn folder_call(path: &Path) -> String {
    let call = Call {
        call: CALL,
        folder: true,
        path: Some(runstav::path_text::encode(path)),
        ..Call::default()
    };
    serde_json::to_string(&call).unwrap()
}

/// The compositor says that window ID is in STATES.
fn states(app: &mut App, id: u64, states: u32) {
    let ev = ConfigureEv {
        w: 1440,
        h: 900,
        states,
        serial: 2,
    };
    app.step(Record::new(ShellEvent::Configure(ev), id, 0))
        .expect("the configure");
}

fn root_of(app: &App, os: u64) -> Option<PathBuf> {
    app.project_at(os).map(|p| p.root().to_path_buf())
}

/// An editor that hears starts, with one window on the project `aaa_project`, and the folder `bbb_project` beside it.
struct Asks {
    env: paths::Env,
    one: PathBuf,
    two: PathBuf,
    app: App,
    rt: saman::Executor,
    _first: First,
    _dir: tempfile::TempDir,
}

fn asks(b: &saman::Blocking) -> Asks {
    let d = tempfile::tempdir().unwrap();
    let env = env_in(b, d.path());
    let one = folder_with(b, d.path(), "aaa_project", "AAA_ONLY.txt");
    let two = folder_with(b, d.path(), "bbb_project", "BBB_ONLY.txt");
    let mut first = first(b, &env);
    let rt = saman::Executor::new(1).unwrap();
    let mut app = app(b, &rt, d.path());
    app.open_now(b, &one).unwrap();
    app.pin_file_tab(1, &one.join("AAA_ONLY.txt")).unwrap();
    common::turn(&mut app, b, 1);
    app.take_calls_of(&mut first).unwrap();
    Asks {
        env,
        one,
        two,
        app,
        rt,
        _first: first,
        _dir: d,
    }
}

impl Asks {
    /// A start gives the folder, and stays for its end; window OS asks about it.
    fn call(&mut self, b: &saman::Blocking, os: u64) -> BufReader<UnixStream> {
        let call_ = Call {
            call: CALL,
            folder: true,
            path: Some(runstav::path_text::encode(&self.two)),
            wait: true,
            ..Call::default()
        };
        let mut caller = call(b, &self.env, &serde_json::to_string(&call_).unwrap());
        until_app(b, &self.rt, &mut self.app, |app| {
            common::turn_only(app, b);
            app.folder_text(os).contains("Open bbb_project?")
        });
        assert_eq!(line(&mut caller), TAKEN);
        caller
    }

    /// The button ID of the question in window OS.
    fn answer(&mut self, b: &saman::Blocking, os: u64, id: &str) {
        self.app.run_id(b, os, id, serde_json::Value::Null);
        common::turn_only(&mut self.app, b);
    }

    fn until_root(&mut self, b: &saman::Blocking, os: u64) {
        let two = self.two.clone();
        until_app(b, &self.rt, &mut self.app, |app| {
            common::turn_only(app, b);
            root_of(app, os).as_deref() == Some(&*two)
        });
    }
}

// Proves: a folder that a second start gives is asked about, and "Cancel" changes nothing and ends the wait.
#[test]
fn a_folder_of_another_project_is_asked_about_and_cancel_changes_nothing() {
    saman::entry(|b| {
        let mut t = asks(b);
        let mut caller = t.call(b, 1);
        let text = t.app.folder_text(1);
        assert!(text.contains("This window shows aaa_project."), "{text}");
        assert_eq!(root_of(&t.app, 1), Some(t.one.clone()));
        t.answer(b, 1, "window.folder-cancel");
        assert_eq!(line(&mut caller), CLOSED);
        assert_eq!(root_of(&t.app, 1), Some(t.one.clone()));
        assert!(!t.app.folder_text(1).contains("Open bbb_project?"));
    })
    .unwrap();
}

// Proves: "This window" changes all of the window: its title, its tabs and its Explorer.
#[test]
fn a_folder_opened_in_this_window_changes_all_of_it() {
    saman::entry(|b| {
        let mut t = asks(b);
        let mut caller = t.call(b, 1);
        common::titles();
        t.answer(b, 1, "window.folder-here");
        t.until_root(b, 1);
        common::turn(&mut t.app, b, 1);
        // no hub lists the files here: the Explorer's own root says what it lists
        let listed = t.app.explorer().map(|x| x.root().to_path_buf());
        assert_eq!(listed, Some(t.two.clone()));
        let text = t.app.window_text(1);
        assert!(text.contains("bbb_project"), "{text}");
        assert!(!text.contains("AAA_ONLY"), "{text}");
        assert!(!text.contains("aaa_project"), "{text}");
        let title = common::titles().pop().map(|(_, t)| t);
        assert_eq!(title.as_deref(), Some("bbb_project"));
        assert!(silent(&mut caller), "a folder's wait ends with the editor");
    })
    .unwrap();
}

// Proves: with two windows and the keyboard in neither, the window that had it last asks, and "New window" leaves both as
// they are.
#[test]
fn the_window_that_had_the_keyboard_last_asks_and_can_open_a_new_window() {
    saman::entry(|b| {
        let mut t = asks(b);
        t.app
            .run_id(b, 1, "window.new-for-project", serde_json::Value::Null);
        common::turn(&mut t.app, b, 1);
        common::configure(&mut t.app, 100, (1440, 900));
        common::draw(&mut t.app, b, 100);
        // the keyboard goes to the first window, then to the new one, then to a terminal
        states(&mut t.app, 1, NHSHELL_STATE_ACTIVATED);
        states(&mut t.app, 1, 0);
        states(&mut t.app, 100, NHSHELL_STATE_ACTIVATED);
        states(&mut t.app, 100, 0);
        let before = [root_of(&t.app, 1), root_of(&t.app, 100)];
        let _caller = t.call(b, 100);
        assert!(!t.app.folder_text(1).contains("Open bbb_project?"));
        t.answer(b, 100, "window.folder-new");
        t.until_root(b, 101);
        assert_eq!([root_of(&t.app, 1), root_of(&t.app, 100)], before);
    })
    .unwrap();
}

// Proves: the switch "Do not ask again" keeps the answer in the setting, which then answers with no question.
#[test]
fn the_kept_answer_asks_no_more() {
    saman::entry(|b| {
        let mut t = asks(b);
        let _caller = t.call(b, 1);
        t.answer(b, 1, "window.folder-remember");
        t.answer(b, 1, "window.folder-here");
        t.until_root(b, 1);
        let kept = t.app.settings().get::<String>("window.open-folder");
        assert_eq!(kept.unwrap(), "this-window");
        // back to the first project, as the user does with the list of projects
        t.app.open_now(b, &t.one.clone()).unwrap();
        let _second = call(b, &t.env, &folder_call(&t.two));
        t.until_root(b, 1);
        assert!(!t.app.folder_text(1).contains("Open bbb_project?"));
    })
    .unwrap();
}

// Proves: a folder that a window shows is asked about too; "Go to the open window" brings it to the front, and "New
// window" opens a second one on it.
#[test]
fn a_folder_that_a_window_shows_is_asked_about_too() {
    saman::entry(|b| {
        let mut t = asks(b);
        let shown = folder_call(&t.one);
        for answer in ["window.folder-here", "window.folder-new"] {
            let mut caller = call(b, &t.env, &shown);
            until_app(b, &t.rt, &mut t.app, |app| {
                common::turn_only(app, b);
                app.folder_text(1).contains("Open aaa_project?")
            });
            assert_eq!(line(&mut caller), TAKEN);
            let text = t.app.folder_text(1);
            assert!(text.contains("Go to the open window"), "{text}");
            let windows = t.app.window_ids().len();
            common::acts();
            t.answer(b, 1, answer);
            if answer == "window.folder-here" {
                let front = (1, WindowAct::Activate(None));
                assert!(common::acts().contains(&front));
                assert_eq!(t.app.window_ids().len(), windows);
            }
        }
        let one = t.one.clone();
        until_app(b, &t.rt, &mut t.app, |app| {
            common::turn_only(app, b);
            root_of(app, 100).as_deref() == Some(&*one)
        });
        assert_eq!(root_of(&t.app, 1), Some(one));
    })
    .unwrap();
}

// Proves: a call of another version gets an answer, and no window of this editor changes.
#[test]
fn a_call_of_another_version_is_refused() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let env = env_in(b, d.path());
        let mut one = first(b, &env);
        let rt = saman::Executor::new(1).unwrap();
        let mut app = app(b, &rt, d.path());
        app.take_calls_of(&mut one).unwrap();
        let mut caller = call(b, &env, r#"{"call":99,"open":["x"]}"#);
        assert_eq!(line(&mut caller), REFUSED);
        drop(app);
    })
    .unwrap();
}

// Proves: an editor that ends with no word is an error for the program that waits.
#[test]
fn an_editor_that_breaks_off_fails_the_wait() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let env = env_in(b, d.path());
        let mut one = first(b, &env);
        let rt = saman::Executor::new(1).unwrap();
        let mut app = app(b, &rt, d.path());
        app.take_calls_of(&mut one).unwrap();
        let (tx, rx) = mpsc::channel();
        let at = env.clone();
        drop(
            saman::spawn_thread("test:start", move |b| {
                let args = Args {
                    wait: true,
                    ..Args::default()
                };
                let is = start_within(b, &at, &args, HANG);
                saman::delivered(tx.send(is), "a start");
            })
            .unwrap(),
        );
        until_app(b, &rt, &mut app, |app| {
            common::turn_only(app, b);
            common::acts()
                .iter()
                .any(|(_, a)| matches!(a, WindowAct::Activate(_)))
        });
        let is = saman::recv_timeout(b, &rx, HANG).expect("the second start");
        let Start::Second(second) = is.unwrap() else {
            panic!("two editors run");
        };
        // it goes with no word: the text of the user is in the journal, but the program must not go on as if all was well
        drop(app);
        assert!(second.finish().is_err());
    })
    .unwrap();
}
