//! The `agents` scenes of a conversation: in the panel, in the narrowest dock and in a tab, with what waits, what failed and
//! what is private. The blocks are made by hand; the rest comes from the commands, the keys and the wheel.

use std::collections::BTreeMap;

use kvardi::Lp;
use lykill::KeyEvent;
use mot::Theme;
use runstav::methods::agent_rows::AgentRow;
use runstav::methods::agent_talk::{AgentTalk, Inside, Talk};
use serde_json::{Value, from_value, json};
use skel::event::{NHSHELL_BUTTON_PRESSED, PointerEv, Record, ScrollEv, ShellEvent};

use super::WINDOW;
use super::agents::{MIGRATE, NOW, agent, asks, asks_change, asks_noted, ended, show, works};
use super::review::TURN;
use crate::agents::{Made, MadeInside};
use crate::frame::App;
use crate::menus::Ask;
use crate::review::Want;

fn wrong(e: serde_json::Error) -> villa::Error {
    villa::Error::internal("The scene's conversation is not one.").with_source(e)
}

fn you(id: u64, text: &str) -> Value {
    json!({ "id": id, "kind": "you", "text": text })
}

fn text(id: u64, text: &str) -> Value {
    json!({ "id": id, "kind": "text", "text": text })
}

fn explored(id: u64, reads: u32, searches: u32, secs: u32) -> Value {
    json!({
        "id": id, "kind": "explored", "reads": reads, "searches": searches, "secs": secs,
        "status": "completed",
    })
}

fn edit(id: u64, path: &str, (plus, minus): (u32, u32), secs: u32, status: &str) -> Value {
    json!({
        "id": id, "kind": "edit", "path": path, "plus": plus, "minus": minus, "secs": secs,
        "status": status,
    })
}

fn step(id: u64, title: &str, tool: &str, secs: u32, status: &str) -> Value {
    json!({ "id": id, "kind": "step", "title": title, "tool": tool, "secs": secs, "status": status })
}

/// The conversation of the first picture.
fn retry() -> Vec<Value> {
    vec![
        you(
            1,
            "Explain why the retry test fails, then repair it. Do not change the public names.",
        ),
        explored(2, 6, 2, 14),
        text(
            9,
            "The count starts again after each reply, so the limit is never reached. I will keep one count in `Retry`.",
        ),
        edit(10, "src/retry.rs", (14, 6), 3, "completed"),
        step(11, "the retry tests", "execute", 41, "failed"),
        edit(12, "src/gateway.rs", (28, 11), 0, "in_progress"),
    ]
}

/// A turn that changed files, with a step of a shell.
fn turn() -> Vec<Value> {
    vec![
        you(
            1,
            "Explain why the retry test fails, then repair it. Do not change the public names.",
        ),
        explored(2, 6, 2, 14),
        edit(3, "src/retry.rs", (14, 6), 3, "completed"),
        step(4, "Run cargo update", "execute", 6, "completed"),
        edit(
            5,
            "src/companion-window-header-and-footer-layout.rs",
            (0, 0),
            2,
            "completed",
        ),
        text(
            6,
            "The count starts again after each reply. I keep one count in `Retry` now.",
        ),
    ]
}

/// The states of the undo of a turn.
const STATES: [&str; 5] = ["running", "undone", "in-part", "refused", "stopped"];

/// What the hub says of the turns, and of what the next message tells.
fn undos(scene: &str) -> Vec<(Want, Value)> {
    let line = |turn: u64, entry: u64, minutes: u32, undo: Value| {
        let at = TURN + f64::from(minutes) * 60.0;
        json!({ "turn": turn, "entry": entry, "at": at, "works": false, "undo": undo })
    };
    let turns = match scene {
        "undostates" => (0u32..)
            .zip(STATES)
            .map(|(n, state)| {
                let mut undo = json!({ "line": state, "operation": 9 });
                if state == "undone" {
                    undo["one"] = json!(true);
                }
                line(u64::from(n), 10 * u64::from(n) + 1, 9 * n, undo)
            })
            .collect(),
        "tell" | "told" => vec![line(1, 1, 0, json!({ "line": "in-part", "operation": 9 }))],
        _ => {
            let mut now = line(2, 20, 9, json!({ "line": "none" }));
            now["works"] = json!(true);
            vec![line(1, 1, 0, json!({ "line": "can" })), now]
        }
    };
    let names = [
        "src/retry.rs",
        "src/main.rs",
        "src/companion-window-header-and-footer-layout.rs",
        "src/generated/schema.rs",
        "tests/retry_test.rs",
        "docs/old-notes.md",
        "a private file",
    ];
    let mut all = vec![(Want::Turns("Claude".to_owned()), json!({ "turns": turns }))];
    if matches!(scene, "tell" | "told") {
        let told = json!({ "entries": [9], "names": names, "put_back": false });
        all.push((Want::Told("Claude".to_owned()), told));
    }
    all
}

/// A conversation that is longer than the panel.
fn long() -> Vec<Value> {
    let mut all = vec![
        explored(100, 31, 12, 69),
        text(
            110,
            "There are three places that count the retries: the gateway, the queue and the client. Only the queue keeps its count when the connection ends.\n\nI see two ways:\n1. Keep the count in `Retry` and give it to the three places.\n2. Count in the gateway only.\n\nThe first way changes more lines, but each place has the same rule. I take the first way.",
        ),
        edit(120, "src/queue.rs", (9, 22), 2, "completed"),
        step(121, "the queue tests", "execute", 58, "failed"),
        text(
            122,
            "The queue test expects the old order. I change the test, because the new order is the one in the guide.",
        ),
        edit(123, "tests/queue_test.rs", (4, 4), 2, "completed"),
    ];
    all.extend((0..30).map(|n| text(130 + n, &format!("Test {} of the queue passes now.", n + 1))));
    all
}

/// The blocks of the conversation of the agent NAME in the scene SCENE.
fn blocks(scene: &str, name: &str) -> Vec<Value> {
    match (scene, name) {
        ("newer" | "early", "Codex") => long(),
        ("talk" | "talkaway" | "talkmenu" | "talkthin" | "tab" | "inside" | "marked", "Codex") => {
            retry()
        }
        ("talkruled" | "talkruledopen", "Codex") => vec![
            you(1, "Run the tests of the two crates."),
            text(2, "I run the tests of the two crates."),
            json!({ "id": 10, "kind": "step", "title": "cargo test -p norn", "tool": "execute",
                "status": "completed", "secs": 41, "ruled": ["cargo test, any package, any test"] }),
            json!({ "id": 11, "kind": "step", "title": "cargo test -p skra", "tool": "execute",
                "status": "completed", "secs": 38, "ruled": ["cargo test, any package, any test"] }),
            json!({ "id": 12, "kind": "edit", "path": "docs/guide/grants.md", "plus": 6, "minus": 2,
                "secs": 1, "status": "completed", "ruled": ["change files in docs/"] }),
        ],
        ("turns" | "stepmenu" | "tell" | "told", "Claude") => {
            let mut all = turn();
            if scene == "turns" {
                all.push(you(20, "Also add a line to the changelog."));
                all.push(edit(21, "CHANGELOG.md", (0, 0), 0, "in_progress"));
            }
            all
        }
        ("undostates", "Claude") => (0..STATES.len() as u64)
            .flat_map(|n| {
                [
                    you(10 * n + 1, "Repair the retry."),
                    edit(10 * n + 2, "src/retry.rs", (14, 6), 3, "completed"),
                ]
            })
            .collect(),
        ("earlierread", _) => vec![
            you(1, "Which files read the setting?"),
            explored(2, 4, 0, 5),
            text(3, "Two files read it: `gateway.rs` and `lease.rs`."),
        ],
        ("states", "Codex") => (1..5)
            .map(|n| step(n, "the retry tests", "execute", 9, "completed"))
            .collect(),
        (_, "Codex") => vec![
            you(1, "Repair the retry."),
            json!({
                "id": 2, "kind": "explored", "reads": 2, "searches": 0, "secs": 2,
                "names": ["gateway.rs", "retry.rs"], "status": "completed",
            }),
            step(
                3,
                "Plan: one place for the retry count",
                "think",
                1,
                "completed",
            ),
            edit(4, "src/gateway.rs", (42, 17), 0, "in_progress"),
        ],
        ("past" | "tabpast", _) => vec![
            you(1, "Which files read the setting?"),
            explored(2, 4, 0, 5),
            text(3, "Two files read it: `gateway.rs` and `lease.rs`."),
        ],
        ("back", _) => vec![
            you(1, "Which setting has the wrong port?"),
            json!({
                "id": 2, "kind": "step", "title": "Read local.env", "tool": "read",
                "status": "completed", "private": true, "secs": 1,
            }),
            text(
                3,
                "The port in the private file is not the port of the guide.",
            ),
            json!({ "id": 4, "kind": "cut", "at": NOW - 1_800.0 }),
            you(5, "Look only at the example file."),
            step(6, "Read example.env", "read", 0, "in_progress"),
        ],
        ("failed", _) => vec![
            you(1, "Write the page about the protocol."),
            explored(2, 3, 0, 6),
            json!({ "id": 3, "kind": "notice", "text": "Login expired", "error": true }),
        ],
        (_, "Claude") => vec![
            you(1, "Move the store to the new table."),
            step(2, "Read docs/protocol.md", "read", 1, "completed"),
            text(
                3,
                "The new table is ready. I must run the migration to test it.",
            ),
        ],
        _ => Vec::new(),
    }
}

/// What the user opened in the scene `agents-inside`.
fn inside() -> villa::Result<MadeInside> {
    let old = "impl Retry {\n    fn next(&mut self) {\n        self.count = 0;\n    }\n}\n";
    let new = "impl Retry {\n    fn next(&mut self) {\n        self.count += 1;\n    }\n}\n";
    let diff = json!({ "path": "src/retry.rs", "old": old, "new": new });
    let output =
        "running 3 tests\ntest the_limit_is_reached ... FAILED\ntest a_reply_ends_it ... ok\n";
    let changes: Inside = from_value(json!({ "steps": [], "diffs": [diff] })).map_err(wrong)?;
    let ran: Inside = from_value(json!({ "steps": [], "diffs": [] })).map_err(wrong)?;
    Ok(BTreeMap::from([
        (10, (changes, None)),
        (11, (ran, Some((output.to_owned(), true)))),
    ]))
}

/// The agents of the scene SCENE, when it shows a conversation.
pub(super) fn rows(scene: &str) -> Option<villa::Result<Vec<AgentRow>>> {
    let next = json!({
        "working": true, "doing": "Editing src/gateway.rs",
        "queue": [{ "item": 1, "text": "Also add a line to the changelog" }],
    });
    let one = match scene {
        "talk" | "talkthin" | "tab" | "talkruled" | "talkruledopen" => agent("Codex", 3, next),
        "newer" | "early" | "talkaway" | "talkmenu" | "inside" | "marked" => {
            works("Codex", 3, "Editing src/gateway.rs")
        }
        "talkask" | "tabask" => asks("Claude", 0, &[MIGRATE]),
        "talkchange" => asks_change("Claude", 2),
        "talknote" => asks_noted("Claude", MIGRATE),
        "talktwo" => asks("Claude", 0, &[MIGRATE, "delete old-table.sql?"]),
        "failed" => agent(
            "Claude 2",
            20,
            json!({ "life": { "state": "did-not-start", "why": "login expired" } }),
        ),
        "past" | "tabpast" => ended("Claude", 1_000, json!({ "why": "user-stop" })),
        "back" => works("Claude", 1, "Reading example.env").map(|r| AgentRow {
            task: Some("read the settings".to_owned()),
            ..r
        }),
        "unread" => works("Claude", 1, "Reading docs/protocol.md"),
        "turns" => {
            let more = json!({ "working": true, "doing": "Editing CHANGELOG.md", "review": 14 });
            agent("Claude", 1, more).map(repairs)
        }
        "stepmenu" => agent("Claude", 1, json!({ "review": 13 })).map(repairs),
        "undostates" | "tell" | "told" => agent("Claude", 1, json!({})).map(repairs),
        _ => return None,
    };
    Some(one.map(|r| vec![r]))
}

fn repairs(row: AgentRow) -> AgentRow {
    AgentRow {
        task: Some("repair the retry".to_owned()),
        ..row
    }
}

/// The conversations of the scene SCENE are here.
pub(super) fn hold(app: &mut App, scene: &str) -> villa::Result<()> {
    // "s1" is the first one of the earlier conversations
    for name in ["Codex", "Claude", "Claude 2", "s1"] {
        let source = if scene == "unread" {
            json!({ "from": "unreadable", "why": "The file is damaged." })
        } else {
            json!({ "from": "live" })
        };
        let talk: Talk = from_value(json!({
            "source": source, "epoch": 1, "blocks": blocks(scene, name),
            "earlier": scene == "early", "later": false,
            "tail": { "requests": [], "queue": [] },
        }))
        .map_err(wrong)?;
        let codex = name == "Codex";
        let known = !matches!(scene, "past" | "tabpast" | "failed" | "talkaway");
        let made = Made {
            talk,
            model: known.then_some(if codex { "GPT-5" } else { "Opus" }),
            context: (known && codex).then_some(38),
            inside: inside()?,
        };
        app.hold_made_talk(name, made);
    }
    if matches!(scene, "turns" | "stepmenu" | "undostates" | "tell" | "told") {
        app.hold_made_reviews(undos(scene), NOW)?;
    }
    Ok(())
}

/// The wheel turns by DY over the conversation in the panel.
fn wheel(app: &mut App, dy: f64) -> villa::Result<()> {
    let at = PointerEv {
        x: 1_240.0,
        y: 300.0,
        button: 0,
        state: 0,
    };
    let scroll = ScrollEv {
        dy,
        ..ScrollEv::default()
    };
    for event in [ShellEvent::PointerMotion(at), ShellEvent::Scroll(scroll)] {
        app.step(Record::new(event, WINDOW, 0))?;
    }
    Ok(())
}

/// The pointer selects from the middle of the first text of the user to the middle of the agent's answer.
fn mark(app: &mut App) -> villa::Result<()> {
    let boxes = app.agents_boxes(WINDOW);
    let of = |words: &str| {
        let it = boxes.iter().find(|x| x.text.starts_with(words));
        let r = it.map(|x| (x.rect.x.0 + x.rect.w.0 / 2.0, x.rect.y.0 + x.rect.h.0 / 2.0));
        r.ok_or_else(|| villa::Error::internal("The scene has no text to select."))
    };
    let (first, last) = (of("Explain why")?, of("The count starts")?);
    let at = |(x, y): (f32, f32), state: u32| PointerEv {
        x: f64::from(x),
        y: f64::from(y),
        button: 0x110,
        state,
    };
    for event in [
        ShellEvent::PointerMotion(at(first, 0)),
        ShellEvent::Button(at(first, NHSHELL_BUTTON_PRESSED)),
        ShellEvent::PointerMotion(at(last, 0)),
        ShellEvent::Button(at(last, 0)),
    ] {
        app.step(Record::new(event, WINDOW, 0))?;
    }
    Ok(())
}

/// The secondary button is clicked on what has WORDS in the panel.
fn menu_of(b: &saman::Blocking, app: &mut App, words: &str) -> villa::Result<()> {
    let boxes = app.agents_boxes(WINDOW);
    let it = boxes.iter().find(|x| x.text.contains(words));
    let r = it.ok_or_else(|| villa::Error::internal("The scene has no such step."))?;
    let at = (
        Lp(r.rect.x.0 + r.rect.w.0 / 2.0),
        Lp(r.rect.y.0 + r.rect.h.0 / 2.0),
    );
    app.run_menu(b, WINDOW, Ask::At(at));
    Ok(())
}

/// The state of the scene SCENE up to its last frame; false when it shows no conversation.
pub(super) fn draw(
    b: &saman::Blocking,
    app: &mut App,
    theme: &Theme,
    scene: &str,
) -> villa::Result<bool> {
    let Some(rows) = rows(scene) else {
        return Ok(false);
    };
    let id = rows?.first().map(|r| r.id.clone()).unwrap_or_default();
    show(b, app, theme)?;
    app.agents_command(WINDOW, "agent.focus", None)?;
    if matches!(scene, "tab" | "tabask" | "tabpast") {
        let group = app.group_ids(WINDOW).first().copied();
        if let Some(group) = group {
            app.intent(WINDOW, |d, _| {
                d.split(group, smidja::Side::Right, smidja::Origin::User)
            })
            .map_err(|r| villa::Error::refused(r.to_string()))?;
        }
        app.agents_command(WINDOW, "agent.open-tab", None)?;
        app.intent(WINDOW, |d, w| {
            d.side(
                w,
                smidja::Region::Right,
                smidja::Vis::Hide,
                smidja::Origin::User,
            )
        })
        .map_err(|r| villa::Error::refused(r.to_string()))?;
    } else {
        app.agents_command(WINDOW, "agent.open", None)?;
    }
    show(b, app, theme)?;
    show(b, app, theme)?;
    let typed = match scene {
        "failed" => "Use the same headings as in the guide.",
        "talkaway" => "Also look at the queue",
        "tell" | "told" => "Try it again, but keep the old names.",
        _ => "",
    };
    for c in typed.chars() {
        app.key(b, WINDOW, KeyEvent::ch(c));
    }
    match scene {
        "newer" => {
            wheel(app, -3_000.0)?;
            show(b, app, theme)?;
            let more: Vec<Value> = (0..12)
                .map(|n| {
                    text(
                        200 + n,
                        &format!("Test {} of the client passes now.", n + 1),
                    )
                })
                .collect();
            let news: AgentTalk = from_value(json!({
                "session": id, "epoch": 1, "seq": 1, "from": 200, "blocks": more,
            }))
            .map_err(wrong)?;
            app.made_news(news);
        }
        "early" => wheel(app, -3_000.0)?,
        "marked" => mark(app)?,
        "talkruledopen" => app.open_made_step(WINDOW, 11)?,
        "inside" => {
            app.open_made_step(WINDOW, 10)?;
            app.open_made_step(WINDOW, 11)?;
        }
        "stepmenu" => menu_of(b, app, "retry.rs")?,
        "told" => {
            app.agents_command(WINDOW, "agent.told", None)?;
        }
        "talkmenu" => {
            app.agents_more(b, WINDOW);
        }
        _ => {}
    }
    show(b, app, theme)?;
    show(b, app, theme)?;
    Ok(true)
}
