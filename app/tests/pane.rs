//! The place of a tab (`drgnx::pane`): a file's text with line numbers, or why there is none. test-pattern: real socket
//! (the stub hub of `erindi::stub`); the files are real ones in a temp folder.

use drgnx::frame::{App, Changed};
use mynd::LpRect;
use serde_json::json;

use crate::common;
use crate::explorer::{Wire, app_at, listing, pool, told_listed, until, woken};
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

/// Waits (one bound) until the table has an answer for PATH, each message handled and drawn as the run loop does it,
/// then draws.
pub(crate) fn read_done(b: &saman::Blocking, rt: &saman::Executor, app: &mut App, path: &Path) {
    until_app(b, rt, app, |app| {
        !matches!(app.pane_state(path), None | Some("loading"))
    });
    common::draw(app, b, 1);
}

/// An editor that was started with the file NAME of bytes TEXT, drawn once; the file's path. GONE: the file is deleted
/// after the editor knows its project and before its tab opens.
pub(crate) fn started(
    b: &saman::Blocking,
    rt: &saman::Executor,
    dir: &Path,
    file: (&str, &[u8], bool),
) -> (Wire, App, PathBuf) {
    started_holding(b, rt, dir, file, &[])
}

/// [`started`] with a stub that holds the methods HELD too from its start: the editor may ask them in its first turns,
/// before the test says a word.
pub(crate) fn started_holding(
    b: &saman::Blocking,
    rt: &saman::Executor,
    dir: &Path,
    (name, text, gone): (&str, &[u8], bool),
    held: &[&str],
) -> (Wire, App, PathBuf) {
    let stub = Wire::start(rt);
    stub.hold("explorer/list");
    for method in held {
        stub.hold(method);
    }
    let root = dir.join("proj");
    eitri::fs::create_dir_all(b, &root).unwrap();
    let root = eitri::fs::canonicalize(b, root).unwrap();
    let file = root.join(name);
    eitri::fs::write(b, &file, text).unwrap();
    let mut app = app_at(b, rt, dir, stub.socket());
    common::configure(&mut app, 1, (1440, 900));
    app.open_now(b, &file).unwrap();
    if gone {
        eitri::fs::remove_file(b, &file).unwrap();
    }
    app.open_named_file(1).unwrap();
    common::draw(&mut app, b, 1);
    (stub, app, file)
}

/// A file whose parse is past its limit of time (the clock is the test's, so no real time is waited for it): the status
/// bar says that the language has no colour, and one notice says why.
#[test]
fn the_status_bar_says_that_a_file_past_its_parse_time_has_no_colour() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        stund::install(std::sync::Arc::new(clock.clone()));
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        // the shell grammar takes near a minute over this
        let text = "<".repeat(100_000);
        let (stub, mut app, _file) = started(b, &rt, dir.path(), ("x.sh", text.as_bytes(), false));
        // the check sets both: the lock and the libraries of the built-in grammars
        let lock = stig::var("DRGNX_PACK_LOCK").expect("DRGNX_PACK_LOCK");
        let grammars = stig::var("DRGNX_PACK_GRAMMARS").expect("DRGNX_PACK_GRAMMARS");
        app.load_grammars_from(lock.into(), grammars.into())
            .unwrap();
        skuld::wait_until("the status bar says no colour", 60, || {
            clock.advance(std::time::Duration::from_secs(2));
            app.poll_hub_told(b).unwrap();
            common::draw(&mut app, b, 1);
            app.window_text(1).contains("no colour").then_some(())
        });
        drop((stub, app));
        stund::uninstall();
    })
    .unwrap();
}

/// An open file is of the language that names it from the moment the set names it, and of none when the set does so no
/// more: the status bar follows both.
#[test]
fn an_open_file_follows_a_language_that_comes_and_goes() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let release = dir.path().join("release");
        let text = skald::builtin::download_texts(&release).join("zed");
        eitri::fs::create_dir_all(b, &text).unwrap();
        eitri::fs::write(
            b,
            text.join("extension.toml"),
            "schema = 1\nid = \"zed\"\nname = \"Zed notes\"\nversion = \"1\"\nlicense = \"MIT\"\n\
             [parts]\nlanguage = \"pack.toml\"\n",
        )
        .unwrap();
        eitri::fs::write(
            b,
            text.join("pack.toml"),
            "schema = 1\nsummary = \"s\"\n[files]\nextensions = [\"zz\"]\n",
        )
        .unwrap();
        let (data, config) = (dir.path().join("data"), dir.path().join("config"));
        let with = skald::builtin::read_set(b, &data, &config, Some(&release));
        let without = skald::builtin::read_set(b, &data, &config, None);
        let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.zz", b"one\n", false));
        read_done(b, &rt, &mut app, &file);
        common::draw(&mut app, b, 1);
        assert!(
            app.window_text(1).contains("Plain text"),
            "{}",
            app.window_text(1)
        );
        app.take_languages_for_test(std::sync::Arc::new(with));
        common::draw(&mut app, b, 1);
        assert!(
            app.window_text(1).contains("Zed notes"),
            "{}",
            app.window_text(1)
        );
        app.take_languages_for_test(std::sync::Arc::new(without));
        common::draw(&mut app, b, 1);
        assert!(
            app.window_text(1).contains("Plain text"),
            "{}",
            app.window_text(1)
        );
        drop((stub, app, rt));
    })
    .unwrap();
}

/// The texts inside the card NTH of window WINDOW, in reading order: the Explorer's card is the first, then the centre's
/// groups.
fn said_in_card(app: &mut App, window: u64, nth: usize) -> Vec<String> {
    let card = app.cards(window)[nth];
    app.window_boxes(window)
        .into_iter()
        .filter(|x| {
            x.kind == "text"
                && x.rect.x.0 >= card.x.0
                && x.rect.x.0 < card.x.0 + card.w.0
                && x.rect.y.0 >= card.y.0
                && x.rect.y.0 < card.y.0 + card.h.0
        })
        .map(|x| x.text)
        .collect()
}

/// Card NTH of window WINDOW has a breadcrumb that says the folder YES, and none that says a folder of NO.
fn crumbs_are(app: &mut App, window: u64, nth: usize, yes: &str, no: &[&str]) {
    let said = said_in_card(app, window, nth);
    assert!(
        said.iter().any(|t| t == yes),
        "card {nth} has no {yes}: {said:?}"
    );
    assert!(
        !said.iter().any(|t| no.contains(&t.as_str())),
        "card {nth} says the folder of another: {said:?}"
    );
}

/// The tops of the files' views of window WINDOW, one for each group.
fn view_tops(app: &mut App, window: u64) -> Vec<f32> {
    app.window_boxes(window)
        .into_iter()
        .filter(|x| x.kind == "view")
        .map(|x| x.rect.y.0)
        .collect()
}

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

/// The centre cards of window WINDOW (by their number, the Explorer's is 0) that draw the line of the group worked in last
/// on a tab: an accent line 2 px high at scale 1. Sizes the window again, so that all of it is drawn.
fn marked_cards(app: &mut App, b: &saman::Blocking, window: u64) -> Vec<usize> {
    let accent = mot::Theme::builtin()
        .into_iter()
        .find(|t| t.name() == "dark")
        .expect("the theme")
        .colour(mot::Token::Accent)
        .to_argb();
    let mut marks = Vec::new();
    for size in [(1440, 901), (1440, 900)] {
        common::configure(app, window, size);
        marks.clear();
        while let Some(frame) = app.commit(b) {
            let prims = frame
                .layers
                .iter()
                .filter(|c| c.kind == glitnir::layer::LayerKind::Content)
                .filter_map(|c| c.scene.as_ref())
                .flat_map(|s| s.layers.iter().flat_map(|l| l.prims.iter()));
            if frame.window == window {
                marks.extend(prims.filter_map(|p| match p {
                    glitnir::prim::Prim::Quad { rect, fill, .. }
                        if *fill == accent && rect.h == 2 && rect.w > 20 =>
                    {
                        Some(rect.x)
                    }
                    _ => None,
                }));
            }
            common::shown(app, frame.window);
        }
    }
    let cards = app.cards(window);
    marks
        .into_iter()
        .map(|x| {
            cards
                .iter()
                .position(|c| (x as f32) >= c.x.0 && (x as f32) < c.x.0 + c.w.0)
                .expect("the line is in a card")
        })
        .collect()
}

/// The box of the tab NAME in a tab strip of window WINDOW (a row 34 px high), and the strip's: of the leftmost strip that
/// has it. A file's name is in other places too (the breadcrumbs), so a tab is found by its strip.
pub(crate) fn tab_in_strip(
    app: &mut App,
    b: &saman::Blocking,
    window: u64,
    name: &str,
) -> (LpRect, LpRect) {
    common::draw(app, b, window);
    let all = app.window_boxes(window);
    let strip_of = |x: &mynd::BoxFact| {
        std::iter::successors(x.parent, |p| all.iter().find(|y| y.id == *p)?.parent)
            .filter_map(|p| all.iter().find(|y| y.id == p))
            .find(|y| y.kind == "row" && (y.rect.h.0 - 34.0).abs() < 0.5)
            .map(|y| y.rect)
    };
    all.iter()
        .filter(|x| x.kind == "text" && x.text == name)
        .filter_map(|x| Some((x.rect, strip_of(x)?)))
        .min_by(|a, b| a.1.x.0.total_cmp(&b.1.x.0))
        .unwrap_or_else(|| panic!("window {window} has no tab {name}"))
}

/// The middle of R.
fn mid(r: LpRect) -> (f32, f32) {
    (r.x.0 + r.w.0 / 2.0, r.y.0 + r.h.0 / 2.0)
}

/// A click on the tab NAME in its strip.
pub(crate) fn click_tab(app: &mut App, b: &saman::Blocking, window: u64, name: &str) {
    let (tab, _) = tab_in_strip(app, b, window, name);
    common::click(app, b, window, mid(tab));
}

/// Clicks the text WORD as window WINDOW draws it now.
pub(crate) fn click_word(app: &mut App, b: &saman::Blocking, window: u64, word: &str) {
    common::draw(app, b, window);
    let at = app
        .window_boxes(window)
        .into_iter()
        .find(|x| x.kind == "text" && x.text == word)
        .unwrap_or_else(|| panic!("window {window} has no {word}"))
        .rect;
    common::click(
        app,
        b,
        window,
        (at.x.0 + at.w.0 / 2.0, at.y.0 + at.h.0 / 2.0),
    );
}

tests! {

fn a_file_that_the_editor_is_started_with_opens_in_a_tab_and_shows_its_text(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let text = b"fn main() {\n    let x = 1;\n}\n";
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("main.rs", text, false));
    read_done(b, &rt, &mut app, &file);
    assert_eq!(app.pane_state(&file), Some("ready"));
    // the empty place after the last newline is not a line
    assert_eq!(app.window_rows(1), ["fn main() {", "    let x = 1;", "}"]);
    (stub, app, rt)
}

// Proves: with two windows, a file that is opened from the second one shows in that window's pane and leaves the first
// one's; the open and the draw of its place make no file call on the thread that draws, nor does a scroll of the text.
fn an_open_from_a_window_shows_in_its_own_pane_and_reads_nothing_on_the_frame_thread(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("main.rs", b"fn main() {}\n", false));
    read_done(b, &rt, &mut app, &file);
    let other = file.with_file_name("other.rs");
    eitri::fs::write(b, &other, b"fn other() {}\n").unwrap();
    app.add_window(2, (1440, 900), 120);
    common::configure(&mut app, 2, (1440, 900));
    common::draw(&mut app, b, 2);
    let read = common::calls_here(b, &other, || {
        app.pin_file_tab(2, &other).unwrap();
        common::draw(&mut app, b, 2);
    });
    assert!(!read, "the open of a file read it on the frame thread");
    until_app(b, &rt, &mut app, |app| app.pane_state(&other) == Some("ready"));
    common::draw(&mut app, b, 1);
    common::draw(&mut app, b, 2);
    assert_eq!(app.window_rows(2), ["fn other() {}"]);
    assert_eq!(app.window_rows(1), ["fn main() {}"]);
    let read = common::calls_here(b, &other, || {
        app.run_id(b, 2, "view.bottom", serde_json::Value::Null);
        common::draw(&mut app, b, 2);
    });
    assert!(!read, "a scroll read the file on the frame thread");
    (stub, app, rt)
}

// Proves: with the focus of window 2 outside the centre (the Explorer's dock), a view command of that window, its status
// bar and its read-only notice are of its own file; window 1 keeps its place.
fn a_view_command_acts_on_the_file_of_its_own_window(b) {
    use smidja::{FocusTarget, Origin, Region};
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    // a file that is not UTF-8 is read only
    let lines = |word: &str| {
        let mut text: Vec<u8> = (0..200).flat_map(|i| format!("{word} {i}\n").into_bytes()).collect();
        text.extend(b"\xe9\n");
        text
    };
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("one.txt", &lines("one"), false));
    read_done(b, &rt, &mut app, &file);
    let two = file.with_file_name("two.txt");
    eitri::fs::write(b, &two, lines("two")).unwrap();
    app.add_window(2, (1440, 900), 120);
    common::configure(&mut app, 2, (1440, 900));
    app.pin_file_tab(2, &two).unwrap();
    until_app(b, &rt, &mut app, |app| app.pane_state(&two) == Some("ready"));
    common::draw(&mut app, b, 1);
    common::draw(&mut app, b, 2);
    let away = |app: &mut App, window| {
        app.intent(window, |d, w| {
            d.focus(w, FocusTarget::Region(Region::Left), Origin::User)
        })
        .expect("the Explorer's dock takes the focus");
    };
    away(&mut app, 2);
    app.run_id(b, 2, "view.goto-line", serde_json::json!({ "line": 100 }));
    common::draw(&mut app, b, 1);
    common::draw(&mut app, b, 2);
    assert!(app.window_text(2).contains("Ln 100, Col 1"), "{}", app.window_text(2));
    assert!(app.window_text(1).contains("Ln 1, Col 1"), "{}", app.window_text(1));
    let first = app.window_rows(1);
    assert_eq!(first[0], "one 0");
    let before = app.window_rows(2);
    app.run_id(b, 2, "view.page-down", serde_json::Value::Null);
    common::draw(&mut app, b, 2);
    common::draw(&mut app, b, 1);
    assert_ne!(app.window_rows(2), before);
    assert_eq!(app.window_rows(1), first, "window 2's scroll moved window 1");
    // an edit key in each window's view says it once for each window's tab
    for window in [2, 1] {
        common::click(&mut app, b, window, (700.0, 300.0));
        common::draw(&mut app, b, window);
        away(&mut app, window);
        common::type_keys(&mut app, b, window, "x");
    }
    let said = app.notices().window(0, 50).entries;
    let read_only = said
        .iter()
        .filter(|e| e.notice.title == "This file is read only")
        .count();
    assert_eq!(read_only, 2, "{said:?}");
    (stub, app, rt)
}

// Proves: in a split window with the focus in the Explorer's dock, the status bar, the breadcrumb and "Go to line" are of
// the group the user worked in last, not of the first group.
fn a_split_window_keeps_to_the_group_worked_in_last(b) {
    use smidja::{FocusTarget, Origin, Region};
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let lines = |word: &str| (0..200).map(|i| format!("{word} {i}\n")).collect::<String>();
    let (stub, mut app, file) =
        started(b, &rt, dir.path(), ("one.txt", lines("one").as_bytes(), false));
    read_done(b, &rt, &mut app, &file);
    let two = file.with_file_name("inner").join("two.txt");
    eitri::fs::create_dir_all(b, two.parent().unwrap()).unwrap();
    eitri::fs::write(b, &two, lines("two")).unwrap();
    // the split's new group, on the right, is the one worked in: the second file opens in it
    app.split_file_tab(1, &file).unwrap();
    app.pin_file_tab(1, &two).unwrap();
    until_app(b, &rt, &mut app, |app| app.pane_state(&two) == Some("ready"));
    common::draw(&mut app, b, 1);
    app.intent(1, |d, w| {
        d.focus(w, FocusTarget::Region(Region::Left), Origin::User)
    })
    .expect("the Explorer's dock takes the focus");
    app.run_id(b, 1, "view.goto-line", serde_json::json!({ "line": 100 }));
    common::draw(&mut app, b, 1);
    let said = app.window_text(1);
    assert!(said.contains("Ln 100, Col 1"), "{said}");
    assert!(said.contains("inner"), "the breadcrumb is not of the second group's file: {said}");
    let rows = app.window_rows(1);
    assert!(rows.contains(&"one 0".to_owned()), "the first group scrolled: {rows:?}");
    assert!(rows.contains(&"two 99".to_owned()), "{rows:?}");
    (stub, app, rt)
}

// Proves: each group that shows a file has the breadcrumb of its own file, whatever has the focus, so that the first row
// of text of two groups stands at one height; a tab that changes in a group changes that group's breadcrumb only; a
// second window has its own.
fn each_group_has_the_breadcrumb_of_its_own_file(b) {
    use smidja::{FocusTarget, How, OpenOpts, Origin, Ref, Region};
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.txt", b"a\n", false));
    read_done(b, &rt, &mut app, &file);
    let root = file.parent().unwrap().to_path_buf();
    let [one, two, three, four] = ["deep", "inner", "other", "far"].map(|folder| {
        let path = root.join(folder).join(format!("{folder}.txt"));
        eitri::fs::create_dir_all(b, path.parent().unwrap()).unwrap();
        eitri::fs::write(b, &path, "text\n").unwrap();
        path
    });
    app.split_file_tab(1, &file).unwrap();
    app.pin_file_tab(1, &two).unwrap();
    read_done(b, &rt, &mut app, &two);
    let groups = app.group_ids(1);
    let focus = |app: &mut App, to: FocusTarget| {
        app.intent(1, |d, w| d.focus(w, to, Origin::User))
            .expect("the focus moves");
    };
    focus(&mut app, FocusTarget::Group(groups[0]));
    app.pin_file_tab(1, &one).unwrap();
    read_done(b, &rt, &mut app, &one);
    let tops = |app: &mut App| {
        let tops = view_tops(app, 1);
        assert_eq!(tops.len(), 2, "{tops:?}");
        assert_eq!(tops[0], tops[1], "the text of the two groups stands at two heights");
        tops[0]
    };
    crumbs_are(&mut app, 1, 1, "deep", &["inner"]);
    crumbs_are(&mut app, 1, 2, "inner", &["deep"]);
    let top = tops(&mut app);
    focus(&mut app, FocusTarget::Region(Region::Left));
    common::draw(&mut app, b, 1);
    crumbs_are(&mut app, 1, 1, "deep", &["inner"]);
    crumbs_are(&mut app, 1, 2, "inner", &["deep"]);
    assert_eq!(tops(&mut app), top);

    // another tab comes to show in the group that has no focus
    focus(&mut app, FocusTarget::Group(groups[0]));
    let path = three.to_str().unwrap().to_owned();
    app.intent(1, |d, w| {
        let opts = OpenOpts {
            group: Some(groups[1]),
            focus: Some(false),
            ..OpenOpts::default()
        };
        d.open(w, Ref::File { path, at: None }, How::Pin, opts, Origin::User)
    })
    .expect("the file opens");
    read_done(b, &rt, &mut app, &three);
    crumbs_are(&mut app, 1, 1, "deep", &["inner", "other"]);
    crumbs_are(&mut app, 1, 2, "other", &["deep", "inner"]);
    assert_eq!(tops(&mut app), top);

    app.add_window(2, (1440, 900), 120);
    common::configure(&mut app, 2, (1440, 900));
    app.pin_file_tab(2, &four).unwrap();
    read_done(b, &rt, &mut app, &four);
    common::draw(&mut app, b, 2);
    crumbs_are(&mut app, 2, 1, "far", &["deep", "other"]);
    crumbs_are(&mut app, 1, 1, "deep", &["far"]);
    crumbs_are(&mut app, 1, 2, "other", &["far"]);
    (stub, app, rt)
}

// Proves: a window that shows no file does nothing to another window's: a view command there is refused, and its status
// bar names no line.
fn a_window_with_no_file_does_nothing_to_another(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let text: String = (0..200).map(|i| format!("one {i}\n")).collect();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("one.txt", text.as_bytes(), false));
    read_done(b, &rt, &mut app, &file);
    app.add_window(2, (1440, 900), 120);
    common::configure(&mut app, 2, (1440, 900));
    common::draw(&mut app, b, 2);
    common::draw(&mut app, b, 1);
    app.run_id(b, 2, "view.bottom", serde_json::Value::Null);
    common::draw(&mut app, b, 1);
    common::draw(&mut app, b, 2);
    assert_eq!(app.window_rows(1)[0], "one 0");
    assert!(app.window_text(1).contains("Ln 1, Col 1"), "{}", app.window_text(1));
    assert!(!app.window_text(2).contains("Ln 1"), "{}", app.window_text(2));
    (stub, app, rt)
}

fn a_file_that_cannot_be_read_says_why(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("gone.rs", b"x", true));
    read_done(b, &rt, &mut app, &file);
    assert_eq!(app.pane_state(&file), Some("failed"));
    assert!(app.window_rows(1).is_empty());
    assert!(app.window_text(1).contains("The file is not there."), "{}", app.window_text(1));
    (stub, app, rt)
}

// A file whose name is not UTF-8, on disk. This proves that quick open, a click on its Explorer row and a click on its
// tab each show the text of that file in the pane, that its row is the selected one while it shows, and that its tab
// is crossed out when it is deleted.
fn a_file_whose_name_is_not_utf8_shows_its_text_from_quick_open_its_row_and_its_tab(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let mut stub = Wire::start(&rt);
    let root = dir.path().join("proj");
    eitri::fs::create_dir_all(b, &root).unwrap();
    let root = eitri::fs::canonicalize(b, root).unwrap();
    let odd = root.join(std::ffi::OsStr::from_bytes(b"f\xe9.txt"));
    let other = root.join("other.txt");
    eitri::fs::write(b, &odd, "odd text\n").unwrap();
    eitri::fs::write(b, &other, "other text\n").unwrap();
    stub.answer("explorer/list", listing(&["f\u{0}E9.txt", "other.txt"]));
    stub.hold("search/files");
    let mut app = app_at(b, &rt, dir.path(), stub.socket());
    common::configure(&mut app, 1, (1440, 900));
    assert!(common::draw(&mut app, b, 1), "the first frame");
    app.open_now(b, &root).unwrap();
    common::draw(&mut app, b, 1);
    rt.drive(told_listed(b, &mut app));
    let name = "f\u{FFFD}.txt";

    // quick open: the hub lists nothing, so the rows are the files that the Explorer holds
    common::press(&mut app, b, 1, "palette.quick-open", None);
    let asked = rt.drive(until(&mut stub, "search/files"));
    stub.push(&json!({"id": asked["id"], "error": {"code": "internal", "message": "no"}}));
    until_app(b, &rt, &mut app, |app| app.palette_text(1).contains("could not list"));
    let enter = lykill::KeyEvent::plain(lykill::KeyCode::Named(lykill::Named::Enter));
    common::key(&mut app, b, 1, enter);
    assert_eq!(app.palette_mode(1), None, "{:?}", app.palette_lines());
    read_done(b, &rt, &mut app, &odd);
    assert_eq!(app.window_rows(1), ["odd text"]);
    assert_eq!(app.selected_explorer_row(1).as_deref(), Some(name));

    // its row, after its tab was closed
    app.close_file_tab(1, &odd).unwrap();
    assert_eq!(app.pane_state(&odd), None);
    common::draw(&mut app, b, 1);
    let row = common::middle(&mut app, 1, name);
    common::click(&mut app, b, 1, row);
    read_done(b, &rt, &mut app, &odd);
    assert_eq!(app.window_rows(1), ["odd text"]);

    // its tab, after another file showed
    app.pin_file_tab(1, &other).unwrap();
    read_done(b, &rt, &mut app, &other);
    assert_eq!(app.window_rows(1), ["other text"]);
    // the Explorer's row says the name too: the tab is the block in the editor's card
    let editor = *app.cards(1).get(1).expect("the editor card");
    let tab = app
        .window_boxes(1)
        .into_iter()
        .find(|x| x.text == name && x.rect.x.0 >= editor.x.0)
        .expect("the tab of the file")
        .rect;
    common::click(&mut app, b, 1, (tab.x.0 + tab.w.0 / 2.0, tab.y.0 + tab.h.0 / 2.0));
    rows_are(b, &rt, &mut app, &["odd text"]);

    // a second window opens it from its Explorer: it shows and is marked there, and window 1 stays
    app.pin_file_tab(1, &other).unwrap();
    common::draw(&mut app, b, 1);
    assert_eq!(app.window_rows(1), ["other text"]);
    app.add_window(2, (1440, 900), 120);
    common::configure(&mut app, 2, (1440, 900));
    common::draw(&mut app, b, 2);
    let row = common::middle(&mut app, 2, name);
    common::click(&mut app, b, 2, row);
    common::draw(&mut app, b, 2);
    assert_eq!(app.window_rows(2), ["odd text"]);
    assert_eq!(app.selected_explorer_row(2).as_deref(), Some(name));
    // the row, the tab and the breadcrumb say the name
    assert!(app.window_text(2).matches(name).count() >= 3, "{}", app.window_text(2));
    assert_eq!(app.window_rows(1), ["other text"]);
    assert_eq!(app.selected_explorer_row(1).as_deref(), Some("other.txt"));

    // its tab in each of the two windows
    eitri::fs::remove_file(b, &odd).unwrap();
    until_app(b, &rt, &mut app, |app| app.crossed_out_tabs() == [name, name]);
    (stub, app, rt)
}

fn a_file_that_is_not_text_says_so_and_shows_no_text(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.bin", b"a\0b", false));
    read_done(b, &rt, &mut app, &file);
    assert_eq!(app.pane_state(&file), Some("failed"));
    assert!(app.window_rows(1).is_empty());
    assert!(app.window_text(1).contains("This file is not text."), "{}", app.window_text(1));
    (stub, app, rt)
}

fn the_keys_scroll_the_file_and_the_status_bar_says_its_words(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let text: String = (0..200).map(|i| format!("    let x{i} = {i};\n")).collect();
    let (stub, mut app, file) =
        started(b, &rt, dir.path(), ("long.rs", text.as_bytes(), false));
    read_done(b, &rt, &mut app, &file);
    let said = app.window_text(1);
    for word in ["Ln 1, Col 1", "Spaces 4", "UTF-8", "LF", "Rust"] {
        assert!(said.contains(word), "no {word}: {said}");
    }
    let press = |app: &mut App, name, ctrl| {
        let ev = lykill::KeyEvent {
            ctrl,
            ..lykill::KeyEvent::plain(lykill::KeyCode::Named(name))
        };
        common::key(app, b, 1, ev);
        common::draw(app, b, 1);
        app.window_rows(1)
    };
    assert_eq!(press(&mut app, lykill::Named::Down, true)[0], "    let x1 = 1;");
    assert_eq!(press(&mut app, lykill::Named::Up, true)[0], "    let x0 = 0;");
    assert_ne!(press(&mut app, lykill::Named::PageDown, false)[0], "    let x1 = 1;");
    let end = press(&mut app, lykill::Named::End, true);
    assert_eq!(end.last().map(String::as_str), Some("    let x199 = 199;"));
    app.run_id(b, 1, "view.goto-line", serde_json::json!({ "line": 100 }));
    common::draw(&mut app, b, 1);
    assert!(app.window_text(1).contains("Ln 100, Col 1"), "{}", app.window_text(1));
    assert!(app.window_rows(1).contains(&"    let x99 = 99;".to_owned()));
    (stub, app, rt)
}

// Proves: `M-<` and `M->` of the emacs profile, as the shell gives them (the sign that the layout made, with Alt, and
// with Shift where the layout needs it), show the end and the start of the file.
fn the_emacs_top_and_bottom_keys_work_as_the_shell_gives_them(b) {
    use skel::event::{KeyEv, NHSHELL_MOD_ALT, NHSHELL_MOD_SHIFT, Record, ShellEvent};
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let text: String = (0..200).map(|i| format!("line {i}\n")).collect();
    let (stub, mut app, file) =
        started(b, &rt, dir.path(), ("long.txt", text.as_bytes(), false));
    read_done(b, &rt, &mut app, &file);
    app.use_profile("emacs").unwrap();
    let press = |app: &mut App, keysym, mods| {
        let ev = KeyEv {
            keysym,
            mods,
            pressed: 1,
            ..KeyEv::default()
        };
        app.step(Record::new(ShellEvent::Key(ev), 1, 0))
            .expect("the key");
        common::turn(app, b, 1);
        common::draw(app, b, 1);
        app.window_rows(1)
    };
    let end = press(&mut app, 0x3e, NHSHELL_MOD_ALT | NHSHELL_MOD_SHIFT);
    assert_eq!(end.last().map(String::as_str), Some("line 199"), "{end:?}");
    // a layout with `<` on a key of its own gives it with no Shift
    let start = press(&mut app, 0x3c, NHSHELL_MOD_ALT);
    assert_eq!(start.first().map(String::as_str), Some("line 0"), "{start:?}");
    (stub, app, rt)
}

fn an_edit_key_in_a_view_says_that_the_file_is_read_only_once(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) =
        started(b, &rt, dir.path(), ("a.rs", b"fn a() {}\n// \xe9\n", false));
    read_done(b, &rt, &mut app, &file);
    common::click(&mut app, b, 1, (700.0, 300.0));
    common::draw(&mut app, b, 1);
    common::type_keys(&mut app, b, 1, "xy");
    common::draw(&mut app, b, 1);
    // a notice is in the notices' own document, not in the window's: the store is read. Two keys make one notice
    let said = app.notices().window(0, 50).entries;
    let read_only = said
        .iter()
        .filter(|e| e.notice.title == "This file is read only")
        .count();
    assert_eq!(read_only, 1, "{said:?}");
    assert_eq!(app.window_rows(1)[0], "fn a() {}");
    (stub, app, rt)
}

fn ctrl_g_asks_for_a_line_and_enter_goes_to_it(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let text: String = (0..200).map(|i| format!("line {i}\n")).collect();
    let (stub, mut app, file) =
        started(b, &rt, dir.path(), ("long.txt", text.as_bytes(), false));
    read_done(b, &rt, &mut app, &file);
    let ask = |app: &mut App| {
        let ev = lykill::KeyEvent {
            ctrl: true,
            ..lykill::KeyEvent::ch('g')
        };
        common::key(app, b, 1, ev);
        common::draw(app, b, 1);
    };
    let enter = lykill::KeyEvent::plain(lykill::KeyCode::Named(lykill::Named::Enter));
    ask(&mut app);
    let asked = app.palette_text(1);
    assert!(asked.contains("Type the number of a line."), "{asked}");
    common::type_keys(&mut app, b, 1, "150");
    common::draw(&mut app, b, 1);
    assert!(app.palette_text(1).contains("Go to line 150"), "{}", app.palette_text(1));
    common::key(&mut app, b, 1, enter);
    common::draw(&mut app, b, 1);
    assert!(app.window_text(1).contains("Ln 150, Col 1"), "{}", app.window_text(1));
    // past the end it is the last line, the empty one after the last newline
    ask(&mut app);
    common::type_keys(&mut app, b, 1, "9999");
    common::draw(&mut app, b, 1);
    common::key(&mut app, b, 1, enter);
    common::draw(&mut app, b, 1);
    assert!(app.window_text(1).contains("Ln 201, Col 1"), "{}", app.window_text(1));
    // no number, no row
    ask(&mut app);
    common::type_keys(&mut app, b, 1, "0");
    common::draw(&mut app, b, 1);
    assert!(!app.palette_text(1).contains("Go to line"), "{}", app.palette_text(1));
    (stub, app, rt)
}

fn a_click_in_the_text_puts_the_focus_in_the_view(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.rs", b"fn a() {}\n", false));
    read_done(b, &rt, &mut app, &file);
    common::click(&mut app, b, 1, (700.0, 300.0));
    common::draw(&mut app, b, 1);
    assert!(app.view_has_focus(1), "the click did not reach the view");
    (stub, app, rt)
}

fn a_deleted_file_is_crossed_out_in_its_tab_until_it_is_back(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.txt", b"one\n", false));
    read_done(b, &rt, &mut app, &file);
    assert!(app.crossed_out_tabs().is_empty());
    eitri::fs::remove_file(b, &file).unwrap();
    said(b, &rt, &mut app, "was deleted. The editor shows the last text that it read.");
    assert_eq!(app.crossed_out_tabs(), ["a.txt"]);
    let entries = app.notices().window(0, 50).entries;
    let about = entries.iter().find(|e| e.notice.title == "a.txt was deleted").expect("a notice");
    assert_eq!(about.notice.level, tidindi::Level::Warning);
    eitri::replace_file(b, &file, b"two\n").unwrap();
    rows_are(b, &rt, &mut app, &["two"]);
    assert!(app.crossed_out_tabs().is_empty(), "the file is back");
    assert!(notices(&app).is_empty(), "the file is back: nothing is left to say");
    (stub, app, rt)
}

fn the_notice_stands_at_the_lower_right_of_the_editor_and_its_button_dismisses_it(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.txt", b"one\n", false));
    read_done(b, &rt, &mut app, &file);
    eitri::fs::remove_file(b, &file).unwrap();
    said(b, &rt, &mut app, "was deleted. The editor shows the last text that it read.");
    // the stack holds this notice alone: a second one would stand under it
    let posted: Vec<_> = app
        .notices()
        .window(0, 50)
        .entries
        .into_iter()
        .map(|e| (e.notice.source, e.notice.title, e.notice.text))
        .collect();
    assert_eq!(posted.len(), 1, "{posted:?}");
    // the cards are the Explorer's, the editor's and the agents'
    let editor = *app.cards(1).get(1).expect("the editor card");
    let boxes = app.notice_boxes(1);
    let card = boxes.iter().find(|x| x.kind == "card").expect("the notice's card").rect;
    let right = card.x.0 + card.w.0;
    let bottom = card.y.0 + card.h.0;
    assert!((right - (editor.x.0 + editor.w.0 - 16.0)).abs() <= 1.0, "right edge {right}, editor {editor:?}");
    // above the status bar (24 px)
    assert!((bottom - (900.0 - 24.0 - 16.0)).abs() <= 1.0, "lower edge {bottom}");
    assert!((card.w.0 - 380.0).abs() <= 1.0, "width {}", card.w.0);
    // an icon button's box says its label; the icon is its mark
    let close = boxes
        .iter()
        .find(|x| x.kind == "button" && x.text == "Dismiss")
        .expect("the close button")
        .rect;
    common::click(&mut app, b, 1, (close.x.0 + close.w.0 / 2.0, close.y.0 + close.h.0 / 2.0));
    assert!(app.notices().is_empty(), "the close button dismisses the notice");
    (stub, app, rt)
}

// Proves: the second line of a notice is set in the size of the approved picture (12 px, on lines of 16; the caption
// size that it had stands on lines of 15).
fn a_notices_second_line_has_the_size_of_the_approved_picture(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.txt", b"one\n", false));
    read_done(b, &rt, &mut app, &file);
    eitri::fs::remove_file(b, &file).unwrap();
    said(b, &rt, &mut app, "was deleted.");
    let text = app.notices().window(0, 50).entries[0].notice.text.clone();
    let boxes = app.notice_boxes(1);
    let line = boxes
        .iter()
        .find(|x| x.kind == "text" && x.text == text)
        .expect("the notice's text")
        .rect;
    assert_eq!(line.h.0 % 16.0, 0.0, "{line:?}");
    (stub, app, rt)
}

// Proves: a notice whose words need many lines shows all of them, and its card still ends above the status bar.
fn a_notice_with_a_long_path_shows_all_of_it(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.txt", b"one\n", false));
    read_done(b, &rt, &mut app, &file);
    let text = format!("It is kept in {}", "/a-folder-with-a-long-name".repeat(8));
    app.notices().post(tidindi::Notice {
        source: "editor".into(),
        title: "A text is kept".into(),
        text: text.clone(),
        ..tidindi::Notice::default()
    });
    common::draw(&mut app, b, 1);
    let boxes = app.notice_boxes(1);
    let words = boxes.iter().find(|x| x.kind == "text" && x.text == text).expect("the words").rect;
    assert!(words.h.0 >= 5.0 * 16.0, "{words:?}");
    let card = boxes.iter().find(|x| x.kind == "card").expect("the notice's card").rect;
    let bottom = card.y.0 + card.h.0;
    assert!((bottom - (900.0 - 24.0 - 16.0)).abs() <= 1.0, "lower edge {bottom}");
    (stub, app, rt)
}

fn a_file_changed_on_disk_is_read_again_and_a_deleted_one_keeps_its_text(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.txt", b"one\n", false));
    read_done(b, &rt, &mut app, &file);
    eitri::fs::write(b, &file, "two\n").unwrap();
    rows_are(b, &rt, &mut app, &["two"]);
    eitri::fs::remove_file(b, &file).unwrap();
    said(b, &rt, &mut app, "was deleted. The editor shows the last text that it read.");
    assert_eq!(app.window_rows(1), ["two"]);
    eitri::fs::write(b, &file, "three\n").unwrap();
    rows_are(b, &rt, &mut app, &["three"]);
    (stub, app, rt)
}

fn a_file_cut_short_under_the_view_is_read_again_with_a_notice(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let text = "line\n".repeat(20_000);
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.txt", text.as_bytes(), false));
    read_done(b, &rt, &mut app, &file);
    eitri::fs::write_in_place(b, &file, b"short\n").unwrap();
    rows_are(b, &rt, &mut app, &["short"]);
    said(b, &rt, &mut app, "The file is shorter now.");
    assert_eq!(
        notices(&app),
        one_notice("a.txt", "The file is shorter now. It was read again.")
    );
    (stub, app, rt)
}

fn a_link_to_a_file_opens_and_its_tab_keeps_its_own_name(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("real.txt", b"behind\n", false));
    read_done(b, &rt, &mut app, &file);
    let link = file.with_file_name("link.txt");
    eitri::fs::symlink(b, &file, &link).unwrap();
    app.pin_file_tab(1, &link).unwrap();
    read_done(b, &rt, &mut app, &link);
    assert_eq!(app.pane_state(&link), Some("ready"), "{}", app.window_text(1));
    assert_eq!(app.window_rows(1), ["behind"]);
    assert!(app.window_text(1).contains("link.txt"), "{}", app.window_text(1));
    (stub, app, rt)
}

fn links_that_go_in_a_circle_say_so(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.txt", b"a\n", false));
    read_done(b, &rt, &mut app, &file);
    let (one, two) = (file.with_file_name("one"), file.with_file_name("two"));
    eitri::fs::symlink(b, &two, &one).unwrap();
    eitri::fs::symlink(b, &one, &two).unwrap();
    app.pin_file_tab(1, &one).unwrap();
    read_done(b, &rt, &mut app, &one);
    assert!(
        app.window_text(1).contains("The path has too many levels of links."),
        "{}",
        app.window_text(1)
    );
    (stub, app, rt)
}

fn the_65th_file_opens_as_the_first_one_does(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("0.txt", b"0\n", false));
    read_done(b, &rt, &mut app, &file);
    for i in 1..=65 {
        let next = file.with_file_name(format!("{i}.txt"));
        eitri::fs::write(b, &next, format!("{i}\n")).unwrap();
        app.pin_file_tab(1, &next).unwrap();
        read_done(b, &rt, &mut app, &next);
        assert_eq!(app.pane_state(&next), Some("ready"), "file {i}");
    }
    assert_eq!(app.window_rows(1), ["65"]);
    (stub, app, rt)
}

fn a_reload_that_fails_keeps_the_last_text(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.txt", b"good\n", false));
    read_done(b, &rt, &mut app, &file);
    eitri::replace_file(b, &file, b"a\0b").unwrap();
    said(b, &rt, &mut app, "This file is not text. The editor shows the last text that it read.");
    assert_eq!(
        notices(&app),
        one_notice(
            "a.txt could not be read",
            "This file is not text. The editor shows the last text that it read."
        )
    );
    assert_eq!(app.window_rows(1), ["good"]);
    assert_eq!(app.pane_state(&file), Some("ready"));
    eitri::replace_file(b, &file, b"better\n").unwrap();
    rows_are(b, &rt, &mut app, &["better"]);
    assert!(notices(&app).is_empty(), "the read went well: nothing is left to say");
    (stub, app, rt)
}

fn a_folder_that_is_removed_and_made_again_is_watched_again(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.txt", b"one\n", false));
    read_done(b, &rt, &mut app, &file);
    let sub = file.with_file_name("sub");
    eitri::fs::create_dir(b, &sub).unwrap();
    let inner = sub.join("b.txt");
    eitri::fs::write(b, &inner, "first\n").unwrap();
    app.pin_file_tab(1, &inner).unwrap();
    read_done(b, &rt, &mut app, &inner);
    eitri::fs::remove_dir_all(b, &sub).unwrap();
    said(b, &rt, &mut app, "was deleted. The editor shows the last text that it read.");
    eitri::fs::create_dir(b, &sub).unwrap();
    eitri::fs::write(b, &inner, "second\n").unwrap();
    rows_are(b, &rt, &mut app, &["second"]);
    (stub, app, rt)
}

fn a_read_that_the_file_keeps_changing_under_ends_with_a_reason(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.txt", b"a\n", false));
    for _ in 0..10 {
        app.conflict_a_read(&file);
    }
    common::draw(&mut app, b, 1);
    assert_eq!(app.pane_state(&file), Some("failed"));
    assert!(
        app.window_text(1).contains("The file changes too fast to be read."),
        "{}",
        app.window_text(1)
    );
    // the view says why: no notice says it too
    assert!(notices(&app).is_empty(), "{:?}", notices(&app));
    (stub, app, rt)
}

fn a_text_that_cannot_be_read_again_says_so_in_one_notice(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.txt", b"a\n", false));
    read_done(b, &rt, &mut app, &file);
    // a change that is heard starts a read; its answer may come in the same turn, then the file is changed again
    for i in 0..20 {
        eitri::replace_file(b, &file, format!("{i}\n").as_bytes()).unwrap();
        rt.drive(stund::timeout(std::time::Duration::from_secs(10), woken(&app)))
            .expect("the write was not heard");
        app.poll_hub_told(b).unwrap();
        if app.is_reading(&file) {
            break;
        }
    }
    assert!(app.is_reading(&file), "no read runs");
    for _ in 0..10 {
        app.conflict_a_read(&file);
    }
    assert_eq!(app.pane_state(&file), Some("ready"), "the text stays");
    assert_eq!(
        notices(&app),
        one_notice(
            "a.txt could not be read",
            "The file changes too fast to be read. The editor shows the last text that it read."
        )
    );
    (stub, app, rt)
}

fn a_file_that_changes_all_the_time_is_read_a_few_times_only(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.txt", b"0\n", false));
    read_done(b, &rt, &mut app, &file);
    let before = app.pane_reads();
    for i in 1..=20 {
        eitri::fs::write_in_place(b, &file, format!("{i}\n").as_bytes()).unwrap();
        // each write is heard before the next one is made
        rt.drive(stund::timeout(std::time::Duration::from_secs(10), woken(&app)))
            .expect("the write was not heard");
        app.poll_hub_told(b).unwrap();
    }
    assert!(app.pane_reads() - before <= 6, "{} reads", app.pane_reads() - before);
    rows_are(b, &rt, &mut app, &["20"]);
    assert!(notices(&app).is_empty(), "the last read went well: nothing is left to say");
    (stub, app, rt)
}

fn a_tab_that_closes_while_its_file_is_read_takes_no_answer(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.txt", b"a\n", false));
    let stop = app.pane_stop(&file).expect("the file is read");
    app.close_file_tab(1, &file).unwrap();
    assert!(stop.is_cancelled(), "the read of a closed tab goes on");
    common::draw(&mut app, b, 1);
    // the answer of the read that ran comes now, or its thread ended without one
    let next = file.with_file_name("b.txt");
    eitri::fs::write(b, &next, "b\n").unwrap();
    app.pin_file_tab(1, &next).unwrap();
    read_done(b, &rt, &mut app, &next);
    assert_eq!(app.pane_state(&file), None);
    assert_eq!(app.window_rows(1), ["b"]);
    (stub, app, rt)
}

fn a_preview_tab_that_changes_its_file_during_a_read_shows_the_new_one(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.txt", b"a\n", false));
    read_done(b, &rt, &mut app, &file);
    let (one, two) = (file.with_file_name("one.txt"), file.with_file_name("two.txt"));
    eitri::fs::write(b, &one, "one\n").unwrap();
    eitri::fs::write(b, &two, "two\n").unwrap();
    app.preview_file_tab(1, &one).unwrap();
    app.preview_file_tab(1, &two).unwrap();
    read_done(b, &rt, &mut app, &two);
    assert_eq!(app.window_rows(1), ["two"]);
    assert_eq!(app.pane_state(&one), None);
    (stub, app, rt)
}

fn a_large_file_shows_its_start_and_then_its_whole(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.txt", b"a\n", false));
    read_done(b, &rt, &mut app, &file);
    app.set_mapped_above(16);
    let big = file.with_file_name("big.txt");
    let text: String = (0..5_000).map(|i| format!("line {i}\n")).collect();
    eitri::fs::write(b, &big, &text).unwrap();
    app.pin_file_tab(1, &big).unwrap();
    read_done(b, &rt, &mut app, &big);
    // the start of the file shows before its whole: a line past the start is there when the whole is
    until_app(b, &rt, &mut app, |app| !app.is_reading(&big));
    common::draw(&mut app, b, 1);
    app.run_id(b, 1, "view.goto-line", serde_json::json!({ "line": 5000 }));
    common::draw(&mut app, b, 1);
    let rows = app.window_rows(1);
    assert!(rows.contains(&"line 4999".to_owned()), "{rows:?}");
    (stub, app, rt)
}

fn a_file_read_before_the_grammars_came_is_told_why_it_has_no_colour(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.rs", b"fn a() {}\n", false));
    read_done(b, &rt, &mut app, &file);
    let too_large = |app: &App| {
        let entries = app.notices().window(0, 50).entries;
        entries
            .iter()
            .filter(|e| e.notice.text.contains("too large for syntax colours"))
            .count()
    };
    assert_eq!(too_large(&app), 0);
    app.colour_now(skald::registry::Grammars::default(), 1).unwrap();
    common::draw(&mut app, b, 1);
    assert_eq!(too_large(&app), 1);
    assert_eq!(
        notices(&app),
        one_notice("a.rs", "This file is too large for syntax colours.")
    );
    (stub, app, rt)
}

fn a_closed_file_is_given_to_the_one_that_drops_it_elsewhere(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.txt", b"a\n", false));
    read_done(b, &rt, &mut app, &file);
    let (tx, rx) = std::sync::mpsc::channel();
    app.set_closer(move |held| {
        saman::delivered(tx.send(held), "the test");
    });
    app.close_file_tab(1, &file).unwrap();
    assert!(rx.try_recv().is_ok(), "the closed file was let go on this thread");
    (stub, app, rt)
}

fn two_tabs_of_one_file_show_the_new_text_after_a_reload(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.txt", b"one\n", false));
    read_done(b, &rt, &mut app, &file);
    app.split_file_tab(1, &file).unwrap();
    common::draw(&mut app, b, 1);
    assert_eq!(app.window_rows(1), ["one", "one"]);
    eitri::fs::write(b, &file, "two\n").unwrap();
    rows_are(b, &rt, &mut app, &["two", "two"]);
    (stub, app, rt)
}

fn a_jump_past_the_start_of_a_large_file_lands_when_the_whole_is_there(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file, release) = half_read(b, &rt, dir.path());
    goto(b, &mut app, 5000);
    assert!(!app.window_text(1).contains("Ln 5000,"), "the whole is held back");
    release.wait();
    until_app(b, &rt, &mut app, |app| !app.is_reading(&file));
    common::draw(&mut app, b, 1);
    let rows = app.window_rows(1);
    assert!(rows.contains(&"line 4999".to_owned()), "{rows:?}");
    assert!(app.window_text(1).contains("Ln 5000, Col 1"), "{}", app.window_text(1));
    (stub, app, rt)
}

fn a_view_that_was_scrolled_after_a_jump_stays_when_the_whole_is_there(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file, release) = half_read(b, &rt, dir.path());
    goto(b, &mut app, 5000);
    app.run_id(b, 1, "view.scroll-up", serde_json::json!({}));
    common::draw(&mut app, b, 1);
    let before = app.window_rows(1);
    release.wait();
    until_app(b, &rt, &mut app, |app| !app.is_reading(&file));
    common::draw(&mut app, b, 1);
    // the start of a file ends with a whole line: no row of it changes, and the view does not move
    let after = app.window_rows(1);
    assert!(before.len() > 30, "{before:?}");
    assert_eq!(after.get(..before.len()), Some(before.as_slice()), "{after:?}");
    (stub, app, rt)
}

// Proves: with two groups or more in a window, the active tab of the group worked in last has the line, also when the
// focus is in the Explorer; one group alone has none; each window has its own.
fn the_group_worked_in_last_has_a_line_on_its_tab_in_each_window(b) {
    use smidja::{FocusTarget, Origin, Region};
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("a.txt", b"a\n", false));
    read_done(b, &rt, &mut app, &file);
    let other = file.parent().unwrap().join("b.txt");
    eitri::fs::write(b, &other, "b\n").unwrap();
    assert_eq!(marked_cards(&mut app, b, 1), Vec::<usize>::new(), "one group alone");
    app.split_file_tab(1, &file).unwrap();
    app.pin_file_tab(1, &other).unwrap();
    read_done(b, &rt, &mut app, &other);
    let groups = app.group_ids(1);
    let focus = |app: &mut App, to: FocusTarget| {
        app.intent(1, |d, w| d.focus(w, to, Origin::User))
            .expect("the focus moves");
    };
    focus(&mut app, FocusTarget::Group(groups[0]));
    assert_eq!(marked_cards(&mut app, b, 1), [1]);
    focus(&mut app, FocusTarget::Region(Region::Left));
    assert_eq!(marked_cards(&mut app, b, 1), [1], "the focus left the groups");
    focus(&mut app, FocusTarget::Group(groups[1]));
    assert_eq!(marked_cards(&mut app, b, 1), [2]);

    app.add_window(2, (1440, 900), 120);
    common::configure(&mut app, 2, (1440, 900));
    app.pin_file_tab(2, &file).unwrap();
    assert_eq!(marked_cards(&mut app, b, 2), Vec::<usize>::new(), "one group alone");
    assert_eq!(marked_cards(&mut app, b, 1), [2], "another window");
    (stub, app, rt)
}

// Proves: a file whose read has no answer yet says so in its tab's place, in each window that shows it, with "Try again",
// which starts a new read, and "Cancel", which closes the tab of that window only.
fn a_file_that_is_still_read_says_so_and_can_be_tried_again_or_cancelled(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    // no answer is taken: the read stays on its way
    let (stub, mut app, file) = started(b, &rt, dir.path(), ("slow.txt", b"slow\n", false));
    let waits = format!("Waiting for {}", file.display());
    let says = |app: &mut App, b: &saman::Blocking, window: u64| {
        common::draw(app, b, window);
        let said = app.window_boxes(window);
        let has = |word: &str| said.iter().any(|x| x.kind == "text" && x.text == word);
        assert_eq!(has(&waits), has("Try again"));
        assert_eq!(has(&waits), has("Cancel"));
        has(&waits)
    };
    assert!(says(&mut app, b, 1), "the place says nothing");
    app.add_window(2, (1440, 900), 120);
    common::configure(&mut app, 2, (1440, 900));
    app.pin_file_tab(2, &file).unwrap();
    assert!(says(&mut app, b, 2), "the second window says nothing");

    let reads = app.pane_reads();
    click_word(&mut app, b, 1, "Try again");
    assert_eq!(app.pane_reads(), reads + 1, "no new read");
    assert!(says(&mut app, b, 1));

    click_word(&mut app, b, 1, "Cancel");
    assert!(!says(&mut app, b, 1), "the tab is still there");
    assert!(says(&mut app, b, 2), "the other window lost its tab");
    read_done(b, &rt, &mut app, &file);
    common::draw(&mut app, b, 2);
    assert!(!says(&mut app, b, 2), "after the answer");
    (stub, app, rt)
}


// Proves: each "Try again" on a file whose read hangs starts a read of its own and abandons the one before.
fn each_try_again_starts_a_read_and_abandons_the_one_before(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, small) = started(b, &rt, dir.path(), ("a.txt", b"a\n", false));
    read_done(b, &rt, &mut app, &small);
    let file = small.with_file_name("hung.txt");
    eitri::fs::write(b, &file, b"hung\n").unwrap();
    let gate = eitri::fs::disk::slow(&file);
    app.pin_file_tab(1, &file).unwrap();
    gate.reached();
    let (reads, abandoned) = (app.pane_reads(), app.looks_now().1);
    for _ in 0..3 {
        click_word(&mut app, b, 1, "Try again");
    }
    assert_eq!(app.pane_reads(), reads + 3, "a click started no read");
    assert_eq!(app.looks_now().1, abandoned + 3);
    gate.release();
    read_done(b, &rt, &mut app, &file);
    assert_eq!(app.pane_state(&file), Some("ready"));
    (stub, app, rt)
}

// Proves: while a file is read, the words of the status bar keep their room, so no other part of the bar moves; the two
// lines of the wait stand 21 px apart; the icons of the bar are 14 px.
fn the_status_bar_keeps_its_room_while_a_file_is_read(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, small) = started(b, &rt, dir.path(), ("a.txt", b"a\n", false));
    read_done(b, &rt, &mut app, &small);
    let bar = |app: &mut App| {
        common::draw(app, b, 1);
        let all = app.window_boxes(1);
        let low = all.iter().map(|x| x.rect.y.0 + x.rect.h.0).fold(0.0, f32::max) - 24.0;
        all.into_iter()
            .filter(|x| x.rect.y.0 >= low && (x.kind == "text" || x.kind == "icon"))
            .map(|x| (x.kind, x.text, x.rect))
            .collect::<Vec<_>>()
    };
    let read = bar(&mut app);
    assert!(read.iter().any(|(_, t, _)| t == "UTF-8"), "{read:?}");
    for (kind, name, rect) in &read {
        if *kind == "icon" {
            assert_eq!((rect.w.0, rect.h.0), (14.0, 14.0), "the icon {name}");
        }
    }

    let file = small.with_file_name("hung.txt");
    eitri::fs::write(b, &file, b"hung\n").unwrap();
    let gate = eitri::fs::disk::slow(&file);
    app.pin_file_tab(1, &file).unwrap();
    gate.reached();
    let frame = app.commit(b).expect("a frame for the new tab");
    common::shown(&mut app, frame.window);
    assert_eq!(bar(&mut app), read, "a part of the status bar moved");

    let all = app.window_boxes(1);
    let middle = |start: &str| {
        let x = all
            .iter()
            .find(|x| x.kind == "text" && x.text.starts_with(start))
            .unwrap_or_else(|| panic!("no {start}"));
        x.rect.y.0 + x.rect.h.0 / 2.0
    };
    assert_eq!(middle("Try again") - middle("Waiting for"), 21.0);
    gate.release();
    read_done(b, &rt, &mut app, &file);
    (stub, app, rt)
}

// Proves: the words of a wait show only after a frame that was drawn after the ask: a read that answers at once never
// flashes "Waiting for".
fn a_wait_is_said_after_the_first_frame_of_the_ask_is_shown(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, small) = started(b, &rt, dir.path(), ("a.txt", b"a\n", false));
    read_done(b, &rt, &mut app, &small);
    let file = small.with_file_name("hung.txt");
    eitri::fs::write(b, &file, b"hung\n").unwrap();
    let gate = eitri::fs::disk::slow(&file);
    app.pin_file_tab(1, &file).unwrap();
    gate.reached();
    let says = |app: &mut App| app.window_boxes(1).iter().any(|x| x.text == "Try again");
    let frame = app.commit(b).expect("a frame for the new tab");
    assert!(!says(&mut app), "said before the first frame of the ask was shown");
    common::shown(&mut app, frame.window);
    let words = app.commit(b).expect("no frame with the words");
    assert!(says(&mut app), "not said after the frame");
    common::shown(&mut app, words.window);
    gate.release();
    read_done(b, &rt, &mut app, &file);
    (stub, app, rt)
}

// Proves: a tab that moves to another window while its wait is not said yet says it after a frame of that window.
fn a_tab_that_moves_says_its_wait_in_the_window_that_has_it(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, small) = started(b, &rt, dir.path(), ("a.txt", b"a\n", false));
    read_done(b, &rt, &mut app, &small);
    app.add_window(2, (1440, 900), 120);
    common::configure(&mut app, 2, (1440, 900));
    common::draw(&mut app, b, 2);
    let file = small.with_file_name("hung.txt");
    eitri::fs::write(b, &file, b"hung\n").unwrap();
    let gate = eitri::fs::disk::slow(&file);
    app.pin_file_tab(1, &file).unwrap();
    gate.reached();
    let tab = app
        .intent(1, |d, w| {
            Ok(d.active_group(w)
                .and_then(|g| d.group(g))
                .and_then(|g| g.active))
        })
        .unwrap()
        .expect("the new tab");
    let there = app
        .intent(2, |d, w| Ok(d.active_group(w)))
        .unwrap()
        .expect("a group in window 2");
    app.intent(1, |d, _| {
        d.move_tab(tab, smidja::MoveTarget::Group(there), smidja::Origin::User)
    })
    .unwrap();
    // only window 2 shows frames: window 1 has no say any more
    loop {
        let mut shown = false;
        while let Some(frame) = app.commit(b) {
            if frame.window == 2 {
                common::shown(&mut app, 2);
                shown = true;
            }
        }
        if !shown {
            break;
        }
    }
    assert!(
        app.window_boxes(2).iter().any(|x| x.text == "Try again"),
        "window 2 does not say the wait"
    );
    gate.release();
    (stub, app, rt)
}

// Proves: after a rebuild of the tab strip the focus is on the tab it was on, never on another one: a later Enter does
// what the focused tab does, and nothing when that tab is gone.
fn the_focus_stays_on_its_tab_when_the_strip_is_built_again(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, a) = started(b, &rt, dir.path(), ("a.txt", b"a\n", false));
    read_done(b, &rt, &mut app, &a);
    let (bee, sea) = (a.with_file_name("b.txt"), a.with_file_name("c.txt"));
    eitri::fs::write(b, &bee, "b\n").unwrap();
    eitri::fs::write(b, &sea, "c\n").unwrap();
    for file in [&bee, &sea] {
        app.pin_file_tab(1, file).unwrap();
        read_done(b, &rt, &mut app, file);
    }
    app.pin_file_tab(1, &a).unwrap();
    app.add_window(2, (1440, 900), 120);
    common::configure(&mut app, 2, (1440, 900));
    for file in [&a, &bee] {
        app.pin_file_tab(2, file).unwrap();
    }
    common::draw(&mut app, b, 2);
    let enter = |app: &mut App, b: &saman::Blocking, window: u64| {
        common::draw(app, b, window);
        let enter = lykill::KeyCode::Named(lykill::Named::Enter);
        common::key(app, b, window, lykill::KeyEvent::plain(enter));
        common::draw(app, b, window);
        app.window_rows(window)
    };

    // tab 3 of 3: the click shows it, and the strip is built again
    click_tab(&mut app, b, 1, "c.txt");
    assert_eq!(enter(&mut app, b, 1), ["c"], "Enter went to another tab");

    // an event that changes a mark of another tab
    eitri::fs::remove_file(b, &bee).unwrap();
    rt.drive(stund::timeout(
        std::time::Duration::from_secs(10),
        woken(&app),
    ))
    .expect("the delete was not heard");
    app.poll_hub_told(b).unwrap();
    assert_eq!(enter(&mut app, b, 1), ["c"], "after an event");

    // the other window's tab has its own focus
    click_tab(&mut app, b, 2, "a.txt");
    assert_eq!(enter(&mut app, b, 2), ["a"], "window 2");
    click_tab(&mut app, b, 1, "c.txt");

    // the dock changes its width
    app.intent(1, |d, w| {
        d.resize(w, smidja::Region::Left, 300, smidja::Origin::User)
    })
    .unwrap();
    assert_eq!(enter(&mut app, b, 1), ["c"], "after a resize of the dock");

    // another tab closes
    app.close_file_tab(1, &a).unwrap();
    assert_eq!(enter(&mut app, b, 1), ["c"], "after another tab closed");

    // a split: the tab with the focus stays where it is
    app.split_file_tab(1, &sea).unwrap();
    enter(&mut app, b, 1);
    assert_eq!(app.keys_in(1), Some((sea.clone(), true)), "after a split");

    // the focused tab closes: the text that shows then has the keys, so Enter makes a line in it
    app.pin_file_tab(2, &bee).unwrap();
    app.pin_file_tab(2, &sea).unwrap();
    app.pin_file_tab(2, &a).unwrap();
    app.pin_file_tab(2, &bee).unwrap();
    click_tab(&mut app, b, 2, "c.txt");
    app.close_file_tab(2, &sea).unwrap();
    common::draw(&mut app, b, 2);
    assert!(app.keys_in(2).is_some_and(|(_, text)| text), "no text has the keys");
    let mut shown = app.window_rows(2);
    shown.insert(0, String::new());
    assert_eq!(enter(&mut app, b, 2), shown, "Enter went to another tab");
    (stub, app, rt)
}

// Proves: a command that takes away the part with the keys says where they go (the text of the tab that is current then,
// in its own window only); a change that no command of the user made leaves them nowhere, and Tab starts at the active
// group.
fn a_command_that_takes_the_focused_part_says_where_the_keys_go(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, a) = started(b, &rt, dir.path(), ("a.txt", b"a\n", false));
    read_done(b, &rt, &mut app, &a);
    let (bee, sea) = (a.with_file_name("b.txt"), a.with_file_name("c.txt"));
    eitri::fs::write(b, &bee, "b\n").unwrap();
    eitri::fs::write(b, &sea, "c\n").unwrap();
    for file in [&bee, &sea] {
        app.pin_file_tab(1, file).unwrap();
        read_done(b, &rt, &mut app, file);
    }
    app.add_window(2, (1440, 900), 120);
    common::configure(&mut app, 2, (1440, 900));
    app.pin_file_tab(2, &a).unwrap();
    common::draw(&mut app, b, 2);
    click_tab(&mut app, b, 2, "a.txt");
    common::draw(&mut app, b, 2);
    let other = app.keys_in(2);
    assert_eq!(other, Some((a.clone(), false)));
    let keys = |app: &mut App, b: &saman::Blocking| {
        common::draw(app, b, 1);
        common::draw(app, b, 2);
        assert_eq!(app.keys_in(2), other, "the other window's keys moved");
        app.keys_in(1)
    };

    // a split moves the current tab into the new group: its text has the keys
    click_tab(&mut app, b, 1, "b.txt");
    app.split_file_tab(1, &bee).unwrap();
    assert_eq!(keys(&mut app, b), Some((bee.clone(), true)), "after a split");
    // a tab without the keys closes: the keys stay
    app.close_file_tab(1, &a).unwrap();
    assert_eq!(keys(&mut app, b), Some((bee.clone(), true)));
    // the last tab of a group that has the keys closes: the active group's text
    click_tab(&mut app, b, 1, "b.txt");
    assert_eq!(keys(&mut app, b), Some((bee.clone(), false)));
    app.close_file_tab(1, &bee).unwrap();
    assert_eq!(keys(&mut app, b), Some((sea.clone(), true)), "after a group");

    // a tab that closes by no command of the user: nowhere, and Tab starts at the active group
    app.pin_file_tab(1, &a).unwrap();
    common::draw(&mut app, b, 1);
    click_tab(&mut app, b, 1, "a.txt");
    app.intent(1, |d, w| {
        let Some(tab) = d.active_tab(w) else {
            return Ok(());
        };
        d.close(tab, smidja::Origin::User).map(|_| ())
    })
    .unwrap();
    assert_eq!(keys(&mut app, b), None, "an event moved the keys");
    let tab = lykill::KeyCode::Named(lykill::Named::Tab);
    common::key(&mut app, b, 1, lykill::KeyEvent::plain(tab));
    assert_eq!(keys(&mut app, b), Some((sea.clone(), true)), "after Tab");

    // "Cancel" of a file that is still read: the text of the tab before it
    let hung = a.with_file_name("hung.txt");
    eitri::fs::write(b, &hung, "hung\n").unwrap();
    let gate = eitri::fs::disk::slow(&hung);
    app.pin_file_tab(1, &hung).unwrap();
    gate.reached();
    common::draw(&mut app, b, 1);
    click_word(&mut app, b, 1, "Cancel");
    assert_eq!(keys(&mut app, b), Some((sea.clone(), true)), "after Cancel");
    gate.release();

    // the last tab of the only group: no text, no keys
    app.close_file_tab(1, &sea).unwrap();
    assert_eq!(keys(&mut app, b), None);
    (stub, app, rt)
}

// Proves: a drag of a split divider, a drop of a tab into another group and the markup beside move the blocks of a text
// that has the keys, and it keeps them; the other window's keys do not move.
fn a_drag_and_the_markup_beside_leave_the_keys_on_their_text(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, a) = started(b, &rt, dir.path(), ("a.txt", b"a\n", false));
    read_done(b, &rt, &mut app, &a);
    app.start_chrome(b, drgnx::chrome::Mode::Overrides(dir.path().join("chrome")))
        .unwrap();
    let (bee, sea) = (a.with_file_name("b.txt"), a.with_file_name("c.txt"));
    eitri::fs::write(b, &bee, "b\n").unwrap();
    eitri::fs::write(b, &sea, "c\n").unwrap();
    app.pin_file_tab(1, &bee).unwrap();
    read_done(b, &rt, &mut app, &bee);
    app.split_file_tab(1, &bee).unwrap();
    app.pin_file_tab(1, &sea).unwrap();
    read_done(b, &rt, &mut app, &sea);
    app.add_window(2, (1440, 900), 120);
    common::configure(&mut app, 2, (1440, 900));
    app.pin_file_tab(2, &a).unwrap();
    click_tab(&mut app, b, 2, "a.txt");
    common::draw(&mut app, b, 2);
    let other = app.keys_in(2);
    assert_eq!(other, Some((a.clone(), false)));
    let keys = |app: &mut App, b: &saman::Blocking| {
        common::draw(app, b, 1);
        common::draw(app, b, 2);
        assert_eq!(app.keys_in(2), other, "the other window's keys moved");
        app.keys_in(1)
    };

    // the card of the group whose strip has the tab NAME (a strip is only as wide as its tabs: the cards say where the
    // divider is)
    let card = |app: &mut App, b: &saman::Blocking, name: &str| {
        let at = mid(tab_in_strip(app, b, 1, name).0);
        let holds = |c: &LpRect| {
            c.x.0 <= at.0 && at.0 < c.x.0 + c.w.0 && c.y.0 <= at.1 && at.1 < c.y.0 + c.h.0
        };
        app.cards(1).into_iter().find(holds).expect("the tab's card")
    };
    let right = card(&mut app, b, "c.txt");
    common::click(&mut app, b, 1, (right.x.0 + right.w.0 / 2.0, right.y.0 + 200.0));
    assert_eq!(keys(&mut app, b), Some((sea.clone(), true)), "a click in the text");

    let left = card(&mut app, b, "a.txt");
    let divider = (left.x.0 + left.w.0 + right.x.0) / 2.0;
    common::drag(&mut app, b, 1, (divider, 400.0), (divider + 80.0, 400.0));
    assert_eq!(keys(&mut app, b), Some((sea.clone(), true)), "after a resize");
    let resized = card(&mut app, b, "c.txt");
    assert!(resized.w.0 < right.w.0, "the divider did not move");

    let (tab, _) = tab_in_strip(&mut app, b, 1, "c.txt");
    let left = card(&mut app, b, "a.txt");
    common::drag(&mut app, b, 1, mid(tab), (left.x.0 + left.w.0 / 2.0, left.y.0 + 300.0));
    assert_eq!(keys(&mut app, b), Some((sea.clone(), true)), "after a drop");
    assert_eq!(
        card(&mut app, b, "c.txt"),
        card(&mut app, b, "a.txt"),
        "the tab was not dropped"
    );

    app.ui_command(
        b,
        1,
        "ui.show-markup",
        serde_json::json!({ "document": "notices" }),
    )
    .unwrap();
    assert_eq!(keys(&mut app, b), Some((sea.clone(), true)), "after the markup");

    // a file that the user opens has the keys
    app.run_id(
        b,
        1,
        "file.open",
        serde_json::json!({ "path": bee.to_str().unwrap() }),
    );
    assert_eq!(keys(&mut app, b), Some((bee.clone(), true)), "after an open");
    // another tab that comes to the front by no command of the user takes no keys
    app.intent(1, |d, w| {
        let Some(g) = d.active_group(w) else {
            return Ok(());
        };
        let front = d.active_tab(w);
        let Some(other) = d.tabs_of(g).into_iter().find(|t| Some(*t) != front) else {
            return Ok(());
        };
        d.focus(w, smidja::FocusTarget::Tab(other), smidja::Origin::User)
            .map(|_| ())
    })
    .unwrap();
    assert_eq!(keys(&mut app, b), None, "the keys went to another file");
    (stub, app, rt)
}

// Proves: with two tabs on one huge file, the read that answered first is the file's: the tab that asked it may close,
// and the other tab still gets the whole file.
fn the_whole_of_a_huge_file_comes_when_the_first_tab_closes(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, small) = started(b, &rt, dir.path(), ("a.txt", b"a\n", false));
    read_done(b, &rt, &mut app, &small);
    app.add_window(2, (1440, 900), 120);
    common::configure(&mut app, 2, (1440, 900));
    app.set_mapped_above(16);
    let release = app.hold_next_whole();
    let big = small.with_file_name("big.txt");
    let text: String = (0..5_000).map(|i| format!("line {i}\n")).collect();
    eitri::fs::write(b, &big, &text).unwrap();
    app.poll_hub(b).unwrap();
    app.pin_file_tab(1, &big).unwrap();
    // the start of the first read is on its way before the second read is asked
    rt.drive(stund::timeout(
        std::time::Duration::from_secs(10),
        woken(&app),
    ))
    .expect("no start of the file");
    app.pin_file_tab(2, &big).unwrap();
    app.poll_hub(b).unwrap();
    app.close_file_tab(1, &big).unwrap();
    release.wait();
    until_app(b, &rt, &mut app, |app| !app.is_reading(&big));
    common::draw(&mut app, b, 2);
    app.run_id(b, 2, "view.bottom", serde_json::json!({}));
    common::draw(&mut app, b, 2);
    let rows = app.window_rows(2);
    assert!(rows.contains(&"line 4999".to_owned()), "{rows:?}");
    (stub, app, rt)
}

// Proves: a window that closes while it shows the start of a huge file leaves no half file: the next window that opens
// it gets the whole.
fn a_window_that_closes_with_the_start_of_a_file_shown_leaves_no_half_file(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, small) = started(b, &rt, dir.path(), ("a.txt", b"a\n", false));
    read_done(b, &rt, &mut app, &small);
    app.add_window(2, (1440, 900), 120);
    common::configure(&mut app, 2, (1440, 900));
    app.set_mapped_above(16);
    let release = app.hold_next_whole();
    let big = small.with_file_name("big.txt");
    let text: String = (0..5_000).map(|i| format!("line {i}\n")).collect();
    eitri::fs::write(b, &big, &text).unwrap();
    app.pin_file_tab(2, &big).unwrap();
    read_done(b, &rt, &mut app, &big);
    app.window_closed(2);
    release.wait();
    app.pin_file_tab(1, &big).unwrap();
    until_app(b, &rt, &mut app, |app| {
        app.pane_state(&big) == Some("ready") && !app.is_reading(&big)
    });
    common::draw(&mut app, b, 1);
    app.run_id(b, 1, "view.bottom", serde_json::json!({}));
    common::draw(&mut app, b, 1);
    let rows = app.window_rows(1);
    assert!(rows.contains(&"line 4999".to_owned()), "{rows:?}");
    (stub, app, rt)
}

// Proves: a window that closes while its file is read again leaves no old text: the next window that opens the file
// shows what it holds now.
fn a_window_that_closes_with_a_reload_on_its_way_leaves_no_old_text(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, small) = started(b, &rt, dir.path(), ("a.txt", b"a\n", false));
    read_done(b, &rt, &mut app, &small);
    app.add_window(2, (1440, 900), 120);
    common::configure(&mut app, 2, (1440, 900));
    let file = small.with_file_name("f.txt");
    eitri::fs::write(b, &file, "one\n").unwrap();
    app.pin_file_tab(2, &file).unwrap();
    read_done(b, &rt, &mut app, &file);
    // a change that is heard starts a read, whose answer waits for the next turn
    for _ in 0..20 {
        eitri::replace_file(b, &file, b"two\n").unwrap();
        rt.drive(stund::timeout(std::time::Duration::from_secs(10), woken(&app)))
            .expect("the write was not heard");
        app.poll_hub_told(b).unwrap();
        if app.is_reading(&file) {
            break;
        }
    }
    assert!(app.is_reading(&file), "no read runs");
    app.window_closed(2);
    app.pin_file_tab(1, &file).unwrap();
    until_app(b, &rt, &mut app, |app| app.window_rows(1) == ["two"]);
    (stub, app, rt)
}

// Proves: a drop that covers the text with the keys gives them to the tab that covers it.
fn a_drop_over_the_text_with_the_keys_gives_them_to_the_tab_that_covers_it(b) {
    let rt = pool();
    let dir = tempfile::tempdir().unwrap();
    let (stub, mut app, a) = started(b, &rt, dir.path(), ("a.txt", b"a\n", false));
    read_done(b, &rt, &mut app, &a);
    let (bee, sea) = (a.with_file_name("b.txt"), a.with_file_name("c.txt"));
    eitri::fs::write(b, &bee, "b\n").unwrap();
    eitri::fs::write(b, &sea, "c\n").unwrap();
    app.pin_file_tab(1, &bee).unwrap();
    read_done(b, &rt, &mut app, &bee);
    app.split_file_tab(1, &bee).unwrap();
    app.pin_file_tab(1, &sea).unwrap();
    read_done(b, &rt, &mut app, &sea);
    let (tab, _) = tab_in_strip(&mut app, b, 1, "c.txt");
    let at = mid(tab);
    let right = app
        .cards(1)
        .into_iter()
        .find(|c| c.x.0 <= at.0 && at.0 < c.x.0 + c.w.0 && c.y.0 <= at.1 && at.1 < c.y.0 + c.h.0)
        .expect("the card of c.txt");
    let over = (right.x.0 + right.w.0 / 2.0, right.y.0 + 300.0);
    common::click(&mut app, b, 1, over);
    common::draw(&mut app, b, 1);
    assert_eq!(app.keys_in(1), Some((sea.clone(), true)), "a click in the text");
    let (tab, _) = tab_in_strip(&mut app, b, 1, "a.txt");
    common::drag(&mut app, b, 1, mid(tab), over);
    common::draw(&mut app, b, 1);
    assert_eq!(app.keys_in(1), Some((a.clone(), true)), "after the drop");
    (stub, app, rt)
}
}

/// The notices on the list, newest first: each one's title and text.
pub(crate) fn notices(app: &App) -> Vec<(String, String)> {
    app.notices()
        .window(0, 50)
        .entries
        .into_iter()
        .map(|e| (e.notice.title, e.notice.text))
        .collect()
}

fn one_notice(title: &str, text: &str) -> Vec<(String, String)> {
    vec![(title.to_owned(), text.to_owned())]
}

/// Turn the app until its window's rows are WANT.
pub(crate) fn rows_are(b: &saman::Blocking, rt: &saman::Executor, app: &mut App, want: &[&str]) {
    until_app(b, rt, app, |app| app.window_rows(1) == want);
}

/// An editor that shows the start of a file of 5,000 lines; its whole comes when the test waits on the barrier too.
fn half_read(
    b: &saman::Blocking,
    rt: &saman::Executor,
    dir: &Path,
) -> (Wire, App, PathBuf, std::sync::Arc<std::sync::Barrier>) {
    let (stub, mut app, small) = started(b, rt, dir, ("a.txt", b"a\n", false));
    read_done(b, rt, &mut app, &small);
    app.set_mapped_above(16);
    let release = app.hold_next_whole();
    let big = small.with_file_name("big.txt");
    let text: String = (0..5_000).map(|i| format!("line {i}\n")).collect();
    eitri::fs::write(b, &big, &text).unwrap();
    app.pin_file_tab(1, &big).unwrap();
    read_done(b, rt, &mut app, &big);
    common::draw(&mut app, b, 1);
    (stub, app, big, release)
}

/// The command "go to line" LINE, and the frame it brings.
fn goto(b: &saman::Blocking, app: &mut App, line: u64) {
    app.run_id(b, 1, "view.goto-line", serde_json::json!({ "line": line }));
    common::draw(app, b, 1);
}

/// Turn the app until its window or one of its notices says TEXT.
fn said(b: &saman::Blocking, rt: &saman::Executor, app: &mut App, text: &str) {
    until_app(b, rt, app, |app| {
        app.window_text(1).contains(text)
            || app
                .notices()
                .window(0, 50)
                .entries
                .iter()
                .any(|e| format!("{}. {}", e.notice.title, e.notice.text).contains(text))
    });
}

/// Turn the app at each of its wakes until DONE says so, ten seconds for each wake at most. It draws as the run loop
/// does: on a thread that is in no runtime.
pub(crate) fn until_app(
    b: &saman::Blocking,
    rt: &saman::Executor,
    app: &mut App,
    done: impl Fn(&mut App) -> bool,
) {
    let begun = stund::Instant::now();
    while !done(app) {
        let limit = std::time::Duration::from_secs(10);
        let woke = begun.elapsed() < limit && rt.drive(stund::timeout(limit, woken(app))).is_ok();
        assert!(
            woke,
            "the change never showed: {}\nrows {:?}\nnotices {:?}",
            app.window_text(1),
            app.window_rows(1).iter().take(20).collect::<Vec<_>>(),
            notices(app)
        );
        let (changed, _) = app.poll_hub_told(b).unwrap();
        if changed != Changed::Nothing {
            assert!(
                saman::Handle::current().is_err(),
                "this thread has a runtime"
            );
            common::draw(app, b, 1);
        }
    }
}
