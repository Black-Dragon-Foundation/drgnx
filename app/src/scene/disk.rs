//! The `file` scenes of a file that changed under its text (the look's `typing-index.html`, states 5 and 6, and
//! `set-aside-draft-2.html`): the lines that came in, the strip in each of its forms, the compare view, the notices and
//! the list of kept texts. Nothing is read from disk: each scene says what a look found there.

use super::WINDOW;
use super::made::{COMPANION, MAIN, ROOT, open_typed, to_first_group};
use crate::frame::App;
use crate::palette::Mode;
use skjal::head::Git;
use skjal::{Found, OnDisk, SaveFailed, Unreadable};
use skra::{Head, KeptHead, WhyKept};
use std::path::{Path, PathBuf};
use stund::Local;

/// The scenes of this file, by the word after `file-`.
const SCENES: [&str; 22] = [
    "narrow",
    "came",
    "seen",
    "branch",
    "compare",
    "absent",
    "names",
    "changed",
    "yours",
    "gone",
    "nottext",
    "noread",
    "nosave",
    "stripkeys",
    "notsaved",
    "whole",
    "told",
    "several",
    "asks",
    "kept",
    "beside",
    "lose",
];

/// The scene of this file that NAME is.
pub(super) fn scene(name: &str) -> Option<&str> {
    let rest = name.strip_prefix("file-")?;
    // two states of the question before a text goes; `lose-secret-narrow` has it in two panes
    for long in ["lose-secret-narrow", "lose-secret"] {
        if rest.starts_with(long) {
            return Some(long);
        }
    }
    let scene = rest.split('-').next()?;
    SCENES.contains(&scene).then_some(scene)
}

const GATEWAY: &str = "src/gateway.rs";

/// The file as the user's text knows it.
const BASE: &str = "impl Gateway {\n    pub fn push(&mut self, reply: Reply) {\n        log(\"a reply\");\n        \
self.pending.push_back(reply);\n    }\n}\n";
/// The file of the other branch, or as another program wrote it.
const THEIRS: &str = "impl Gateway {\n    pub fn push(&mut self, reply: Reply) {\n        if self.full() { return; \
}\n        self.pending.push_back(reply);\n    }\n}\n";
/// What the user typed in it, and where.
const TYPED: (usize, usize, &str) = (2, 20, " came in");

/// The file of the `came` and `seen` scenes, before the disk had another text and after.
const REPLIES: &str = "// The replies that wait, oldest first.\nuse std::collections::VecDeque;\nuse \
std::time::Instant;\n\n\nimpl Gateway {\n    pub fn push(&mut self, reply: Reply) {\n        log(\"a reply\");\n        \
self.pending.push_back(reply);\n    }\n    pub fn len(&self) -> usize { 0 }\n}\n";
const REPLIES_NOW: &str = "// The replies that wait, oldest first.\nuse std::collections::VecDeque;\n\n/// The largest \
reply, in bytes.\nconst LIMIT: usize = 16 * 1024 * 1024;\n\nimpl Gateway {\n    pub fn push(&mut self, reply: Reply) \
{\n        log(\"a reply\");\n        self.pending.push_back(reply);\n    }\n    pub fn len(&self) -> usize { \
self.pending.len() }\n}\n";

/// TEXT with so many lines after it that the pane has a scroll bar, which shows a mark for each block that came in.
fn longer(text: &str) -> String {
    let more = (0..60).map(|n| format!("// Slot {n} is free.\n"));
    text.to_owned() + &more.collect::<String>()
}

const MAIN_BRANCH: &str = "main";
const OTHER: &str = "fix/replies";
const LONG: &str = "feature/companion-window-header-and-footer-layout";

fn at(name: &str) -> PathBuf {
    Path::new(ROOT).join(name)
}

/// The editor looks at the file NAME and finds FOUND there, while git is on BRANCH.
fn look(
    b: &saman::Blocking,
    app: &mut App,
    name: &str,
    found: Found,
    branch: &str,
) -> villa::Result<()> {
    let path = at(name);
    let doc = app
        .text_at(&path)
        .ok_or_else(|| villa::Error::internal("The scene has no text of this file."))?;
    let docs = app.docs.docs();
    let began = docs.text_doc(doc, |d| d.disk())?;
    let head = Head {
        branch: Some(format!("refs/heads/{branch}")),
        commit: None,
    };
    let now = OnDisk {
        found,
        git: Some(Git::at(head)),
    };
    docs.store().look(b, doc, began, &now)?;
    app.looked(&path, doc);
    app.sync_chrome();
    Ok(())
}

/// The file NAME of the branch `main` in a tab of its own: it has the text TEXT, and then the user typed TYPED.
fn mine(
    b: &saman::Blocking,
    app: &mut App,
    name: &str,
    text: &str,
    (line, col, typed): (usize, usize, &str),
) -> villa::Result<()> {
    // the text comes with its branch from a look, as when the file opens
    open_typed(b, app, name, "\n", (0, 0, ""))?;
    look(b, app, name, Found::of(text.as_bytes()), MAIN_BRANCH)?;
    if let Some((_, view)) = app.shown_view(WINDOW) {
        let docs = app.docs.documents();
        docs.goto_line(&mut app.engine, view, line, col);
        docs.type_text(b, &mut app.engine, view, typed, false)?;
    }
    app.sync_chrome();
    Ok(())
}

/// What the disk has for the file of the scene SCENE; none when nothing changed there.
fn found(scene: &str) -> Option<Found> {
    let unread = |why| Found::Unreadable { why, hash: None };
    Some(match scene {
        "came" | "seen" => Found::of(longer(REPLIES_NOW).as_bytes()),
        "absent" | "gone" => Found::Gone,
        "nottext" => unread(Unreadable::NotText),
        "yours" | "noread" => unread(Unreadable::NoPermission),
        "nosave" | "kept" | "beside" => return None,
        _ => Found::of(THEIRS.as_bytes()),
    })
}

/// The tabs, the texts and what the disk has in the scene SCENE; LONG: its file has a long name.
pub(super) fn state(
    b: &saman::Blocking,
    app: &mut App,
    scene: &str,
    long: bool,
) -> villa::Result<()> {
    open_typed(b, app, "src/main.rs", MAIN, (0, 0, ""))?;
    let name = if long || scene == "absent" {
        COMPANION
    } else {
        GATEWAY
    };
    match scene {
        "came" | "seen" => mine(b, app, name, &longer(REPLIES), (7, 20, " came in"))?,
        // the user kept the file's text, or saved: nothing is unsaved now
        "kept" => open_typed(b, app, name, THEIRS, (0, 0, ""))?,
        "beside" => {
            let saved = BASE.replace("a reply", "a reply came in");
            open_typed(b, app, name, &saved, (0, 0, ""))?;
        }
        // the file was empty: no merge of two new texts is possible
        "whole" | "narrow" => mine(b, app, name, "", (0, 0, "// What waits for the gateway."))?,
        _ => mine(b, app, name, BASE, TYPED)?,
    }
    let branch = match scene {
        "branch" | "compare" | "absent" | "stripkeys" => OTHER,
        "names" => LONG,
        _ => MAIN_BRANCH,
    };
    match scene {
        // the one tab in two panes, each with a cursor of its own
        "changed" => {
            app.close_file_tab(WINDOW, &at("src/main.rs"))?;
            app.split_file_tab(WINDOW, &at(name))?;
            if let Some((_, view)) = app.shown_view(WINDOW) {
                let docs = app.docs.documents();
                docs.goto_line(&mut app.engine, view, 5, 1);
            }
            to_first_group(app)?;
        }
        "narrow" | "lose-secret-narrow" => {
            app.close_file_tab(WINDOW, &at("src/main.rs"))?;
            app.split_file_tab(WINDOW, &at(name))?;
            to_first_group(app)?;
        }
        // a file that is different there, and one that is not there
        "names" => {
            mine(b, app, COMPANION, BASE, TYPED)?;
            app.split_file_tab(WINDOW, &at(COMPANION))?;
            look(b, app, COMPANION, Found::Gone, branch)?;
            to_first_group(app)?;
            app.pin_file_tab(WINDOW, &at(name))?;
        }
        // the user is in another file
        "told" | "several" | "asks" => {
            if scene != "told" {
                mine(b, app, COMPANION, BASE, TYPED)?;
                mine(b, app, "Cargo.toml", BASE, TYPED)?;
            }
            app.pin_file_tab(WINDOW, &at("src/main.rs"))?;
            if scene != "told" {
                look(b, app, COMPANION, Found::of(THEIRS.as_bytes()), branch)?;
                look(b, app, "Cargo.toml", Found::Gone, branch)?;
            }
        }
        _ => {}
    }
    if let Some(found) = found(scene) {
        look(b, app, name, found, branch)?;
    }
    match scene {
        // the user chose the file's text, and the file is a private one: the strip asks once more
        "lose" | "lose-secret" | "lose-secret-narrow" => {
            app.strip_command(WINDOW, "file.keep-disk", None)?;
            let doc = app.text_at(&at(name));
            let doc = doc.ok_or_else(|| villa::Error::internal("The scene has no text."))?;
            app.made_private(doc, scene != "lose");
            app.sync_chrome();
        }
        "nosave" => {
            let doc = app.text_at(&at(name));
            let doc = doc.ok_or_else(|| villa::Error::internal("The scene has no text."))?;
            let store = app.docs.docs().store();
            drop(store.save_job(doc)?);
            let full = SaveFailed {
                why: Some("the disk is full"),
                ..SaveFailed::from(villa::Error::io("The file was not written."))
            };
            store.save_failed(doc, &full)?;
        }
        "kept" => app.say_text_kept(&at(name)),
        "beside" => {
            let beside = at("src/.gateway.rs.mirror-save-1");
            app.notices.post(mynd::save::kept_beside(&beside));
        }
        _ => {}
    }
    app.sync_chrome();
    Ok(())
}

/// What the user did once the text has the keys: the cursor of the scene NAME, its compare view and its list.
pub(super) fn done(b: &saman::Blocking, app: &mut App, name: &str) -> villa::Result<()> {
    match scene(name) {
        Some("seen") => {
            if let Some((_, view)) = app.shown_view(WINDOW) {
                let docs = app.docs.documents();
                docs.place_cursors(&mut app.engine, view, &[[(4, 38), (4, 38)]]);
            }
        }
        Some("compare" | "yours" | "whole") => {
            app.strip_command(WINDOW, "file.compare", None)?;
            wait_for_rows(b, app)?;
        }
        Some("stripkeys") => {
            app.strip_command(WINDOW, "strip.focus", None)?;
        }
        Some("notsaved") => {
            app.save_command(WINDOW)?;
        }
        Some("asks") => {
            app.open_changed(WINDOW)?;
        }
        Some("kept") => kept_texts(app),
        _ => {}
    }
    app.sync_chrome();
    Ok(())
}

/// The rows of a compare view are made off this thread: 5 s at most.
fn wait_for_rows(b: &saman::Blocking, app: &mut App) -> villa::Result<()> {
    let deadline = stund::Instant::now() + std::time::Duration::from_secs(5);
    while app.compare_waits() {
        if stund::Instant::now() > deadline {
            return Err(villa::Error::internal("The compare view has no rows."));
        }
        stund::sleep_blocking(std::time::Duration::from_millis(10));
        app.poll_hub(b)?;
    }
    Ok(())
}

/// The list of the kept texts, over the notice that says where a text is.
fn kept_texts(app: &mut App) {
    let day = stund::days_from_civil(2026, 12, 28);
    let now = Local {
        day,
        minute: 15 * 60,
    };
    let head = |name: &str, why, lines| KeptHead {
        path: at(name),
        head: Some(Head {
            branch: Some(format!("refs/heads/{OTHER}")),
            commit: None,
        }),
        why,
        time_ms: 0,
        lines,
        waits: false,
    };
    let texts = [
        (head(GATEWAY, WhyKept::KeptFile, 2), day, 14 * 60 + 32),
        (head(COMPANION, WhyKept::ShowedFile, 1), day, 11 * 60 + 5),
        (head("STATUS.md", WhyKept::Deleted, 14), day - 2, 0),
    ];
    let rows = (0..).zip(&texts).map(|(n, (head, day, minute))| {
        let kept = Local {
            day: *day,
            minute: *minute,
        };
        crate::kept::row_of(&format!("text-{n}"), head, kept, now)
    });
    let rows = rows.collect();
    app.palette_open(WINDOW, Mode::Kept);
    app.palette
        .set_entries(&mut app.engine, Mode::Kept, rows, true, String::new());
}
