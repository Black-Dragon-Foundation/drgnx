//! The editor opens as it was left (docs/develop/restore.md): each test ends an editor in some way, starts another one on
//! the same folder, and compares what is there. test-pattern: real socket (the stub hub of `erindi::stub`); the files, the
//! journals and the places are real ones in a temp folder; a kill drops the editor with no end of its own, a crash is an
//! editor that never runs again, and a disk that does not answer is `eitri::fs::disk::slow`.

use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use drgnx::frame::{App, Changed};
use drgnx::settings::Files;
use drgnx::workbench::declarations;
use serde_json::{Value, json};
use skel::event::{KeyEv, PointerEv, Record, ScrollEv, ShellEvent};
use skra::places::{Kept, Shape, Shows, Whole, WindowNo};
use smidja::sim::Rng;
use smidja::{Decl, Keeps};

use crate::agents::{agent, place, says, talk, words};
use crate::common;
use crate::cursor::start_of;
use crate::explorer::{Wire, click_row, pool, tree};
use crate::forget::files_with;
use crate::kept::{closed, hold_saves, saves_end};
use crate::pane::{notices, until_app};
use crate::thumb::{numbered_lines, views};
use crate::tiles::pointer;

/// A word that is in the files, the searches and the messages of the tests, and never in a remembered place.
const SECRET: &str = "marked-word";
/// It has room for both sides, and is not the size of a first start.
const SIZE: (i32, i32) = (1500, 860);

macro_rules! run {
    ($name:ident, |$b:ident, $rt:ident, $at:ident| $body:block) => {
        #[test]
        fn $name() {
            saman::entry(|$b| {
                let $rt = pool();
                let temp = tempfile::tempdir().unwrap();
                let $at = Home::new($b, &$rt, temp.path());
                $body
                drop($at);
                drop($rt);
            })
            .unwrap();
        }
    };
}

/// A conversation of 100 lines, whose blocks the hub counted the time EPOCH.
fn hundred_lines(epoch: u64) -> Value {
    let line = |n: u64| json!({"id": n, "kind": "text", "text": format!("line {n}")});
    let mut all = talk(&(1..101).map(line).collect::<Vec<_>>(), false, false);
    all["epoch"] = json!(epoch);
    all
}

/// The lines of a conversation that window 1 shows.
fn lines_shown(app: &App) -> Vec<String> {
    let all = words(app, 1).into_iter();
    all.filter(|w| w.starts_with("line ")).collect()
}

/// The user goes up in the conversation that window 1 shows at its end.
fn goes_up(b: &saman::Blocking, app: &mut App) {
    let at = place(app, 1, "line 100");
    common::wheel(app, b, 1, at, -900.0, 0);
    lifts(app, b);
    assert!(!says(app, 1, "line 100"), "it is still at its end");
}

/// The conversation of the agent that is selected is read in the panel, not at its end, and a message to the agent is
/// written and not sent.
fn reads_talk(b: &saman::Blocking, rt: &saman::Executor, app: &mut App) {
    command(app, b, "agent.open");
    until(b, rt, app, |app| {
        let field = ["one", "three"]
            .iter()
            .any(|s| app.agents_draft(s).is_some());
        app.agents_reads(1) && field && !lines_shown(app).is_empty()
    });
    types(app, b, SECRET);
    // the field above can be of the other agent: the letters for a message that is still read from the disk are in it when
    // the app took that read, which a key alone does not do
    until(b, rt, app, |app| {
        let mut all = ["one", "three"].iter();
        all.any(|s| app.agents_draft(s).is_some_and(|t| t.contains(SECRET)))
    });
    if says(app, 1, "line 100") {
        goes_up(b, app);
    }
}

/// The files PATHS, each with a change that is not reviewed.
fn changed(paths: &[&str]) -> serde_json::Value {
    let files = paths.iter().map(|path| {
        json!({
            "path": path, "kind": "edited", "hash": "h", "plus": 1, "minus": 0,
            "marks": {"not_certain": false, "mixed": false, "no_old_text": false},
            "open": 1, "kept": 0, "undone": 0, "writers": [],
        })
    });
    let files: Vec<_> = files.collect();
    json!({"version": 1, "unreviewed": files.len(), "keepable": files.len(), "files": files})
}

/// The changes of the file PATH: more of them than a window has room for.
fn twenty_changes(path: &str) -> serde_json::Value {
    let parts = (0..20u32).map(|n| {
        json!({
            "now": {"start": 10 * n, "end": 10 * n + 1}, "text": ["new\n"], "old": ["old\n"],
            "before": ["over\n"], "behind": ["under\n"], "writers": [],
            "proof": "recorded", "state": {"state": "open"}, "mixed": false,
        })
    });
    let parts: Vec<_> = parts.collect();
    json!({"path": path, "kind": "edited", "hash": "h", "version": 1, "parts": parts})
}

/// The folder of a user: two projects, the hub, and where the editor keeps its things.
struct Home {
    dir: PathBuf,
    stub: Wire,
}

impl Home {
    fn new(b: &saman::Blocking, rt: &saman::Executor, dir: &Path) -> Home {
        let stub = Wire::start(rt);
        stub.answer("explorer/list", tree(&["src"], &["a.txt", "b.txt"]));
        stub.answer("files/private", json!({ "files": ["normal"] }));
        let agents = [
            agent("one", "Claude", &json!({"since": 10.0})),
            agent("three", "Gemini", &json!({"since": 20.0})),
        ];
        let agents = json!({"instance": "i1", "version": 1, "rows": agents, "others": []});
        stub.answer("agents/rows", agents);
        stub.answer("agents/talk/open", hundred_lines(1));
        stub.answer("agents/get", json!({"seq": 1, "session": {"id": "one"}}));
        stub.answer("review/files", changed(&["src/first.rs", "src/second.rs"]));
        stub.answer("review/file", twenty_changes("src/second.rs"));
        let dir = eitri::fs::canonicalize(b, dir).unwrap();
        let home = Home { dir, stub };
        for project in ["one", "two"] {
            eitri::fs::create_dir_all(b, home.root(project).join("src")).unwrap();
            for name in ["a.txt", "b.txt", "c.txt"] {
                let text = format!("{}{SECRET}\n", numbered_lines(300));
                eitri::fs::write(b, home.file(project, name), text).unwrap();
            }
        }
        home
    }

    fn root(&self, project: &str) -> PathBuf {
        self.dir.join(project)
    }

    fn file(&self, project: &str, name: &str) -> PathBuf {
        self.root(project).join(name)
    }

    fn places(&self) -> PathBuf {
        self.dir.join("windows")
    }

    /// An editor that did not start yet.
    fn app(&self, b: &saman::Blocking, rt: &saman::Executor) -> App {
        let files = Files {
            pieces: Some(self.dir.join("pieces")),
            ..Files::in_dir(&self.dir)
        };
        let pool = rt.handle();
        let hub = erindi::Hub::open_at(self.stub.socket(), erindi::Opts::default(), &pool);
        let mut app = App::open(b, &files, hub, pool).unwrap();
        app.start_chrome(b, drgnx::chrome::Mode::Shipped).unwrap();
        app
    }

    /// The start of APP as `drgnx PATH` does it, up to its first picture.
    fn begin(&self, b: &saman::Blocking, app: &mut App, path: Option<&Path>) {
        let start = app.start_places(b, &self.places(), path).unwrap();
        app.add_window(1, start.size, 120);
        app.begin_places(1).unwrap();
        common::configure(app, 1, start.size);
        common::draw(app, b, 1);
    }

    fn open(&self, b: &saman::Blocking, rt: &saman::Executor) -> App {
        let mut app = self.app(b, rt);
        self.begin(b, &mut app, None);
        app
    }

    /// An editor that was started with the project `one` and shows its files NAMES in tabs. The last one has the keys. The
    /// agents are read, so what it keeps and what it shows are final.
    fn with(&self, b: &saman::Blocking, rt: &saman::Executor, names: &[&str]) -> App {
        let mut app = self.app(b, rt);
        self.begin(b, &mut app, Some(&self.root("one")));
        common::configure(&mut app, 1, SIZE);
        for name in names {
            shows(b, rt, &mut app, &self.file("one", name));
        }
        until(b, rt, &mut app, |app| there(app, "agents"));
        let text = views(&mut app)[0];
        common::click(&mut app, b, 1, start_of(text, 0));
        app
    }

    /// The bytes of all files of the places.
    fn bytes(&self, b: &saman::Blocking) -> Vec<(PathBuf, Vec<u8>)> {
        let dir = eitri::fs::read_dir(b, self.places()).unwrap();
        let mut out: Vec<_> = dir
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "places"))
            .map(|p| (p.clone(), eitri::fs::read(b, &p).unwrap()))
            .collect();
        out.sort();
        out
    }
}

/// The file PATH opens in a tab and its text shows.
fn shows(b: &saman::Blocking, rt: &saman::Executor, app: &mut App, path: &Path) {
    app.pin_file_tab(1, path).unwrap();
    ready(b, rt, app, path);
}

fn ready(b: &saman::Blocking, rt: &saman::Executor, app: &mut App, path: &Path) {
    until(b, rt, app, |app| app.pane_state(path) == Some("ready"));
}

/// Turn the app at each of its wakes until DONE says so.
fn until(
    b: &saman::Blocking,
    rt: &saman::Executor,
    app: &mut App,
    done: impl Fn(&mut App) -> bool,
) {
    until_app(b, rt, app, |app| {
        common::turn(app, b, 1);
        done(app)
    });
    common::turn(app, b, 1);
}

/// The desktop tells of a key: it is PRESSED or let go, or a REPEAT of one that is held.
fn tells_key(app: &mut App, pressed: u8, repeat: u8) {
    let ev = KeyEv {
        pressed,
        repeat,
        ..Default::default()
    };
    app.step(Record::new(ShellEvent::Key(ev), 1, 0)).unwrap();
}

/// The user lets the key go, and the turn runs.
fn lifts(app: &mut App, b: &saman::Blocking) {
    tells_key(app, 0, 0);
    common::turn(app, b, 1);
}

fn keys(app: &mut App, b: &saman::Blocking, chords: &[&str]) {
    crate::cursor::keys(app, b, chords);
    lifts(app, b);
}

fn types(app: &mut App, b: &saman::Blocking, text: &str) {
    common::type_keys(app, b, 1, text);
    lifts(app, b);
}

/// The user runs the command ID by its key.
fn command(app: &mut App, b: &saman::Blocking, id: &str) {
    app.run_id(b, 1, id, Value::Null);
    lifts(app, b);
}

fn goto(app: &mut App, b: &saman::Blocking, line: u64) {
    app.run_id(b, 1, "view.goto-line", json!({ "line": line }));
    lifts(app, b);
}

/// The names of the files in the tabs of the open window, with the closed ones last.
fn names(whole: &Whole) -> Vec<String> {
    let inside = &whole.windows[0].inside;
    let files = inside.tabs().filter_map(|t| match &t.shows {
        Shows::File(path) => path
            .full(None)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned()),
        _ => None,
    });
    files.collect()
}

fn open_root(whole: &Whole) -> Option<&Path> {
    whole.windows[0].inside.root.as_deref()
}

/// The window closes, as the X of the desktop does it, and the editor ends as the run loop ends it.
fn ends(b: &saman::Blocking, mut app: App) {
    assert!(matches!(common::step_close(&mut app, 1), Changed::Quit));
    over(b, app);
}

fn over(b: &saman::Blocking, mut app: App) {
    app.keep_unsaved(b).unwrap();
    app.end_places(b);
    app.end_pieces(b);
    app.end_history(b);
}

/// What was written is on the disk, and the editor is killed.
fn killed(b: &saman::Blocking, mut app: App) {
    app.keep_unsaved(b).unwrap();
    assert!(app.flush_places(b), "the disk did not answer");
    drop(app);
}

/// A file ends the editor at its start: nothing of it runs again, and nothing says so.
fn crashed(b: &saman::Blocking, app: App) {
    assert!(app.flush_places(b), "the disk did not answer");
    std::mem::forget(app);
}

/// Two tiles, each at a place of its own, and a file that is behind.
fn at_places(b: &saman::Blocking, rt: &saman::Executor, at: &Home) -> App {
    let mut app = at.with(b, rt, &["c.txt", "a.txt"]);
    goto(&mut app, b, 120);
    app.split_file_tab(1, &at.file("one", "a.txt")).unwrap();
    shows(b, rt, &mut app, &at.file("one", "b.txt"));
    goto(&mut app, b, 210);
    app
}

/// APP shows what the editor before showed: its places WAS and the rows ROWS.
fn as_before(
    b: &saman::Blocking,
    rt: &saman::Executor,
    app: &mut App,
    (was, rows): (&Whole, &[String]),
) {
    assert_eq!(
        app.places_now().windows,
        was.windows,
        "before a file is read"
    );
    until(b, rt, app, |app| app.window_rows(1) == rows);
    assert_eq!(app.places_now().windows, was.windows, "with its texts");
}

run!(each_way_to_end_brings_all_back, |b, rt, at| {
    let mut app = at_places(b, &rt, &at);
    let rows = app.window_rows(1);
    assert!(rows.len() > 20, "{rows:?}");
    let was = app.places_now();
    assert_eq!(names(&was), ["c.txt", "a.txt", "b.txt"]);
    // the X of the window
    ends(b, app);
    app = at.open(b, &rt);
    as_before(b, &rt, &mut app, (&was, &rows));
    // the command, by its key
    common::acts();
    command(&mut app, b, "window.close");
    assert_eq!(closed(), [1]);
    over(b, app);
    app = at.open(b, &rt);
    as_before(b, &rt, &mut app, (&was, &rows));
    // the desktop goes
    let gone = Record::new(ShellEvent::Disconnected, 0, 0);
    assert!(matches!(app.step(gone).unwrap(), Changed::Quit));
    over(b, app);
    app = at.open(b, &rt);
    as_before(b, &rt, &mut app, (&was, &rows));
    killed(b, app);
    app = at.open(b, &rt);
    as_before(b, &rt, &mut app, (&was, &rows));
    assert_eq!(app.window_ids(), [1].into());
    drop(app);
});

run!(
    a_start_in_the_folder_of_the_window_keeps_showing_it,
    |b, rt, at| {
        let two = at.root("two");
        // work in `one`, then a start in `two`, which then has a tab with a file of `one`
        let app = at.with(b, &rt, &["a.txt", "b.txt"]);
        ends(b, app);
        let mut app = at.app(b, &rt);
        at.begin(b, &mut app, Some(&two));
        shows(b, &rt, &mut app, &at.file("two", "c.txt"));
        shows(b, &rt, &mut app, &at.file("one", "a.txt"));
        ends(b, app);
        // three starts in `two`, one of them with an editor that is killed
        for kill in [false, true, false] {
            let mut app = at.app(b, &rt);
            common::titles();
            at.begin(b, &mut app, Some(&two));
            until(b, &rt, &mut app, |app| there(app, "agents"));
            common::turn(&mut app, b, 1);
            let root = |app: &App| app.project_at(1).map(|p| p.root().to_path_buf());
            assert_eq!(root(&app), Some(two.clone()));
            assert_eq!(open_root(&app.places_now()), Some(two.as_path()));
            let listed = app.explorer().map(|x| x.root().to_path_buf());
            assert_eq!(listed, Some(two.clone()));
            let title = common::titles().pop().map(|(_, t)| t);
            assert!(
                title.as_deref().is_none_or(|t| t.contains("two")),
                "{title:?}"
            );
            match kill {
                true => killed(b, app),
                false => ends(b, app),
            }
        }
    }
);

run!(a_close_while_a_save_runs_brings_all_back, |b, rt, at| {
    let mut app = at.with(b, &rt, &["a.txt", "b.txt"]);
    types(&mut app, b, "x");
    let gate = hold_saves(&mut app);
    keys(&mut app, b, &["ctrl+s"]);
    common::acts();
    assert!(!matches!(common::step_close(&mut app, 1), Changed::Quit));
    common::turn(&mut app, b, 1);
    assert!(closed().is_empty(), "the window waits for the save");
    gate.wait();
    saves_end(b, &rt, &mut app);
    common::turn_only(&mut app, b);
    assert_eq!(closed(), [1]);
    let was = names(&app.places_now());
    over(b, app);
    let app = at.open(b, &rt);
    assert_eq!(names(&app.places_now()), was);
    assert_eq!(was, ["a.txt", "b.txt"]);
    drop(app);
});

run!(the_first_picture_of_a_text_is_at_its_place, |b, rt, at| {
    let file = at.file("one", "a.txt");
    eitri::fs::write(b, &file, numbered_lines(9_000)).unwrap();
    let mut app = at.with(b, &rt, &["a.txt"]);
    goto(&mut app, b, 5_000);
    let rows = app.window_rows(1);
    assert!(rows.contains(&"line 4999".to_owned()), "{rows:?}");
    // the message field of the Agents panel is there now, and is no row of the file
    assert!(rows.iter().all(|r| r.starts_with("line ")), "{rows:?}");
    killed(b, app);
    let gate = eitri::fs::disk::slow(&file);
    let mut app = at.open(b, &rt);
    assert!(
        app.window_rows(1).is_empty(),
        "no text before its file is read"
    );
    assert!(app.window_text(1).contains("a.txt"), "its tab is there");
    common::turn(&mut app, b, 1);
    gate.release();
    until_app(b, &rt, &mut app, |app| {
        let now = app.window_rows(1);
        assert!(
            now.is_empty() || now == rows,
            "at another place: {now:?}, not {rows:?}"
        );
        !now.is_empty()
    });
    let words = app.window_text(1);
    assert!(words.contains("Ln 5000, Col"), "the status bar: {words}");
    drop(app);
});

run!(a_kept_window_has_its_size_and_shape, |b, rt, at| {
    let mut app = at.with(b, &rt, &["a.txt"]);
    let full = skel::event::ConfigureEv {
        w: 1920,
        h: 1080,
        states: skel::event::NHSHELL_STATE_MAXIMIZED,
        serial: 2,
    };
    app.step(Record::new(ShellEvent::Configure(full), 1, 0))
        .unwrap();
    common::turn(&mut app, b, 1);
    killed(b, app);
    let mut app = at.app(b, &rt);
    let start = app.start_places(b, &at.places(), None).unwrap();
    assert_eq!(start.size, SIZE, "the size before it was maximised");
    assert_eq!(start.flags, skel::api::NHSHELL_WIN_MAXIMIZED);
    let frame = app.places_now().windows[0].frame.clone();
    assert_eq!(frame.shape, Shape::Maximised);
    drop(app);
});

run!(
    after_two_crashes_no_file_is_read_before_the_user_asks,
    |b, rt, at| {
        let app = at.with(b, &rt, &["a.txt", "b.txt"]);
        ends(b, app);
        for tries in 1..=2 {
            let app = at.open(b, &rt);
            assert_eq!(app.places_now().tries, tries);
            crashed(b, app);
        }
        let (a, bee) = (at.file("one", "a.txt"), at.file("one", "b.txt"));
        for _ in 0..2 {
            let mut app = at.open(b, &rt);
            until(b, &rt, &mut app, |app| app.project().is_some());
            assert_eq!(app.pane_state(&a), None);
            assert_ne!(app.pane_state(&bee), Some("ready"));
            assert!(app.window_text(1).contains("b.txt is not open yet"));
            assert!(app.places_now().windows[0].inside.tabs().all(|t| t.held));
            crashed(b, app);
        }
        // the user opens one: it is not held after its text showed, and the other one still is
        let mut app = at.open(b, &rt);
        let button = common::middle(&mut app, 1, "Open b.txt");
        common::click(&mut app, b, 1, button);
        ready(b, &rt, &mut app, &bee);
        until(b, &rt, &mut app, |app| {
            let held: Vec<bool> = app.places_now().windows[0]
                .inside
                .tabs()
                .map(|t| t.held)
                .collect();
            held == [true, false]
        });
        // and all of them
        app.pin_file_tab(1, &a).unwrap();
        common::turn(&mut app, b, 1);
        let button = common::middle(&mut app, 1, "Open all as before");
        common::click(&mut app, b, 1, button);
        ready(b, &rt, &mut app, &a);
        until(b, &rt, &mut app, |app| {
            let now = app.places_now();
            now.tries == 0 && now.windows[0].inside.tabs().all(|t| !t.held)
        });
        drop(app);
    }
);

run!(
    a_folder_that_does_not_answer_stops_no_window,
    |b, rt, at| {
        let app = at.with(b, &rt, &["a.txt"]);
        killed(b, app);
        let gate = eitri::fs::disk::slow(&at.root("one"));
        let mut app = at.open(b, &rt);
        let text = app.window_text(1);
        assert!(text.contains("a.txt") && text.contains("one"), "{text}");
        assert!(app.project().is_none());
        gate.release();
        until(b, &rt, &mut app, |app| app.project().is_some());
        drop(app);
    }
);

run!(a_project_comes_back_with_its_tabs, |b, rt, at| {
    let mut app = at_places(b, &rt, &at);
    let (rows, was) = (app.window_rows(1), app.places_now());
    let (one, two) = (at.root("one"), at.root("two"));
    app.open_now(b, &two).unwrap();
    common::turn(&mut app, b, 1);
    assert!(names(&app.places_now()).is_empty(), "a first open");
    shows(b, &rt, &mut app, &at.file("two", "b.txt"));
    killed(b, app);
    let mut app = at.open(b, &rt);
    let now = app.places_now();
    assert_eq!(open_root(&now), Some(&*two));
    assert_eq!(names(&now), ["b.txt"]);
    assert_eq!(now.away.len(), 1);
    until(b, &rt, &mut app, |app| app.project().is_some());
    app.open_now(b, &one).unwrap();
    until(b, &rt, &mut app, |app| app.window_rows(1) == rows);
    let now = app.places_now();
    assert_eq!(now.windows[0].inside.layout, was.windows[0].inside.layout);
    assert_eq!(now.away[0].root, two);
    killed(b, app);
    // a file of another project is a tab: the project stays
    let mut app = at.app(b, &rt);
    at.begin(b, &mut app, Some(&at.file("two", "c.txt")));
    ready(b, &rt, &mut app, &at.file("two", "c.txt"));
    let now = app.places_now();
    assert_eq!(open_root(&now), Some(&*one));
    assert_eq!(names(&now).last().map(String::as_str), Some("c.txt"));
    // and a folder is its project, as it was
    ends(b, app);
    let mut app = at.app(b, &rt);
    at.begin(b, &mut app, Some(&two));
    let now = app.places_now();
    assert_eq!(open_root(&now), Some(&*two));
    assert_eq!(names(&now), ["b.txt"]);
    drop(app);
});

run!(the_start_page_loses_no_tab, |b, rt, at| {
    let app = at.with(b, &rt, &["a.txt"]);
    ends(b, app);
    let settings = at.dir.join("settings.toml");
    eitri::fs::write(b, &settings, "[start]\nshow = \"start-page\"\n").unwrap();
    let mut app = at.open(b, &rt);
    assert!(app.window_text(1).contains("Open a project to start."));
    app.open_now(b, &at.root("one")).unwrap();
    ready(b, &rt, &mut app, &at.file("one", "a.txt"));
    drop(app);
});

run!(a_gone_file_waits_at_its_place, |b, rt, at| {
    let file = at.file("one", "a.txt");
    let mut app = at.with(b, &rt, &["a.txt"]);
    goto(&mut app, b, 120);
    let (rows, was) = (app.window_rows(1), app.places_now());
    killed(b, app);
    let aside = at.dir.join("aside");
    eitri::fs::rename(b, &file, &aside).unwrap();
    let mut app = at.open(b, &rt);
    let said = "You were at line 120 of";
    until(b, &rt, &mut app, |app| app.window_text(1).contains(said));
    assert!(app.window_text(1).contains("This file is not there now"));
    assert_eq!(app.crossed_out_tabs(), ["a.txt"]);
    assert_eq!(
        app.places_now().windows[0].inside.layout,
        was.windows[0].inside.layout
    );
    // it comes back
    eitri::fs::rename(b, &aside, &file).unwrap();
    until(b, &rt, &mut app, |app| app.window_rows(1) == rows);
    // no right to read it
    killed(b, app);
    let mode = |m| std::fs::Permissions::from_mode(m);
    eitri::fs::set_permissions(b, &file, mode(0)).unwrap();
    let mut app = at.open(b, &rt);
    let said = "you have no right to read it. You were at line 120.";
    until(b, &rt, &mut app, |app| app.window_text(1).contains(said));
    eitri::fs::set_permissions(b, &file, mode(0o600)).unwrap();
    drop(app);
});

run!(a_gone_file_with_unsaved_text_shows_its_text, |b, rt, at| {
    let file = at.file("one", "a.txt");
    eitri::fs::write(b, &file, "one").unwrap();
    let mut app = at.with(b, &rt, &["a.txt"]);
    keys(&mut app, b, &["ctrl+home"]);
    types(&mut app, b, "my ");
    assert_eq!(app.window_rows(1), ["my one"]);
    killed(b, app);
    eitri::fs::remove_file(b, &file).unwrap();
    let mut app = at.open(b, &rt);
    until(b, &rt, &mut app, |app| app.window_rows(1) == ["my one"]);
    assert_eq!(names(&app.places_now()), ["a.txt"], "one tab, not two");
    assert_eq!(app.unsaved_tabs(), ["a.txt"]);
    drop(app);
});

run!(a_changed_file_is_at_its_line, |b, rt, at| {
    let file = at.file("one", "a.txt");
    let mut app = at.with(b, &rt, &["a.txt"]);
    goto(&mut app, b, 120);
    killed(b, app);
    // fewer lines than the place has
    eitri::fs::write(b, &file, "one\ntwo\nthree").unwrap();
    let mut app = at.open(b, &rt);
    until(b, &rt, &mut app, |app| {
        app.window_text(1).contains("Ln 3, Col")
    });
    drop(app);
});

run!(
    a_large_file_shows_its_place_before_the_count_ends,
    |b, rt, at| {
        let big = at.file("one", "big.txt");
        eitri::fs::write(b, &big, numbered_lines(60_000)).unwrap();
        let mut app = at.app(b, &rt);
        app.set_mapped_above(16);
        at.begin(b, &mut app, Some(&at.root("one")));
        common::configure(&mut app, 1, SIZE);
        shows(b, &rt, &mut app, &big);
        until(b, &rt, &mut app, |app| !app.is_reading(&big));
        goto(&mut app, b, 50_000);
        let rows = app.window_rows(1);
        assert!(rows.contains(&"line 49999".to_owned()), "{rows:?}");
        killed(b, app);
        let mut app = at.app(b, &rt);
        app.set_mapped_above(16);
        let whole = app.hold_next_whole();
        at.begin(b, &mut app, None);
        until(b, &rt, &mut app, |app| app.window_rows(1) == rows);
        assert!(app.is_reading(&big), "the count did not end");
        whole.wait();
        until(b, &rt, &mut app, |app| !app.is_reading(&big));
        assert_eq!(app.window_rows(1), rows);
        drop(app);
    }
);

run!(a_gone_folder_keeps_its_tabs, |b, rt, at| {
    let mut app = at.with(b, &rt, &["a.txt"]);
    goto(&mut app, b, 120);
    let rows = app.window_rows(1);
    killed(b, app);
    let (one, moved) = (at.root("one"), at.dir.join("moved"));
    eitri::fs::rename(b, &one, &moved).unwrap();
    let mut app = at.open(b, &rt);
    until(b, &rt, &mut app, |app| {
        app.window_text(1).contains("Folder not found")
    });
    let text = app.window_text(1);
    assert!(
        text.contains("The project comes back with the folder."),
        "{text}"
    );
    assert_eq!(app.crossed_out_tabs(), ["a.txt"]);
    // the user says where it is now: all tabs come along
    let button = common::middle(&mut app, 1, "Open folder\u{2026}");
    common::click(&mut app, b, 1, button);
    let asked = common::chooser().expect("the button asks the desktop for a folder");
    asked.answer(skel::dialog::Answer::Chosen(moved.clone()));
    until(b, &rt, &mut app, |app| app.window_rows(1) == rows);
    let now = app.places_now();
    assert_eq!(open_root(&now), Some(&*moved));
    assert_eq!(names(&now), ["a.txt"]);
    assert!(!app.window_text(1).contains("Folder not found"));
    drop(app);
});

run!(damaged_places_are_said_on_the_start_page, |b, rt, at| {
    let app = at.with(b, &rt, &["a.txt"]);
    ends(b, app);
    for (path, _) in at.bytes(b) {
        eitri::fs::write(b, &path, "no places").unwrap();
    }
    let mut app = at.open(b, &rt);
    let said =
        "drgnx could not read which files were open. Your files and your unsaved text are safe.";
    let text = app.window_text(1);
    assert!(text.contains(said), "{text}");
    drop(app);
    // it is said one time
    let mut app = at.open(b, &rt);
    assert!(!app.window_text(1).contains(said));
    drop(app);
});

run!(forget_leaves_no_old_name, |b, rt, at| {
    let mut app = at.with(b, &rt, &["a.txt", "c.txt"]);
    app.open_now(b, &at.root("two")).unwrap();
    shows(b, &rt, &mut app, &at.file("two", "a.txt"));
    shows(b, &rt, &mut app, &at.file("two", "b.txt"));
    app.close_file_tab(1, &at.file("two", "b.txt")).unwrap();
    common::turn(&mut app, b, 1);
    assert!(app.flush_places(b));
    let has = |word: &str| !files_with(b, &at.places(), word).is_empty();
    assert!(has("c.txt") && has("b.txt") && has("a.txt"));
    command(&mut app, b, "places.forget");
    assert_eq!(
        notices(&app)[0],
        (
            "Forget all remembered places?".to_owned(),
            "drgnx forgets the tabs and places of 1 closed project, and 1 closed tab. What is open now stays. Your \
             files do not change."
                .to_owned()
        )
    );
    assert!(has("c.txt"), "it asks first");
    let boxes = app.notice_boxes(1);
    let button = boxes.iter().find(|x| x.text == "Forget");
    let r = button.expect("the button of the notice").rect;
    let button = (r.x.0 + r.w.0 / 2.0, r.y.0 + r.h.0 / 2.0);
    common::click(&mut app, b, 1, button);
    assert!(app.flush_places(b));
    assert!(!has("c.txt") && !has("b.txt"), "an old name is there");
    assert!(has("a.txt"), "what is open stays");
    drop(app);
});

run!(a_forgotten_project_leaves_no_name, |b, rt, at| {
    let mut app = at.with(b, &rt, &["c.txt"]);
    app.open_now(b, &at.root("two")).unwrap();
    common::turn(&mut app, b, 1);
    app.open_command(
        1,
        "project.forget-recent",
        json!({ "path": at.root("one") }),
    )
    .unwrap();
    common::turn(&mut app, b, 1);
    assert!(app.flush_places(b));
    assert!(app.places_now().away.is_empty());
    assert!(files_with(b, &at.places(), "c.txt").is_empty());
    drop(app);
});

run!(a_closed_tab_opens_again_after_a_restart, |b, rt, at| {
    let file = at.file("one", "a.txt");
    let mut app = at.with(b, &rt, &["b.txt", "a.txt"]);
    goto(&mut app, b, 120);
    let rows = app.window_rows(1);
    app.close_file_tab(1, &file).unwrap();
    common::turn(&mut app, b, 1);
    killed(b, app);
    let mut app = at.open(b, &rt);
    assert_eq!(app.pane_state(&file), None);
    command(&mut app, b, "tab.open-closed");
    until(b, &rt, &mut app, |app| app.window_rows(1) == rows);
    command(&mut app, b, "tab.open-closed");
    let said = notices(&app);
    let none = "No closed tab is remembered in this window.";
    assert!(
        said.iter()
            .any(|n| n.0.contains(none) || n.1.contains(none)),
        "{said:?}"
    );
    drop(app);
});

run!(
    a_file_whose_wrap_the_user_turned_off_comes_back_so,
    |b, rt, at| {
        let long = format!("{}\nend\n", "word ".repeat(200));
        eitri::fs::write(b, at.file("one", "c.txt"), long).unwrap();
        let mut app = at.with(b, &rt, &["c.txt"]);
        let wraps = |app: &mut App| app.window_rows(1)[1] != "end";
        assert!(wraps(&mut app), "a plain text wraps at first");
        command(&mut app, b, "view.toggle-wrap");
        common::draw(&mut app, b, 1);
        assert!(!wraps(&mut app));
        ends(b, app);
        let mut app = at.open(b, &rt);
        ready(b, &rt, &mut app, &at.file("one", "c.txt"));
        assert!(!wraps(&mut app), "the choice is of the file");
        drop(app);
    }
);

// ---- the writer

/// A wheel or a touchpad movement EV over the text of window 1, and its turn.
fn scrolls(app: &mut App, b: &saman::Blocking, ev: ScrollEv) {
    app.step(Record::new(ShellEvent::Scroll(ev), 1, 0)).unwrap();
    common::turn(app, b, 1);
}

run!(a_gesture_writes_one_place, |b, rt, at| {
    let mut app = at.with(b, &rt, &["a.txt"]);
    let over = PointerEv {
        x: 700.0,
        y: 400.0,
        ..PointerEv::default()
    };
    app.step(Record::new(ShellEvent::PointerMotion(over), 1, 0))
        .unwrap();
    common::turn(&mut app, b, 1);
    let size = |app: &App| {
        assert!(app.flush_places(b));
        at.bytes(b).iter().map(|f| f.1.len()).sum::<usize>()
    };
    let first = app.window_rows(1);
    let start = size(&app);
    for _ in 0..200 {
        let dy = 4.0;
        scrolls(
            &mut app,
            b,
            ScrollEv {
                dy,
                ..ScrollEv::default()
            },
        );
    }
    assert_ne!(app.window_rows(1), first, "it scrolled");
    assert_eq!(size(&app), start, "a movement that goes on writes nothing");
    let stop = 1;
    scrolls(
        &mut app,
        b,
        ScrollEv {
            stop,
            ..ScrollEv::default()
        },
    );
    let one = size(&app) - start;
    assert!(
        one > 0 && one < 1000,
        "its end writes one place: {one} bytes"
    );
    // a held key writes at its press and at its release
    let down = lykill::parse_chord("down").unwrap()[0];
    let key = |app: &mut App, pressed: u8, repeat: u8| {
        tells_key(app, pressed, repeat);
        if pressed != 0 {
            app.queue_key(1, down);
        }
        common::turn(app, b, 1);
        size(app)
    };
    let pressed = key(&mut app, 1, 0);
    let mut held = pressed;
    for _ in 0..30 {
        held = key(&mut app, 1, 1);
    }
    assert_eq!(held, pressed, "a repeat writes nothing");
    assert!(key(&mut app, 0, 0) > held);
    drop(app);
});

run!(an_idle_minute_writes_nothing, |b, rt, at| {
    let mut app = at_places(b, &rt, &at);
    until(b, &rt, &mut app, |app| app.places_now().tries == 0);
    assert!(app.flush_places(b));
    let was = at.bytes(b);
    let clock =
        stund::Manual::with_wall(std::time::UNIX_EPOCH + Duration::from_secs(1_800_000_000));
    let _now = clock.on_this_thread();
    clock.advance(Duration::from_secs(60));
    assert_eq!(common::turn_only(&mut app, b), Changed::Nothing);
    assert!(app.flush_places(b));
    assert_eq!(at.bytes(b), was);
    drop(app);
});

run!(a_stopped_disk_does_not_stop_the_window, |b, rt, at| {
    let mut app = at.with(b, &rt, &["a.txt"]);
    assert!(app.flush_places(b));
    let (path, _) = at.bytes(b).pop().expect("a file of places");
    let called = common::calls_here(b, &path, || {
        goto(&mut app, b, 90);
        goto(&mut app, b, 120);
        app.close_file_tab(1, &at.file("one", "a.txt")).unwrap();
        common::turn(&mut app, b, 1);
    });
    assert!(!called, "the window's thread wrote the places");
    let was = app.places_now();
    killed(b, app);
    let app = at.open(b, &rt);
    assert_eq!(app.places_now().windows, was.windows);
    drop(app);
});

run!(a_full_disk_is_said_and_then_all_is_written, |b, rt, at| {
    let mut app = at.with(b, &rt, &["a.txt"]);
    let title = "drgnx cannot remember your tabs now";
    let said = |app: &App| notices(app).iter().any(|n| n.0 == title);
    skra::refuse_writes_under(&at.places(), Some(ErrorKind::StorageFull));
    shows(b, &rt, &mut app, &at.file("one", "b.txt"));
    assert!(app.flush_places(b));
    assert!(said(&app));
    skra::refuse_writes_under(&at.places(), None);
    goto(&mut app, b, 50);
    assert!(app.flush_places(b));
    assert!(!said(&app), "it goes when the disk takes it again");
    let was = app.places_now();
    killed(b, app);
    let app = at.open(b, &rt);
    assert_eq!(app.places_now().windows, was.windows);
    drop(app);
});

// ---- the rule for each view

/// What a user does in the view of KIND that it keeps, up to a view that shows it; none: nobody wrote it yet.
fn touches(b: &saman::Blocking, rt: &saman::Executor, app: &mut App, kind: &str) -> Option<()> {
    match kind {
        "explorer" => {
            until(b, rt, app, |app| app.window_text(1).contains("src"));
            click_row(b, app, "src");
            command(app, b, "explorer.toggle-changed");
        }
        "agents" => {
            until(b, rt, app, |app| there(app, kind));
            command(app, b, "agent.focus");
            keys(app, b, &["down"]);
            reads_talk(b, rt, app);
        }
        "clipboard" => {
            keys(app, b, &["ctrl+home", "shift+end", "ctrl+c"]);
            command(app, b, "clipboard.open");
            until(b, rt, app, |app| there(app, kind));
            // a piece is on the disk when the hub said that its file is normal
            until(b, rt, app, |app| {
                let rows = app.pieces().rows();
                rows.iter().all(|p| !app.pieces().asked(p.id))
            });
            command(app, b, "clipboard.filter-copied");
        }
        "review" => {
            until(b, rt, app, |app| there(app, "agents"));
            command(app, b, "agent.review");
            until(b, rt, app, |app| there(app, kind));
            // the list has the keys from the frame after the one that shows it
            common::turn(app, b, 1);
            keys(app, b, &["down"]);
            until(b, rt, app, |app| app.window_text(1).contains("Line 11"));
            command(app, b, "review.all");
            let at = common::middle(app, 1, "Line 11");
            common::wheel(app, b, 1, at, 900.0, 0);
            lifts(app, b);
            until(b, rt, app, |app| {
                let kept = kept_of(&app.places_now(), kind);
                matches!(kept, Kept::Review(r) if r.top > 0)
            });
        }
        "work" => {
            // the view of the left panel; the tab has its own test (work.rs)
            command(app, b, "work.focus");
            until(b, rt, app, |app| there(app, kind));
            // the view has the keys from the frame after the one that shows it
            common::turn(app, b, 1);
            command(app, b, "work.board");
        }
        "history" => {
            keys(app, b, &["ctrl+home"]);
            types(app, b, "X");
            crate::typing::save(b, rt, app);
            keys(app, b, &["ctrl+alt+z"]);
            until(b, rt, app, |app| there(app, kind));
            keys(app, b, &["down"]);
            command(app, b, "history.mode-compare");
            // the place under it is one in the saved file: the read after the save came
            let saved = (numbered_lines(300).len() + SECRET.len() + 2) as u64;
            until(b, rt, app, |app| {
                let Kept::History(past) = kept_of(&app.places_now(), kind) else {
                    return false;
                };
                let basis = past.under.map(|p| p.basis);
                matches!(basis, Some(skra::places::Basis::File { size, .. }) if size == saved)
            });
        }
        _ => return None,
    }
    common::turn(app, b, 1);
    Some(())
}

/// The view of KIND has what it shows.
fn there(app: &mut App, kind: &str) -> bool {
    match kind {
        "explorer" => !app.explorer_rows().is_empty(),
        "agents" => app.agents_boxes(1).iter().any(|x| x.text == "Claude"),
        "clipboard" => app.window_text(1).contains("Copied from a.txt"),
        "review" => app.window_text(1).contains("second.rs"),
        // the left panel: its list is read by the hub, or it says so
        "work" => app.window_text(1).contains("The tasks are read"),
        "history" => app
            .past_rows(1)
            .is_some_and(|(rests, rows)| rests && !rows.is_empty()),
        _ => false,
    }
}

/// What is kept of the view of KIND.
fn kept_of(whole: &Whole, kind: &str) -> Kept {
    let inside = &whole.windows[0].inside;
    let of = |k: &&Kept| {
        matches!(
            (kind, k),
            ("explorer", Kept::Explorer(_))
                | ("agents", Kept::Agents(_))
                | ("clipboard", Kept::Clipboard(_))
                | ("history", Kept::History(_))
                | ("review", Kept::Review(_))
                | ("work", Kept::Work(_))
        )
    };
    let all = [&inside.explorer, &inside.agents, &inside.work].into_iter();
    let found = all.chain(inside.tabs().map(|t| &t.view)).find(of);
    found.cloned().unwrap_or_default()
}

// Proves: each view that the editor declares comes back as the user left it, or says why it keeps nothing and has no record.
#[test]
fn each_view_comes_back() {
    for decl in declarations() {
        let (name, keeps) = match decl {
            Decl::Place { place, keeps, .. } => (place, keeps),
            Decl::Panel(p) => (p.name, p.keeps),
            Decl::PageKind { kind, keeps, .. } => (kind, keeps),
            // they declare no view
            Decl::TabKind { .. }
            | Decl::SelectionKind { .. }
            | Decl::BottomKind { .. }
            | Decl::Preset(_) => continue,
        };
        saman::entry(|b| {
            let rt = pool();
            let temp = tempfile::tempdir().unwrap();
            let at = Home::new(b, &rt, temp.path());
            let mut app = at.with(b, &rt, &["a.txt"]);
            match keeps {
                Keeps::Nothing(why) => {
                    assert!(!why.is_empty(), "{name} does not say why it keeps nothing");
                    let before = app.places_now().windows[0].inside.tabs().count();
                    keys(&mut app, b, &["ctrl+home", "shift+end"]);
                    command(&mut app, b, "history.forget-text");
                    assert!(app.forget_rows(1).is_some(), "{name} is not open");
                    let tabs = app.places_now().windows[0].inside.tabs().count();
                    assert_eq!(tabs, before, "{name} has a record");
                    drop(app);
                }
                Keeps::State(kind) => {
                    let kind = kind.0;
                    let fresh = kept_of(&app.places_now(), kind);
                    let touched = touches(b, &rt, &mut app, kind);
                    assert!(
                        touched.is_some(),
                        "{name}: say in `touches` what a user does in it"
                    );
                    let was = kept_of(&app.places_now(), kind);
                    if let Kept::Agents(kept) = &was {
                        let all = (kept.tops.len(), kept.drafts.len());
                        assert_eq!(all, (1, 1), "a conversation and a message: {kept:?}");
                    }
                    assert_ne!(was, fresh, "{name} keeps nothing of what the user did");
                    assert_ne!(was, Kept::Nothing);
                    ends(b, app);
                    let mut app = at.open(b, &rt);
                    until(b, &rt, &mut app, |app| there(app, kind));
                    assert_eq!(kept_of(&app.places_now(), kind), was, "{name}");
                    drop(app);
                }
            }
            drop((at, rt));
        })
        .unwrap();
    }
}

run!(
    letters_typed_before_the_message_is_read_come_into_it,
    |b, rt, at| {
        let mut app = at.with(b, &rt, &["a.txt"]);
        until(b, &rt, &mut app, |app| app.agents_draft("three").is_some());
        command(&mut app, b, "agent.focus");
        keys(&mut app, b, &["down"]);
        command(&mut app, b, "agent.open");
        types(&mut app, b, SECRET);
        // the read of its journal is off this thread, and no key takes it
        assert_eq!(app.agents_draft("one"), None);
        let Kept::Agents(kept) = kept_of(&app.places_now(), "agents") else {
            panic!("the panel keeps nothing");
        };
        assert!(kept.drafts.is_empty(), "{kept:?}");
        until(b, &rt, &mut app, |app| app.agents_draft("one").is_some());
        assert_eq!(app.agents_draft("one").as_deref(), Some(SECRET));
        drop(app);
    }
);

run!(
    an_agent_that_is_gone_leaves_no_line_selected,
    |b, rt, at| {
        let mut app = at.with(b, &rt, &["a.txt"]);
        touches(b, &rt, &mut app, "agents").unwrap();
        ends(b, app);
        let rows = [agent("two", "Codex", &json!({"since": 20.0}))];
        let rows = json!({"instance": "i2", "version": 1, "rows": rows, "others": []});
        at.stub.answer("agents/rows", rows);
        let mut app = at.open(b, &rt);
        // the message that has no field any more is not lost without a word
        let lost = "Your message to the agent was not sent";
        until(b, &rt, &mut app, |app| {
            let there = app.agents_boxes(1).iter().any(|x| x.text == "Codex");
            there && notices(app).iter().any(|n| n.0 == lost)
        });
        lifts(&mut app, b);
        let Kept::Agents(kept) = app.places_now().windows[0].inside.agents.clone() else {
            panic!("the panel keeps nothing");
        };
        assert_eq!(kept.chosen, None);
        assert_eq!(kept.tops, Vec::new());
        // until the user has the text or closes the notice, the message is kept and said again
        assert_eq!(kept.drafts.len(), 1, "{:?}", kept.drafts);
        ends(b, app);
        let mut app = at.open(b, &rt);
        until(b, &rt, &mut app, |app| {
            notices(app).iter().any(|n| n.0 == lost)
        });
        drop(app);
    }
);

// Proves: a conversation in a tab and one in the panel show the same lines after a restart, also when the hub counted the
// blocks again meanwhile, and the message that was not sent is in its field. When the agent is gone, the tab says so and
// there is no notice.
run!(a_conversation_comes_back_at_its_place, |b, rt, at| {
    let mut app = at.with(b, &rt, &["a.txt"]);
    until(b, &rt, &mut app, |app| there(app, "agents"));
    command(&mut app, b, "agent.focus");
    command(&mut app, b, "agent.open-tab");
    until(b, &rt, &mut app, |app| says(app, 1, "line 100"));
    goes_up(b, &mut app);
    let (seen, was) = (lines_shown(&app), app.places_now());
    assert!(seen.len() > 5, "{seen:?}");
    ends(b, app);
    at.stub.answer("agents/talk/open", hundred_lines(2));
    let mut app = at.open(b, &rt);
    assert_eq!(app.places_now().windows, was.windows, "before it is read");
    until(b, &rt, &mut app, |app| lines_shown(app) == seen);
    lifts(&mut app, b);
    assert_eq!(app.places_now().windows, was.windows, "with its text");
    ends(b, app);
    let rows = [agent("two", "Codex", &json!({"since": 20.0}))];
    let rows = json!({"instance": "i2", "version": 1, "rows": rows, "others": []});
    at.stub.answer("agents/rows", rows);
    let mut gone = talk(&[], false, false);
    gone["source"] = json!({"from": "gone"});
    gone["epoch"] = json!(0);
    at.stub.answer("agents/talk/open", gone);
    let mut app = at.open(b, &rt);
    until(b, &rt, &mut app, |app| {
        says(app, 1, "This conversation has ended.")
    });
    assert_eq!(notices(&app).len(), 0, "{:?}", notices(&app));
    drop(app);
});

// Proves: a conversation whose text comes before its project is open keeps its place when the project opens, also when no
// turn is between the two.
run!(
    a_conversation_keeps_its_place_when_its_project_opens,
    |b, rt, at| {
        let mut app = at.with(b, &rt, &["a.txt"]);
        command(&mut app, b, "agent.focus");
        command(&mut app, b, "agent.open-tab");
        until(b, &rt, &mut app, |app| says(app, 1, "line 100"));
        goes_up(b, &mut app);
        let seen = lines_shown(&app);
        killed(b, app);
        let gate = eitri::fs::disk::slow(&at.root("one"));
        let mut app = at.open(b, &rt);
        until_app(b, &rt, &mut app, |app| !lines_shown(app).is_empty());
        assert!(app.project().is_none(), "the text came first");
        gate.release();
        until_app(b, &rt, &mut app, |app| app.project().is_some());
        until(b, &rt, &mut app, |app| lines_shown(app) == seen);
        drop(app);
    }
);

// Proves: the tab of a conversation that is hidden behind a file has the name of its agent when the agents are read, and then
// what the agent does. No word of it goes into the places.
run!(a_conversation_is_dragged_to_another_window, |b, rt, at| {
    let mut app = at.with(b, &rt, &["a.txt"]);
    until(b, &rt, &mut app, |app| there(app, "agents"));
    let text = views(&mut app)[0];
    command(&mut app, b, "agent.focus");
    command(&mut app, b, "agent.open-tab");
    until(b, &rt, &mut app, |app| says(app, 1, "line 100"));
    // the tab of the agent's name, in the row of tabs over the text
    let tab_of = |app: &mut App, os: u64, title: &str| {
        let (from, to) = (text.x.0, text.x.0 + text.w.0);
        let over = |r: &mynd::LpRect| r.y.0 < text.y.0 && r.x.0 >= from && r.x.0 < to;
        let all = app.window_boxes(os);
        let tab = all.iter().find(|x| x.text == title && over(&x.rect));
        tab.map(|x| (x.rect.x.0 + x.rect.w.0 / 2.0, x.rect.y.0 + x.rect.h.0 / 2.0))
    };
    let names = ["Claude", "Gemini"];
    let name = names.into_iter().find(|n| tab_of(&mut app, 1, n).is_some());
    let name = name.expect("the name of the agent");
    command(&mut app, b, "window.new-for-project");
    common::configure(&mut app, 100, SIZE);
    common::draw(&mut app, b, 100);
    common::draw(&mut app, b, 1);
    let at_tab = tab_of(&mut app, 1, name).expect("the tab");
    let held = Some(skel::event::NHSHELL_BUTTON_PRESSED);
    pointer(&mut app, b, 1, at_tab, None);
    pointer(&mut app, b, 1, at_tab, held);
    pointer(&mut app, b, 1, (at_tab.0, at_tab.1 + 40.0), None);
    pointer(&mut app, b, 1, (at_tab.0, 2000.0), None);
    let over = skel::event::DndEv {
        x: 700.0,
        y: 450.0,
        own: 1,
        ..Default::default()
    };
    for event in [ShellEvent::DndEnter(over), ShellEvent::DndDrop(over)] {
        app.step(Record::new(event, 100, 0)).expect("the drag");
    }
    common::turn(&mut app, b, 100);
    common::draw(&mut app, b, 1);
    until(b, &rt, &mut app, |app| says(app, 100, "line 100"));
    assert!(tab_of(&mut app, 100, name).is_some(), "the tab came");
    assert!(tab_of(&mut app, 1, name).is_none(), "the tab left");
    drop(app);
});

run!(a_hidden_conversation_has_its_agents_name, |b, rt, at| {
    let mut app = at.with(b, &rt, &["a.txt"]);
    let file = at.file("one", "a.txt");
    let text = views(&mut app)[0];
    let strip = |app: &mut App, title: &str| {
        let (from, to) = (text.x.0, text.x.0 + text.w.0);
        let over = |r: &mynd::LpRect| r.y.0 < text.y.0 && r.x.0 >= from && r.x.0 < to;
        let all = app.window_boxes(1);
        all.iter().any(|x| x.text == title && over(&x.rect))
    };
    command(&mut app, b, "agent.focus");
    command(&mut app, b, "agent.open-tab");
    until(b, &rt, &mut app, |app| says(app, 1, "line 100"));
    let names = ["Claude", "Gemini"];
    let name = names.into_iter().find(|n| strip(&mut app, n));
    let name = name.expect("the name of the agent");
    shows(b, &rt, &mut app, &file);
    ends(b, app);
    let mut app = at.open(b, &rt);
    assert!(strip(&mut app, "Conversation"), "no agent is read yet");
    until(b, &rt, &mut app, |app| strip(app, name));
    ready(b, &rt, &mut app, &file);
    assert!(!app.window_rows(1).is_empty(), "the file is over it");
    // it does something else now
    let task = format!("look for {SECRET}");
    let rows = [
        agent("one", "Claude", &json!({"since": 10.0, "task": task})),
        agent("three", "Gemini", &json!({"since": 20.0, "task": task})),
    ];
    let rows = json!({"instance": "i1", "version": 2, "rows": rows, "others": []});
    at.stub.answer("agents/rows", rows);
    let ids = json!({"kind": "agents", "ids": ["one", "three"]});
    at.stub.push(&json!({"event": "bus/change", "data": {
        "store": "agents", "instance_id": "i1", "version": 2, "delta": ids}}));
    until(b, &rt, &mut app, |app| strip(app, &task));
    ends(b, app);
    assert!(files_with(b, &at.places(), SECRET).is_empty());
});

run!(
    the_panel_opens_a_conversation_where_you_left_it,
    |b, rt, at| {
        let mut app = at.with(b, &rt, &["a.txt"]);
        until(b, &rt, &mut app, |app| there(app, "agents"));
        command(&mut app, b, "agent.focus");
        reads_talk(b, &rt, &mut app);
        let seen = lines_shown(&app);
        killed(b, app);
        at.stub.answer("agents/talk/open", hundred_lines(2));
        let mut app = at.open(b, &rt);
        until(b, &rt, &mut app, |app| there(app, "agents"));
        command(&mut app, b, "agent.focus");
        command(&mut app, b, "agent.open");
        until(b, &rt, &mut app, |app| lines_shown(app) == seen);
        let draft = |app: &App| {
            let all = ["one", "three"].iter().filter_map(|s| app.agents_draft(s));
            all.collect::<String>()
        };
        until(b, &rt, &mut app, |app| draft(app) == SECRET);
        drop(app);
    }
);

run!(a_page_of_the_guide_comes_back, |b, rt, at| {
    let mut app = at.with(b, &rt, &["a.txt"]);
    let page = smidja::Ref::Buffer {
        id: "guide:codex".to_owned(),
        name: "Guide: Codex (read only)".to_owned(),
    };
    let opened = app.intent(1, |d, w| {
        let (how, by) = (smidja::How::Pin, smidja::Origin::User);
        d.open(w, page, how, smidja::OpenOpts::default(), by)
    });
    opened.unwrap();
    lifts(&mut app, b);
    let rows = app.window_rows(1);
    assert!(!rows.is_empty());
    ends(b, app);
    let mut app = at.open(b, &rt);
    until(b, &rt, &mut app, |app| app.window_rows(1) == rows);
    assert!(app.window_text(1).contains("Guide: Codex (read only)"));
    drop(app);
});

// ---- any order of events

/// What a restart must bring back.
fn same(whole: &Whole) -> (Vec<skra::places::Window>, Vec<skra::places::Away>) {
    (whole.windows.clone(), whole.away.clone())
}

/// Each window and each tab is there one time.
fn is_sound(whole: &Whole) {
    let away = whole
        .away
        .iter()
        .flat_map(|a| &a.windows)
        .map(|c| &c.window);
    let mut tabs = Vec::new();
    for w in whole.windows.iter().chain(away) {
        tabs.extend(w.inside.tabs().map(|t| t.no.0));
    }
    let all = tabs.len();
    tabs.sort_unstable();
    tabs.dedup();
    assert_eq!(tabs.len(), all, "a tab is there two times: {whole:#?}");
    let open: Vec<WindowNo> = whole.windows.iter().map(|w| w.no).collect();
    assert_eq!(open.len(), 1, "{open:?}");
}

/// One life of a user with one folder.
struct Life<'a> {
    b: &'a saman::Blocking,
    rt: &'a saman::Executor,
    at: &'a Home,
    rng: Rng,
    /// What was on the disk after each event of the run.
    written: Vec<Whole>,
    turns: i32,
}

impl Life<'_> {
    /// No file is on its way, and the start is good.
    fn rests(&self, app: &mut App) {
        let files: Vec<PathBuf> = ["one", "two"]
            .iter()
            .flat_map(|p| ["a.txt", "b.txt", "c.txt"].map(|n| self.at.file(p, n)))
            .collect();
        until(self.b, self.rt, app, |app| {
            let loads = |p: &PathBuf| app.pane_state(p) == Some("loading") || app.is_reading(p);
            let there = app.project().is_some();
            there
                && !files.iter().any(loads)
                && app.places_now().tries == 0
                && app.saves_pending() == 0
        });
    }

    fn event(&mut self, app: &mut App) {
        let b = self.b;
        self.turns += 1;
        let project = app.project().map(|p| p.root().to_path_buf()).unwrap();
        let name = ["a.txt", "b.txt", "c.txt"][self.rng.below(3)];
        let file = project.join(name);
        match self.rng.below(10) {
            0 | 1 => {
                app.pin_file_tab(1, &file).unwrap();
            }
            2 if app.pane_state(&file).is_some() => {
                // a file that shows in no tab has none to close
                drop(app.close_file_tab(1, &file));
            }
            3 if app.pane_state(&file) == Some("ready") => drop(app.split_file_tab(1, &file)),
            4 | 5 => goto(app, b, 1 + self.rng.below(290) as u64),
            6 => types(app, b, "z"),
            7 => {
                let other = ["one", "two"][self.rng.below(2)];
                app.open_now(b, &self.at.root(other)).unwrap();
            }
            8 => {
                // the disk refuses, and takes it again
                let places = self.at.places();
                skra::refuse_writes_under(&places, Some(ErrorKind::StorageFull));
                common::configure(app, 1, (1200 + self.turns, 800));
                common::turn(app, b, 1);
                assert!(app.flush_places(b));
                skra::refuse_writes_under(&places, None);
                common::configure(app, 1, (1100 + self.turns, 800));
            }
            9 => {
                command(app, b, "agent.focus");
                until(b, self.rt, app, |app| {
                    app.agents_reads(1) || there(app, "agents")
                });
                reads_talk(b, self.rt, app);
            }
            _ => {}
        }
        common::turn(app, b, 1);
        self.rests(app);
        app.keep_unsaved(b).unwrap();
        assert!(app.flush_places(b));
        let now = app.places_now();
        is_sound(&now);
        self.written.push(now);
    }

    /// One act that is written as one group.
    fn one_group(&mut self, app: &mut App) {
        let b = self.b;
        self.turns += 1;
        if self.rng.below(2) == 0 {
            goto(app, b, 1 + self.rng.below(290) as u64);
        } else {
            common::configure(app, 1, (1100 + self.turns, 800));
            common::turn(app, b, 1);
        }
        assert!(app.flush_places(b));
        self.written.push(app.places_now());
    }

    /// The editor ends in some way, and another one starts.
    fn again(&mut self, mut app: App) -> App {
        let b = self.b;
        // what came from the hub since the last event is known too
        lifts(&mut app, b);
        assert!(app.flush_places(b));
        self.written.push(app.places_now());
        let files = self.at.bytes(b);
        let was = app.places_now();
        let way = self.rng.below(4);
        match way {
            0 => ends(b, app),
            1 => killed(b, app),
            2 => {
                let gone = Record::new(ShellEvent::Disconnected, 0, 0);
                app.step(gone).unwrap();
                over(b, app);
            }
            _ => {
                // the last write is cut
                let grown = common_file(&files, || {
                    self.one_group(&mut app);
                    self.at.bytes(b)
                });
                app.keep_unsaved(b).unwrap();
                drop(app);
                if let Some((path, bytes, from)) = grown {
                    let cut = from + self.rng.below(bytes.len() - from);
                    eitri::fs::write(b, &path, &bytes[..cut]).unwrap();
                }
            }
        }
        let mut app = self.at.open(b, self.rt);
        let now = app.places_now();
        is_sound(&now);
        if way < 3 {
            assert_eq!(same(&now), same(&was), "after the end {way}");
        } else {
            let known = self.written.iter().any(|w| same(w) == same(&now));
            assert!(known, "a state that never was: {now:#?}");
        }
        assert!(now.windows[0].inside.tabs().all(|t| !t.held));
        self.rests(&mut app);
        assert!(app.flush_places(b));
        self.written = vec![app.places_now()];
        app
    }
}

/// The file that STEP made longer, its bytes after it, and how long it was. None: STEP made another file.
fn common_file(
    before: &[(PathBuf, Vec<u8>)],
    step: impl FnOnce() -> Vec<(PathBuf, Vec<u8>)>,
) -> Option<(PathBuf, Vec<u8>, usize)> {
    let after = step();
    let (path, bytes) = after.into_iter().next_back()?;
    let from = before.iter().find(|f| f.0 == path)?.1.len();
    (bytes.len() > from).then_some((path, bytes, from))
}

fn a_life(seed: u64) {
    saman::entry(|b| {
        // a test that fails shows it
        annall::err_line(&format!("seed {seed}"));
        let rt = pool();
        let temp = tempfile::tempdir().unwrap();
        let at = Home::new(b, &rt, temp.path());
        let mut app = at.with(b, &rt, &["a.txt"]);
        let mut life = Life {
            b,
            rt: &rt,
            at: &at,
            rng: Rng::new(seed),
            written: Vec::new(),
            turns: 0,
        };
        life.rests(&mut app);
        assert!(app.flush_places(b));
        life.written.push(app.places_now());
        for _ in 0..5 {
            for _ in 0..1 + life.rng.below(6) {
                life.event(&mut app);
            }
            app = life.again(app);
        }
        // a second start with no event between has the same state
        ends(b, app);
        let app = at.open(b, &rt);
        let one = app.places_now();
        ends(b, app);
        let app = at.open(b, &rt);
        assert_eq!(same(&app.places_now()), same(&one));
        drop(app);
        assert!(
            files_with(b, &at.places(), SECRET).is_empty(),
            "seed {seed}"
        );
        drop((at, rt));
    })
    .unwrap();
}

macro_rules! lives {
    ($($name:ident: $seeds:expr),* $(,)?) => {
        $(
            #[test]
            fn $name() {
                for seed in $seeds {
                    a_life(seed);
                }
            }
        )*
    };
}

lives! {
    any_life_comes_back_part_0: 0..6,
    any_life_comes_back_part_1: 6..12,
    any_life_comes_back_part_2: 12..18,
    any_life_comes_back_part_3: 18..24,
}

run!(no_text_is_in_the_places, |b, rt, at| {
    let mut app = at.with(b, &rt, &["a.txt"]);
    // in a text, on the clipboard, in a search of the palette and as a closed tab's text
    common::type_keys(&mut app, b, 1, SECRET);
    keys(&mut app, b, &["shift+home", "ctrl+c"]);
    command(&mut app, b, "clipboard.open");
    common::type_keys(&mut app, b, 1, SECRET);
    common::turn(&mut app, b, 1);
    keys(&mut app, b, &["escape", "f1"]);
    common::type_keys(&mut app, b, 1, SECRET);
    keys(&mut app, b, &["escape"]);
    app.close_file_tab(1, &at.file("one", "a.txt")).unwrap();
    common::turn(&mut app, b, 1);
    ends(b, app);
    assert!(files_with(b, &at.places(), "a.txt").len() == 1);
    assert!(files_with(b, &at.places(), SECRET).is_empty());
    let mode = |p: PathBuf| eitri::fs::metadata(b, p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(at.places()), 0o700);
    let files = at.bytes(b);
    assert!(files.into_iter().all(|(p, _)| mode(p) == 0o600));
});

// Proves: the gate of a start opens after the disk has its try, and a file waits for it.
run!(
    no_file_is_read_before_the_try_is_on_the_disk,
    |b, rt, at| {
        let app = at.with(b, &rt, &["a.txt"]);
        ends(b, app);
        let file = at.file("one", "a.txt");
        let (path, _) = at.bytes(b).pop().expect("a file of places");
        let next = path.with_file_name(format!("{:08}.new", number_of(&path) + 1));
        let gate = Arc::new(eitri::fs::disk::slow(&next));
        let mut app = at.open(b, &rt);
        gate.reached();
        common::turn(&mut app, b, 1);
        assert_ne!(app.pane_state(&file), Some("ready"));
        assert!(app.window_rows(1).is_empty());
        // another file, which the start does not read, is read meanwhile: a read that did not wait had as long
        shows(b, &rt, &mut app, &at.file("one", "c.txt"));
        assert_ne!(app.pane_state(&file), Some("ready"));
        gate.release();
        ready(b, &rt, &mut app, &file);
        drop(app);
    }
);

/// The number in the name of the places file PATH.
fn number_of(path: &Path) -> u64 {
    let name = path.file_stem().and_then(|s| s.to_str());
    name.and_then(|s| s.parse().ok()).expect("a number")
}
