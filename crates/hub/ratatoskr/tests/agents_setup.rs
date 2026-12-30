//! `ratatoskr agents setup` (`agents_kit::setup`): the kit an agent CLI gets, per kind, in a temporary home and
//! project: a setup, a second one that changes nothing, a check, a moved binary, the removal, and the user's own
//! entries kept through all of it.
//!
//! test-pattern: pure (D). Files in a temporary folder in, files out; nothing runs.

use holl::agents_kit::hook::Served;
use holl::agents_kit::setup::{self, BEGIN, END, Kind, Scope, Setup};
use holl::agents_kit::texts::TEXTS;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const BIN: &str = "/opt/drgnx/bin/drgnx";

fn read(b: &saman::Blocking, p: &Path) -> String {
    eitri::fs::read_to_string(b, p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn json_of(b: &saman::Blocking, p: &Path) -> Value {
    serde_json::from_str(&read(b, p)).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn write(b: &saman::Blocking, p: &Path, text: &str) {
    eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
    eitri::fs::write(b, p, text).unwrap();
}

struct Place {
    _dir: tempfile::TempDir,
    home: PathBuf,
    proj: PathBuf,
}

fn place(b: &saman::Blocking) -> Place {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let proj = dir.path().join("proj");
    eitri::fs::create_dir_all(b, &home).unwrap();
    eitri::fs::create_dir_all(b, proj.join("app")).unwrap();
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

fn run(b: &saman::Blocking, s: &Setup) {
    let changes = setup::plan(b, s).unwrap();
    assert!(!changes.is_empty(), "a first setup writes something");
    setup::apply(b, &changes).unwrap();
    assert_eq!(
        setup::plan(b, s).unwrap(),
        [],
        "a second setup changes nothing"
    );
}

fn remove(b: &saman::Blocking, s: &Setup) {
    setup::apply(b, &setup::plan_remove(b, s).unwrap()).unwrap();
    assert_eq!(
        setup::plan_remove(b, s).unwrap(),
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
    saman::entry(|b| {
    let p = place(b);
    let mcp = p.proj.join(".mcp.json");
    let settings = p.proj.join(".claude/settings.json");
    let claude_md = p.proj.join("CLAUDE.md");
    let mine = p.proj.join(".claude/skills/mine/SKILL.md");
    write(b, &mcp, r#"{"mcpServers": {"mine": {"command": "x"}}}"#);
    write(b,
        &settings,
        r#"{"permissions": {"allow": ["Bash(ls:*)"]},
            "hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "my-hook"}]}]}}"#,
    );
    write(b, &claude_md, "# My project\n\nMy own rules.\n");
    write(b, &mine, "my skill\n");
    let s = project(&p, Kind::Claude, BIN);
    let shown = setup::render(&setup::plan(b, &s).unwrap());
    assert!(
        shown.contains(".mcp.json")
            && shown.contains("add the MCP server drgnx")
            && shown.contains("CLAUDE.md"),
        "the plan names each file and what changes: {shown}"
    );
    run(b, &s);
    let m = json_of(b, &mcp);
    assert_eq!(m["mcpServers"]["mine"], json!({"command": "x"}));
    let proj = p.proj.display().to_string();
    // one server: the outside bridge; the older search and code servers are none
    assert_eq!(
        m["mcpServers"]["drgnx"],
        json!({"command": BIN, "args": ["mcp-bridge", "--outside", "--kind", "claude", "--tier", "full"]})
    );
    let mut names: Vec<&String> = m["mcpServers"].as_object().unwrap().keys().collect();
    names.sort();
    assert_eq!(names, ["drgnx", "mine"], "{m}");
    let st = json_of(b, &settings);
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
            format!("{BIN} agents hook pre-grep --kind claude --project {proj}"),
            format!("{BIN} agents hook pre-mcp --kind claude --project {proj}"),
            format!("{BIN} agents hook pre-edit --kind claude --project {proj}"),
        ]
    );
    // the hook that every drgnx call waits for is ended by the CLI after a second; no other hook has a limit
    let limits: Vec<(String, Value)> = st["hooks"]["PreToolUse"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|e| e["hooks"].as_array().cloned().unwrap_or_default())
        .filter(|h| !h["timeout"].is_null())
        .map(|h| {
            (
                h["command"].as_str().unwrap_or("").to_owned(),
                h["timeout"].clone(),
            )
        })
        .collect();
    assert_eq!(
        limits,
        [(
            format!("{BIN} agents hook pre-mcp --kind claude --project {proj}"),
            json!(1)
        )]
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
        // Claude Code's own search tools: a content search over code is judged as the shell's grep is, a Glob is allowed
        ("PreToolUse", "pre-grep", json!("Grep|Glob|Read")),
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
    let mut cut = json_of(b, &settings);
    cut["hooks"]["SessionEnd"] = json!([]);
    write(b, &settings, &cut.to_string());
    let drift = setup::render(&setup::plan(b, &s).unwrap());
    assert!(
        drift.contains("add the shell hooks of SessionEnd"),
        "{drift}"
    );
    run(b, &s);
    assert!(
        json_of(b, &settings)["hooks"]["SessionEnd"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .contains("agents hook session-end")
    );
    for t in TEXTS {
        let f = p.proj.join(format!(".claude/skills/{}/SKILL.md", t.name));
        assert_eq!(read(b, &f), t.source, "{}", t.name);
    }
    assert_eq!(read(b, &mine), "my skill\n");
    let md = read(b, &claude_md);
    assert!(md.starts_with("# My project\n\nMy own rules.\n"), "{md}");
    assert!(block(&md).contains("drgnx-search-and-read"), "{md}");
    // a moved binary: the check names it
    let moved = project(&p, Kind::Claude, "/new/bin/drgnx");
    let again = setup::plan(b, &moved).unwrap();
    assert!(
        setup::render(&again).contains("update the MCP server drgnx"),
        "{}",
        setup::render(&again)
    );
    remove(b, &s);
    assert_eq!(
        json_of(b, &mcp),
        json!({"mcpServers": {"mine": {"command": "x"}}})
    );
    let st = json_of(b, &settings);
    assert_eq!(st["permissions"], json!({"allow": ["Bash(ls:*)"]}));
    assert_eq!(
        st["hooks"],
        json!({"PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "my-hook"}]}]})
    );
    assert!(!eitri::fs::present(b, p.proj.join(".claude/skills/drgnx-edit")));
    assert_eq!(read(b, &mine), "my skill\n");
    assert_eq!(read(b, &claude_md), "# My project\n\nMy own rules.\n");
}).unwrap();
}

#[test]
fn a_project_with_nothing_of_its_own_is_left_with_nothing() {
    saman::entry(|b| {
        let p = place(b);
        let s = project(&p, Kind::Claude, BIN);
        run(b, &s);
        remove(b, &s);
        for f in [".mcp.json", ".claude/settings.json", "CLAUDE.md"] {
            assert!(
                !eitri::fs::present(b, p.proj.join(f)),
                "{f} held only drgnx's entries"
            );
        }
    })
    .unwrap();
}

/// The servers an older setup wrote (`drgnx-search`, `drgnx-work`, `drgnx-code…`) go when the one server comes, and the
/// user's own stay; a second setup changes nothing.
#[test]
fn a_setup_takes_out_the_servers_of_an_older_one() {
    saman::entry(|b| {
        let p = place(b);
        let mcp = p.proj.join(".mcp.json");
        write(
            b,
            &mcp,
            r#"{"mcpServers": {"mine": {"command": "x"},
                "drgnx-search": {"command": "old", "args": ["search", "mcp"]},
                "drgnx-code": {"command": "old", "args": ["search", "mcp", "/p/app"]},
                "drgnx-work": {"command": "old", "args": ["mcp-bridge"]}}}"#,
        );
        let s = project(&p, Kind::Claude, BIN);
        let shown = setup::render(&setup::plan(b, &s).unwrap());
        for old in ["drgnx-search", "drgnx-code", "drgnx-work"] {
            assert!(
                shown.contains(&format!("remove the older MCP server {old}")),
                "{shown}"
            );
        }
        run(b, &s);
        let m = json_of(b, &mcp);
        let mut names: Vec<&String> = m["mcpServers"].as_object().unwrap().keys().collect();
        names.sort();
        assert_eq!(names, ["drgnx", "mine"], "{m}");
    })
    .unwrap();
}

#[test]
fn the_user_scope_serves_every_folder() {
    saman::entry(|b| {
        let p = place(b);
        let state = p.home.join(".claude.json");
        write(
            b,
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
        run(b, &s);
        let m = json_of(b, &state);
        assert_eq!(m["numStartups"], 3);
        assert_eq!(m["mcpServers"]["mine"], json!({"command": "x"}));
        assert_eq!(
            m["mcpServers"]["drgnx"],
            json!({"command": BIN, "args": ["mcp-bridge", "--outside", "--kind", "claude", "--tier", "full"]}),
            "the folder the agent starts in"
        );
        assert!(m["mcpServers"].get("drgnx-code").is_none());
        assert!(m["mcpServers"].get("drgnx-search").is_none());
        let st = json_of(b, &p.home.join(".claude/settings.json"));
        assert_eq!(
            st["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
            format!("{BIN} agents hook pre-bash --kind claude")
        );
        assert_eq!(
            st["hooks"]["Stop"][0]["hooks"][0]["command"],
            format!("{BIN} agents hook stop --kind claude")
        );
        assert!(eitri::fs::present(
            b,
            p.home.join(".claude/skills/drgnx-wait/SKILL.md")
        ));
        assert!(block(&read(b, &p.home.join(".claude/CLAUDE.md"))).contains("drgnx-wait"));
        remove(b, &s);
        assert_eq!(
            json_of(b, &state),
            json!({"numStartups": 3, "mcpServers": {"mine": {"command": "x"}}})
        );
    })
    .unwrap();
}

#[test]
fn opencode_gets_its_servers_plugin_and_instructions() {
    saman::entry(|b2| {
    let p = place(b2);
    let conf = p.proj.join("opencode.json");
    write(b2,
        &conf,
        r#"{"model": "x/y", "mcp": {"mine": {"type": "local", "command": ["x"]}}, "instructions": ["docs/mine.md"]}"#,
    );
    let s = project(&p, Kind::Opencode, BIN);
    run(b2, &s);
    let c = json_of(b2, &conf);
    assert_eq!(c["model"], "x/y");
    assert_eq!(c["mcp"]["mine"], json!({"type": "local", "command": ["x"]}));
    assert_eq!(
        c["mcp"]["drgnx"],
        json!({"type": "local", "command": [BIN, "mcp-bridge", "--outside", "--kind", "opencode", "--tier", "full"], "enabled": true})
    );
    assert_eq!(c["instructions"], json!(["docs/mine.md"]), "the user's own");
    let plugin = read(b2, &p.proj.join(".opencode/plugin/drgnx-hook.js"));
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
    let agents = read(b2, &p.proj.join("AGENTS.md"));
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
    remove(b2, &s);
    assert!(!eitri::fs::present(b2, p.proj.join("AGENTS.md")));
    assert!(!eitri::fs::present(b2, p.proj.join(".agents/skills/drgnx-next")));
    assert_eq!(
        json_of(b2, &conf),
        json!({"model": "x/y", "mcp": {"mine": {"type": "local", "command": ["x"]}}, "instructions": ["docs/mine.md"]})
    );
    assert!(!eitri::fs::present(b2, p.proj.join(".opencode/plugin/drgnx-hook.js")));
}).unwrap();
}

#[test]
fn zed_gets_its_context_servers_and_the_rules_in_its_instructions() {
    saman::entry(|b2| {
        let p = place(b2);
        let conf = p.proj.join(".zed/settings.json");
        write(b2, &conf, r#"{"theme": "One Dark"}"#);
        let s = project(&p, Kind::Zed, BIN);
        run(b2, &s);
        let c = json_of(b2, &conf);
        assert_eq!(c["theme"], "One Dark");
        assert_eq!(
            c["context_servers"]["drgnx"],
            json!({"source": "custom", "command": BIN, "args": ["mcp-bridge", "--outside", "--kind", "zed", "--tier", "full"]})
        );
        let agents = read(b2, &p.proj.join("AGENTS.md"));
        let b = block(&agents);
        for t in TEXTS {
            assert!(
                b.contains(&format!("`{}`", t.name)),
                "the block lists {}",
                t.name
            );
        }
        assert!(!eitri::fs::present(b2, p.proj.join(".zed/hooks")));
        remove(b2, &s);
        assert_eq!(json_of(b2, &conf), json!({"theme": "One Dark"}));
        assert!(!eitri::fs::present(b2, p.proj.join("AGENTS.md")));
    })
    .unwrap();
}

/// opencode and Zed both read `AGENTS.md`: one block serves both, written by the first setup and kept by the other's,
/// and a removal leaves it while the other is still set up.
#[test]
fn opencode_and_zed_share_one_block_in_agents_md() {
    saman::entry(|b2| {
        let p = place(b2);
        let agents = p.proj.join("AGENTS.md");
        write(b2, &agents, "# Mine\n");
        let open = project(&p, Kind::Opencode, BIN);
        let zed = project(&p, Kind::Zed, BIN);
        run(b2, &open);
        let first = read(b2, &agents);
        run(b2, &zed);
        assert_eq!(
            read(b2, &agents),
            first,
            "Zed's setup keeps the block opencode wrote"
        );
        assert_eq!(setup::plan(b2, &open).unwrap(), [], "opencode stays set up");
        let b = block(&first);
        for t in TEXTS {
            assert!(
                b.contains(&format!("`{}`", t.name)),
                "the block lists {}",
                t.name
            );
        }
        remove(b2, &open);
        assert_eq!(read(b2, &agents), first, "Zed still reads the block");
        assert_eq!(setup::plan(b2, &zed).unwrap(), [], "Zed stays set up");
        assert!(
            eitri::fs::is_file(b2, p.proj.join(".agents/skills/drgnx-next/SKILL.md")),
            "Zed still reads the skills opencode shared"
        );
        remove(b2, &zed);
        assert_eq!(read(b2, &agents), "# Mine\n");
        assert!(!eitri::fs::present(
            b2,
            p.proj.join(".agents/skills/drgnx-next")
        ));
    })
    .unwrap();
}

/// opencode and Zed read `.agents/skills`: each gets the kit's texts and the eight process skills there, and the
/// block lists them by name and description, with no body pasted.
#[test]
fn opencode_and_zed_get_skills_in_agents_skills_and_a_listing_block() {
    saman::entry(|b2| {
        use holl::agents_kit::process::{EXTRAS, PROCESS};
        for kind in [Kind::Opencode, Kind::Zed] {
            let p = place(b2);
            let s = project(&p, kind, BIN);
            run(b2, &s);
            let skills = p.proj.join(".agents/skills");
            for t in TEXTS.iter().chain(PROCESS) {
                assert_eq!(
                    read(b2, &skills.join(t.name).join("SKILL.md")),
                    t.source,
                    "{kind:?} {}",
                    t.name
                );
            }
            for (skill, file, text) in EXTRAS {
                assert_eq!(read(b2, &skills.join(skill).join(file)), *text);
            }
            let agents = read(b2, &p.proj.join("AGENTS.md"));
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
    })
    .unwrap();
}

/// `setups apply drgnx-process --outside` runs the kit's plan for a kind: the eight process skills and the files beside
/// two of them land under the kind's skills folder, and a second apply plans nothing.
#[test]
fn setups_apply_outside_writes_the_eight_skills_and_a_second_apply_changes_nothing() {
    saman::entry(|b| {
        use holl::agents_kit::process::{EXTRAS, PROCESS};
        let p = place(b);
        let s = project(&p, Kind::Claude, BIN);
        run(b, &s);
        let skills = p.proj.join(".claude/skills");
        assert_eq!(PROCESS.len(), 8);
        for t in PROCESS {
            assert_eq!(
                read(b, &skills.join(t.name).join("SKILL.md")),
                t.source,
                "{}",
                t.name
            );
        }
        for (skill, file, text) in EXTRAS {
            assert_eq!(read(b, &skills.join(skill).join(file)), *text);
        }
        let claude_md = read(b, &p.proj.join("CLAUDE.md"));
        for t in PROCESS {
            assert!(
                block(&claude_md).contains(&format!("`{}`", t.name)),
                "{}",
                t.name
            );
        }
        // the hook entries carry the session and compaction events
        let hooks = json_of(b, &p.proj.join(".claude/settings.json"));
        for event in ["SessionStart", "PreCompact", "UserPromptSubmit", "Stop"] {
            assert!(hooks["hooks"][event].is_array(), "{event} in {hooks}");
        }
        assert_eq!(setup::plan(b, &s).unwrap(), []);
    })
    .unwrap();
}

/// The design text (one owner per state, fresh over cached, stop patching) ships in the kit: a Claude Code setup's dry
/// run lists its skill and names it in the block, and the shared `AGENTS.md` block of an opencode setup holds its body.
#[test]
fn the_design_text_is_in_the_kit() {
    saman::entry(|b2| {
        let p = place(b2);
        let claude = setup::plan(b2, &project(&p, Kind::Claude, BIN)).unwrap();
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
        let open = setup::plan(b2, &project(&p, Kind::Opencode, BIN)).unwrap();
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
    })
    .unwrap();
}

/// `ratatoskr doctor`'s lines: none set up, current, then out of date after the binary moved.
#[test]
fn the_doctor_says_whether_the_kit_is_current() {
    saman::entry(|b| {
        let p = place(b);
        let none = setup::report(b, &p.home, Some(&p.proj), Path::new(BIN));
        assert!(
            none.iter().any(|l| l.contains("drgnx agents setup")),
            "{none:?}"
        );
        let s = project(&p, Kind::Claude, BIN);
        setup::apply(b, &setup::plan(b, &s).unwrap()).unwrap();
        let now = setup::report(b, &p.home, Some(&p.proj), Path::new(BIN));
        assert!(
            now.iter()
                .any(|l| l.contains("claude") && l.contains("current")),
            "{now:?}"
        );
        let moved = setup::report(b, &p.home, Some(&p.proj), Path::new("/new/bin/drgnx"));
        assert!(
            moved.iter().any(|l| l.contains("claude")
                && l.contains("out of date")
                && l.contains("--check")),
            "{moved:?}"
        );
    })
    .unwrap();
}

/// The tier the user set on drgnx's entry (`--tier full` shows every tool, the default `process` fewer) is theirs: a
/// rewrite for another reason (a moved binary) keeps it, a kit with the tier is current, and an entry with none gets none.
#[test]
fn a_rewrite_keeps_the_tier_the_user_set_on_the_entry() {
    saman::entry(|b| {
        for (kind, file, key) in [
            (Kind::Claude, ".mcp.json", "mcpServers"),
            (Kind::Opencode, "opencode.json", "mcp"),
            (Kind::Zed, ".zed/settings.json", "context_servers"),
        ] {
            let p = place(b);
            let s = project(&p, kind, BIN);
            // the entry as the setup writes it, from the old binary, with the user's tier added
            let args = |tier: Option<&str>| -> Vec<String> {
                let mut a: Vec<String> = ["mcp-bridge", "--outside", "--kind", kind.name()]
                    .map(str::to_owned)
                    .into();
                a.extend(
                    tier.into_iter()
                        .flat_map(|t| ["--tier", t])
                        .map(str::to_owned),
                );
                a
            };
            let entry = |bin: &str, tier: Option<&str>| match kind {
                Kind::Claude => json!({"command": bin, "args": args(tier)}),
                Kind::Opencode => {
                    let mut c = vec![bin.to_owned()];
                    c.extend(args(tier));
                    json!({"type": "local", "command": c, "enabled": true})
                }
                Kind::Zed => json!({"source": "custom", "command": bin, "args": args(tier)}),
            };
            let path = p.proj.join(file);
            for tier in [Some("full"), Some("core"), None] {
                write(
                    b,
                    &path,
                    &json!({key: {"drgnx": entry("/old/bin/drgnx", tier)}}).to_string(),
                );
                let shown = setup::render(&setup::plan(b, &s).unwrap());
                assert!(
                    shown.contains("update the MCP server drgnx"),
                    "{kind:?}: the moved binary is out of date: {shown}"
                );
                run(b, &s);
                assert_eq!(
                    json_of(b, &path)[key]["drgnx"],
                    entry(BIN, tier.or(Some("full"))),
                    "{kind:?} keeps tier {tier:?}"
                );
            }
            // an entry with the tier and the right binary is current
            write(
                b,
                &path,
                &json!({key: {"drgnx": entry(BIN, Some("full"))}}).to_string(),
            );
            let shown = setup::render(&setup::plan(b, &s).unwrap());
            assert!(
                !shown.contains("MCP server"),
                "{kind:?}: a tier is not drift: {shown}"
            );
        }
    })
    .unwrap();
}

/// Zed's settings file is JSONC (comments, trailing commas): the plan and the check read it; a setup never rewrites
/// it (a rewrite would lose the user's comments) and writes nothing at all, naming the file; an entry added by hand
/// leaves the plan nothing to do for it.
#[test]
fn a_settings_file_with_comments_reads_and_a_setup_never_rewrites_it() {
    saman::entry(|b| {
        let p = place(b);
        let conf = p.proj.join(".zed/settings.json");
        let jsonc = "// the user's own note\n{\n  \"theme\": \"One Dark\", // why this theme\n  \"vim_mode\": true,\n}\n";
        write(b, &conf, jsonc);
        let s = project(&p, Kind::Zed, BIN);
        let changes = setup::plan(b, &s).unwrap();
        let c = changes
            .iter()
            .find(|c| c.path == conf)
            .expect("a change for the settings file");
        assert!(c.by_hand, "{c:?}");
        let e = setup::apply(b, &changes).unwrap_err().to_string();
        assert!(e.contains("settings.json") && e.contains("comments"), "{e}");
        assert_eq!(read(b, &conf), jsonc);
        assert!(!eitri::fs::present(b, p.proj.join("AGENTS.md")));
        // the user adds the entry by hand, comments kept: nothing left to do for the file, and it counts as set up
        let entry = format!(
            "\"context_servers\": {{ \"drgnx\": {{ \"source\": \"custom\", \"command\": \"{BIN}\", \"args\": [\"mcp-bridge\", \"--outside\", \"--kind\", \"zed\", \"--tier\", \"full\"] }} }}, // drgnx\n"
        );
        let by_hand = jsonc.replace("  \"vim_mode\": true,\n", &format!("  \"vim_mode\": true,\n  {entry}"));
        write(b, &conf, &by_hand);
        assert!(
            setup::plan(b, &s).unwrap().iter().all(|c| c.path != conf),
            "set up by hand"
        );
        // a removal is the user's to make too
        let rm = setup::plan_remove(b, &s).unwrap();
        assert!(rm.iter().any(|c| c.path == conf && c.by_hand), "{rm:?}");
        assert!(setup::apply(b, &rm).is_err());
        assert_eq!(read(b, &conf), by_hand);
    })
    .unwrap();
}

#[test]
fn a_file_that_does_not_read_stops_the_setup_before_anything_is_written() {
    saman::entry(|b| {
        let p = place(b);
        write(b, &p.proj.join(".mcp.json"), "{ not json");
        let s = project(&p, Kind::Claude, BIN);
        let e = setup::plan(b, &s).unwrap_err();
        assert!(e.to_string().contains(".mcp.json"), "{e}");
        assert!(!eitri::fs::present(b, p.proj.join("CLAUDE.md")));
        assert!(!eitri::fs::present(b, p.proj.join(".claude")));
    })
    .unwrap();
}
