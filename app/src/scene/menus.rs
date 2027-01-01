//! The `menu` scenes, an open menu over a made-up project, and the `card` scenes, the card of the search field on each of
//! its pages. The files, the agents and the pieces are made by hand; the menus come from the pointer and the keys, and the
//! card from its commands, as the user opens them.

use std::path::{Path, PathBuf};

use kvardi::Lp;
use lykill::{KeyCode, KeyEvent, Named};
use mot::Theme;
use mynd::{BoxFact, ScrollBy};
use skra::pieces::How;
use smidja::{Region, Vis};

use super::made::{item, ready};
use super::{WINDOW, agents, clipboard, colour, coloured};
use crate::clipboard::owner::Made;
use crate::frame::App;
use crate::history::source::Held;
use crate::menus::Ask;
use crate::palette::Mode;
use crate::project::Project;
use crate::restore::writer;

const ROOT: &str = "/projects/drgnx";
/// The project of the scene with the Agents drawer: a name that the title row cuts.
const LONG_ROOT: &str = "/projects/northern-lights-observatory-control-room";

/// The lines from 98 on of the file of these scenes; the ones before are empty.
const GATEWAY: &str = r#"use std::collections::VecDeque;

/// Sends one request, and again if the server is busy.
pub async fn send(&self, request: Request) -> Result<Reply> {
    for attempt in 0..self.tries {
        let reply = self.client.execute(request.clone()).await?;
        if reply.status() != Status::Busy {
            return Reply::read(reply).await;
        }
        let wait = next_wait(attempt).max(FIRST_WAIT);
        log::info!("busy, attempt {attempt}");
        sleep(wait).await;
    }
    Err(Error::Busy)
}

/// The name of the ledger in the path of a request.
fn ledger_name(path: &str) -> Option<&str> {
    let name = path.strip_prefix("/ledger/")?;
    name.split('/').next()
}

/// The time to wait before the next attempt.
fn next_wait(attempt: u32) -> Duration {
    let base = FIRST_WAIT * 2u32.pow(attempt.min(6));
    base + jitter(base / 4)
}

pub struct Gateway {
    client: Client,
    tries: u32,
    pending: VecDeque<Reply>,
}
"#;
/// The first of these lines, and the line and the columns of the selection, from 0.
const FIRST: usize = 97;
const LINE: usize = 106;
const SELECTED: (usize, usize) = (19, 28);

/// The size of the window of the scene NAME; none when it is not one of these.
pub(super) fn size(name: &str) -> Option<(i32, i32)> {
    let mut parts = name.split('-');
    let (kind, scene) = (parts.next()?, parts.next()?);
    Some(match (kind, scene) {
        // the pictures are 900 wide with an Explorer; a real window folds it until 1072
        ("menu", "text" | "off" | "offkey") => (1100, 600),
        ("menu", "agent") => (480, 460),
        ("menu", _) => (1100, 500),
        ("card", "400") => (400, 600),
        ("card", "480") => (480, 540),
        ("card", "1920") => (1920, 640),
        ("card", "typed" | "typedfile") => (960, 380),
        ("card", "low") => (960, 340),
        ("card", "tiles") => (1200, 560),
        ("card", _) => (960, 540),
        _ => return None,
    })
}

fn show(b: &saman::Blocking, app: &mut App, theme: &Theme) -> villa::Result<()> {
    app.sync_clipboard(b);
    app.sync_agents();
    app.sync_chrome();
    app.scene_frame(b, WINDOW, theme)?;
    Ok(())
}

fn press(b: &saman::Blocking, app: &mut App, key: Named) {
    app.key(b, WINDOW, KeyEvent::plain(KeyCode::Named(key)));
}

/// The project ROOT with its Explorer and its agents.
fn project(app: &mut App, root: &Path, agents: &str) -> villa::Result<()> {
    app.open_projects.show(Project::unread(root.to_path_buf()));
    app.open_explorer();
    let folders = [
        (
            root.to_path_buf(),
            vec![
                item("src", true, ""),
                item("tests", true, ""),
                item("docs", true, ""),
                item("Cargo.toml", false, ""),
                item("README.md", false, ""),
            ],
        ),
        (
            root.join("src"),
            vec![
                item("agents", true, ""),
                item("client.rs", false, ""),
                item("gateway.rs", false, "modified"),
                item("ledger.rs", false, ""),
                item("reply.rs", false, "untracked"),
            ],
        ),
        (
            root.join("tests"),
            vec![item("gateway.rs", false, ""), item("ledger.rs", false, "")],
        ),
    ];
    if let Some(x) = app.explorers.values_mut().next() {
        for (dir, entries) in folders {
            x.open_folder(dir.clone());
            let total = u32::try_from(entries.len()).unwrap_or(u32::MAX);
            x.listed(dir, Ok((entries, total)));
        }
        x.sync(&mut app.engine);
    }
    let rows = agents::answer(agents)?;
    app.hold_made_agents(root.to_path_buf(), rows, agents::NOW, false);
    app.made_branch("main", 0, 0);
    app.hold_past(Held::default());
    let refused = |r: smidja::Refusal| villa::Error::refused(r.to_string());
    // the "1 needs you" of the title row, with no notice over the menu
    app.intent(WINDOW, |d, _| Ok(d.set_attention(1, Vec::new())))
        .map_err(refused)?;
    if app.palette_area(WINDOW).0 >= 700.0 {
        let user = smidja::Origin::User;
        app.intent(WINDOW, |d, w| {
            d.side(w, Region::Right, Vis::Hide, user)?;
            d.side(w, Region::Left, Vis::Show, user)
        })
        .map_err(refused)?;
    }
    Ok(())
}

/// The file NAME of ROOT, which takes edits when FIXED is not so, in a tab of its own.
fn open(app: &mut App, root: &Path, name: &str, fixed: bool) -> villa::Result<()> {
    let file = root.join(name);
    let text = "\n".repeat(FIRST) + GATEWAY;
    let why = fixed.then_some(skjal::ReadOnlyWhy::Perm);
    let doc = skjal::Document::open_bytes(&file, text.as_bytes(), why);
    app.hold_made(file.clone(), doc);
    app.open_tab(WINDOW, &file, smidja::How::Pin)?;
    app.sync_chrome();
    Ok(())
}

/// The view that shows is at the first line of [`GATEWAY`], with the cursor in it, or with a word selected.
fn look(app: &mut App, selects: bool) -> villa::Result<()> {
    let (tab, view) = app
        .shown_view(WINDOW)
        .ok_or_else(|| villa::Error::internal("The scene shows no file."))?;
    let doc = app.doc_of_tab(tab);
    let docs = app.docs.documents();
    docs.scroll_view(view, ScrollBy::Top);
    docs.scroll_view(view, ScrollBy::Lines(FIRST as i64));
    docs.goto_line(&mut app.engine, view, LINE, SELECTED.0);
    let Some(doc) = doc.filter(|_| selects) else {
        return Ok(());
    };
    let line = docs.text_doc(doc, |d| d.buffer().line_chars(LINE))?;
    if let Some(line) = line {
        let me = docs.user_writer();
        let word = skjal::Sel {
            anchor: line.start + SELECTED.1,
            head: line.start + SELECTED.0,
        };
        docs.set_cursors(&mut app.engine, view, me, &[word])?;
    }
    Ok(())
}

/// The pieces of the scene `menu-clipboard`, the oldest use first.
fn pieces() -> Made {
    let texts = [
        "Err(Error::Busy)",
        "https://docs.rs/tokio",
        "cargo update --workspace",
        "pending: VecDeque<Reply>",
        "fn ledger_name(path: &str) -> Option<&str>",
        "next_wait(attempt).max(FIRST_WAIT)",
    ];
    let pieces = (1..).zip(texts).map(|(n, text): (u8, _)| {
        let from = clipboard::file(ROOT, "src/gateway.rs", 107);
        clipboard::piece(n, How::Copied, from, text, (0, 9, u64::from(n)))
    });
    Made {
        pieces: pieces.collect(),
        ..Made::default()
    }
}

/// The secondary button is pressed at (X, Y), and the pointer goes to the row of the menu that says ON.
fn right_click(
    b: &saman::Blocking,
    app: &mut App,
    theme: &Theme,
    (x, y): (f32, f32),
    on: &str,
) -> villa::Result<()> {
    app.run_menu(b, WINDOW, Ask::At((Lp(x), Lp(y))));
    show(b, app, theme)?;
    if on.is_empty() {
        return Ok(());
    }
    let boxes = app.menu_boxes(WINDOW);
    let row = boxes.iter().find(|x| x.kind == "text" && x.text == on);
    let row = row.ok_or_else(|| villa::Error::internal(format!("The menu has no row {on}.")))?;
    let at = (
        Lp(row.rect.x.0 + 2.0),
        Lp(row.rect.y.0 + row.rect.h.0 / 2.0),
    );
    app.menu_moved(WINDOW, at);
    Ok(())
}

/// How far the page of the scene SCENE is below the group File in the groups of the card; none when it shows no group.
fn group_at(scene: &str) -> Option<usize> {
    let groups = [
        "file",
        "edit",
        "selection",
        "view",
        "go",
        "run",
        "agents",
        "window",
        "help",
        "all",
    ];
    groups.iter().position(|g| *g == scene)
}

/// The middle of the part of the window with the tag TAG.
fn middle_of(app: &App, tag: &str) -> villa::Result<(f32, f32)> {
    let place = app.place_of(WINDOW, tag);
    let r = place.ok_or_else(|| villa::Error::internal(format!("The scene has no {tag}.")))?;
    Ok((r.x.0 + r.w.0 / 2.0, r.y.0 + r.h.0 / 2.0))
}

/// The middle of the first of BOXES that IS says.
fn middle(boxes: &[BoxFact], is: impl Fn(&BoxFact) -> bool) -> villa::Result<(f32, f32)> {
    let r = boxes.iter().find(|x| is(x)).map(|x| x.rect);
    let r = r.ok_or_else(|| villa::Error::internal("The scene has no part to click on."))?;
    Ok((r.x.0 + r.w.0 / 2.0, r.y.0 + r.h.0 / 2.0))
}

/// The state of the scene NAME, up to its last frame.
pub(super) fn draw(
    b: &saman::Blocking,
    app: &mut App,
    theme: &Theme,
    name: &str,
) -> villa::Result<()> {
    let mut parts = name.split('-');
    let is_card = parts.next() == Some("card");
    let scene = parts.next().unwrap_or_default();
    let hub = ready()?;
    app.hub_state.set(&mut app.engine, hub);
    let agent = scene == "agent";
    let root = PathBuf::from(if agent { LONG_ROOT } else { ROOT });
    project(app, &root, if agent { "need" } else { "empty" })?;
    if matches!(scene, "tab" | "tiles") {
        open(app, &root, "src/ledger.rs", false)?;
    }
    if scene == "tiles" {
        app.split_file_tab(WINDOW, &root.join("src/ledger.rs"))?;
    }
    let fixed = scene.starts_with("off");
    open(app, &root, "src/gateway.rs", fixed)?;
    let parses = colour(b, app, theme)?;
    let tab = app.current_tab(WINDOW);
    app.keys_to(WINDOW, tab);
    show(b, app, theme)?;
    look(app, !is_card && (fixed || scene == "text"))?;
    show(b, app, theme)?;
    if is_card {
        card(b, app, theme, scene)?;
    } else {
        menu(b, app, theme, scene)?;
    }
    show(b, app, theme)?;
    if let Some(parses) = parses {
        coloured(b, app, theme, &parses)?;
    }
    Ok(())
}

fn menu(b: &saman::Blocking, app: &mut App, theme: &Theme, scene: &str) -> villa::Result<()> {
    match scene {
        "text" | "off" => right_click(b, app, theme, (510.0, 302.0), "Copy")?,
        "offkey" => {
            right_click(b, app, theme, (510.0, 302.0), "")?;
            for _ in 0..3 {
                press(b, app, Named::Down);
            }
        }
        "file" => right_click(b, app, theme, (140.0, 190.0), "Open")?,
        "folder" => right_click(b, app, theme, (140.0, 242.0), "New file here\u{2026}")?,
        "edge" => right_click(b, app, theme, (140.0, 384.0), "")?,
        // the number of the line of the cursor
        "lines" => right_click(b, app, theme, (285.0, 302.0), "")?,
        "path" => {
            let boxes = app.window_boxes(WINDOW);
            // the part of the path, and not the folder of the Explorer
            let at = middle(&boxes, |x| x.text == "src" && x.rect.x.0 > 260.0)?;
            right_click(b, app, theme, at, "Copy path")?;
        }
        "project" => {
            let at = middle_of(app, "title-name")?;
            right_click(b, app, theme, at, "")?;
        }
        "status" => {
            let at = middle_of(app, "position")?;
            right_click(b, app, theme, at, "")?;
        }
        "notice" => {
            app.notices
                .post(writer::refused(Some(&skra::Trouble::DiskFull)));
            app.sync_chrome();
            show(b, app, theme)?;
            let boxes = app.notice_boxes(WINDOW);
            let at = middle(&boxes, |x| x.kind == "text" && !x.text.is_empty())?;
            right_click(b, app, theme, at, "")?;
        }
        "field" => {
            app.run_id(b, WINDOW, "explorer.filter", serde_json::Value::Null);
            show(b, app, theme)?;
            let boxes = app.window_boxes(WINDOW);
            let at = middle(&boxes, |x| x.kind == "input")?;
            right_click(b, app, theme, at, "")?;
        }
        "tab" => {
            let ledger = Path::new(ROOT).join("src/ledger.rs");
            open(app, Path::new(ROOT), "src/reply.rs", false)?;
            app.open_tab(
                WINDOW,
                &Path::new(ROOT).join("src/gateway.rs"),
                smidja::How::Pin,
            )?;
            show(b, app, theme)?;
            let boxes = app.window_boxes(WINDOW);
            let words = ledger.file_name().map(|n| n.to_string_lossy());
            // the tab, and not the row of the Explorer, which is before it
            let on = boxes
                .iter()
                .find(|x| x.rect.x.0 > 260.0 && Some(x.text.as_str()) == words.as_deref())
                .ok_or_else(|| villa::Error::internal("The scene has no second tab."))?;
            let at = (on.rect.x.0 + 20.0, 60.0);
            right_click(b, app, theme, at, "Copy path")?;
        }
        "keyboard" => {
            app.docs.documents().focus_list(WINDOW, "explorer");
            for _ in 0..12 {
                let row = app.selected_explorer_row(WINDOW);
                if row.is_some_and(|r| r.contains("ledger.rs")) {
                    break;
                }
                press(b, app, Named::Down);
                show(b, app, theme)?;
            }
            app.run_id(b, WINDOW, "menu.open", serde_json::Value::Null);
        }
        "clipboard" => {
            app.pieces.hold_made(pieces());
            app.clip_command(b, WINDOW, "clipboard.open")?;
            show(b, app, theme)?;
            show(b, app, theme)?;
            let boxes = app.window_boxes(WINDOW);
            let on = boxes.iter().rfind(|x| x.text.starts_with("fn ledger_name"));
            let on = on.ok_or_else(|| villa::Error::internal("The scene has no second piece."))?;
            let at = (478.0, on.rect.y.0 + on.rect.h.0 / 2.0);
            right_click(b, app, theme, at, "Paste")?;
        }
        "agent" => {
            app.agents_command(WINDOW, "agent.focus", None)?;
            show(b, app, theme)?;
            show(b, app, theme)?;
            let boxes = app.agents_boxes(WINDOW);
            let on = boxes.iter().find(|x| x.text.starts_with("Kimi"));
            let on = on.ok_or_else(|| villa::Error::internal("The scene has no third agent."))?;
            let at = (168.0, on.rect.y.0 + on.rect.h.0 / 2.0);
            right_click(b, app, theme, at, "Take over")?;
        }
        _ => return Err(villa::Error::internal("There is no such menu scene.")),
    }
    Ok(())
}

fn card(b: &saman::Blocking, app: &mut App, theme: &Theme, scene: &str) -> villa::Result<()> {
    let root = Path::new(ROOT);
    let recent = [
        "README.md",
        "Cargo.toml",
        "tests/gateway.rs",
        "src/reply.rs",
        "src/client.rs",
        "src/ledger.rs",
        "src/gateway.rs",
    ];
    for file in recent {
        app.palette.window_shows(WINDOW, Some(root.join(file)), 50);
    }
    for id in ["clipboard.open", "edit.undo", "view.goto-line"] {
        app.palette.ran(id);
    }
    let (files, typed): (&[&str], &str) = match scene {
        "typed" => (&["src/save.rs", "src/saved_names.rs"], "sav"),
        "typedfile" => (&["src/open.rs", "src/open_requests.rs"], "open"),
        _ => (&[], ""),
    };
    let group = group_at(scene);
    match scene {
        _ if group.is_some() => {
            app.palette_file_menu(WINDOW);
            show(b, app, theme)?;
            for _ in 0..group.unwrap_or(0) {
                press(b, app, Named::Down);
            }
            press(b, app, Named::Right);
        }
        "tiles" => {
            app.palette_open(WINDOW, Mode::Commands);
        }
        _ => {
            app.palette_open(WINDOW, Mode::Files);
        }
    }
    show(b, app, theme)?;
    if group.is_some() || scene == "tiles" {
        return Ok(());
    }
    let files: Vec<PathBuf> = files.iter().map(|f| root.join(f)).collect();
    app.card_files(Some(root), &files, String::new());
    app.card_fill();
    for c in typed.chars() {
        app.key(b, WINDOW, KeyEvent::ch(c));
    }
    Ok(())
}
