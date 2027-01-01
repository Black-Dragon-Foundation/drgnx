//! The made-up state of the `start`, `explorer`, `file`, `title` and `projects` scenes, put into the app's own stores (the
//! hub's answers as the link would post them): nothing is read from disk and no hub is asked.

use crate::explorer::Item;
use crate::frame::App;
use crate::index::View;
use crate::project::{Project, Wanted};
use runstav::methods::agent_rows::Rows;
use runstav::methods::hub::{EmbedderState, EmbedderStatus};
use runstav::methods::packs::{PackRow, PackState};
use runstav::methods::search::{Device, IndexState, PauseWhy};
use std::path::PathBuf;

/// The project of the `explorer` scenes. It is a name only.
pub(super) const ROOT: &str = "/projects/aurora";
/// The project of `explorer-long` and `title-long`: a name that is wider than the head of a dock.
const LONG_ROOT: &str = "/projects/aurora-observatory-control-room";

/// The project's folder in the scene NAME.
fn root_of(name: &str) -> PathBuf {
    let long = name.starts_with("explorer-long") || name.starts_with("title-long");
    PathBuf::from(if long { LONG_ROOT } else { ROOT })
}

/// A hub that answers, with no detail a scene shows.
pub(super) fn ready() -> villa::Result<erindi::State> {
    let hello = serde_json::from_value(serde_json::json!({"proto": 1, "proto_min": 1}))
        .map_err(|e| villa::Error::internal("The scene's hello is not one.").with_source(e))?;
    Ok(erindi::State::Ready {
        hello: Box::new(hello),
    })
}

/// Put the state of the scene NAME into APP. A project of such a scene has no agents.
pub(super) fn state(b: &saman::Blocking, app: &mut App, name: &str) -> villa::Result<()> {
    let hub = ready()?;
    app.hub_state.set(&mut app.engine, hub);
    if name.starts_with("start") {
        start(app, name);
    } else if name.starts_with("title-none") {
        start(app, "start-ready");
    } else {
        explorer(app, name);
        no_agents(app, name, name.starts_with("explorer-away"));
    }
    if name.starts_with("explorer-away-small") {
        app.intent(super::WINDOW, |d, w| {
            // the workbench makes it the smallest width that a dock has
            d.resize(w, smidja::Region::Left, 0, smidja::Origin::User)
        })
        .map_err(|r| villa::Error::refused(r.to_string()))?;
    }
    let has_row = name.starts_with("title") || name.starts_with("projects");
    if has_row && !name.starts_with("title-none") {
        title(app, name)?;
    }
    if name == "explorer-tab" {
        open(app, "Cargo.toml", MANIFEST, smidja::How::Pin)?;
    }
    if let Some(scene) = super::many::scene(name) {
        super::many::state(b, app, scene)?;
    } else if let Some(scene) = super::disk::scene(name) {
        super::disk::state(b, app, scene, name.starts_with("file-whole-long"))?;
    } else if let Some(scene) = typing(name) {
        typed(b, app, scene)?;
    } else if name.starts_with("file") || name.starts_with("goto-line") {
        open(app, "Cargo.toml", MANIFEST, smidja::How::Pin)?;
        open(app, "README.md", "# aurora\n", smidja::How::Preview)?;
        open(app, "src/main.rs", SOURCE, smidja::How::Pin)?;
        if name.starts_with("file-select") {
            open(app, "docs/notes.txt", NOTES, smidja::How::Pin)?;
        }
        if let Some(state) = file_state(name) {
            show_state(app, state)?;
        }
        documents(app, name)?;
    }
    if let Some(path) = opening(name) {
        app.hold_made_open(super::WINDOW, Wanted::Path(path.into()));
    }
    // the open that waits for a place, with its notice
    if name.starts_with("file-held") {
        app.hold_made_held(super::WINDOW, Wanted::Path("/projects/billing".into()));
    }
    if name.starts_with("file-counts") {
        app.made_counts(3, 12);
    }
    app.sync_chrome();
    Ok(())
}

/// The project of the README's pictures: its files take edits, as the user's own files do.
pub(super) fn readme(b: &saman::Blocking, app: &mut App) -> villa::Result<()> {
    let hub = ready()?;
    app.hub_state.set(&mut app.engine, hub);
    explorer(app, "file");
    no_agents(app, "file", false);
    open_typed(b, app, "Cargo.toml", MANIFEST, (0, 0, ""))?;
    open_typed(b, app, "src/main.rs", SOURCE, (0, 0, ""))?;
    app.sync_chrome();
    Ok(())
}

/// No agent runs in the project of the scene NAME. AWAY: its hub is not there.
pub(super) fn no_agents(app: &mut App, name: &str, away: bool) {
    let none = Rows {
        instance: String::new(),
        version: 1,
        project: None,
        rows: Vec::new(),
        others: Vec::new(),
        unwatched: false,
    };
    app.hold_made_agents(root_of(name), none, super::agents::NOW, away);
}

/// The title row and the status bar with all that they can hold: an agent that needs the user, a file, and a branch with a
/// long name. `title-two` has a second window. A `projects` scene has recent projects, one of them gone.
fn title(app: &mut App, name: &str) -> villa::Result<()> {
    let file = root_of(name).join("src/main.rs");
    app.hold_made(file.clone(), skjal::Document::made(&file, SOURCE));
    app.open_tab(super::WINDOW, &file, smidja::How::Pin)?;
    app.made_branch("feature/a-title-row-that-moves-the-window", 2, 1);
    app.made_counts(3, 12);
    if name.starts_with("title-both") {
        // both chips, each from the rows of the agents
        let rows = super::agents::answer("need")?;
        app.hold_made_agents(root_of(name), rows, super::agents::NOW, false);
    } else {
        app.intent(super::WINDOW, |d, _| Ok(d.set_attention(1, Vec::new())))
            .map_err(|r| villa::Error::refused(r.to_string()))?;
    }
    if name.starts_with("title-two") {
        app.add_window(2, super::SIZE, 120);
    }
    let some = [
        "harbour-tools",
        "billing-service/worktrees/the-invoice-export-that-runs-at-night/billing",
        "old-notes",
    ];
    let more = [
        "weather",
        "kiln",
        "letters",
        "orchard",
        "paper-mill",
        "lantern",
        "tide-tables",
        "glasshouse",
        "north-pier",
        "bell-tower",
        "rope-walk",
        "salt-works",
        "cartographer",
        "night-train",
        "observatory",
        "windmill",
        "foundry",
    ];
    let few = if name.starts_with("projects-none") {
        &[][..]
    } else {
        &some[..]
    };
    let many = if name.starts_with("projects-many") {
        &more[..]
    } else {
        &[][..]
    };
    let home = PathBuf::from(HOME);
    let src = home.join("src");
    let mut roots = vec![root_of(name)];
    roots.extend(few.iter().chain(many).map(|folder| src.join(folder)));
    let gone = roots.iter().map(|r| r.ends_with("old-notes")).collect();
    app.welcome.set_home(Some(home));
    app.welcome.set_recent(roots, gone);
    Ok(())
}

/// The states of a text that the user types in (the look's `typing-index.html`): `unsaved` has files that are not saved
/// and a closed folder that holds one, `window` is what another window says when one with such files closed, `next` the
/// start after it, `composing` a text that an input method still composes, with the file in two panes.
fn typing(name: &str) -> Option<&str> {
    let scene = name.strip_prefix("file-")?.split('-').next()?;
    ["unsaved", "window", "next", "composing"]
        .contains(&scene)
        .then_some(scene)
}

pub(super) const COMPANION: &str = "src/companion-window-header-and-toolbar.rs";
pub(super) const MAIN: &str = "// One reply for each request, oldest first.\nuse aurora::Gateway;\n\nfn main() {\n    \
let mut gateway = Gateway::default()\n    gateway.run(30);\n}";

/// The tabs and the texts of the typing scene SCENE. What is not saved was typed.
fn typed(b: &saman::Blocking, app: &mut App, scene: &str) -> villa::Result<()> {
    let main = MAIN;
    let companion = "//! The header of a companion window\n";
    match scene {
        "unsaved" => {
            open(
                app,
                "src/gateway.rs",
                "//! The gateway.\n",
                smidja::How::Pin,
            )?;
            open_typed(b, app, COMPANION, companion, (0, 36, "."))?;
            open_typed(b, app, "Cargo.toml", MANIFEST, (2, 17, " # next"))?;
            open_typed(b, app, "src/main.rs", main, (4, 40, ";"))?;
            open_typed(b, app, "docs/notes.md", "# Notes\n", (0, 7, " to keep"))?;
            app.pin_file_tab(
                super::WINDOW,
                &std::path::Path::new(ROOT).join("src/main.rs"),
            )?;
        }
        "window" => {
            open_typed(b, app, COMPANION, companion, (0, 36, "."))?;
            open_typed(b, app, "src/main.rs", main, (4, 40, ";"))?;
            // the window that showed them is closed: their text stays
            let files = [COMPANION, "src/main.rs"].map(|n| std::path::Path::new(ROOT).join(n));
            for file in &files {
                app.close_file_tab(super::WINDOW, file)?;
            }
            open(app, "README.md", "# aurora\n", smidja::How::Pin)?;
            let manifest = "[package]\nname = \"aurora\"\nversion = \"0.3.0\"\n";
            open_typed(b, app, "Cargo.toml", manifest, (0, 0, ""))?;
            if let Some((_, view)) = app.shown_view(super::WINDOW) {
                let docs = app.docs.documents();
                docs.goto_line(&mut app.engine, view, 0, 9);
            }
            app.say_window_unsaved(2, files.to_vec());
            // another window is still open, so the title says the number of this one
            app.add_window(3, super::SIZE, 120);
        }
        "next" => {
            open_typed(b, app, COMPANION, companion, (0, 36, "."))?;
            open_typed(b, app, "src/main.rs", main, (4, 40, ";"))?;
            app.say_text_is_back(2);
        }
        _ => {
            open_typed(b, app, "src/names.rs", NAMES, (0, 0, ""))?;
            let file = std::path::Path::new(ROOT).join("src/names.rs");
            app.split_file_tab(super::WINDOW, &file)?;
            // the other pane keeps its own cursor
            if let Some((_, view)) = app.shown_view(super::WINDOW) {
                let docs = app.docs.documents();
                docs.goto_line(&mut app.engine, view, 0, 25);
            }
            to_first_group(app)?;
        }
    }
    Ok(())
}

/// The first group of the window is the one worked in last.
pub(super) fn to_first_group(app: &mut App) -> villa::Result<()> {
    let first = app.group_ids(super::WINDOW).first().copied();
    let first = first.ok_or_else(|| villa::Error::internal("The scene has no group."))?;
    app.intent(super::WINDOW, |d, w| {
        d.focus(w, smidja::FocusTarget::Group(first), smidja::Origin::User)
    })
    .map_err(|r| villa::Error::refused(r.to_string()))?;
    Ok(())
}

/// The text of the `file-composing` and `file-composed` scenes.
pub(super) const NAMES: &str = "// Names of the settings.\nconst TITLE: &str = \"\";\nconst SHORT: &str = \"\";\n\
const LONG: &str = \"The  page\";\n\nconst NEXT: &str = \"\u{5E9}\u{5DC}\u{5D5}\u{5DD} \";\n";

/// The file NAME of the project (or the whole path of a file of another one), which takes edits, in a tab of its own: TEXT
/// was read, and then the user typed at the line and the column (from 0) of TYPED.
pub(super) fn open_typed(
    b: &saman::Blocking,
    app: &mut App,
    name: &str,
    text: &str,
    (line, col, typed): (usize, usize, &str),
) -> villa::Result<()> {
    let file = std::path::Path::new(ROOT).join(name);
    app.hold_made(
        file.clone(),
        skjal::Document::open_bytes(&file, text.as_bytes(), None),
    );
    app.open_tab(super::WINDOW, &file, smidja::How::Pin)?;
    let (_, view) = app
        .shown_view(super::WINDOW)
        .ok_or_else(|| villa::Error::internal("The scene has no text to type in."))?;
    let docs = app.docs.documents();
    docs.goto_line(&mut app.engine, view, line, col);
    if !typed.is_empty() {
        docs.type_text(b, &mut app.engine, view, typed, false)?;
    }
    app.sync_chrome();
    Ok(())
}

/// The made-up home folder of the start page's scenes, so that a row shows it as `~`, and the first recent project.
const HOME: &str = "/people/dev";
const AURORA: &str = "/people/dev/src/aurora";

/// What the window of the scene NAME opens now: another project from a project's window (`file-opening-*`) or a recent
/// project from the start page (`start-opening-*`). A folder that is no recent one is asked by the action
/// ([`press_open_folder`], `start-opening-folder-*`).
fn opening(name: &str) -> Option<&'static str> {
    if name.starts_with("file-opening") {
        Some("/projects/billing")
    } else if name.starts_with("start-opening-folder") {
        None
    } else if name.starts_with("start-opening") {
        // the first row, as the approved picture has it: the waiting row has the focus
        Some(AURORA)
    } else {
        None
    }
}

/// The user presses "Open folder…" on the start page, which was drawn: the focus goes to the action, Enter runs it,
/// and the open of what the dialog answers is on its way.
pub(super) fn press_open_folder(b: &saman::Blocking, app: &mut App) -> villa::Result<()> {
    let boxes = app.window_boxes(super::WINDOW);
    let mut at = boxes
        .iter()
        .find(|x| x.kind == "text" && x.text == "Open folder\u{2026}")
        .map(|x| x.id);
    // the words take no focus: the row around them does
    while let Some(id) = at {
        if app.docs.documents().set_focus(super::WINDOW, id) {
            break;
        }
        at = boxes.iter().find(|x| x.id == id).and_then(|x| x.parent);
    }
    if at.is_none() {
        return Err(villa::Error::internal(
            "The scene has no \"Open folder…\" to focus.",
        ));
    }
    let enter = lykill::KeyCode::Named(lykill::Named::Enter);
    app.key(b, super::WINDOW, lykill::KeyEvent::plain(enter));
    // no desktop shows the dialog: the scene is its answer
    if app.take_chooser().is_none() {
        return Err(villa::Error::internal(
            "\"Open folder…\" asked for no dialog.",
        ));
    }
    app.hold_made_open(super::WINDOW, Wanted::Path("/projects/notes".into()));
    app.sync_chrome();
    Ok(())
}

/// The commands that the scene NAME runs in the view of its file: a selection over several lines (`file-select-*`) or
/// over coloured code (`file-code-select-*`), or the cursor at the end of a line that is longer than the card
/// (`file-side-*`), where the view moves to the side.
pub(super) fn moves(name: &str) -> Vec<&'static str> {
    if name.starts_with("file-select") {
        // from the end of the first word, over the tabbed rows, to the end of the wide characters
        let mut out = vec!["cursor.word-right"];
        out.extend(["select.down"; 5]);
        out.extend(["select.word-right"; 3]);
        out
    } else if name.starts_with("file-code-select") {
        // from a comment over constants, a function and its loops
        let mut out = vec!["cursor.down"; 5];
        out.extend(["select.down"; 10]);
        out.extend(["select.word-right"; 3]);
        out
    } else if name.starts_with("file-side") {
        let mut out = vec!["cursor.down"; 29];
        out.push("cursor.line-end");
        out
    } else {
        Vec::new()
    }
}

/// The text of the `file-markdown` and `file-pack` scenes.
const GUIDE: &str = "# Aurora\n\nA *small* gateway with **one** reply for each request. Run `aurora serve`.\n\n## Start\n\n\
- copy `aurora.toml`\n- read the [guide](docs/start.md)\n\n```sh\naurora serve --port 8080\n```\n\n## Notes\n\n\
1. The gateway keeps each request for a moment, so that a retry of the same request gets the same reply and nothing is done two times; the store is described at https://example.org/aurora/store.\n\
2. See https://example.org/aurora, or ask.\n";

/// The text of the `file-dockerfile` scenes.
const DOCKERFILE: &str = "# The build of the gateway.\nFROM rust:1 AS build\nWORKDIR /src\nCOPY . .\n\
RUN cargo build --release\n\nFROM debian:stable-slim\nENV PORT=8080\nCOPY --from=build /src/target/release/aurora /bin/\n\
ENTRYPOINT [\"/bin/aurora\", \"serve\"]\n";

/// The text of the `file-wide` scenes: a file of code with more lines than the view has rows, and one of them, near the
/// end, wider than the view.
fn wide() -> String {
    let mut text = String::from("//! The routes of the gateway.\n\n");
    for n in 0..56 {
        text.push_str(&format!(
            "const ROUTE_{n:02}: &str = \"/v1/routes/{n:02}\";\n"
        ));
    }
    text.push_str(
        "const EVERY: [&str; 12] = [ROUTE_00, ROUTE_01, ROUTE_02, ROUTE_03, ROUTE_04, ROUTE_05, ",
    );
    text.push_str("ROUTE_06, ROUTE_07, ROUTE_08, ROUTE_09, ROUTE_10, ROUTE_11]; // in the order of the table\n");
    text.push_str("// the last line of the file\n");
    text
}

/// The file in front of a `file-markdown`, `file-dockerfile` or `file-pack` scene NAME, and the hub's row of the
/// Markdown pack of a `file-pack` one.
fn documents(app: &mut App, name: &str) -> villa::Result<()> {
    let file = match name.split('-').nth(1) {
        Some("markdown" | "pack") => ("docs/guide.md", GUIDE),
        Some("dockerfile") => ("Dockerfile", DOCKERFILE),
        Some("table") => ("data/replies.csv", TABLE),
        Some("wide") => {
            let text = wide();
            open(app, "src/routes.rs", &text, smidja::How::Pin)?;
            // at the end of the file, so that the picture has the last line and both bars
            let (_, view) = app
                .shown_view(1)
                .ok_or_else(|| villa::Error::internal("The scene opened no file."))?;
            let last = text.lines().count() - 1;
            app.docs
                .documents()
                .goto_line(&mut app.engine, view, last, 0);
            return Ok(());
        }
        _ => return Ok(()),
    };
    open(app, file.0, file.1, smidja::How::Pin)?;
    if name.starts_with("file-pack") {
        let (state, step, reason) = match name.split('-').nth(2) {
            Some("works") => (PackState::Working, Some("build"), None),
            Some("failed") => (
                PackState::Failed,
                None,
                Some(
                    "markdown: no C compiler in /usr/bin or /bin: install one (failed to find tool)",
                ),
            ),
            _ => (PackState::Absent, None, None),
        };
        let row = PackRow {
            name: "markdown".into(),
            shipped: true,
            state,
            step: step.map(str::to_owned),
            version: None,
            offer: None,
            reason: reason.map(str::to_owned),
        };
        app.offers.rows = Some([(row.name.clone(), row)].into());
    }
    Ok(())
}

/// The state of a file that the scene NAME shows, when it is one of the states' scenes (`file-<state>-<theme>`).
pub(super) fn file_state(name: &str) -> Option<&str> {
    let state = name.strip_prefix("file-")?.split('-').next()?;
    ["binary", "unreadable", "deleted", "empty", "loading"]
        .contains(&state)
        .then_some(state)
}

/// The tab of the state STATE, over the tabs of the `file` scene, and shown.
fn show_state(app: &mut App, state: &str) -> villa::Result<()> {
    let at = |name: &str| std::path::Path::new(ROOT).join(name);
    let file = match state {
        "binary" => {
            let file = at("assets/logo.png");
            app.hold_made_refused(file.clone(), "This file is not text.");
            file
        }
        "unreadable" => {
            let file = at("docs/notes.txt");
            app.hold_made_refused(
                file.clone(),
                "You do not have permission to read this file.",
            );
            file
        }
        "deleted" => {
            let file = at("src/lib.rs");
            let doc = skjal::Document::made(&file, "//! The library.\n\npub mod gateway;\n");
            app.hold_made_deleted(file.clone(), doc);
            file
        }
        "empty" => return open(app, "docs/empty.txt", "", smidja::How::Pin),
        _ => {
            let file = at("docs/slow.log");
            app.hold_made_loading(file.clone());
            file
        }
    };
    app.open_tab(super::WINDOW, &file, smidja::How::Pin)?;
    Ok(())
}

/// The file NAME of the project, with the text TEXT, in a tab (HOW).
pub(super) fn open(app: &mut App, name: &str, text: &str, how: smidja::How) -> villa::Result<()> {
    let file = std::path::Path::new(ROOT).join(name);
    app.hold_made(file.clone(), skjal::Document::made(&file, text));
    app.open_tab(super::WINDOW, &file, how)?;
    Ok(())
}

/// The text of the `file-table` scenes: seven columns, quotes with a separator, a doubled quote and a line end.
const TABLE: &str = "id,request,\"waited, in seconds\",reply,open,note,client\n\
7,GET /routes,31,200,true,\"a \"\"slow\"\" client\",aurora\n\
8,POST /replies,2,202,false,,borealis\n\
9,,0,404,false,\"a note of\ntwo lines\",aurora\n";

const MANIFEST: &str = "[package]\nname = \"aurora\"\nversion = \"0.3.0\"\nedition = \"2024\"\n";

/// The text of the `file-select` scenes: empty lines, tabs and wide characters.
const NOTES: &str = "Replies that wait\n\n\tid\tsize\twaited\n\t7\t2 kB\t31 s\n\n\
The sender of \u{8FD4}\u{4FE1} takes one reply at a time,\nso a slow client holds up only itself.\n";

/// The source file of the `file` scenes: comments, strings, numbers, a line longer than the card and lines with tabs.
const SOURCE: &str = r#"//! The gateway: one reply for each request, oldest first.

use std::collections::VecDeque;
use std::time::Duration;

/// How long a reply may wait before it is dropped.
const PATIENCE: Duration = Duration::from_secs(30);

/// The largest reply, in bytes.
const LIMIT: usize = 16 * 1024 * 1024;

fn main() {
	let mut gateway = Gateway::default();
	for id in 0..3 {
		let body = "ok\n".repeat(2);
		let weight = 0.5 * f64::from(id as u32);
		if let Err(why) = gateway.push(Reply { id, body, weight }) {
			eprintln!("{why}");
		}
	}
	while let Some(reply) = gateway.next() {
		println!("{}: {:?}", reply.id, PATIENCE);
	}
}

impl Gateway {
    /// Queue a reply. A reply over the limit is refused.
    pub fn push(&mut self, reply: Reply) -> Result<(), String> {
        if reply.body.len() > LIMIT {
            return Err(format!("the reply {} has {} bytes, which is more than the limit of {LIMIT} bytes, so it is refused", reply.id, reply.body.len()));
        }
        self.pending.push_back(reply);
        Ok(())
    }

    /* The sender takes one reply at a time,
       so that a slow client holds up only itself. */
    pub fn next(&mut self) -> Option<Reply> {
        let reply = self.pending.pop_front()?;
        self.sent += 1;
        Some(reply)
    }

    pub fn summary(&self) -> String {
        match (self.sent, self.pending.len()) {
            (0, 0) => "nothing yet".to_string(),
            (sent, 0) => format!("{sent} sent"),
            (sent, left) => format!("{sent} sent, {left} waiting"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Reply {
    pub id: u64,
    pub body: String,
    pub weight: f64,
}

#[derive(Default)]
pub struct Gateway {
    pending: VecDeque<Reply>,
    sent: u64,
}
"#;

/// The start page: three recent projects, one of them gone, and the embedder of NAME. `start-long` has a project whose
/// path does not fit.
pub(super) fn start(app: &mut App, name: &str) {
    let home = PathBuf::from(HOME);
    let long = "src/a-group-with-a-long-name/and-another-one-under-it/the-project-itself/aurora";
    let first = if name == "start-long" {
        home.join(long)
    } else {
        PathBuf::from(AURORA)
    };
    let roots = [
        first,
        home.join("src").join("harbour-tools"),
        PathBuf::from("/projects").join("old-notes"),
    ];
    app.welcome.set_home(Some(home));
    app.welcome
        .set_recent(roots.to_vec(), vec![false, false, true]);
    // the scenes of an open on its way show the page of a ready desktop
    let page = if name.starts_with("start-opening") {
        "start-ready"
    } else {
        name
    };
    let embedder = match page {
        "start-ready" | "start-light" | "start-hc" | "start-long" => EmbedderStatus {
            state: EmbedderState::Running,
            device: Some(Device {
                kind: "gpu".into(),
                name: "CUDA0".into(),
                why: String::new(),
            }),
            why: None,
            fallback: None,
        },
        "start-waiting" => EmbedderStatus {
            state: EmbedderState::Waiting,
            device: None,
            why: Some("the model is being downloaded.".into()),
            fallback: None,
        },
        _ => EmbedderStatus {
            state: EmbedderState::None,
            device: None,
            why: Some("No GPU with Vulkan or CUDA was found.".into()),
            fallback: None,
        },
    };
    app.embedder = Some(embedder);
}

pub(super) fn item(name: &str, folder: bool, git: &str) -> Item {
    Item {
        name: name.into(),
        folder,
        git: git.into(),
    }
}

/// What the project's root and its `src` hold in the typing scene SCENE; its other folders are closed.
fn typing_folders(scene: &str) -> Vec<(PathBuf, Vec<Item>)> {
    let root = PathBuf::from(ROOT);
    let companion = COMPANION.trim_start_matches("src/");
    let (src_git, src) = match scene {
        "unsaved" => (
            "modified",
            vec![
                item(companion, false, "untracked"),
                item("gateway.rs", false, "modified"),
                item("main.rs", false, "modified"),
            ],
        ),
        "cursors" | "folds" | "disk" => (
            "modified",
            vec![
                item(companion, false, ""),
                item("gateway.rs", false, "modified"),
                item("main.rs", false, ""),
            ],
        ),
        "columns" | "replaced" => (
            "",
            vec![item("main.rs", false, ""), item("rates.rs", false, "")],
        ),
        "composing" | "composed" => (
            "",
            vec![
                item(companion, false, ""),
                item("gateway.rs", false, ""),
                item("names.rs", false, ""),
            ],
        ),
        _ => (
            "modified",
            vec![
                item(companion, false, "modified"),
                item("main.rs", false, "modified"),
            ],
        ),
    };
    let mut top = vec![item("docs", true, ""), item("src", true, src_git)];
    match scene {
        "unsaved" => top.push(item("tests", true, "modified")),
        "composing" | "composed" | "cursors" => top.push(item("tests", true, "")),
        "limit" => top.insert(1, item("logs", true, "")),
        _ => {}
    }
    top.push(item("Cargo.toml", false, ""));
    if scene == "unsaved" {
        top.push(item("README.md", false, ""));
    }
    vec![(root.clone(), top), (root.join("src"), src)]
}

/// A project with its Explorer, and its index in the state of NAME. `explorer-empty` and `explorer-focus` have an empty
/// folder, `explorer-listing` waits for its first listing, `explorer-filter` filters by `rs`, `explorer-away` has a hub
/// that gave up, `explorer-more` has a root with more entries than its window, `explorer-changed` shows the changed
/// files only. `explorer-long` has a project with a long name and a folder that git ignores, `explorer-away-small` a hub that
/// gave up and the changed files only in a dock of the smallest width.
pub(super) fn explorer(app: &mut App, name: &str) {
    let root = root_of(name);
    app.open_projects.show(Project::unread(root.clone()));
    let gave_up = erindi::State::GaveUp {
        why: erindi::DialFailure::NoSocket,
    };
    let away = name.starts_with("explorer-away").then_some(gave_up);
    if let Some(state) = &away {
        app.hub_state.set(&mut app.engine, state.clone());
    }
    app.open_explorer();
    let empty = matches!(name, "explorer-empty" | "explorer-focus");
    let folders = vec![
        (
            root.clone(),
            vec![
                item("assets", true, ""),
                item("docs", true, ""),
                item("src", true, "modified"),
                item(
                    "a-file-with-a-name-far-too-long-for-the-width-of-the-explorer-card.rs",
                    false,
                    "untracked",
                ),
                item("Cargo.lock", false, "ignored"),
                item("Cargo.toml", false, "modified"),
                item("README.md", false, ""),
            ],
        ),
        // the scenes of a file have tabs of files in `docs`, so it holds them
        (
            root.join("docs"),
            if name.starts_with("file") {
                vec![
                    item("empty.txt", false, ""),
                    item("notes.txt", false, ""),
                    item("slow.log", false, ""),
                ]
            } else {
                Vec::new()
            },
        ),
        (
            root.join("src"),
            [("lib.rs", ""), ("main.rs", "modified")]
                .into_iter()
                // the file of the `deleted` scenes is gone from its folder
                .filter(|(file, _)| !(name.starts_with("file-deleted") && *file == "lib.rs"))
                .map(|(file, git)| item(file, false, git))
                .collect(),
        ),
    ];
    let made = super::many::scene(name)
        .or_else(|| super::disk::scene(name).map(|_| "disk"))
        .or_else(|| typing(name));
    let mut folders = made.map_or(folders, typing_folders);
    if name.starts_with("explorer-long") {
        folders[0].1.insert(3, item("target", true, "ignored"));
    }
    if let Some(x) = app.explorers.values_mut().next() {
        if empty {
            x.listed(root.clone(), Ok((Vec::new(), 0)));
        } else if name != "explorer-listing" {
            for (dir, entries) in folders {
                // the `closed` scenes: the folder of the active file is closed, and holds its soft mark
                if name.starts_with("file-closed") && dir.ends_with("src") {
                    continue;
                }
                x.open_folder(dir.clone());
                if name == "explorer-refused" && dir.ends_with("docs") {
                    x.listed(dir, Err("permission denied".to_owned()));
                    continue;
                }
                let mut total = u32::try_from(entries.len()).unwrap_or(u32::MAX);
                if name == "explorer-more" && dir == root {
                    total += 420;
                }
                x.listed(dir, Ok((entries, total)));
            }
        }
        if name == "explorer-filter" || name.starts_with("explorer-composing") {
            // the field shows; the text is typed after the first frame, as the user types it
            x.start_filter();
        }
        if name == "explorer-changed" || name.starts_with("explorer-away-small") {
            x.toggle_changed();
        }
        // the Explorer takes this from the cell when there is a link, and a scene's app has none: put in here
        if away.is_some() {
            x.set_away(&app.hub_state.words(&app.engine).away);
        }
        x.sync(&mut app.engine);
    }
    if name == "explorer-filter" || name.starts_with("explorer-composing") {
        // as the filter's command does
        app.docs.documents().focus_field(super::WINDOW, "explorer");
    }
    let state = match name {
        "explorer-at-work" => IndexState::Running,
        "explorer-paused" => IndexState::Paused {
            why: PauseWhy::User,
            text: String::new(),
        },
        _ => IndexState::Idle,
    };
    let held = app.state_of_root(&root).held;
    held.accept(
        &mut app.engine,
        View {
            root: root.to_string_lossy().into_owned(),
            state,
            files: 1_248,
            chunks: 9_310,
            gaps: String::new(),
            version: None,
        },
    );
}
