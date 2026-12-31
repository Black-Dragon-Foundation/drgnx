//! The `clipboard` scenes: the Clipboard beside a file, in a narrow tile, empty, with the keys on a filter, and one for each
//! state of its rows and strips; and the small list over a file (`small…`). The pieces are made by hand; the selection, the
//! search and the preview come from keys, as the user gives them.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};

use lykill::{KeyCode, KeyEvent, Named};
use mot::Theme;
use mynd::ScrollBy;
use skra::pieces::{How, Keep, NoDisk, Origin, Piece, PieceId, PieceState, Use};
use skra::{DocId, EventId, Trouble, WriterId};
use smidja::{Region, Side, Vis};

use super::made::{open_typed, ready};
use super::{WINDOW, colour, coloured};
use crate::clipboard::owner::{Made, NotKept};
use crate::clipboard::rows::Row;
use crate::frame::App;
use crate::history::source::Held;
use crate::project::Project;

/// The project of these scenes, and another one that a piece is from. They are names only.
pub(super) const ROOT: &str = "/projects/drgnx";
const OTHER: &str = "/projects/notes-app";

/// The file beside the Clipboard, from line 100 on: a function was deleted at line 118.
const GATEWAY: &str = r#"    pub fn next(&mut self) -> Option<Reply> {
        self.pending.pop_front()
    }

    /// Sends one request, and again if the server is busy.
    pub async fn send(&self, request: Request) -> Result<Reply> {
        for attempt in 0..self.tries {
            let reply = self.client.execute(request.clone()).await?;
            if reply.status() != StatusCode::TOO_MANY_REQUESTS {
                return Reply::read(reply).await;
            }
            let wait = next_wait(attempt).max(FIRST_WAIT);
            log::info!("busy, attempt {attempt}: {} s", wait.as_secs());
            sleep(wait).await;
        }
        Err(Error::Busy)
    }
}

const FIRST_WAIT: Duration = Duration::from_secs(1);

/// The name of the ledger in the path of a request.
fn ledger_name(path: &str) -> Option<&str> {
    let name = path.strip_prefix("/ledger/")?;
    name.split('/').next()
}

/// The wait before the next attempt. It grows with each one.
fn next_wait(attempt: u32) -> Duration {
    let seconds = 2u64.pow(attempt);
    let wait = Duration::from_secs(seconds.min(60));
    wait + jitter()
}

/// A part of a second, different for each client.
///
/// Without it, all clients that the server sent away
/// come back together, and the server is busy again.
fn jitter() -> Duration {
    Duration::from_millis(rand::random::<u64>() % 500)
}
"#;

/// The function that was deleted.
pub(super) const RETRY: &str = r#"fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get("retry-after")?.to_str().ok()?;
    let seconds: u64 = value.trim().parse().ok()?;
    if seconds == 0 {
        return None;
    }
    // A server can ask for hours. We wait at most one minute.
    Some(Duration::from_secs(seconds.min(60)))
}"#;

const QUERY: &str = "SELECT id, name, owner, created_at, changed_at, size_bytes, pack_id, parent_id, kind, state, hash \
FROM ledger_entry JOIN pack ON pack.id = ledger_entry.pack_id WHERE owner = ?1 AND state IN (?2, ?3, ?4) AND changed_at \
BETWEEN ?5 AND ?6 AND size_bytes < 262144 ORDER BY changed_at DESC, id LIMIT 200 OFFSET ?7";

const PACKAGE: &str = "{ \"name\": \"ledger\", \"private\": true }\n// 2\n// 3\n// 4\n// 5\n// 6\n// 7\n// 8\n// 9\n\
// 10\n// 11\n// 12";

/// A text from right to left.
const GREETING: &str =
    "\u{645}\u{631}\u{62d}\u{628}\u{627} \u{628}\u{627}\u{644}\u{639}\u{627}\u{644}\u{645}";

/// The name of a file that is too long for a button.
pub(super) const LONG_NAME: &str =
    "reconnect-after-the-server-was-busy-and-said-when-to-come-again.rs";

/// The whole file: 99 lines, and [`GATEWAY`].
pub(super) fn gateway() -> String {
    let mut text = "//! The gateway\n".to_owned();
    for n in 2..99 {
        text.push_str(&format!("// Rule {n} of the gateway.\n"));
    }
    text.push_str("impl Gateway {\n");
    text + GATEWAY
}

/// The time of a day: so many days before now, the hour and the minute.
pub(super) type Time = (u64, u64, u64);

/// TIME in milliseconds since 1970, on the clock of this machine.
pub(super) fn at((days, hour, minute): Time) -> u64 {
    let now = stund::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let today = now - now % 60 - u64::from(stund::local(now).minute) * 60;
    (today + (hour * 60 + minute) * 60).saturating_sub(days * 86_400) * 1000
}

pub(super) fn file(project: &str, name: &str, line: u64) -> Origin {
    Origin::File {
        project: project.into(),
        path: Path::new(project).join(name),
        line: line - 1,
        step: None,
    }
}

fn program(name: Option<&str>) -> Origin {
    Origin::Outside {
        program: name.map(str::to_owned),
    }
}

/// A piece with the number N.
pub(super) fn piece(n: u8, how: How, origin: Origin, text: &str, time: Time) -> Piece {
    Piece {
        id: PieceId([n; 16]),
        used: Use {
            time_ms: at(time),
            how,
            origin,
            parts: Vec::new(),
        },
        text: Arc::from(text),
        name: None,
        state: PieceState::Kept,
        keep: Keep::Disk,
    }
}

/// The numbers of the pieces that a scene does something to.
const STORE_PATH: u8 = 20;
const CUT: u8 = 18;

/// The pieces of the approved pictures, the oldest use first.
fn pieces() -> Vec<Piece> {
    let pin = |n, name: &str, text: &str| Piece {
        name: Some(name.to_owned()),
        state: PieceState::Pinned,
        ..piece(n, How::Copied, Origin::Field, text, (9, 9, 0))
    };
    let copy = |n, origin, text, time| piece(n, How::Copied, origin, text, time);
    vec![
        pin(
            1,
            "licence header",
            "// SPDX-License-Identifier: GPL-3.0-or-later\n// See LICENSES.",
        ),
        pin(
            2,
            "review checklist",
            "- [ ] Tests fail first\n- [ ] Docs\n- [ ] Names\n- [ ] Pictures\n- [ ] Limits\n- [ ] Words",
        ),
        pin(
            3,
            "the sentence for a pull request that changes the public format",
            "This changes the public format.\nOld files are read one time.\nThe guide says how.",
        ),
        copy(12, file(OTHER, "package.json", 1), PACKAGE, (1, 16, 45)),
        copy(13, program(None), QUERY, (0, 11, 2)),
        copy(
            14,
            file(ROOT, "docs/greeting.txt", 2),
            GREETING,
            (0, 13, 20),
        ),
        copy(
            15,
            Origin::Agent {
                name: "Claude".to_owned(),
            },
            "The limit is 256 KB for one pack.\nA larger one is cut.\nThe parts have numbers.\nThe last one is short.",
            (0, 13, 55),
        ),
        copy(
            16,
            Origin::Terminal {
                project: ROOT.into(),
            },
            "cargo nextest run -p skjal --no-fail-fast",
            (0, 14, 12),
        ),
        piece(
            CUT,
            How::Cut,
            file(ROOT, "src/gateway.rs", 3),
            "use std::time::Duration;\nuse std::collections::VecDeque;\nuse http::HeaderMap;",
            (0, 14, 29),
        ),
        copy(
            STORE_PATH,
            file(ROOT, "src/ledger.rs", 14),
            "store_path",
            (0, 14, 36),
        ),
        copy(
            21,
            program(Some("Firefox")),
            "https://docs.rs/zstd/latest/zstd/stream/index.html",
            (0, 14, 38),
        ),
    ]
}

/// TEXT that was deleted in the file NAME at LINE.
fn deleted(seq: u64, name: &str, line: u64, text: &'static str, time: Time) -> Row {
    let deletion = skjal::Deletion {
        id: EventId {
            writer: WriterId::default(),
            seq,
        },
        time_ms: at(time),
        line: line - 1,
        replaced: false,
        parts: vec![Cow::Borrowed(text)],
    };
    let path = Path::new(ROOT).join(name);
    Row::deletion(DocId(u64::MAX), &deletion, Path::new(ROOT), &path)
}

/// A thousand pieces: among them one with a very long line, and one of a file with a long name.
fn thousand() -> Vec<Piece> {
    let long = "a-file-with-a-name-far-too-long-for-the-column-of-the-origin.rs";
    (0..1000u64)
        .map(|n| {
            let text = match n {
                998 => "0123456789 ".repeat(8000),
                _ => format!("let slot_{n} = gateway.slot({n});"),
            };
            let name = if n == 997 { long } else { "slots.rs" };
            let time = (0, n / 60, n % 60);
            let mut p = piece(0, How::Copied, file(ROOT, name, n + 1), &text, time);
            p.id.0[..8].copy_from_slice(&n.to_le_bytes());
            p
        })
        .collect()
}

/// What was deleted in closed files in the scene SCENE.
fn closed(scene: &str) -> Vec<Row> {
    let retry = deleted(1, "src/gateway.rs", 120, RETRY, (0, 14, 31));
    match scene {
        // in some the scene deletes a line of the open file
        "empty" | "on" | "many" | "nodeleted" | "heredeleted" | "undo" | "nohere" => Vec::new(),
        "deleted" => {
            let old = "let old = cfg.clone();\ncfg.merge(new);";
            vec![retry, deleted(2, "src/config.rs", 88, old, (0, 10, 15))]
        }
        _ => vec![retry],
    }
}

/// What the pieces are in the scene SCENE.
fn made(scene: &str) -> Made {
    let mut out = Made {
        pieces: pieces(),
        ..Made::default()
    };
    let of = |n| PieceId([n; 16]);
    match scene {
        "empty" | "on" => return Made::default(),
        "many" => {
            return Made {
                pieces: thousand(),
                ..Made::default()
            };
        }
        "narrow" => {
            out.paused = true;
            let cut = out.pieces.iter().position(|p| p.id == of(CUT));
            out.gone.extend(cut.map(|at| out.pieces.remove(at)));
        }
        "search" | "marks" | "unequal" => {
            let from = |line| file(ROOT, "src/gateway.rs", line);
            let none = piece(10, How::Cut, from(64), "return None;", (0, 9, 50));
            let call = "retry_after(&headers)";
            let call = piece(11, How::Copied, from(88), call, (0, 10, 2));
            out.pieces.splice(4..4, [none, call]);
        }
        "secret" => out.not_kept = Some(NotKept::Secret),
        "large" => out.not_kept = Some(NotKept::TooLarge { bytes: 40 << 20 }),
        "asked" | "ignored" => {
            for p in out.pieces.iter_mut().filter(|p| p.id == of(STORE_PATH)) {
                p.keep = Keep::Memory;
            }
            out.asked = (scene == "asked").then(|| of(STORE_PATH));
        }
        "failed" => {
            let why = "You do not have permission to write in this folder";
            out.failed = Some((of(STORE_PATH), why.to_owned()));
        }
        "full" => out.no_disk = Some(NoDisk::Trouble(Trouble::DiskFull)),
        "other" => out.no_disk = Some(NoDisk::OtherProgram),
        "newer" => out.no_disk = Some(NoDisk::Newer { version: 2 }),
        "nocopied" => out.pieces.clear(),
        "nooutside" => out
            .pieces
            .retain(|p| !matches!(p.used.origin, Origin::Outside { .. })),
        "nohere" => {
            out.pieces.retain(|p| match &p.used.origin {
                Origin::File { project, .. } | Origin::Terminal { project } => {
                    project != Path::new(ROOT)
                }
                _ => true,
            });
        }
        // the newest one is more lines than the list and the preview show, or a line that is too long for both
        "long" | "rtl" => {
            let (name, text) = if scene == "long" {
                (
                    "src/gateway.rs",
                    GATEWAY.lines().take(24).collect::<Vec<_>>(),
                )
            } else {
                ("docs/greeting.txt", vec![GREETING; 12])
            };
            let text = text.join(if scene == "long" { "\n" } else { " " });
            let from = file(ROOT, name, 2);
            out.pieces
                .push(piece(22, How::Copied, from, &text, (0, 14, 39)));
        }
        _ => {}
    }
    out
}

/// The keys of the scene SCENE, after the Clipboard opened and its first command ran.
fn keys(scene: &str) -> Vec<KeyEvent> {
    let key = |n| KeyEvent::plain(KeyCode::Named(n));
    let down = |n| vec![key(Named::Down); n];
    match scene {
        "search" => "ret".chars().map(KeyEvent::ch).collect(),
        // each hit gets a mark, and the first one is the selected one again; or two of them
        "marks" | "unequal" => {
            let mut out: Vec<KeyEvent> = "ret".chars().map(KeyEvent::ch).collect();
            let marks = if scene == "marks" { 3 } else { 2 };
            for _ in 0..marks {
                out.extend([key(Named::Down), KeyEvent::ch(' ')]);
            }
            out.extend(vec![key(Named::Up); marks - 1]);
            out
        }
        "nohit" | "deletednohit" => "ledgr".chars().map(KeyEvent::ch).collect(),
        "empty" | "on" | "many" | "asks" => Vec::new(),
        // back over the projects to the filters
        "deleted" => vec![
            KeyEvent {
                shift: true,
                ..key(Named::Tab)
            };
            2
        ],
        "nodeleted" | "nocopied" | "nooutside" | "nohere" | "heredeleted" | "undo" | "here" => {
            Vec::new()
        }
        "secret" | "large" | "long" | "rtl" => down(3),
        "asked" | "ignored" | "failed" | "medium" | "open" => down(4),
        "narrow" => down(7),
        "text" => {
            let mut out = down(5);
            out.push(key(Named::Tab));
            out
        }
        _ => down(5),
    }
}

/// The views are drawn, and what they show is what the app holds.
fn show(b: &saman::Blocking, app: &mut App, theme: &Theme) -> villa::Result<()> {
    app.sync_clipboard(b);
    app.sync_chrome();
    app.scene_frame(b, WINDOW, theme)?;
    Ok(())
}

pub(super) fn refused(why: smidja::Refusal) -> villa::Error {
    villa::Error::refused(why.to_string())
}

/// The state of the scene NAME, up to its last frame.
pub(super) fn draw(
    b: &saman::Blocking,
    app: &mut App,
    theme: &Theme,
    name: &str,
) -> villa::Result<()> {
    let scene = name.split('-').nth(1).unwrap_or_default();
    let hub = ready()?;
    app.hub_state.set(&mut app.engine, hub);
    app.open_projects.show(Project::unread(PathBuf::from(ROOT)));
    app.intent(WINDOW, |d, w| {
        d.side(w, Region::Left, Vis::Hide, smidja::Origin::User)?;
        d.side(w, Region::Right, Vis::Hide, smidja::Origin::User)
    })
    .map_err(refused)?;
    app.pieces.hold_made(made(scene));
    app.clip.closed.hold(closed(scene));
    app.clip.desktop = "GNOME".to_owned();
    if scene.ends_with("nohit") {
        // the older changes can have what no piece has
        app.hold_past(Held::default());
    }
    if scene == "on" {
        // for this picture only: no file and no hub has it
        let on = serde_json::json!(true);
        app.settings()
            .set_override(b, "clipboard.outside", on, None, "scene")?;
    }
    let beside = !matches!(scene, "empty" | "on" | "alone");
    let parses;
    let mut file_view = None;
    if beside {
        let name = if scene == "name" {
            LONG_NAME
        } else {
            "gateway.rs"
        };
        let file = PathBuf::from(format!("{ROOT}/src/{name}"));
        if scene == "readonly" {
            let why = Some(skjal::ReadOnlyWhy::Perm);
            let doc = skjal::Document::open_bytes(&file, gateway().as_bytes(), why);
            app.hold_made(file.clone(), doc);
            app.open_tab(WINDOW, &file, smidja::How::Pin)?;
            app.sync_chrome();
        } else {
            open_typed(b, app, &file.to_string_lossy(), &gateway(), (0, 15, "."))?;
        }
        parses = colour(b, app, theme)?;
        // the keys go to the text: a paste goes in there
        let tab = app.current_tab(WINDOW);
        app.keys_to(WINDOW, tab);
        app.scene_frame(b, WINDOW, theme)?;
        if let Some((_, view)) = app.shown_view(WINDOW) {
            file_view = Some(view);
            let docs = app.docs.documents();
            docs.scroll_view(view, ScrollBy::Top);
            if scene == "bottom" {
                // a page less one line: how many rows the view has. The cursor has two rows below it
                docs.scroll_view(view, ScrollBy::Pages(1));
                let rows = docs.top_line(view).unwrap_or_default() as i64 + 1;
                docs.scroll_view(view, ScrollBy::Lines(121 - 2 * rows));
            } else {
                docs.scroll_view(view, ScrollBy::Lines(99));
            }
            let line = match scene {
                "undo" => 118,
                // no room for the list over the row of the cursor
                "smalllow" => 104,
                // a line with an indent
                "smallindent" => 123,
                _ => 117,
            };
            docs.goto_line(&mut app.engine, view, line, 0);
            if let Some(doc) = tab
                .and_then(|t| app.doc_of_tab(t))
                .filter(|_| scene == "marks")
            {
                // a cursor in each empty line between two functions
                let docs = app.docs.documents();
                let at = docs.text_doc(doc, |d| {
                    let starts = [117, 125, 132].map(|line| d.buffer().line_chars(line));
                    let starts = starts.into_iter().flatten().map(|l| l.start);
                    starts
                        .map(|at| skjal::Sel {
                            anchor: at,
                            head: at,
                        })
                        .collect::<Vec<_>>()
                })?;
                let me = docs.user_writer();
                docs.set_cursors(&mut app.engine, view, me, &at)?;
            }
        }
        if scene == "undo" {
            // the user deletes the line
            let key = |n| KeyEvent::plain(KeyCode::Named(n));
            let to_end = KeyEvent {
                shift: true,
                ..key(Named::End)
            };
            for key in [to_end, key(Named::Delete)] {
                app.key(b, WINDOW, key);
            }
        }
        app.note_targets();
    } else {
        // the text below the list has colours without a file too
        parses = colour(b, app, theme)?;
    }
    if scene.starts_with("small") {
        small(b, app, theme, scene)?;
        return done(b, app, theme, parses);
    }
    app.clip_command(b, WINDOW, "clipboard.open")?;
    if let Some(tab) = app.current_tab(WINDOW) {
        app.pieces.hold_gone_in(tab.0);
    }
    if beside {
        let group = app.group_ids(WINDOW).first().copied();
        let group = group.ok_or_else(|| villa::Error::internal("The scene has no group."))?;
        // the Clipboard is at the right, or below the file
        let (side, sizes) = match scene {
            "narrow" | "text" | "open" | "here" | "name" | "narrowedit" | "narroweditasks" => {
                (Side::Right, [1022.0, 400.0])
            }
            "medium" => (Side::Right, [972.0, 450.0]),
            "low" => (Side::Down, [532.0, 300.0]),
            _ => (Side::Right, [690.0, 732.0]),
        };
        app.intent(WINDOW, |d, w| {
            d.split(group, side, smidja::Origin::User)?;
            d.resize_split(w, &[], &sizes, smidja::Origin::User)
        })
        .map_err(refused)?;
    }
    // the list is there after the first frame, and has the keys
    show(b, app, theme)?;
    if let Some(view) = file_view.filter(|_| scene == "low") {
        // the file is low now too, and has the whole preview
        app.docs.documents().scroll_view(view, ScrollBy::Lines(10));
    }
    if scene == "undo" {
        app.clip.hold_deletions_at(at((0, 14, 40)));
    }
    let filters: &[&str] = match scene {
        "deleted" | "nodeleted" | "deletednohit" | "undo" => &["clipboard.filter-deleted"],
        "nocopied" => &["clipboard.filter-copied"],
        "nooutside" => &["clipboard.filter-outside"],
        "nohere" | "here" => &["clipboard.this-project"],
        "heredeleted" => &["clipboard.this-project", "clipboard.filter-deleted"],
        _ => &[],
    };
    for id in filters {
        app.clip_command(b, WINDOW, id)?;
        show(b, app, theme)?;
    }
    for key in keys(scene) {
        app.key(b, WINDOW, key);
        app.sync_clipboard(b);
    }
    let last: &[&str] = match scene {
        "asks" | "undo" => &["clipboard.delete"],
        "open" => &["clipboard.filters", "clipboard.more"],
        "pinned" => &["clipboard.pin"],
        "naming" => &["clipboard.name"],
        "edit" | "narrowedit" | "editasks" | "narroweditasks" => &["clipboard.edit"],
        _ => &[],
    };
    for id in last {
        app.clip_command(b, WINDOW, id)?;
    }
    show(b, app, theme)?;
    let typed = match scene {
        "naming" => "the imports",
        "edit" | "narrowedit" | "editasks" | "narroweditasks" => "// ",
        _ => "",
    };
    for ch in typed.chars() {
        app.key(b, WINDOW, KeyEvent::ch(ch));
        app.sync_clipboard(b);
    }
    show(b, app, theme)?;
    if scene.ends_with("editasks") {
        app.clip_command(b, WINDOW, "clipboard.back")?;
    }
    show(b, app, theme)?;
    done(b, app, theme, parses)
}

/// The last frame has the colours of PARSES.
fn done(
    b: &saman::Blocking,
    app: &mut App,
    theme: &Theme,
    parses: Option<mpsc::Receiver<()>>,
) -> villa::Result<()> {
    if let Some(parses) = parses {
        coloured(b, app, theme, &parses)?;
    }
    Ok(())
}

/// The small list over the file, for the scene SCENE, up to the frame before the last one.
fn small(b: &saman::Blocking, app: &mut App, theme: &Theme, scene: &str) -> villa::Result<()> {
    let key = |n| KeyEvent::plain(KeyCode::Named(n));
    let emacs = scene == "smallyank";
    if emacs {
        app.use_profile("emacs")?;
    }
    if emacs || scene == "smallreplace" {
        // the newest piece was pasted just now
        let row = app.pieces.rows().first().map(|p| Arc::clone(&p.text));
        if let (Some(text), Some((_, view))) = (row, app.shown_view(WINDOW)) {
            let docs = app.docs.documents();
            let place = docs.paste_place(view)?;
            docs.paste_parts(b, &mut app.engine, &place, (&text, None), &mut Vec::new())?;
            app.note_paste(WINDOW, view, crate::clipboard::copies::hash(&text), None);
        }
    }
    if scene == "smallfield" {
        // the filter of the Explorer is the field with the keys
        super::made::explorer(app, scene);
        app.intent(WINDOW, |d, w| {
            d.side(w, Region::Left, Vis::Show, smidja::Origin::User)
        })
        .map_err(refused)?;
        show(b, app, theme)?;
        app.run_id(b, WINDOW, "explorer.filter", serde_json::Value::Null);
        show(b, app, theme)?;
    }
    if scene == "smallwait" {
        app.copies.theirs = true;
    }
    if emacs {
        app.yank_older(b, WINDOW)?;
    } else {
        app.paste_older(b, WINDOW)?;
    }
    show(b, app, theme)?;
    let keys: Vec<KeyEvent> = match scene {
        "smalllines" => vec![key(Named::Down)],
        "smalldeleted" => vec![key(Named::Tab)],
        "smallpinned" | "smallasks" => vec![key(Named::Tab); 2],
        "smallnohit" => "ledgr".chars().map(KeyEvent::ch).collect(),
        "smallsearch" => "ret".chars().map(KeyEvent::ch).collect(),
        "smallwait" => vec![key(Named::Enter)],
        _ => Vec::new(),
    };
    for key in keys {
        app.key(b, WINDOW, key);
        app.sync_clipboard(b);
    }
    if scene == "smallmarks" {
        // three rows get a mark, and the next list starts at the first of them
        for _ in 0..3 {
            app.clip_command(b, WINDOW, "clipboard.mark")?;
            app.key(b, WINDOW, key(Named::Down));
            app.sync_clipboard(b);
        }
        app.close_small(WINDOW);
        app.paste_older(b, WINDOW)?;
        show(b, app, theme)?;
    }
    let last = match scene {
        "smallasks" => "clipboard.delete",
        "smallindent" => "clipboard.indent",
        "smallnaming" => "clipboard.name",
        _ => "",
    };
    if !last.is_empty() {
        app.clip_command(b, WINDOW, last)?;
    }
    show(b, app, theme)?;
    show(b, app, theme)
}
