//! `ui.show-markup` and `ui.why` (spec 9.9): the markup of a chrome part opens as a tab beside the focused group (the
//! user's override, else a copy of the shipped part), a document with no Luau source is one notice, and the why-audit
//! says the model fields a point on the window read.
//! test-pattern: the `App` is driven with records and commands; the files are in a temporary folder; the tabs are read
//! from the workbench through an intent, the notices from the app's list.

use drgnx::chrome::{Mode, PARTS};
use drgnx::frame::{App, Changed};
use serde_json::json;
use skel::event::{ConfigureEv, FrameDoneEv, Record, ShellEvent};
use smidja::Ref;

const W: u64 = 7;

fn shown(b: &saman::Blocking, size: (i32, i32)) -> App {
    let mut app = App::new(b).unwrap();
    app.add_window(W, size, 120);
    let configure = Record::new(
        ShellEvent::Configure(ConfigureEv {
            w: size.0,
            h: size.1,
            states: 0,
            serial: 1,
        }),
        W,
        0,
    );
    assert_eq!(app.step(configure).unwrap(), Changed::Redraw);
    app.commit(b).expect("the first frame");
    app.step(Record::new(
        ShellEvent::FrameDone(FrameDoneEv::default()),
        W,
        0,
    ))
    .unwrap();
    app
}

/// The files the window's tabs show.
fn open_files(app: &mut App) -> Vec<String> {
    app.intent(W, |d, w| {
        let mut out = Vec::new();
        for g in d.groups(w) {
            for t in d.tabs_of(g) {
                if let Some(Ref::File { path, .. }) = d.tab(t).map(|t| t.r.clone()) {
                    out.push(path);
                }
            }
        }
        Ok(out)
    })
    .expect("the tabs")
}

fn said_by_ui(app: &App) -> Vec<(String, String)> {
    app.notices()
        .window(0, 50)
        .entries
        .into_iter()
        .filter(|e| e.notice.source == "ui")
        .map(|e| (e.notice.title, e.notice.text))
        .collect()
}

#[test]
fn show_markup_opens_the_luau_source() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let chrome = dir.path().join("chrome");
        let mut app = shown(b, (1440, 900));
        app.start_chrome(b, Mode::Overrides(chrome.clone())).unwrap();
        // no override: the tab shows a copy of the part the editor ships
        app.ui_command(b, W, "ui.show-markup", json!({ "document": "notices" }))
            .unwrap();
        let copy = chrome.join("shipped").join("notices.luau");
        assert_eq!(open_files(&mut app), vec![copy.display().to_string()]);
        let shipped = PARTS.iter().find(|(n, _)| *n == "notices").unwrap().1;
        assert_eq!(eitri::fs::read_to_string(b, &copy).unwrap(), shipped);
        // an override: the tab shows the user's own file
        let own = chrome.join("notices.luau");
        eitri::replace_file(
            b,
            &own,
            b"local ui = require \"drgnx.ui\"\nui.doc(\"notices\", function(ui, toasts) ui.label(\"mine\") end)\n",
        )
        .unwrap();
        app.start_chrome(b, Mode::Overrides(chrome.clone())).unwrap();
        app.ui_command(b, W, "ui.show-markup", json!({ "document": "notices" }))
            .unwrap();
        let files = open_files(&mut app);
        assert!(
            files.contains(&own.display().to_string()),
            "the override is not a tab: {files:?}"
        );
    })
    .unwrap();
}

/// The hover link (spec 9.9): a point over a block of the Luau chrome names the line that built it, and that line, given
/// back, links the blocks it built.
#[test]
fn hover_names_the_source_line_and_the_line_links_its_blocks() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut app = shown(b, (1440, 900));
        app.start_chrome(b, Mode::Overrides(dir.path().join("chrome")))
            .unwrap();
        // the chrome's blocks are placed by a frame
        app.commit(b).expect("a frame of the chrome");
        let (at, site) = (0..90)
            .flat_map(|y| (0..144).map(move |x| (x as f32 * 10.0, y as f32 * 10.0)))
            .find_map(|at| app.hover_site(W, at).map(|s| (at, s)))
            .expect("some block of the Luau chrome has a source line");
        assert!(site.line > 0, "{site:?}");
        // a pointer move over that block is what the markup pane reads
        assert_eq!(app.hover_link(), None);
        app.pointer_move(W, at);
        assert_eq!(app.hover_link(), Some(&site));
        app.pointer_move(W, (-50.0, -50.0));
        assert_eq!(app.hover_link(), None, "the pointer left every block");
        assert_eq!(
            app.link_source_line(&site.module, site.line),
            Changed::Redraw
        );
        assert_eq!(
            app.link_source_line(&site.module, site.line),
            Changed::Nothing,
            "the same link again changes nothing"
        );
        assert_eq!(
            app.link_source_line(&site.module, 100_000),
            Changed::Redraw,
            "a line that built nothing ends the link"
        );
    })
    .unwrap();
}

#[test]
fn a_document_with_no_luau_source_is_one_notice() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut app = shown(b, (1440, 900));
        app.start_chrome(b, Mode::Overrides(dir.path().join("chrome")))
            .unwrap();
        for _ in 0..2 {
            app.ui_command(b, W, "ui.show-markup", json!({ "document": "rust_only" }))
                .unwrap();
        }
        assert!(
            open_files(&mut app).is_empty(),
            "a tab opened for Rust code"
        );
        let said = said_by_ui(&app);
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].0.contains("rust_only"), "{said:?}");
        assert!(said[0].1.contains("Rust"), "{said:?}");
    })
    .unwrap();
}

#[test]
fn why_says_the_model_field_a_point_on_the_window_read() {
    saman::entry(|b| {
        let mut app = shown(b, (1440, 900));
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("orchard");
        eitri::fs::create_dir(b, &project).unwrap();
        app.open_path(b, &project).unwrap();
        app.commit(b).expect("a frame for the new title");
        // the project's name is the title row's first text
        app.ui_command(b, W, "ui.why", json!({ "x": 52.0, "y": 19.0 }))
            .unwrap();
        let said = said_by_ui(&app);
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(
            said[0].1.contains("TitleRow.project"),
            "the chain does not name the field: {said:?}"
        );
        // a point outside the window draws nothing
        assert!(
            app.ui_command(b, W, "ui.why", json!({ "x": 9000.0, "y": 9000.0 }))
                .is_err()
        );
    })
    .unwrap();
}
