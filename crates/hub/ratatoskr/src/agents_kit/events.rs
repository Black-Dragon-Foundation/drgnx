//! The agent hook's other events (docs/guide/agents.md, "The hook"): what each decides from the agent's hook JSON, the
//! hub's answers and the hook's own stamps, as values. The calls to the hub are `agents_cli`'s.
//!
//! - `pre-edit`: [`guard`] refuses an Edit or Write of a mirror of the hub's records.
//! - `pre-bash` and `post-bash`: [`named_mirrors`] finds the mirrors a shell command names (claimed before it runs,
//!   released after it, [`claim_end`] says how the claim ended); after it [`changed_since`] and [`bash_report`] say
//!   which files the command changed and with what tool.
//! - `post-edit`: [`edit_tool`] names the tool of an Edit or Write report.
//! - `stop`: [`stop`] asks the main session once, after the user's words, to record the decisions it was given.
//!
//! The stamps are the hook's own files (`<state>/hub/agents-hook/…`): the edit stamp's time marks the last tool call of
//! a session, the stop stamp holds the count of the user's messages the hook already asked about. Nothing else
//! writes them.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::SystemTime;

use regex::Regex;
use serde_json::{Value, json};

use super::hook::{Context, Verdict, message};
use super::shell;

/// The agent id a claim or a report carries: `KIND:SESSION`; none for a call with no session.
pub fn agent_id(kind: &str, input: &Value) -> Option<String> {
    let sid = input["session_id"].as_str().filter(|s| !s.is_empty())?;
    Some(format!("{kind}:{sid}"))
}

/// The file an edit tool's input names (`file_path`, or a notebook's `notebook_path`).
pub fn edited_path(input: &Value) -> Option<String> {
    ["file_path", "notebook_path"]
        .iter()
        .find_map(|k| input["tool_input"][*k].as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// `pre-edit`: the verdict on the edit INPUT names and what to print. A file that is one of MIRRORS (the mirrors of the
/// hub's records, as it lists them) is refused, and the refusal names the tool that changes the record instead.
pub fn guard(input: &Value, cx: &Context, mirrors: &[PathBuf]) -> (Verdict, Option<String>) {
    let Some(file) = edited_path(input) else {
        return (Verdict::of("allow"), None);
    };
    let cwd = input["cwd"].as_str().unwrap_or("/");
    let abs = cx.norm(cwd, &file);
    if !mirrors
        .iter()
        .any(|m| cx.norm("/", &m.to_string_lossy()) == abs)
    {
        return (Verdict::of("allow"), None);
    }
    let v = Verdict {
        fired: vec!["deny-mirror".into()],
        ..Verdict::of_path("deny-mirror", Path::new(&abs))
    };
    let out = super::hook::deny_output(&message(&v, cx));
    (v, Some(out))
}

/// The MIRRORS a shell command names: by full path, by path from PROJECT, or by file name.
pub fn named_mirrors(cmd: &str, project: &Path, mirrors: &[PathBuf]) -> Vec<PathBuf> {
    mirrors
        .iter()
        .filter(|m| {
            let rel = m.strip_prefix(project).ok();
            let base = m.file_name();
            cmd.contains(&*m.to_string_lossy())
                || rel.is_some_and(|r| cmd.contains(&*r.to_string_lossy()))
                || base.is_some_and(|b| cmd.contains(&*b.to_string_lossy()))
        })
        .cloned()
        .collect()
}

/// How a command's claim ended, from the mirrors it named and the claims the release ended: `claim-released`, or
/// `claim-expired` when the hub ended one before the release (it restarted: a claim lasts until its release, the
/// session's end or a hub restart, never by time).
pub fn claim_end(named: usize, ended: u64) -> &'static str {
    if ended < named as u64 {
        "claim-expired"
    } else {
        "claim-released"
    }
}

/// The report's tool word of an Edit, MultiEdit or Write call; none for any other tool.
pub fn edit_tool(tool_name: &str) -> Option<&'static str> {
    match tool_name {
        "Edit" | "MultiEdit" => Some("edit"),
        "Write" => Some("write"),
        _ => None,
    }
}

static FORMATTER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(^|[;&| ])(cargo (\+[^ ]+ )?fmt|rustfmt)( |$)").expect("a fixed pattern")
});
static SCRIPT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(^|[;&| ])(sed|perl|awk|gawk|ruby) [^|;&]*-i|(^|[;&| ])(python3?|node|ruby|perl) ")
        .expect("a fixed pattern")
});

/// The tool word of a shell command that changed files: `formatter` (cargo fmt), `generator` (one of GENERATORS'
/// texts is in it), `script` (sed -i, perl -i, a python or other script) or `shell`.
pub fn shell_tool(cmd: &str, generators: &[String]) -> &'static str {
    if FORMATTER.is_match(cmd) {
        "formatter"
    } else if generators
        .iter()
        .any(|g| !g.is_empty() && cmd.contains(g.as_str()))
    {
        "generator"
    } else if SCRIPT.is_match(cmd) {
        "script"
    } else {
        "shell"
    }
}

/// A file a shell command changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Changed {
    pub path: PathBuf,
    /// The repository tracks it.
    pub tracked: bool,
}

/// What `post-bash` reports to the hub about a shell command's changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub tool: &'static str,
    /// The rule note for the lane: a shell command changed a source file.
    pub note: Option<&'static str>,
    pub paths: Vec<PathBuf>,
}

/// The note a shell edit of a source file carries.
pub const NOTE: &str = "a shell command changed a source file outside a formatter, a generator and the check commands: edit source with the Edit tool";

fn is_source(p: &Path) -> bool {
    p.extension()
        .is_some_and(|e| ["rs", "toml", "luau", "zig"].iter().any(|s| e == *s))
}

/// The report of CMD, which changed CHANGED (none: nothing changed). A change of a tracked source file carries the
/// note unless the tool was a formatter or a generator, or the command ran a check command (its writes are the
/// check's).
pub fn bash_report(
    cmd: &str,
    changed: &[Changed],
    generators: &[String],
    cx: &Context,
) -> Option<Report> {
    if changed.is_empty() {
        return None;
    }
    let tool = shell_tool(cmd, generators);
    let source = changed.iter().any(|c| c.tracked && is_source(&c.path));
    let note =
        (source && tool != "formatter" && tool != "generator" && !shell::runs_check(cmd, cx))
            .then_some(NOTE);
    Some(Report {
        tool,
        note,
        paths: changed.iter().map(|c| c.path.clone()).collect(),
    })
}

/// The output of `git -C DIR ARGS`, when it ran and succeeded.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = crate::proc::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn modified(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// The files of the git work tree around CWD that changed since STAMP's time: the tracked ones modified and the new
/// ones git does not ignore. None without a stamp (the session's first call), or outside a repository.
pub fn changed_since(cwd: &Path, stamp: &Path) -> Vec<Changed> {
    let Some(since) = modified(stamp) else {
        return Vec::new();
    };
    let Some(top) = git(cwd, &["rev-parse", "--show-toplevel"]) else {
        return Vec::new();
    };
    let top = PathBuf::from(top.trim());
    let mut out = Vec::new();
    for (args, tracked) in [
        (&["ls-files", "-m"][..], true),
        (&["ls-files", "-o", "--exclude-standard"][..], false),
    ] {
        for f in git(&top, args).unwrap_or_default().lines() {
            let p = top.join(f);
            if modified(&p).is_some_and(|t| t > since) {
                out.push(Changed { path: p, tracked });
            }
        }
    }
    out
}

/// The hook's stamp file of KIND (`edit`, `stop`) for SESSION in STATE's hook folder; the session's characters are
/// cut to letters, digits, `_` and `-`.
pub fn stamp_path(state: &Path, kind: &str, session: &str) -> PathBuf {
    let sid: String = session
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    state
        .join("hub")
        .join("agents-hook")
        .join(kind)
        .join(if sid.is_empty() { "none".into() } else { sid })
}

/// The stamp at P touched: written again, so its time is now.
pub fn touch(p: &Path) -> villa::Result<()> {
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir)?;
    }
    crate::fsio::write(p, b"")?;
    Ok(())
}

/// What the Stop hook asks the main session.
pub const ASK: &str = "Before you stop: did the user decide anything in this session (a rule, a direction, a choice between options)? For each decision not yet recorded, call record_decision with origin needs-user, the user's own words as a source ({\"said\": \"...\"}) and the paths it is about; it stays proposed until the user accepts it. If there is none, stop.";

/// How many messages the user typed in TRANSCRIPT (JSON lines; a tool result is a user line too: only plain text
/// counts).
pub fn user_messages(transcript: &str) -> u64 {
    transcript
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["type"] == "user" && v["message"]["content"].is_string())
        .count() as u64
}

/// Whether the stop of the session INPUT names is one the setting (`agents.hook-stop-decisions`) asks: its agent type
/// is listed, or `main` is, for a session with no agent type.
pub fn stop_asked(input: &Value, listed: &[String]) -> bool {
    let who = input["agent_type"]
        .as_str()
        .filter(|t| !t.is_empty())
        .unwrap_or("main");
    listed.iter().any(|l| l == who)
}

/// `stop`: the count of the user's messages to remember and the block to print, when the user spoke since the last ask
/// (WAS messages were counted then). Quiet for the hook's own stop (`stop_hook_active`).
pub fn stop(input: &Value, transcript: &str, was: u64) -> Option<(u64, String)> {
    if input["stop_hook_active"].as_bool().unwrap_or(false) {
        return None;
    }
    let now = user_messages(transcript);
    (now > was).then(|| (now, json!({"decision": "block", "reason": ASK}).to_string()))
}
