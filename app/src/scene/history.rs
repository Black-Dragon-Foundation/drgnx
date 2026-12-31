//! The `history` scenes: the History of a file in the place of its text, in a narrow tile, and the page of a project, one
//! for each state. The changes are made by hand ([`crate::history::source`]) and lead to the text that is open; the rows,
//! the pictures and what waits come from them as in the live editor, and the selection from keys.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use lykill::{KeyCode, KeyEvent, Named};
use mot::Theme;
use skjal::Sel;
use skra::history::{Entry, MASK, Why};
use skra::{DocId, EventId, Made, Step, StepEdit, StepKind, Version, WriterId};
use smidja::{Region, Vis};

use super::clipboard::{LONG_NAME, RETRY, ROOT, Time, at, gateway, refused};
use super::made::{open_typed, ready, to_first_group};
use super::{WINDOW, colour, coloured};
use crate::frame::App;
use crate::history::source::Held;
use crate::menus::Ask;
use crate::project::Project;

const YOU: WriterId = WriterId([1; 16]);
const CLAUDE: WriterId = WriterId([2; 16]);

/// The end of the file.
const TESTS: &str = r"
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wait_grows() {
        assert!(next_wait(3) > next_wait(1));
    }

    #[test]
    fn a_wait_has_a_limit() {
        assert!(next_wait(40) < Duration::from_secs(61));
    }
}
";

const FIRST: &str = "const FIRST_WAIT: Duration = Duration::from_secs(1);\n";
const STOP: &str = "// We stop then, also if the server asks for more.\n\
const LAST_WAIT: Duration = Duration::from_secs(90);\n";
const PART: &str = "/// A part of a second, different for each client.\n///\n\
/// Without it, all clients that the server sent away\n/// come back together, and the server is busy again.\n";
const REPLY: &str = "    /// The next reply, if one is here.\n    ///\n    /// It never waits.\n";
const RULE: &str = "// Rule 98 of the gateway.\n";
const WAIT: &str = "let wait = Duration::from_secs(seconds.min(";

/// Who made a step.
enum By {
    You(Made),
    /// The user took the step back.
    Undo(EventId),
    /// Another program wrote the file.
    Program,
    Agent,
}

/// A text, and the steps that made it.
struct Script {
    text: String,
    entries: Vec<Entry>,
}

impl Script {
    /// At TIME, BY changes the text at each place: after the words BEFORE, which are in the text one time, the text DEL
    /// gives way to INS.
    fn step(
        &mut self,
        time: Time,
        by: By,
        places: &[(&str, &str, &str)],
    ) -> villa::Result<EventId> {
        let mut edits = Vec::with_capacity(places.len());
        for (before, del, ins) in places {
            let found = self.text.find(&[*before, del].concat());
            let start = found.ok_or_else(|| {
                villa::Error::internal(format!("The text of the scene has no {before}{del}"))
            })?;
            edits.push((start + before.len(), *del, *ins));
        }
        // from the last place to the first, so that each one is a place of the text before
        edits.sort_by_key(|(at, ..)| std::cmp::Reverse(*at));
        let first = edits.last().map_or(0, |e| e.0);
        let line = self.text[..first].matches('\n').count() as u64;
        let made = edits.iter().map(|(at, del, ins)| StepEdit {
            at: self.text[..*at].chars().count(),
            del: (*del).to_owned(),
            ins: (*ins).to_owned(),
            secret: (false, false),
        });
        let made = made.collect();
        for (at, del, ins) in edits {
            self.text.replace_range(at..at + del.len(), ins);
        }
        let mut kind = StepKind::Typed { continues: false };
        let (user, writer, how) = match by {
            By::You(how) => (true, YOU, how),
            By::Undo(of) => {
                kind = StepKind::Undo { of };
                (true, YOU, Made::Other)
            }
            By::Program => (false, YOU, Made::Disk),
            By::Agent => (false, CLAUDE, Made::Other),
        };
        let id = EventId {
            writer,
            // more than a step has events
            seq: self.entries.len() as u64 * 100 + 1,
        };
        self.entries.push(Entry::Step(Step {
            doc: DocId(1),
            first: id,
            parents: Version(Vec::new()),
            time_ms: at(time),
            kind,
            user,
            made: how,
            group: None,
            line,
            edits: made,
            before: Vec::new(),
            after: Vec::new(),
        }));
        Ok(id)
    }

    /// The day of the approved pictures, and the line that was typed the day before.
    fn of_gateway() -> villa::Result<Script> {
        let text = gateway()
            .replacen("gateway\n", "gateway.\n", 1)
            .replace(RULE, "")
            .replace("// Rule 40 of the gateway.", "// Rule 40.")
            .replace("// Rule 41 of the gateway.", "// Rule 41.")
            .replace("split('/').next()", "split('/').nth(0)")
            .replace("min(60)", "min(300)")
            .replace("ledger", "store")
            .replace(PART, "")
            .replace(FIRST, &format!("{FIRST}{RETRY}\n"));
        let mut s = Script {
            text: text + TESTS,
            entries: Vec::new(),
        };
        let typed = || By::You(Made::Typed);
        let rule = [("// Rule 97 of the gateway.\n", "", RULE)];
        s.step((1, 16, 20), typed(), &rule)?;
        let rules = [
            ("// Rule 40", ".", " of the gateway."),
            ("// Rule 41", ".", " of the gateway."),
        ];
        s.step((0, 13, 50), By::Program, &rules)?;
        let reply = s.step((0, 13, 58), typed(), &[("impl Gateway {\n", "", REPLY)])?;
        let back = [("impl Gateway {\n", REPLY, "")];
        s.step((0, 13, 59), By::Undo(reply), &back)?;
        let six = [
            ("split('/').", "nth(0)", "next()"),
            (WAIT, "300", "120"),
            ("    wait + jitter()\n}\n\n", "", PART),
        ];
        s.step((0, 14, 5), By::Agent, &six)?;
        s.entries.push(Entry::Saved {
            time_ms: at((0, 14, 12)),
            hash: [1; 32],
            branch: Some("refs/heads/main".to_owned()),
        });
        let names = [
            ("name of the ", "store", "ledger"),
            ("fn ", "store", "ledger"),
            ("\"/", "store", "ledger"),
        ];
        s.step((0, 14, 20), typed(), &names)?;
        s.step((0, 14, 22), typed(), &[(WAIT, "120", "60")])?;
        let retry = format!("{RETRY}\n");
        let gone = [(FIRST, retry.as_str(), "")];
        s.step((0, 14, 31), By::You(Made::Deleted), &gone)?;
        let end = "        Err(Error::Busy)\n    }\n}\n";
        s.step((0, 14, 39), typed(), &[(end, "", STOP)])?;
        Ok(s)
    }

    /// One change of a file that is not open.
    fn of_one(time: Time, by: By, ins: &str) -> villa::Result<Script> {
        let mut s = Script {
            text: String::new(),
            entries: Vec::new(),
        };
        s.step(time, by, &[("", "", ins)])?;
        Ok(s)
    }
}

fn in_project(name: &str) -> PathBuf {
    Path::new(ROOT).join(name)
}

/// The history of the scene SCENE, with the steps S of the open file.
fn held(scene: &str, s: &Script) -> villa::Result<Held> {
    let mut out = Held::default();
    if scene == "empty" {
        return Ok(out);
    }
    let mut entries = s.entries.clone();
    match scene {
        "gap" => {
            let after = |e: &Entry| e.time_ms() > at((0, 14, 16));
            let place = entries.iter().position(after).unwrap_or(entries.len());
            let gap = Entry::Gap {
                time_ms: at((0, 14, 16)),
                why: Why::Paused,
            };
            entries.insert(place, gap);
        }
        "secret" => {
            // the name of the header stands for a secret that was not kept
            let name = "retry-after";
            let mask = MASK.to_string().repeat(name.len());
            for e in &mut entries {
                if let Entry::Step(step) = e
                    && step.made == Made::Deleted
                {
                    for edit in &mut step.edits {
                        edit.del = edit.del.replace(name, &mask);
                        edit.secret.0 = true;
                    }
                }
            }
        }
        _ => {}
    }
    let gone = (scene == "gone").then_some(skra::history::Gone::Days(90));
    out.file(in_project("src/gateway.rs"), entries, gone);
    out.agent(CLAUDE, "Claude");
    out.tests(at((1, 16, 45)), 213, 0);
    if scene == "gone" {
        out.tests(at((0, 13, 30)), 211, 2);
    }
    out.commit(at((0, 13, 40)), "7310cfb");
    if matches!(scene, "project" | "deleted") {
        let long = Script::of_one((0, 14, 41), By::Agent, "use std::time::Duration;\n")?;
        out.file(in_project(&format!("src/{LONG_NAME}")), long.entries, None);
        let retry = Script::of_one((0, 14, 40), By::You(Made::Pasted), RETRY)?;
        out.deleted_file(in_project("src/retry.rs"), retry.entries, RETRY);
    }
    Ok(out)
}

/// How long the thread of a History view may take: the bound only ends a scene that would hang.
const LOOK: Duration = Duration::from_secs(5);

/// Frames are drawn until the view shows the answer to what is asked now.
fn settle(b: &saman::Blocking, app: &mut App, theme: &Theme) -> villa::Result<()> {
    let start = stund::Instant::now();
    loop {
        app.poll_hub(b)?;
        app.sync_pasts(b);
        app.sync_chrome();
        app.scene_frame(b, WINDOW, theme)?;
        if app.past_rows(WINDOW).is_some_and(|(settled, _)| settled) {
            break;
        }
        let left = LOOK.saturating_sub(start.elapsed());
        if left.is_zero() || !app.wait_told(b, left)? {
            return Err(villa::Error::unavailable(format!(
                "The scene is not drawn: its history was not read in {LOOK:?}."
            )));
        }
    }
    // the list and the text are there after a frame, and what stands beside them follows
    for _ in 0..2 {
        app.sync_pasts(b);
        app.follow_questions(WINDOW);
        app.sync_chrome();
        app.scene_frame(b, WINDOW, theme)?;
    }
    Ok(())
}

/// The file is open, and its text is the one that the steps S lead to.
fn open_file(
    b: &saman::Blocking,
    app: &mut App,
    theme: &Theme,
    s: &Script,
) -> villa::Result<Option<mpsc::Receiver<()>>> {
    let file = in_project("src/gateway.rs");
    let read = s.text.replacen("gateway.\n", "gateway\n", 1);
    open_typed(b, app, &file.to_string_lossy(), &read, (0, 15, "."))?;
    let parses = colour(b, app, theme)?;
    let tab = app.current_tab(WINDOW);
    app.keys_to(WINDOW, tab);
    app.scene_frame(b, WINDOW, theme)?;
    if let Some((_, view)) = app.shown_view(WINDOW) {
        let docs = app.docs.documents();
        docs.goto_line(&mut app.engine, view, 117, 0);
    }
    Ok(parses)
}

/// The function `next_wait` is selected in the open file.
fn select_wait(app: &mut App, s: &Script) -> villa::Result<()> {
    let place = |words: &str| {
        let found = s.text.find(words);
        found.map_or(0, |at| s.text[..at].chars().count())
    };
    let (anchor, head) = (place("fn next_wait("), place("fn jitter("));
    if let Some((_, view)) = app.shown_view(WINDOW) {
        let docs = app.docs.documents();
        let me = docs.user_writer();
        docs.set_cursors(&mut app.engine, view, me, &[Sel { anchor, head }])?;
    }
    Ok(())
}

/// The file shows in a narrow tile, which is worked in, and beside it.
fn split(b: &saman::Blocking, app: &mut App, theme: &Theme) -> villa::Result<()> {
    app.split_file_tab(WINDOW, &in_project("src/gateway.rs"))?;
    app.intent(WINDOW, |d, w| {
        d.resize_split(w, &[], &[500.0, 922.0], smidja::Origin::User)
    })
    .map_err(refused)?;
    app.scene_frame(b, WINDOW, theme)?;
    if let Some((_, view)) = app.shown_view(WINDOW) {
        let docs = app.docs.documents();
        docs.goto_line(&mut app.engine, view, 117, 0);
    }
    to_first_group(app)?;
    let tab = app.current_tab(WINDOW);
    app.keys_to(WINDOW, tab);
    app.scene_frame(b, WINDOW, theme)?;
    Ok(())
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
    let mut s = Script::of_gateway()?;
    app.hold_past(held(scene, &s)?);
    let parses = open_file(b, app, theme, &s)?;
    let view = app.shown_view(WINDOW).map(|(_, view)| view);
    match scene {
        "selection" => select_wait(app, &s)?,
        "tile" | "more" => split(b, app, theme)?,
        _ => {}
    }
    let first = match scene {
        "project" | "deleted" => "history.open-project",
        "asks" => "history.forget-file",
        _ => "history.open",
    };
    app.history_command(b, WINDOW, first)?;
    settle(b, app, theme)?;
    // the row that the scene is about, counted from the newest one
    let down = match scene {
        "back" | "tile" | "more" | "compare" | "again" | "secret" | "deleted" | "menu" => 1,
        "out" => 5,
        "gap" | "undone" => 6,
        _ => 0,
    };
    for _ in 0..down {
        app.key(b, WINDOW, KeyEvent::plain(KeyCode::Named(Named::Down)));
        app.sync_pasts(b);
    }
    let words = match scene {
        "search" => "retry",
        "nohit" => "ledgr",
        _ => "",
    };
    for c in words.chars() {
        app.key(b, WINDOW, KeyEvent::ch(c));
        app.sync_pasts(b);
    }
    settle(b, app, theme)?;
    let last = match scene {
        "out" | "undone" => "history.mode-take-out",
        "compare" => "history.mode-compare",
        "more" => "history.more",
        _ => "",
    };
    if !last.is_empty() {
        app.history_command(b, WINDOW, last)?;
        settle(b, app, theme)?;
    }
    if let Some(view) = view.filter(|_| scene == "again") {
        // the user types in the same file meanwhile, at a place that the picture changes
        let before = "const LAST_WAIT: Duration = Duration::from_secs(90";
        s.step((0, 14, 45), By::You(Made::Typed), &[(before, "", "0")])?;
        app.hold_past(held(scene, &s)?);
        let line = s.text.lines().position(|l| l.starts_with(before));
        let docs = app.docs.documents();
        docs.goto_line(&mut app.engine, view, line.unwrap_or(0), before.len());
        docs.type_text(b, &mut app.engine, view, "0", false)?;
        settle(b, app, theme)?;
    }
    if scene == "menu" {
        app.run_menu(b, WINDOW, Ask::Keys);
    }
    if let Some(parses) = parses {
        coloured(b, app, theme, &parses)?;
    }
    Ok(())
}
