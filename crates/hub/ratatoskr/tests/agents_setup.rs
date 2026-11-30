//! `ratatoskr agents setup` (`agents_kit::setup`): the kit an agent CLI gets, per kind, in a temporary home and
//! project: a setup, a second one that changes nothing, a check, a moved binary, the removal, and the user's own
//! entries kept through all of it.
//!
//! test-pattern: pure (D). Files in a temporary folder in, files out; nothing runs.

use ratatoskr::agents_kit::hook::Served;
use ratatoskr::agents_kit::setup::{self, BEGIN, END, Kind, Scope, Setup};
use ratatoskr::agents_kit::texts::TEXTS;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const BIN: &str = "/opt/drgnx/bin/ratatoskr";

fn read(p: &Path) -> String {
    eitri::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn json_of(p: &Path) -> Value {
    serde_json::from_str(&read(p)).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn write(p: &Path, text: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    eitri::fs::write(p, text).unwrap();
}

struct Place {
    _dir: tempfile::TempDir,
    home: PathBuf,
    proj: PathBuf,
}

fn place() -> Place {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(proj.join("app")).unwrap();
    Place {
        _dir: dir,
        home,
        proj,
    }
}

fn project(p: &Place, kind: Kind, bin: &str) -> Setup {
    Setup {
        kind,
        scope: Scope::Project(p.proj.clone()),
        home: p.home.clone(),
        bin: bin.into(),
        code: vec![Served {
            root: p.proj.join("app"),
            server: "drgnx-code".into(),
            worktree: false,
        }],
    }
}

fn run(s: &Setup) {
    let changes = setup::plan(s).unwrap();
    assert!(!changes.is_empty(), "a first setup writes something");
    setup::apply(&changes).unwrap();
    assert_eq!(
        setup::plan(s).unwrap(),
        [],
        "a second setup changes nothing"
    );
}

fn remove(s: &Setup) {
    setup::apply(&setup::plan_remove(s).unwrap()).unwrap();
    assert_eq!(
        setup::plan_remove(s).unwrap(),
        [],
        "a second remove changes nothing"
    );
}

/// The block in TEXT: present once, between the markers.
fn block(text: &str) -> &str {
    assert_eq!(text.matches(BEGIN).count(), 1, "{text}");
    let a = text.find(BEGIN).unwrap();
    let b = text.find(END).unwrap();
    &text[a..b]
}

#[test]
fn claude_gets_its_servers_hook_skills_and_block_and_keeps_the_users_own() {
    let p = place();
    let mcp = p.proj.join(".mcp.json");
    let settings = p.proj.join(".claude/settings.json");
    let claude_md = p.proj.join("CLAUDE.md");
    let mine = p.proj.join(".claude/skills/mine/SKILL.md");
    write(&mcp, r#"{"mcpServers": {"mine": {"command": "x"}}}"#);
    write(
        &settings,
        r#"{"permissions": {"allow": ["Bash(ls:*)"]},
            "hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "my-hook"}]}]}}"#,
    );
    write(&claude_md, "# My project\n\nMy own rules.\n");
    write(&mine, "my skill\n");
    let s = project(&p, Kind::Claude, BIN);
    let shown = setup::render(&setup::plan(&s).unwrap());
    assert!(
        shown.contains(".mcp.json")
            && shown.contains("drgnx-search")
            && shown.contains("CLAUDE.md"),
        "the plan names each file and what changes: {shown}"
    );
    run(&s);
    let m = json_of(&mcp);
    assert_eq!(m["mcpServers"]["mine"], json!({"command": "x"}));
    let proj = p.proj.display().to_string();
    let app = p.proj.join("app").display().to_string();
    assert_eq!(
        m["mcpServers"]["drgnx-search"],
        json!({"command": BIN, "args": ["search", "mcp", proj]})
    );
    assert_eq!(
        m["mcpServers"]["drgnx-code"],
        json!({"command": BIN, "args": ["search", "mcp", app]})
    );
    assert_eq!(
        m["mcpServers"]["drgnx-work"],
        json!({"command": BIN, "args": ["mcp-bridge", "--outside", "--kind", "claude"]})
    );
    let st = json_of(&settings);
    assert_eq!(st["permissions"], json!({"allow": ["Bash(ls:*)"]}));
    let hooks: Vec<String> = st["hooks"]["PreToolUse"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|e| e["hooks"].as_array().cloned().unwrap_or_default())
        .map(|h| h["command"].as_str().unwrap_or("").to_owned())
        .collect();
    assert_eq!(
        hooks,
        [
            "my-hook".to_string(),
            format!("{BIN} agents hook pre-bash --kind claude --project {proj}"),
            format!("{BIN} agents hook pre-monitor --kind claude --project {proj}"),
            format!("{BIN} agents hook pre-edit --kind claude --project {proj}"),
        ]
    );
    // every other event has its entry, with the matcher of the tools it judges
    let entry = |agent_event: &str, event: &str| -> (Value, String) {
        let list = st["hooks"][agent_event].as_array().unwrap();
        let e = list
            .iter()
            .find(|e| {
                e["hooks"][0]["command"]
                    .as_str()
                    .is_some_and(|c| c.contains(event))
            })
            .unwrap_or_else(|| panic!("{agent_event} has no {event}: {list:?}"));
        (
            e["matcher"].clone(),
            e["hooks"][0]["command"].as_str().unwrap().to_owned(),
        )
    };
    for (agent_event, event, matcher) in [
        ("PreToolUse", "pre-monitor", json!("Monitor")),
        (
            "PreToolUse",
            "pre-edit",
            json!("Edit|Write|MultiEdit|NotebookEdit"),
        ),
        ("PostToolUse", "post-bash", json!("Bash")),
        ("PostToolUse", "post-edit", json!("Edit|Write|MultiEdit")),
        ("Stop", "stop", Value::Null),
        ("SessionEnd", "session-end", Value::Null),
        ("SessionStart", "session-start", Value::Null),
        ("UserPromptSubmit", "prompt", Value::Null),
        ("PreCompact", "pre-compact", Value::Null),
    ] {
        let (m, c) = entry(agent_event, event);
        assert_eq!(m, matcher, "{event}");
        assert_eq!(
            c,
            format!("{BIN} agents hook {event} --kind claude --project {proj}")
        );
    }
    // the check reports a hook that was removed (drift), and a re-run restores it
    let mut cut = json_of(&settings);
    cut["hooks"]["SessionEnd"] = json!([]);
    write(&settings, &cut.to_string());
    let drift = setup::render(&setup::plan(&s).unwrap());
    assert!(
        drift.contains("add the shell hooks of SessionEnd"),
        "{drift}"
    );
    run(&s);
    assert!(
        json_of(&settings)["hooks"]["SessionEnd"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .contains("agents hook session-end")
    );
    for t in TEXTS {
        let f = p.proj.join(format!(".claude/skills/{}/SKILL.md", t.name));
        assert_eq!(read(&f), t.source, "{}", t.name);
    }
    assert_eq!(read(&mine), "my skill\n");
    let md = read(&claude_md);
    assert!(md.starts_with("# My project\n\nMy own rules.\n"), "{md}");
    assert!(block(&md).contains("drgnx-search-and-read"), "{md}");
    // a moved binary: the check names it
    let moved = project(&p, Kind::Claude, "/new/bin/ratatoskr");
    let again = setup::plan(&moved).unwrap();
    assert!(
        setup::render(&again).contains("drgnx-search"),
        "{}",
        setup::render(&again)
    );
    remove(&s);
    assert_eq!(
        json_of(&mcp),
        json!({"mcpServers": {"mine": {"command": "x"}}})
    );
    let st = json_of(&settings);
    assert_eq!(st["permissions"], json!({"allow": ["Bash(ls:*)"]}));
    assert_eq!(
        st["hooks"],
        json!({"PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "my-hook"}]}]})
    );
    assert!(!p.proj.join(".claude/skills/drgnx-edit").exists());
    assert_eq!(read(&mine), "my skill\n");
    assert_eq!(read(&claude_md), "# My project\n\nMy own rules.\n");
}

#[test]
fn a_project_with_nothing_of_its_own_is_left_with_nothing() {
    let p = place();
    let s = project(&p, Kind::Claude, BIN);
    run(&s);
    remove(&s);
    for f in [".mcp.json", ".claude/settings.json", "CLAUDE.md"] {
        assert!(!p.proj.join(f).exists(), "{f} held only drgnx's entries");
    }
}

#[test]
fn the_user_scope_serves_every_folder() {
    let p = place();
    let state = p.home.join(".claude.json");
    write(
        &state,
        r#"{"numStartups": 3, "mcpServers": {"mine": {"command": "x"}}}"#,
    );
    let s = Setup {
        kind: Kind::Claude,
        scope: Scope::User,
        home: p.home.clone(),
        bin: BIN.into(),
        code: Vec::new(),
    };
    run(&s);
    let m = json_of(&state);
    assert_eq!(m["numStartups"], 3);
    assert_eq!(m["mcpServers"]["mine"], json!({"command": "x"}));
    assert_eq!(
        m["mcpServers"]["drgnx-search"],
        json!({"command": BIN, "args": ["search", "mcp"]}),
        "the folder the agent starts in"
    );
    assert!(m["mcpServers"].get("drgnx-code").is_none());
    let st = json_of(&p.home.join(".claude/settings.json"));
    assert_eq!(
        st["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
        format!("{BIN} agents hook pre-bash --kind claude")
    );
    assert_eq!(
        st["hooks"]["Stop"][0]["hooks"][0]["command"],
        format!("{BIN} agents hook stop --kind claude")
    );
    assert!(p.home.join(".claude/skills/drgnx-wait/SKILL.md").exists());
    assert!(block(&read(&p.home.join(".claude/CLAUDE.md"))).contains("drgnx-wait"));
    remove(&s);
    assert_eq!(
        json_of(&state),
        json!({"numStartups": 3, "mcpServers": {"mine": {"command": "x"}}})
    );
}

#[test]
fn opencode_gets_its_servers_plugin_and_instructions() {
    let p = place();
    let conf = p.proj.join("opencode.json");
    write(
        &conf,
        r#"{"model": "x/y", "mcp": {"mine": {"type": "local", "command": ["x"]}}, "instructions": ["docs/mine.md"]}"#,
    );
    let s = project(&p, Kind::Opencode, BIN);
    run(&s);
    let c = json_of(&conf);
    assert_eq!(c["model"], "x/y");
    assert_eq!(c["mcp"]["mine"], json!({"type": "local", "command": ["x"]}));
    let proj = p.proj.display().to_string();
    assert_eq!(
        c["mcp"]["drgnx-search"],
        json!({"type": "local", "command": [BIN, "search", "mcp", proj], "enabled": true})
    );
    assert_eq!(c["instructions"], json!(["docs/mine.md"]), "the user's own");
    let plugin = read(&p.proj.join(".opencode/plugin/drgnx-hook.js"));
    for event in ["pre-bash", "post-bash", "pre-edit", "post-edit"] {
        assert!(
            plugin.contains(&format!("agents hook {event} --kind opencode")),
            "{event} in {plugin}"
        );
    }
    assert!(plugin.contains(BIN), "{plugin}");
    assert!(
        !plugin.contains("session-end"),
        "opencode has no such event"
    );
    let agents = read(&p.proj.join("AGENTS.md"));
    let b = block(&agents);
    for t in TEXTS {
        assert!(
            b.contains(&format!("`{}`", t.name)),
            "opencode reads AGENTS.md: the block lists {}",
            t.name
        );
        assert!(
            !b.contains(t.body().trim()),
            "the block lists {}, it does not paste it",
            t.name
        );
    }
    remove(&s);
    assert!(!p.proj.join("AGENTS.md").exists());
    assert!(!p.proj.join(".agents/skills/drgnx-next").exists());
    assert_eq!(
        json_of(&conf),
        json!({"model": "x/y", "mcp": {"mine": {"type": "local", "command": ["x"]}}, "instructions": ["docs/mine.md"]})
    );
    assert!(!p.proj.join(".opencode/plugin/drgnx-hook.js").exists());
}

#[test]
fn zed_gets_its_context_servers_and_the_rules_in_its_instructions() {
    let p = place();
    let conf = p.proj.join(".zed/settings.json");
    write(&conf, r#"{"theme": "One Dark"}"#);
    let s = project(&p, Kind::Zed, BIN);
    run(&s);
    let c = json_of(&conf);
    assert_eq!(c["theme"], "One Dark");
    let proj = p.proj.display().to_string();
    assert_eq!(
        c["context_servers"]["drgnx-search"],
        json!({"source": "custom", "command": BIN, "args": ["search", "mcp", proj]})
    );
    let agents = read(&p.proj.join("AGENTS.md"));
    let b = block(&agents);
    for t in TEXTS {
        assert!(
            b.contains(&format!("`{}`", t.name)),
            "the block lists {}",
            t.name
        );
    }
    assert!(!p.proj.join(".zed/hooks").exists());
    remove(&s);
    assert_eq!(json_of(&conf), json!({"theme": "One Dark"}));
    assert!(!p.proj.join("AGENTS.md").exists());
}

/// opencode and Zed both read `AGENTS.md`: one block serves both, written by the first setup and kept by the other's,
/// and a removal leaves it while the other is still set up.
#[test]
fn opencode_and_zed_share_one_block_in_agents_md() {
    let p = place();
    let agents = p.proj.join("AGENTS.md");
    write(&agents, "# Mine\n");
    let open = project(&p, Kind::Opencode, BIN);
    let zed = project(&p, Kind::Zed, BIN);
    run(&open);
    let first = read(&agents);
    run(&zed);
    assert_eq!(
        read(&agents),
        first,
        "Zed's setup keeps the block opencode wrote"
    );
    assert_eq!(setup::plan(&open).unwrap(), [], "opencode stays set up");
    let b = block(&first);
    for t in TEXTS {
        assert!(
            b.contains(&format!("`{}`", t.name)),
            "the block lists {}",
            t.name
        );
    }
    remove(&open);
    assert_eq!(read(&agents), first, "Zed still reads the block");
    assert_eq!(setup::plan(&zed).unwrap(), [], "Zed stays set up");
    assert!(
        p.proj.join(".agents/skills/drgnx-next/SKILL.md").is_file(),
        "Zed still reads the skills opencode shared"
    );
    remove(&zed);
    assert_eq!(read(&agents), "# Mine\n");
    assert!(!p.proj.join(".agents/skills/drgnx-next").exists());
}

/// opencode and Zed read `.agents/skills`: each gets the kit's texts and the eight process skills there, and the
/// block lists them by name and description, with no body pasted.
#[test]
fn opencode_and_zed_get_skills_in_agents_skills_and_a_listing_block() {
    use ratatoskr::agents_kit::process::{EXTRAS, PROCESS};
    for kind in [Kind::Opencode, Kind::Zed] {
        let p = place();
        let s = project(&p, kind, BIN);
        run(&s);
        let skills = p.proj.join(".agents/skills");
        for t in TEXTS.iter().chain(PROCESS) {
            assert_eq!(
                read(&skills.join(t.name).join("SKILL.md")),
                t.source,
                "{kind:?} {}",
                t.name
            );
        }
        for (skill, file, text) in EXTRAS {
            assert_eq!(read(&skills.join(skill).join(file)), *text);
        }
        let agents = read(&p.proj.join("AGENTS.md"));
        let b = block(&agents);
        for t in PROCESS {
            assert!(
                b.contains(&format!("`{}`: {}", t.name, t.description())),
                "{b}"
            );
            assert!(
                !b.contains(t.body().trim()),
                "{} is listed, not pasted",
                t.name
            );
        }
    }
}

/// `setups apply drgnx-process --outside` runs the kit's plan for a kind: the eight process skills and the files beside
/// two of them land under the kind's skills folder, and a second apply plans nothing.
#[test]
fn setups_apply_outside_writes_the_eight_skills_and_a_second_apply_changes_nothing() {
    use ratatoskr::agents_kit::process::{EXTRAS, PROCESS};
    let p = place();
    let s = project(&p, Kind::Claude, BIN);
    run(&s);
    let skills = p.proj.join(".claude/skills");
    assert_eq!(PROCESS.len(), 8);
    for t in PROCESS {
        assert_eq!(
            read(&skills.join(t.name).join("SKILL.md")),
            t.source,
            "{}",
            t.name
        );
    }
    for (skill, file, text) in EXTRAS {
        assert_eq!(read(&skills.join(skill).join(file)), *text);
    }
    let claude_md = read(&p.proj.join("CLAUDE.md"));
    for t in PROCESS {
        assert!(
            block(&claude_md).contains(&format!("`{}`", t.name)),
            "{}",
            t.name
        );
    }
    // the hook entries carry the session and compaction events
    let hooks = json_of(&p.proj.join(".claude/settings.json"));
    for event in ["SessionStart", "PreCompact", "UserPromptSubmit", "Stop"] {
        assert!(hooks["hooks"][event].is_array(), "{event} in {hooks}");
    }
    assert_eq!(setup::plan(&s).unwrap(), []);
}

/// The design text (one owner per state, fresh over cached, stop patching) ships in the kit: a Claude Code setup's dry
/// run lists its skill and names it in the block, and the shared `AGENTS.md` block of an opencode setup holds its body.
#[test]
fn the_design_text_is_in_the_kit() {
    let p = place();
    let claude = setup::plan(&project(&p, Kind::Claude, BIN)).unwrap();
    let shown = setup::render(&claude);
    assert!(
        shown.contains(".claude/skills/drgnx-design/SKILL.md"),
        "{shown}"
    );
    let md = claude
        .iter()
        .find(|c| c.path.ends_with("CLAUDE.md"))
        .and_then(|c| c.text.clone())
        .unwrap();
    assert!(block(&md).contains("`drgnx-design`"), "{md}");
    let open = setup::plan(&project(&p, Kind::Opencode, BIN)).unwrap();
    let agents = open
        .iter()
        .find(|c| c.path.ends_with(".agents/skills/drgnx-design/SKILL.md"))
        .and_then(|c| c.text.clone())
        .unwrap();
    let b = agents.as_str();
    for want in [
        "# Design: one owner per state, fresh over cached, stop patching",
        "## One owner, one writer",
        "## Fresh over cached",
        "## Stop patching",
    ] {
        assert!(b.contains(want), "{want:?} in {agents}");
    }
}

/// `ratatoskr doctor`'s lines: none set up, current, then out of date after the binary moved.
#[test]
fn the_doctor_says_whether_the_kit_is_current() {
    let p = place();
    let none = setup::report(&p.home, Some(&p.proj), Path::new(BIN));
    assert!(
        none.iter().any(|l| l.contains("ratatoskr agents setup")),
        "{none:?}"
    );
    let s = project(&p, Kind::Claude, BIN);
    setup::apply(&setup::plan(&s).unwrap()).unwrap();
    let now = setup::report(&p.home, Some(&p.proj), Path::new(BIN));
    assert!(
        now.iter()
            .any(|l| l.contains("claude") && l.contains("current")),
        "{now:?}"
    );
    let moved = setup::report(&p.home, Some(&p.proj), Path::new("/new/bin/ratatoskr"));
    assert!(
        moved
            .iter()
            .any(|l| l.contains("claude") && l.contains("out of date") && l.contains("--check")),
        "{moved:?}"
    );
}

#[test]
fn a_file_that_does_not_read_stops_the_setup_before_anything_is_written() {
    let p = place();
    write(&p.proj.join(".mcp.json"), "{ not json");
    let s = project(&p, Kind::Claude, BIN);
    let e = setup::plan(&s).unwrap_err();
    assert!(e.to_string().contains(".mcp.json"), "{e}");
    assert!(!p.proj.join("CLAUDE.md").exists());
    assert!(!p.proj.join(".claude").exists());
}
