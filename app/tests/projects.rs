//! The list of projects under the project's name (docs/guide/projects.md, "The list of projects").
//! test-pattern: the `App` of `start.rs`, on a hub that is not there, with real folders and the recent list in a temporary
//! folder; the pointer and the keys come in through the user's door (`common::click`, `common::key`).

use drgnx::frame::App;
use lykill::{KeyCode, KeyEvent, Named};
use mynd::Role;
use std::path::PathBuf;

use crate::common;
use crate::pane::read_done;
use crate::start::{app_with, checked, folder};

const W: u64 = 1;

/// An app in the project NAMES[0], the newest, with the others after it; the ones of GONE are no folders any more.
fn in_project(
    b: &saman::Blocking,
    rt: &saman::Executor,
    dir: &std::path::Path,
    names: &[&str],
    gone: &[&str],
) -> App {
    let roots: Vec<PathBuf> = names.iter().map(|n| folder(b, dir, n)).collect();
    let oldest_first: Vec<&PathBuf> = roots.iter().rev().collect();
    let removed: Vec<&PathBuf> = names
        .iter()
        .zip(&roots)
        .filter_map(|(n, r)| gone.contains(n).then_some(r))
        .collect();
    let mut app = app_with(b, rt, dir, &oldest_first, &removed);
    common::configure(&mut app, W, (1440, 900));
    app.open_now(b, &roots[0]).unwrap();
    common::settle(&mut app, b);
    common::turn(&mut app, b, W);
    app
}

fn press(app: &mut App, b: &saman::Blocking, n: Named) {
    common::key(app, b, W, KeyEvent::plain(KeyCode::Named(n)));
    common::settle(app, b);
    common::draw(app, b, W);
}

fn mid(r: mynd::LpRect) -> (f32, f32) {
    (r.x.0 + r.w.0 / 2.0, r.y.0 + r.h.0 / 2.0)
}

/// The click on the project's name in the title row.
fn click_name(app: &mut App, b: &saman::Blocking) {
    let at = mid(app.place_of(W, "title-name").expect("the name"));
    common::click(app, b, W, at);
}

/// The words of the list over window W, top to bottom.
fn words(app: &mut App) -> Vec<String> {
    let texts = app.project_boxes(W).into_iter();
    texts.filter(|x| x.kind == "text").map(|x| x.text).collect()
}

/// Those of WORDS that are one of NAMES, in their order.
fn only(words: &[String], names: &[&str]) -> Vec<String> {
    let is = |w: &&String| names.contains(&w.as_str());
    words.iter().filter(is).cloned().collect()
}

fn root_name(app: &App) -> String {
    app.project().expect("a project").name()
}

#[test]
fn a_text_has_the_tab_width_of_its_project_and_an_outside_file_the_users() {
    saman::entry(|b| {
        let rt = saman::Executor::new(1).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut app = in_project(b, &rt, dir.path(), &["one"], &[]);
        let root = dir.path().join("one");
        let inside = root.join("a.rs");
        let outside = dir.path().join("b.rs");
        for file in [&inside, &outside] {
            eitri::fs::write(b, file, "\tx\n").unwrap();
            // a tab of the window: the project stays the one that is open
            app.pin_file_tab(W, file).unwrap();
            common::draw(&mut app, b, W);
            read_done(b, &rt, &mut app, file);
        }
        common::settle(&mut app, b);
        assert_eq!(app.tab_width(&inside), Some(4));
        // an answer for a folder that no window shows changes nothing
        assert!(!app.project_tab_for_test(&dir.path().join("gone"), 8));
        assert_eq!(app.tab_width(&inside), Some(4));
        assert!(app.project_tab_for_test(&root, 2));
        assert_eq!(app.tab_width(&inside), Some(2));
        assert_eq!(app.tab_width(&outside), Some(4));
        drop((app, rt));
    })
    .unwrap();
}

#[test]
fn a_markdown_file_shows_as_a_page_in_its_tab_and_follows_the_text() {
    saman::entry(|b| {
        let rt = saman::Executor::new(1).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut app = in_project(b, &rt, dir.path(), &["one"], &[]);
        let file = dir.path().join("one").join("a.md");
        eitri::fs::write(b, &file, "# One\n\ntwo\n").unwrap();
        app.open_now(b, &file).unwrap();
        app.open_named_file(W).unwrap();
        common::draw(&mut app, b, W);
        read_done(b, &rt, &mut app, &file);
        assert_eq!(app.page_lines(W), None);
        app.press(W, "view.as-page", None);
        common::turn(&mut app, b, W);
        common::draw(&mut app, b, W);
        common::turn(&mut app, b, W);
        assert_eq!(app.page_lines(W), Some(vec![(0, 1), (2, 3)]));
        app.press(W, "view.as-page", None);
        common::turn(&mut app, b, W);
        common::draw(&mut app, b, W);
        assert_eq!(app.page_lines(W), None);
        drop((app, rt));
    })
    .unwrap();
}

#[test]
fn a_link_in_a_heading_and_in_a_table_is_followed_and_the_copy_button_takes_the_whole_block() {
    saman::entry(|b| {
        let rt = saman::Executor::new(1).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut app = in_project(b, &rt, dir.path(), &["one"], &[]);
        let file = dir.path().join("one").join("a.md");
        let code: String = (0..60).map(|i| format!("line {i}\n")).collect();
        let text = format!(
            "# [Up](https://h.example)\n\n|k|\n|-|\n|[Cell](https://c.example)|\n\n```\n{code}```\n"
        );
        eitri::fs::write(b, &file, text).unwrap();
        app.open_now(b, &file).unwrap();
        app.open_named_file(W).unwrap();
        app.keep_outside();
        common::draw(&mut app, b, W);
        read_done(b, &rt, &mut app, &file);
        app.press(W, "view.as-page", None);
        common::turn(&mut app, b, W);
        common::draw(&mut app, b, W);
        common::turn(&mut app, b, W);
        for words in ["Up", "Cell"] {
            common::draw(&mut app, b, W);
            // the words stand at the start of their line, whose box is as wide as the page
            let boxes = app.window_boxes(W);
            let r = boxes.iter().find(|x| x.text == words).unwrap().rect;
            common::click(&mut app, b, W, (r.x.0 + 4.0, r.y.0 + r.h.0 / 2.0));
        }
        assert_eq!(
            app.asked_outside(),
            ["https://h.example", "https://c.example"]
        );
        common::draw(&mut app, b, W);
        let at = common::middle(&mut app, W, "Copy");
        common::click(&mut app, b, W, at);
        let copied = common::clipboard().map(|(text, _)| text);
        assert_eq!(copied, Some(code.trim_end().to_owned()));
        drop((app, rt));
    })
    .unwrap();
}

#[test]
fn the_name_opens_the_list_and_enter_opens_the_row() {
    saman::entry(|b| {
        let rt = saman::Executor::new(1).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let names = ["three", "two", "one"];
        let mut app = in_project(b, &rt, dir.path(), &names, &[]);
        assert_eq!(
            app.role_and_name_of(W, "title-name"),
            Some((Role::Button, "Project three".to_owned()))
        );
        click_name(&mut app, b);
        let said = words(&mut app);
        // the open project first, and once; then the others, the newest first
        assert_eq!(only(&said, &names), names, "{said:?}");
        assert!(said.iter().any(|t| t == "Recent projects"), "{said:?}");
        assert!(said.iter().any(|t| t == "Open folder\u{2026}"), "{said:?}");
        press(&mut app, b, Named::Enter);
        assert_eq!(root_name(&app), "two", "the first recent project");
        assert!(words(&mut app).is_empty(), "the list closes");
        // two, three, one: the second row is `one`
        click_name(&mut app, b);
        press(&mut app, b, Named::Down);
        press(&mut app, b, Named::Enter);
        assert_eq!(root_name(&app), "one");
        // and a click opens a row
        click_name(&mut app, b);
        let row = app
            .project_boxes(W)
            .into_iter()
            .find(|x| x.text == "three")
            .expect("the row");
        common::click(&mut app, b, W, mid(row.rect));
        common::settle(&mut app, b);
        assert_eq!(root_name(&app), "three");
        drop((app, rt));
    })
    .unwrap();
}

#[test]
fn the_list_closes_and_runs_nothing_below() {
    saman::entry(|b| {
        let rt = saman::Executor::new(1).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut app = in_project(b, &rt, dir.path(), &["two", "one"], &[]);
        let maximise = common::middle(&mut app, W, "Maximise");
        common::acts();
        click_name(&mut app, b);
        press(&mut app, b, Named::Escape);
        assert!(words(&mut app).is_empty(), "Esc");
        click_name(&mut app, b);
        click_name(&mut app, b);
        assert!(words(&mut app).is_empty(), "a second click on the name");
        // beside the list, over a button, and in its column but under its last row
        for at in [maximise, (100.0, 700.0)] {
            click_name(&mut app, b);
            assert!(!words(&mut app).is_empty());
            common::click(&mut app, b, W, at);
            assert!(words(&mut app).is_empty(), "a click at {at:?}");
        }
        assert!(common::acts().is_empty(), "the click ran what is under it");
        assert_eq!(root_name(&app), "two");
        // one layer at a time
        app.press(W, "palette.quick-open", None);
        common::turn(&mut app, b, W);
        app.press(W, "project.list", None);
        common::turn(&mut app, b, W);
        assert!(app.palette_mode(W).is_none() && !words(&mut app).is_empty());
        app.press(W, "palette.quick-open", None);
        common::turn(&mut app, b, W);
        assert!(app.palette_mode(W).is_some() && words(&mut app).is_empty());
        drop((app, rt));
    })
    .unwrap();
}

#[test]
fn more_than_eight_recent_projects_have_a_filter() {
    saman::entry(|b| {
        let rt = saman::Executor::new(1).unwrap();
        let all: Vec<String> = (0..10).map(|i| format!("p{i:02}")).collect();
        for (n, field) in [(9, false), (10, true)] {
            let dir = tempfile::tempdir().unwrap();
            let names: Vec<&str> = all[..n].iter().map(String::as_str).collect();
            let mut app = in_project(b, &rt, dir.path(), &names, &[]);
            click_name(&mut app, b);
            // the field is an input; its hint is no text block
            let has = app.project_boxes(W).iter().any(|x| x.kind == "input");
            assert_eq!(has, field, "{n} projects");
            if field {
                common::type_keys(&mut app, b, W, "P07");
                common::draw(&mut app, b, W);
                let said = words(&mut app);
                assert_eq!(only(&said, &names[1..]), ["p07"], "{said:?}");
                press(&mut app, b, Named::Enter);
                assert_eq!(root_name(&app), "p07");
                // a list that opens again has no words in its field
                click_name(&mut app, b);
                assert_eq!(only(&words(&mut app), &names).len(), n);
                common::type_keys(&mut app, b, W, "none has this");
                common::draw(&mut app, b, W);
                let said = words(&mut app);
                assert!(said.iter().any(|t| t == "No match"), "{said:?}");
            }
            drop(app);
        }
        drop(rt);
    })
    .unwrap();
}

// Proves: a list with more projects than fit ends above the status bar, in a high window and in a low one, and scrolls.
#[test]
fn a_long_list_ends_above_the_status_bar() {
    saman::entry(|b| {
        let rt = saman::Executor::new(1).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let all: Vec<String> = (0..40).map(|i| format!("p{i:02}")).collect();
        let names: Vec<&str> = all.iter().map(String::as_str).collect();
        let mut app = in_project(b, &rt, dir.path(), &names, &[]);
        for high in [900, 420] {
            common::configure(&mut app, W, (960, high));
            common::turn(&mut app, b, W);
            click_name(&mut app, b);
            common::draw(&mut app, b, W);
            // the status bar is 24 high
            let status = high as f32 - 24.0;
            let boxes = app.project_boxes(W);
            let card = boxes.first().expect("the list").rect;
            assert!(card.y.0 + card.h.0 <= status, "{card:?} in {high}");
            let list = boxes.iter().find(|x| x.kind == "list").expect("the rows");
            assert!(list.rect.h.0 > 100.0, "{:?}", list.rect);
            press(&mut app, b, Named::Escape);
        }
        drop((app, rt));
    })
    .unwrap();
}

#[test]
fn a_gone_folder_says_so_and_open_folder_asks_the_desktop() {
    saman::entry(|b| {
        let rt = saman::Executor::new(1).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut app = in_project(b, &rt, dir.path(), &["two", "one"], &["one"]);
        click_name(&mut app, b);
        checked(b, &rt, &mut app);
        common::draw(&mut app, b, W);
        let said = words(&mut app);
        assert!(said.iter().any(|t| t == "Folder not found"), "{said:?}");
        let row = app
            .project_boxes(W)
            .into_iter()
            .find(|x| x.text == "Open folder\u{2026}")
            .expect("the row");
        common::click(&mut app, b, W, mid(row.rect));
        let asked = common::chooser().expect("the chooser is asked");
        assert_eq!(asked.ask, skel::dialog::Ask::Folder);
        assert!(words(&mut app).is_empty(), "the list closes");
        drop((app, rt));
    })
    .unwrap();
}

#[test]
fn the_list_is_over_one_window() {
    saman::entry(|b| {
        let rt = saman::Executor::new(1).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut app = in_project(b, &rt, dir.path(), &["two", "one"], &[]);
        app.add_window(2, (900, 700), 120);
        common::configure(&mut app, 2, (900, 700));
        common::draw(&mut app, b, W);
        app.press(W, "project.list", None);
        common::turn(&mut app, b, W);
        assert!(!app.project_boxes(W).is_empty() && app.project_boxes(2).is_empty());
        app.press(2, "project.list", None);
        common::turn(&mut app, b, 2);
        assert!(app.project_boxes(W).is_empty() && !app.project_boxes(2).is_empty());
        common::step_close(&mut app, 2);
        common::draw(&mut app, b, W);
        // the window that had it is gone: it opens in the other one
        app.press(W, "project.list", None);
        common::turn(&mut app, b, W);
        assert!(!app.project_boxes(W).is_empty());
        drop((app, rt));
    })
    .unwrap();
}
