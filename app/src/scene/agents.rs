//! The `agents` scenes: the Agents panel in each state of its list, its notes, its question and its dialogs, in the dock,
//! in the narrowest dock, and in a narrow window as a strip and as a drawer. The rows are made by hand; what is selected
//! and what is open comes from the commands and the keys, as the user gives them.

use std::path::PathBuf;

use lykill::{KeyCode, KeyEvent, Named};
use mot::Theme;
use runstav::methods::agent_rows::{AgentRow, Elsewhere, Rows};
use runstav::methods::agents::{BackgroundItem, ProjectRule, RuleCard, RuleReading};
use serde_json::{Value, json};
use smidja::{Region, Vis};

use super::made::{COMPANION, MAIN, ROOT, open, ready};
use super::{WINDOW, agents_new, agents_talk};
use crate::agents::made;
use crate::frame::App;
use crate::project::Project;

/// The time of the pictures, in seconds since the epoch.
pub(super) const NOW: f64 = 1_800_000_000.0;

/// The agent NAME, which is in its state for so many MINUTES, with the fields of MORE.
pub(super) fn agent(name: &str, minutes: u32, more: Value) -> villa::Result<AgentRow> {
    let (sign, number) = match name {
        "Antigravity" => ("A", 1),
        "opencode" => ("O", 1),
        "Codex" => ("X", 1),
        "Codex 3" => ("X", 3),
        "Claude 2" => ("C", 2),
        "Claude 5" => ("C", 5),
        one if one.starts_with("Claude") => ("C", 1),
        _ => ("K", 1),
    };
    let (task, branch) = match name {
        "Codex" => ("repair the retry", "fix/retry"),
        "Claude" => ("move the store", "main"),
        "Claude 2" => ("the protocol page", "main"),
        _ => ("", "main"),
    };
    let mut all = json!({
        "name": name, "sign": sign, "number": number, "task": task, "branch": branch,
        "since": NOW - f64::from(minutes) * 60.0,
    });
    if let (Some(all), Value::Object(more)) = (all.as_object_mut(), more) {
        all.extend(more);
    }
    made(name, all)
        .map_err(|e| villa::Error::internal("The scene's row is not one.").with_source(e))
}

pub(super) fn works(name: &str, minutes: u32, doing: &str) -> villa::Result<AgentRow> {
    agent(name, minutes, json!({ "working": true, "doing": doing }))
}

fn done(name: &str, minutes: u32, files: u32) -> villa::Result<AgentRow> {
    agent(name, minutes, json!({ "files": files }))
}

pub(super) fn ended(name: &str, minutes: u32, reason: Value) -> villa::Result<AgentRow> {
    let life = json!({ "state": "ended", "reason": reason });
    agent(name, minutes, json!({ "life": life }))
}

fn held(name: &str, minutes: u32, hold: Value) -> villa::Result<AgentRow> {
    agent(name, minutes, json!({ "holds": [hold] }))
}

/// The three answers that an agent offers.
fn options() -> Value {
    json!([
        { "id": "once", "name": "Yes", "kind": "allow_once" },
        { "id": "always", "name": "Yes, always", "kind": "allow_always" },
        { "id": "no", "name": "No", "kind": "reject_once" },
    ])
}

/// The agent NAME asks to run each of COMMANDS.
pub(super) fn asks(name: &str, minutes: u32, commands: &[&str]) -> villa::Result<AgentRow> {
    let requests: Vec<Value> = (1..)
        .zip(commands)
        .map(|(id, title): (u64, _)| {
            json!({ "id": id, "title": title, "kind": "execute", "options": options() })
        })
        .collect();
    let more = json!({ "needs_you": true, "working": true, "requests": requests });
    agent(name, minutes, more)
}

/// The agent NAME asks to run a command with values that its card does not show.
fn asks_values(name: &str) -> villa::Result<AgentRow> {
    let own = json!({
        "id": 1, "title": MIGRATE, "kind": "execute", "options": options(),
        "outside_sandbox": [],
        "unshown": [
            "description: Move the store to version 14",
            "run_in_background: true",
            "timeout: 600000",
        ],
    });
    agent(
        name,
        0,
        json!({ "needs_you": true, "working": true, "requests": [own] }),
    )
}

/// The agent NAME asks for a change of LINES lines in a file.
pub(super) fn asks_change(name: &str, lines: usize) -> villa::Result<AgentRow> {
    let mut change = vec![
        "  impl Retry {".to_owned(),
        "      fn next(&mut self) {".to_owned(),
        "\u{2212}         self.count = 0;".to_owned(),
    ];
    change.extend((1..=lines).map(|n| format!("+         self.count += {n};")));
    let own = json!({
        "id": 1, "title": "Edit src/retry.rs", "kind": "edit", "detail": "src/retry.rs",
        "options": options(), "change": change,
    });
    agent(
        name,
        0,
        json!({ "needs_you": true, "working": true, "requests": [own] }),
    )
}

/// The agent NAME of a project chat asks to run COMMAND: the card says that the project is read-only for it.
pub(super) fn asks_noted(name: &str, command: &str) -> villa::Result<AgentRow> {
    let note = "This chat can read your project but not change it: a command that writes a file there fails.";
    let own = json!({
        "id": 1, "title": command, "kind": "execute", "options": options(), "note": note,
    });
    agent(
        name,
        0,
        json!({ "needs_you": true, "working": true, "requests": [own] }),
    )
}

/// The agent NAME asks QUESTION, with answers of its own.
fn asks_own(name: &str, minutes: u32, question: &str) -> villa::Result<AgentRow> {
    let own = json!({ "id": 1, "title": question, "options": [
        { "id": "a", "name": "ledger_entry", "kind": "" },
        { "id": "b", "name": "ledger_row", "kind": "" },
    ] });
    agent(
        name,
        minutes,
        json!({ "needs_you": true, "requests": [own] }),
    )
}

/// The agent NAME waits: the budget of its task is used up.
fn out_of_budget(name: &str, minutes: u32) -> villa::Result<AgentRow> {
    let limit = json!({
        "card": 1, "scope": { "task": "bl-1" }, "unit": "usd", "limit": 5.0, "spent": 5.02,
    });
    let hold = json!({ "hold": "budget", "pausing": false, "limits": [limit] });
    agent(name, minutes, json!({ "needs_you": true, "holds": [hold] }))
}

pub(super) const MIGRATE: &str = "aurora migrate --to 14";
const MIGRATE_LONG: &str = "aurora migrate --to 14 --store /srv/aurora/store";

/// More than ten agents: the list has groups.
fn many() -> villa::Result<Vec<AgentRow>> {
    let mut out = vec![
        asks("Claude 2", 1, &[MIGRATE])?,
        asks_own("Claude 5", 2, "which name?")?,
        out_of_budget("Codex 3", 4)?,
    ];
    let more = |n: u32, kind: &str, row: villa::Result<AgentRow>| {
        row.map(|r| AgentRow {
            id: format!("{kind}-{n}"),
            ..r
        })
    };
    for n in 0..20 {
        out.push(more(n, "run", works("Codex", n + 3, "Running tests"))?);
    }
    for n in 0..6 {
        out.push(more(n, "done", done("opencode", n + 12, n))?);
    }
    for n in 0..35 {
        let stop = json!({ "why": "user-stop" });
        out.push(more(n, "end", ended("Claude", n + 60, stop))?);
    }
    Ok(out)
}

/// The agents of the scene SCENE.
fn rows(scene: &str) -> villa::Result<Vec<AgentRow>> {
    if let Some(rows) = agents_talk::rows(scene).or_else(|| agents_new::rows(scene)) {
        return rows;
    }
    let codex = works("Codex", 3, "Editing src/gateway.rs");
    Ok(match scene {
        "empty" => Vec::new(),
        "quiet" => vec![
            works("Claude", 1, "Reading docs/protocol.md")?,
            works("Claude 2", 8, "Editing src/lease.rs")?,
        ],
        "states" => vec![
            agent("Antigravity", 0, json!({ "life": { "state": "starting" } }))?,
            // the hub knows no time of an agent of another program
            agent(
                "Kimi",
                0,
                json!({ "life": { "state": "outside", "at": "terminal", "now": "unknown" }, "since": 0.0 }),
            )?,
            agent("Claude", 9, json!({ "waiting_on": "tests" }))?,
            held("Codex", 14, json!({ "hold": "stopped", "pausing": false }))?,
            agent(
                "Claude 2",
                20,
                json!({ "life": { "state": "did-not-start", "why": "login expired" } }),
            )?,
        ],
        "values" | "valuesopen" => vec![
            asks_values("Claude")?,
            codex?,
            works("Kimi", 6, "Running tests")?,
        ],
        "ask" | "askkeys" => vec![
            asks("Claude", 0, &[MIGRATE, "delete old-table.sql?"])?,
            codex?,
            works("Kimi", 6, "Running tests")?,
        ],
        "gone" => vec![works("Claude", 0, "Running aurora migrate")?, codex?],
        // an agent that offers answers of its own
        "own" => vec![asks_own("Kimi", 1, "Which name shall the table have?")?],
        "budget" | "raise" => vec![out_of_budget("Claude", 2)?, codex?],
        "took" => {
            let mut by_claude = held(
                "Claude",
                9,
                json!({ "hold": "paused", "by": "manager", "pausing": false }),
            )?;
            by_claude.parent = Some("Claude 2".to_owned());
            vec![
                held("Codex", 4, json!({ "hold": "took-over", "pausing": false }))?,
                by_claude,
                works("Claude 2", 12, "Reviewing src/lease.rs")?,
            ]
        }
        "broken" => vec![
            agent(
                "Antigravity",
                0,
                json!({ "life": { "state": "starts-again", "attempt": 2, "of": 4 } }),
            )?,
            agent(
                "Claude 2",
                1,
                json!({ "life": { "state": "program-ended", "code": 1, "last": [
                    "error: connection closed by the server",
                    "error: 3 tries, no answer",
                ] } }),
            )?,
        ],
        "many" => many()?,
        "undomenu" => vec![codex?, agent("Claude", 12, json!({ "review": 13 }))?],
        "ended" | "menu" => vec![
            works("Codex", 3, "Running tests")?,
            works("opencode", 5, "Reading docs/protocol.md")?,
            ended("Claude", 60, json!({ "why": "user-stop" }))?,
            ended("Claude 2", 180, json!({ "why": "user-stop" }))?,
            ended(
                "Antigravity",
                240,
                json!({ "why": "resume-failed", "tries": 4, "detail": "" }),
            )?,
            ended(
                "Kimi",
                4 * 1440,
                json!({ "why": "profile-gone", "name": "kimi" }),
            )?,
        ],
        "end" | "endone" => vec![works("Codex", 6, "Running tests")?],
        "forty" => {
            const PROGRAMS: [(&str, &str); 4] = [
                ("Codex", "X"),
                ("Claude", "C"),
                ("opencode", "O"),
                ("Kimi", "K"),
            ];
            let some = (0..40u32).map(|n| {
                let (name, sign) = PROGRAMS[n as usize % PROGRAMS.len()];
                let number = n / PROGRAMS.len() as u32 + 1;
                // the first one of a program has no number in its name
                let of = match number {
                    1 => name.to_owned(),
                    more => format!("{name} {more}"),
                };
                works(name, n + 1, "Running tests").map(|r| AgentRow {
                    id: format!("run-{n:02}"),
                    name: of,
                    sign: sign.to_owned(),
                    number,
                    ..r
                })
            });
            some.collect::<villa::Result<_>>()?
        }
        "name" => {
            let long = "Claude of the team that looks after the store and its leases";
            vec![works(long, 3, "Editing src/gateway.rs")?, codex?]
        }
        "command" | "commandhint" | "commandkeys" => {
            let command: String = "aurora migrate --to 14 --store /srv/aurora/store "
                .chars()
                .cycle()
                .take(2000)
                .collect();
            vec![asks("Claude", 0, &[&command])?, codex?]
        }
        "change" => vec![asks_change("Claude", 200)?, codex?],
        "againcard" | "again" | "againp" | "againoff" | "againcopy" | "againthin" => {
            vec![asks("Claude", 0, &["cargo test -p norn grants"])?, codex?]
        }
        "againf" => vec![asks_change("Claude", 2)?, codex?],
        "thin" => vec![
            asks("Claude", 0, &[MIGRATE_LONG])?,
            codex?,
            works("Kimi", 6, "Running tests")?,
        ],
        _ => vec![
            asks("Claude", 0, &["run the migration?"])?,
            codex?,
            works("Kimi", 6, "Running tests")?,
            done("opencode", 12, 3)?,
        ],
    })
}

/// What the hub says the card of the scene SCENE can give.
type MadeRules = (
    Vec<ProjectRule>,
    Option<String>,
    Option<(String, RuleReading)>,
);

/// The list of the scene `agents-rules*`: its rules, the open one, and the field with the hub's answer.
fn rules_made(scene: &str) -> villa::Result<MadeRules> {
    let bad = |e: serde_json::Error| {
        villa::Error::internal("The scene's rules are not some.").with_source(e)
    };
    // a date of this year, as a list mostly has: the page says the year only for another one
    let yes_at = crate::edit::now_ms() / 1000 - 3 * 86_400;
    let rule = |id: &str, more: Value| {
        let mut rule = json!({
            "id": id, "title": "", "exact": false, "path": "/projects/aurora", "at": yes_at,
            "chips": [], "holes": [], "files": false, "also_runs": [], "still_asks": [], "can": [],
            "changed": [], "changes": [],
        });
        if let (Some(into), Some(from)) = (rule.as_object_mut(), more.as_object()) {
            into.extend(from.clone());
        }
        serde_json::from_value::<ProjectRule>(rule).map_err(bad)
    };
    let rules = vec![
        rule(
            "r1",
            json!({"title": "cargo test", "chips": ["cargo test"], "holes": ["any package", "any test"],
            "also_runs": ["cargo test --lib", "cargo test -p core"],
            "still_asks": ["cargo test --config \u{2026}", "cargo run"],
            "can": ["Run code of the project, which agents can change. The sandbox holds it."],
            "changes": [
                {"label": "All of these", "files": null, "only_this": false, "covers": [], "current": true},
                {"label": "Only this command", "files": null, "only_this": true, "covers": [], "current": false},
            ]}),
        )?,
        rule(
            "r2",
            json!({"title": "read git", "chips": ["git status", "diff", "log", "show", "blame"], "holes": ["only read"]}),
        )?,
        rule(
            "r3",
            json!({"title": "make test", "chips": ["make test"], "changed": ["Makefile"]}),
        )?,
        rule(
            "r4",
            json!({"title": "change files in docs/", "chips": ["docs/"], "holes": ["all files in it"], "files": true}),
        )?,
    ];
    let open = matches!(scene, "rulesopen" | "rulespage").then(|| "r1".to_owned());
    let reading = |value: Value| serde_json::from_value::<RuleReading>(value).map_err(bad);
    let part = |words: Value, free: bool, by: Value| json!({"words": words, "free": free, "covered_by": by, "proposal": null, "exact": false, "why": null});
    let asked = match scene {
        "ruleswide" => Some((
            "git".to_owned(),
            reading(
                json!({"readable": true, "seen": "", "parts": [part(json!(["git"]), false, Value::Null)],
                "too_wide": {"program": "git", "why": "It would also allow git push and git reset --hard.",
                    "kinds": [
                        {"chips": ["git status", "diff", "log", "show", "blame"], "holes": ["only read"],
                            "command": "git status"},
                        {"chips": ["git add"], "holes": ["files of the project"], "command": "git add ."},
                    ]}}),
            )?,
        )),
        "rulestry" => Some((
            "cargo test 2>&1 | tail -20".to_owned(),
            reading(
                json!({"readable": true, "seen": "", "too_wide": null, "parts": [
                    part(json!(["cargo", "test"]), false, json!("r1")),
                    part(json!(["tail", "-20"]), true, Value::Null),
                ]}),
            )?,
        )),
        _ => None,
    };
    Ok((rules, open, asked))
}

fn rule_card(scene: &str) -> villa::Result<RuleCard> {
    const WHERE: &str = "Where: any folder of /projects/aurora and of its worktrees.";
    let mut card = json!({
        "project": "aurora", "folder": "/projects/aurora",
        "command": "cargo test -p norn grants",
        "rules": [{"title": "cargo test", "covers": [
            "Can change: any package, any test, any feature, any number.",
            "Flags: -p --workspace --lib --release --features; behind --: --exact --nocapture --test-threads.",
            WHERE,
        ], "also_runs": ["cargo test -p core"], "still_asks": ["cargo run"]}],
        "only_this": ["Only these words: cargo test -p norn grants.", WHERE],
        "places": [], "place": 0,
        "sandbox": "The sandbox holds it: no open internet, and your files are read only.",
        "runs": true,
        "notes": ["An agent with its own copy of the project can also change files there."],
        "off": null, "before": null, "seen": "s",
        "asked": 14, "covered": 9, "commands": ["cargo test -p norn grants", "cargo test"],
    });
    match scene {
        "againoff" => {
            card["rules"] = json!([]);
            card["only_this"] = json!([]);
            card["off"] =
                json!("drgnx cannot read all of it, so it cannot say what it would allow.");
        }
        "againcopy" => card["before"] = json!("You allow this in aurora. Also in this copy?"),
        "againf" => {
            card["command"] = Value::Null;
            card["sandbox"] = json!("");
            card["runs"] = json!(false);
            card["rules"] = json!([]);
            card["only_this"] = json!([]);
            card["notes"] = json!([
                "After it, the change is in the review, with its undo.",
                "An agent with its own copy of the project can also change files there.",
            ]);
            card["places"] = json!([
                {"path": "src/retry.rs", "label": "This file", "covers": []},
                {"path": "src", "label": "src/", "covers": [
                    "Changes of all files in src/ and below.",
                    "Not files that start programs, and not private files.", WHERE,
                ]},
                {"path": "", "label": "The whole project", "covers": []},
            ]);
            card["place"] = json!(1);
        }
        _ => {}
    }
    serde_json::from_value(card)
        .map_err(|e| villa::Error::internal("The scene's card is none.").with_source(e))
}

/// What the hub answers in the scene SCENE.
pub(super) fn answer(scene: &str) -> villa::Result<Rows> {
    let other = Elsewhere {
        project: "2".to_owned(),
        folder: "/projects/borealis".to_owned(),
        needs_you: 1,
    };
    Ok(Rows {
        instance: String::new(),
        version: 1,
        project: None,
        rows: rows(scene)?,
        others: if scene == "quiet" {
            vec![other]
        } else {
            Vec::new()
        },
        unwatched: false,
    })
}

fn refused(why: smidja::Refusal) -> villa::Error {
    villa::Error::refused(why.to_string())
}

pub(super) fn show(b: &saman::Blocking, app: &mut App, theme: &Theme) -> villa::Result<()> {
    app.sync_reviews();
    app.sync_agents();
    app.sync_chrome();
    app.scene_frame(b, WINDOW, theme)?;
    Ok(())
}

/// What runs in the chat of the scene `agents-end`.
fn runs() -> villa::Result<Vec<BackgroundItem>> {
    let started = |seconds: f64| ((NOW - seconds) * 1000.0) as u64;
    let items = json!([
        {
            "kind": "terminal", "id": "1", "description": "aurora test --all",
            "started_ms": started(252.0), "status": "running", "can_cancel": true,
        },
        {
            "kind": "subagent", "id": "2", "description": "review the retry",
            "started_ms": started(125.0), "status": "running", "can_cancel": true,
        },
    ]);
    serde_json::from_value(items)
        .map_err(|e| villa::Error::internal("The scene's items are not some.").with_source(e))
}

/// The state of the scene NAME, up to its last frame.
pub(super) fn draw(
    b: &saman::Blocking,
    app: &mut App,
    theme: &Theme,
    name: &str,
) -> villa::Result<()> {
    let scene = name.split('-').nth(1).unwrap_or_default();
    let away = matches!(scene, "away" | "talkaway");
    let hub = if away {
        erindi::State::GaveUp {
            why: erindi::DialFailure::NoSocket,
        }
    } else {
        ready()?
    };
    app.hub_state.set(&mut app.engine, hub);
    app.open_projects.show(Project::unread(PathBuf::from(ROOT)));
    // the dock is not narrower than 320
    let width = if matches!(scene, "thin" | "talkthin" | "againthin" | "newnosignthin") {
        320
    } else {
        392
    };
    let readme = scene == "readme";
    app.intent(WINDOW, |d, w| {
        // the README's picture is the whole window, with its Explorer
        if !readme {
            d.side(w, Region::Left, Vis::Hide, smidja::Origin::User)?;
        }
        // in a narrow window this opens the drawer, and the strip is the dock that nobody opened
        // the page of the rules alone: its picture of a narrow window has no drawer over it
        if matches!(scene, "strip" | "rulespage") {
            return Ok(());
        }
        d.side(w, Region::Right, Vis::Show, smidja::Origin::User)?;
        d.resize(w, Region::Right, width, smidja::Origin::User)?;
        Ok(())
    })
    .map_err(refused)?;
    if !readme {
        open(app, COMPANION, MAIN, smidja::How::Pin)?;
    }
    if matches!(scene, "ended" | "menu") {
        // six agents are enough for the groups of this picture
        let five = json!(5);
        app.settings()
            .set_override(b, "agents.panel.group-after", five, None, "scene")?;
    }
    if scene == "gone" {
        let asked = answer("ask")?;
        app.hold_made_agents(PathBuf::from(ROOT), asked, NOW, false);
    }
    agents_talk::hold(app, scene)?;
    app.hold_made_agents(PathBuf::from(ROOT), answer(scene)?, NOW, away);
    if agents_talk::draw(b, app, theme, scene)? || agents_new::draw(b, app, theme, scene)? {
        return Ok(());
    }
    let picked = match scene {
        "need" | "readme" | "states" | "took" | "drawer" => "Codex",
        "broken" => "Claude 2",
        "undomenu" => "Claude",
        _ => "",
    };
    if !picked.is_empty() {
        app.pick_made_agent(WINDOW, picked);
    }
    show(b, app, theme)?;
    match scene {
        // the strip stays closed, and the list of these has no keys
        "strip" | "quiet" | "empty" | "away" => {}
        "askkeys" | "commandhint" | "commandkeys" => {
            app.agents_command(WINDOW, "agent.next-needs-you", None)?;
        }
        "rules" | "rulesopen" | "rulespage" | "ruleswide" | "rulestry" => {
            app.agents_command(WINDOW, "agent.rules", None)?;
            show(b, app, theme)?;
            let (rules, open, asked) = rules_made(scene)?;
            app.hold_made_rules(WINDOW, rules, open, asked);
            if matches!(scene, "rules" | "rulesopen" | "rulespage") {
                let again = runstav::methods::agents::RuleAgain {
                    command: "cargo clippy".to_owned(),
                    times: 11,
                    chips: vec!["cargo clippy".to_owned()],
                    holes: vec!["any checks".to_owned()],
                };
                app.hold_made_again(WINDOW, vec![again], 14);
            }
        }
        "againcard" | "again" | "againp" | "againf" | "againoff" | "againcopy" | "againthin" => {
            app.agents_command(WINDOW, "agent.next-needs-you", None)?;
            show(b, app, theme)?;
            app.hold_made_card(WINDOW, rule_card(scene)?);
            if !matches!(scene, "againcard" | "againcopy") {
                app.agents_command(WINDOW, "agent.allow-again", None)?;
            }
            if matches!(scene, "againp" | "againf" | "againthin") {
                app.agents_command(WINDOW, "agent.again-project", None)?;
            }
        }
        _ => {
            app.agents_command(WINDOW, "agent.focus", None)?;
        }
    }
    show(b, app, theme)?;
    let keys: &[Named] = match scene {
        // the heading of the ended ones opens, and the last one is selected
        "ended" | "menu" => &[Named::End, Named::Enter, Named::End],
        // the only heading opens
        "forty" => &[Named::Home, Named::Enter],
        // to the last line of the command
        "commandkeys" => &[Named::PageDown; 12],
        _ => &[],
    };
    for key in keys {
        app.key(b, WINDOW, KeyEvent::plain(KeyCode::Named(*key)));
        show(b, app, theme)?;
    }
    match scene {
        "menu" | "undomenu" => {
            app.run_id(b, WINDOW, "menu.open", serde_json::Value::Null);
        }
        "raise" => {
            app.agents_command(WINDOW, "agent.raise-budget", None)?;
        }
        "valuesopen" => {
            app.agents_command(WINDOW, "agent.ask-values", None)?;
        }
        "end" => app.ask_before_end(WINDOW, "Codex", &runs()?),
        "endone" => app.ask_before_end(WINDOW, "Codex", &runs()?[..1]),
        _ => {}
    }
    show(b, app, theme)?;
    show(b, app, theme)
}
