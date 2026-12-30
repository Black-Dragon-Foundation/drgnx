//! test-pattern: sandbox (D): the user files of the three agent kinds in a temp HOME, written by the setup itself
//! (`saman::entry`). The program paths are words in those files: nothing runs them.

use std::path::{Path, PathBuf};

use runstav::methods::mcp::ToolTier;
use serde_json::{Value, json};

use super::*;

const KINDS: [Kind; 3] = [Kind::Claude, Kind::Opencode, Kind::Zed];

fn user(kind: Kind, home: &Path, bin: &Path) -> Setup {
    Setup {
        kind,
        scope: Scope::User,
        home: home.to_path_buf(),
        bin: bin.to_path_buf(),
        code: Vec::new(),
    }
}

fn set_up(b: &saman::Blocking, kind: Kind, home: &Path, bin: &Path, tier: Option<ToolTier>) {
    let changes = plan_with(b, &user(kind, home, bin), tier).unwrap();
    apply(b, &changes).unwrap();
}

fn json_of(b: &saman::Blocking, path: &Path) -> Value {
    serde_json::from_str(&eitri::fs::read_to_string(b, path).unwrap()).unwrap()
}

fn write_json(b: &saman::Blocking, path: &Path, v: &Value) {
    eitri::fs::write(b, path, serde_json::to_string_pretty(v).unwrap()).unwrap();
}

/// The changes of [`repoint`] from FROM to TO, applied; how many files they are.
fn move_to(b: &saman::Blocking, home: &Path, from: &Path, to: &Path) -> usize {
    let mut files = 0;
    for (kind, changes) in repoint(b, home, from, to) {
        let changes = changes.unwrap_or_else(|e| panic!("{}: {e}", kind.name()));
        apply(b, &changes).unwrap();
        files += changes.len();
    }
    files
}

/// The commands of Claude's hooks in SETTINGS.
fn hook_commands(settings: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for list in settings["hooks"].as_object().unwrap().values() {
        for entry in list.as_array().unwrap() {
            for hook in entry["hooks"].as_array().unwrap() {
                out.push(hook["command"].as_str().unwrap().to_owned());
            }
        }
    }
    out
}

fn bins(home: &Path) -> (PathBuf, PathBuf) {
    let dir = home.join("data/bin");
    (
        dir.join(crate::update::swap::OLD_PROGRAM),
        dir.join(crate::update::swap::PROGRAM),
    )
}

#[test]
fn repoint_changes_only_the_path_of_our_entries() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        let (old, new) = bins(home);
        set_up(b, Kind::Claude, home, &old, Some(ToolTier::Full));
        let old_text = old.display().to_string();
        // the user's own hook and server, which hold the old name and the old path
        let settings_file = home.join(".claude/settings.json");
        let mut settings = json_of(b, &settings_file);
        let theirs = format!("echo ratatoskr {old_text} agents hook pre-bash");
        settings["hooks"]["PreToolUse"]
            .as_array_mut()
            .unwrap()
            .push(json!({"matcher": "Bash", "hooks": [{"type": "command", "command": theirs}]}));
        write_json(b, &settings_file, &settings);
        let servers_file = home.join(".claude.json");
        let mut servers = json_of(b, &servers_file);
        servers["mcpServers"]["mine"] = json!({"command": old_text, "args": ["ratatoskr"]});
        write_json(b, &servers_file, &servers);

        // what has to come out: our entries with the new path, everything else as it is
        let mut want_settings = settings.clone();
        let mut ours = 0;
        for list in want_settings["hooks"].as_object_mut().unwrap().values_mut() {
            for entry in list.as_array_mut().unwrap() {
                for hook in entry["hooks"].as_array_mut().unwrap() {
                    let command = hook["command"].as_str().unwrap().to_owned();
                    if let Some(rest) = command.strip_prefix(&format!("{old_text} agents hook ")) {
                        hook["command"] = json!(format!("{} agents hook {rest}", new.display()));
                        ours += 1;
                    }
                }
            }
        }
        assert_eq!(ours, CLAUDE_HOOKS.len());
        let mut want_servers = servers.clone();
        want_servers["mcpServers"]["drgnx"]["command"] = json!(new.display().to_string());

        assert_eq!(move_to(b, home, &old, &new), 2);
        assert_eq!(json_of(b, &settings_file), want_settings);
        assert_eq!(json_of(b, &servers_file), want_servers);
    })
    .unwrap();
}

#[test]
fn repoint_there_and_back_gives_the_same_bytes() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        let (old, new) = bins(home);
        for kind in KINDS {
            set_up(b, kind, home, &old, None);
        }
        let files = [
            ".claude.json",
            ".claude/settings.json",
            ".config/opencode/opencode.json",
            ".config/opencode/plugin/drgnx-hook.js",
            ".config/zed/settings.json",
        ];
        let bytes = || -> Vec<String> {
            files
                .iter()
                .map(|f| eitri::fs::read_to_string(b, home.join(f)).unwrap())
                .collect()
        };
        let before = bytes();
        assert_eq!(move_to(b, home, &old, &new), files.len());
        let moved = bytes();
        for ((file, text), was) in files.iter().zip(&moved).zip(&before) {
            assert_ne!(text, was, "{file}");
            assert!(text.contains(&new.display().to_string()), "{file}: {text}");
            assert!(!text.contains(&old.display().to_string()), "{file}: {text}");
        }
        assert_eq!(move_to(b, home, &new, &old), files.len());
        assert_eq!(bytes(), before);
    })
    .unwrap();
}

#[test]
fn a_setup_over_old_entries_makes_no_second_hook() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        let (old, new) = bins(home);
        set_up(b, Kind::Claude, home, &old, None);
        set_up(b, Kind::Claude, home, &new, None);
        let commands = hook_commands(&json_of(b, &home.join(".claude/settings.json")));
        assert_eq!(commands.len(), CLAUDE_HOOKS.len(), "{commands:?}");
    })
    .unwrap();
}

#[test]
fn the_report_names_a_program_that_is_missing() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        let (old, _) = bins(home);
        set_up(b, Kind::Claude, home, &old, None);
        let lines = report(b, home, None, &old);
        let named = old.display().to_string();
        assert!(
            lines
                .iter()
                .any(|l| l.contains(&named) && l.contains("is missing")),
            "{lines:?}"
        );
    })
    .unwrap();
}
/// A file that changed after the plan was made is not written over.
#[test]
fn a_setup_does_not_write_over_a_file_that_changed_since_the_plan() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        let (old, new) = bins(home);
        set_up(b, Kind::Claude, home, &old, None);
        let changes = plan(b, &user(Kind::Claude, home, &new)).unwrap();
        let changed = changes[0].path.clone();
        eitri::fs::write(b, &changed, "{\"mine\": 1}").unwrap();
        apply(b, &changes).expect_err("the file changed");
        assert_eq!(
            eitri::fs::read_to_string(b, &changed).unwrap(),
            "{\"mine\": 1}"
        );
    })
    .unwrap();
}
/// The calls to drgnx's tools reach the hook too, so `agents hook stats` can give drgnx's share of an agent's calls.
#[test]
fn claude_gets_a_hook_that_counts_drgnx_calls() {
    assert!(crate::agents_cli::HookEvent::parse("pre-mcp").is_some());
    assert!(CLAUDE_HOOKS.contains(&("PreToolUse", Some("mcp__drgnx__.*"), "pre-mcp")));
}

/// Every session reads these texts before its first call: each one and their sum have a most, so that a text does not
/// grow without a look at its cost. The tool schemas have their own (`verk`).
#[test]
fn the_texts_that_a_session_starts_with_stay_small() {
    let skills: usize = TEXTS
        .iter()
        .chain(PROCESS)
        .map(|t| t.name.len() + t.description().len())
        .sum();
    let sizes = [
        (
            "the server's instructions",
            mimir::server::INSTRUCTIONS.len(),
            320,
        ),
        ("the block of CLAUDE.md", names_block().len(), 1100),
        (
            "the hook's start text",
            crate::agents_kit::events::BOOTSTRAP.len(),
            340,
        ),
        ("the skills' names and descriptions", skills, 3600),
    ];
    for (what, size, most) in sizes {
        assert!(size <= most, "{what}: {size} bytes, at most {most}");
    }
    let sum: usize = sizes.iter().map(|(_, size, _)| size).sum();
    assert!(sum <= 4800, "the start texts: {sum} bytes {sizes:?}");
}
