//! The `agents` scenes of "New agent" and of "Earlier conversations". What the hub would say is made by hand; the rest comes
//! from the commands and the keys.

use lykill::{KeyCode, KeyEvent, Named};
use mot::Theme;
use runstav::methods::agent_rows::{AgentRow, Conversations, Profiles};
use runstav::methods::past::PastHits;
use serde_json::{Value, from_value, json};

use super::WINDOW;
use super::agents::{NOW, agent, show, works};
use super::made::ROOT;
use crate::frame::App;
use crate::menus::Ask;

fn wrong(e: serde_json::Error) -> villa::Error {
    villa::Error::internal("The scene's answer is not one.").with_source(e)
}

/// The agent of another program in the scene of its page.
const OUTSIDE: &str = "ext:claude:1";

/// The agents of the scene SCENE, when it is one of these.
pub(super) fn rows(scene: &str) -> Option<villa::Result<Vec<AgentRow>>> {
    let mine = matches!(
        scene,
        "new"
            | "newmissing"
            | "newfailed"
            | "newpick"
            | "newnosign"
            | "newnosignthin"
            | "earlier"
            | "earliermenu"
            | "earlierone"
            | "earlierall"
            | "earlierfound"
            | "earliernone"
            | "earliermany"
            | "earlierread"
            | "panelmenu"
            | "outside"
    );
    mine.then(|| {
        let mut rows = vec![works("Codex", 3, "Editing src/gateway.rs")?];
        if scene == "outside" {
            let more =
                json!({ "id": OUTSIDE, "life": { "state": "outside", "at": "terminal", "now": "unknown" }, "folder": ROOT, "since": NOW - 1800.0 });
            rows.push(agent("Claude", 30, more)?);
        }
        Ok(rows)
    })
}

/// The agents that can start in the scene SCENE.
fn profiles(scene: &str) -> villa::Result<Profiles> {
    let codex = matches!(scene, "newmissing" | "newfailed");
    let one = |name: &str, word: &str, sign: &str, default: bool, installed: bool| {
        json!({
            "name": name, "word": word, "sign": sign, "default": default, "installed": installed,
        })
    };
    let mut all = vec![
        one("claude", "Claude", "C", !codex, true),
        one("codex", "Codex", "X", codex, scene != "newmissing"),
        one("antigravity", "Antigravity", "A", false, true),
        one("opencode", "opencode", "O", false, true),
        one("kimi", "Kimi", "K", false, true),
    ];
    let long = "claude for the team that looks after the store";
    all.push(one(long, "Claude", "C", false, true));
    if codex {
        // the approved picture has no word beside this one
        all[1]["default"] = json!(false);
        all.swap(0, 1);
    } else if scene != "newpick" {
        all.pop();
    }
    if scene.starts_with("newnosign") {
        all[0]["default"] = json!(false);
        all[2]["default"] = json!(true);
        all[2]["no_sign_in"] = json!("Run `agy` one time in a terminal and sign in.");
    }
    let tree = scene == "newmissing";
    from_value(json!({ "profiles": all, "folders": [
        { "path": ROOT, "branch": "main", "last": !tree },
        { "path": "/projects/aurora-worktrees/fix-retry", "branch": "fix/retry", "last": tree },
    ] }))
    .map_err(wrong)
}

/// A conversation of drgnx that was written so many seconds before the time of the pictures.
fn ours(session: &str, (name, sign, number): (&str, &str, u32), title: &str, ago: f64) -> Value {
    json!({
        "session": session, "title": title, "name": name, "sign": sign, "number": number,
        "project": "1", "folder": ROOT, "at": NOW - ago, "lives": false,
    })
}

fn theirs(provider: &str, id: &str, title: &str, updated: &str) -> Value {
    let (name, sign) = match provider {
        "codex" => ("Codex", "X"),
        _ => ("Claude", "C"),
    };
    json!({ "snippet": "", "session": {
        "program": {"word": provider, "name": name, "sign": sign}, "id": id, "title": title, "cwd": ROOT, "updated": updated, "turns": 4,
    } })
}

const DAY: f64 = 86_400.0;

/// What there is of earlier conversations in the scene SCENE.
fn shelf(scene: &str) -> villa::Result<(Conversations, PastHits)> {
    let claude = ("Claude", "C", 1);
    let codex = ("Codex", "X", 1);
    // 16:20 and 11:02 of the day before
    let mut mine = vec![
        ours(
            "s1",
            claude,
            "Which files read the setting?",
            DAY - 30_000.0,
        ),
        ours("s2", codex, "Repair the lease", DAY - 10_920.0),
    ];
    let mut other = vec![
        theirs(
            "codex",
            "c1",
            "Move the parser to its own module",
            "2027-01-12T09:00:00Z",
        ),
        theirs(
            "claude",
            "c2",
            "A page about the protocol",
            "2027-01-11T09:00:00Z",
        ),
    ];
    if scene == "earliermany" {
        mine.push(ours(
            "s3",
            claude,
            "Look at the store, its leases and its limits, and write down which of them the new table does not need",
            600.0,
        ));
        mine.push(json!({
            "session": "loose", "title": "a text that no agent has any more", "at": NOW - 90.0 * DAY,
            "lives": false,
        }));
        for n in 0..60 {
            let title = format!("Question {} about the queue", n + 1);
            let ago = f64::from(n + 9) * DAY;
            mine.push(ours(&format!("old{n}"), codex, &title, ago));
        }
    }
    if matches!(scene, "earlierfound" | "earliernone") {
        // the hub finds none of the other programs
        other.clear();
    }
    let count = mine.len();
    let mine = json!({ "conversations": mine, "count": count });
    Ok((
        from_value(mine).map_err(wrong)?,
        from_value(json!({ "hits": other })).map_err(wrong)?,
    ))
}

fn typed(b: &saman::Blocking, app: &mut App, text: &str) {
    for c in text.chars() {
        app.key(b, WINDOW, KeyEvent::ch(c));
    }
}

/// The state of the scene SCENE up to its last frame; false when it is none of these.
pub(super) fn draw(
    b: &saman::Blocking,
    app: &mut App,
    theme: &Theme,
    scene: &str,
) -> villa::Result<bool> {
    if rows(scene).is_none() {
        return Ok(false);
    }
    show(b, app, theme)?;
    if scene == "panelmenu" {
        app.agents_command(WINDOW, "agent.focus", None)?;
        show(b, app, theme)?;
        app.agents_more(b, WINDOW);
    } else if scene == "outside" {
        app.show_agent(WINDOW, OUTSIDE)?;
        app.agents_command(WINDOW, "agent.open", None)?;
    } else if scene.starts_with("new") {
        app.agents_command(WINDOW, "agent.new", None)?;
        app.hold_made_profiles(profiles(scene)?);
        show(b, app, theme)?;
        show(b, app, theme)?;
        typed(b, app, "Repair the retry test.");
        if scene == "newfailed" {
            app.hold_made_failure("codex", "Not signed in");
        }
        show(b, app, theme)?;
        if scene == "newpick" {
            app.agents_command(WINDOW, "agent.pick-agent", None)?;
            app.run_menu(b, WINDOW, Ask::Keys);
        }
    } else {
        app.agents_command(WINDOW, "agent.earlier", None)?;
        show(b, app, theme)?;
        match scene {
            "earlierfound" => typed(b, app, "lease"),
            "earliernone" => typed(b, app, "budget"),
            _ => {}
        }
        let (ours, theirs) = shelf(scene)?;
        app.hold_made_shelf(WINDOW, ours, theirs);
        show(b, app, theme)?;
        match scene {
            "earliermenu" => {
                app.docs
                    .documents()
                    .want_list(WINDOW, &format!("agents-earlier:{WINDOW}"));
                show(b, app, theme)?;
                app.run_menu(b, WINDOW, Ask::Keys);
            }
            "earlierone" => {
                app.agents_command(WINDOW, "agent.delete-conversation", None)?;
            }
            "earlierall" => {
                app.agents_command(WINDOW, "agent.delete-all-conversations", None)?;
            }
            "earliermany" => {
                for _ in 0..30 {
                    app.key(b, WINDOW, KeyEvent::plain(KeyCode::Named(Named::Down)));
                }
            }
            "earlierread" => {
                app.agents_command(WINDOW, "agent.open-earlier", None)?;
            }
            _ => {}
        }
    }
    show(b, app, theme)?;
    show(b, app, theme)?;
    Ok(true)
}
