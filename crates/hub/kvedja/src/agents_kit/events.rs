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

/// The hook's own parent chain, nearest first, at most 8 processes (`agents/hook-session`'s `pids`): the agent CLI is
/// one of them, and the hub joins the hook's session to the first that is the agent process of a live bridge.
pub fn agent_pids() -> Vec<u32> {
    let mut chain = Vec::new();
    let mut pid = i32::try_from(std::process::id()).unwrap_or(0);
    while chain.len() < 8 {
        match stofn::peer::parent_of(pid) {
            Ok(parent) if parent.pid > 1 => {
                chain.push(parent.pid);
                pid = i32::try_from(parent.pid).unwrap_or(0);
            }
            _ => break,
        }
    }
    chain
}

/// How the CLI's `SessionStart` says the session came (`source`): one of the four words, `startup` when it says none.
pub fn start_source(input: &Value) -> &'static str {
    match input["source"].as_str() {
        Some("resume") => "resume",
        Some("clear") => "clear",
        Some("compact") => "compact",
        _ => "startup",
    }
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

/// An agent's Edit or Write of a memory or research file, as the hub's `memory/write hook-write` takes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    pub path: String,
    pub content: Option<String>,
    pub old: Option<String>,
    pub new: Option<String>,
    pub replace_all: bool,
}

/// The write INPUT makes, when it is a `Write` (the whole text) or an `Edit` (one old text changed to a new one); none
/// for any other call (a `MultiEdit` stays refused as a mirror: it names no one text).
pub fn route_of(input: &Value, cx: &Context) -> Option<Route> {
    let file = edited_path(input)?;
    let cwd = input["cwd"].as_str().unwrap_or("/");
    let path = cx.norm(cwd, &file);
    let t = &input["tool_input"];
    match input["tool_name"].as_str()? {
        "Write" => Some(Route {
            path,
            content: Some(t["content"].as_str()?.to_owned()),
            old: None,
            new: None,
            replace_all: false,
        }),
        "Edit" => Some(Route {
            path,
            content: None,
            old: Some(t["old_string"].as_str()?.to_owned()),
            new: Some(t["new_string"].as_str()?.to_owned()),
            replace_all: t["replace_all"].as_bool().unwrap_or(false),
        }),
        _ => None,
    }
}

/// Whether PATH is where a memory or research file lives (`…/kb/memory/NAME.md`, `…/docs/research/DIR/FILE.md`): what
/// the log calls `unrouted-memory-write` when the hub could not be asked.
pub fn looks_like_memory(path: &str) -> bool {
    let p = Path::new(path);
    let parts: Vec<&str> = p
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect();
    let tail = |n: usize| parts.len() >= n && p.extension().is_some_and(|e| e == "md");
    (tail(3) && parts[parts.len() - 3..parts.len() - 1] == ["kb", "memory"])
        || (tail(4) && parts[parts.len() - 4..parts.len() - 2] == ["docs", "research"])
}

/// The deny the hook prints when the hub made the record write: SAVED is the hub's words (`saved as memory NAME`).
pub fn routed_output(saved: &str, kind: &str) -> String {
    let said = if kind == "research" {
        format!(
            "{saved}: the file is written as a record; use `memory op=research_write` next time"
        )
    } else {
        format!("{saved}: memories are records; use `memory op=write` next time")
    };
    super::hook::deny_output(&said)
}

/// The deny the hook prints when the hub refused the record write: WHY is its sentence.
pub fn route_refused_output(why: &str) -> String {
    super::hook::deny_output(&format!(
        "not saved: {why} (a memory is a record: write it with `memory op=write`, and research with `memory op=research_write`)"
    ))
}

/// What the Stop hook adds when the user corrected the agent since the last capture ask.
pub const CAPTURE_ASK: &str = "The user corrected you in this session. If a correction holds beyond this task, call `memory op=write` with candidate=true in args: a name, a one-line description, and a body that stands alone (what is true, and why). The user confirms it before anyone recalls it. If nothing lasts, say nothing.";

static CORRECTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\s*(no[,.! ]|nope|wrong|not that|that'?s not|don'?t |do not |stop |i said|actually[, ])")
        .expect("a fixed pattern")
});

/// How many messages the user typed in TRANSCRIPT that open as a correction ("no, …", "don't …", "I said …").
pub fn corrections(transcript: &str) -> u64 {
    transcript
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["type"] == "user")
        .filter_map(|v| v["message"]["content"].as_str().map(str::to_owned))
        .filter(|t| CORRECTION.is_match(t))
        .count() as u64
}

/// `stop`'s capture part: the count of corrections to remember, when the user corrected the agent since the last ask (WAS
/// corrections were counted then): one ask per signal, never twice for the same correction.
pub fn capture(input: &Value, transcript: &str, was: u64) -> Option<u64> {
    if input["stop_hook_active"].as_bool().unwrap_or(false) {
        return None;
    }
    let now = corrections(transcript);
    (now > was).then_some(now)
}

/// The Stop block's reason from its parts: the decisions' ask when DECISIONS, the capture ask when CAPTURE.
pub fn stop_block(decisions: bool, capture: bool) -> String {
    let mut parts = Vec::new();
    if decisions {
        parts.push(ASK);
    }
    if capture {
        parts.push(CAPTURE_ASK);
    }
    json!({"decision": "block", "reason": parts.join(" ")}).to_string()
}

/// A prompt shorter than this many characters asks memory nothing ("yes", "go on").
pub const PROMPT_MIN: usize = 12;

/// What memory recalled for a prompt (the `hits` of `memory/read recall`), as lines for the turn's context; none when
/// nothing was recalled. An episodic hit says it has no authority.
pub fn recalled_text(hits: &Value) -> Option<String> {
    let lines: Vec<String> = hits
        .as_array()?
        .iter()
        .filter_map(|h| {
            let line = h["line"].as_str()?;
            let tag = h["authority"]
                .as_str()
                .unwrap_or("unconfirmed, from an old session");
            Some(format!("- {line} ({tag})"))
        })
        .collect();
    (!lines.is_empty()).then(|| format!("Memory recalled for this prompt:\n{}", lines.join("\n")))
}

/// What a session starts with, before the memory index: the work loop's one rule and where its skills are.
pub const BOOTSTRAP: &str = "drgnx work loop: call `work op=next` first and read the skill it names; the skills are \
`drgnx-next`, `drgnx-brainstorm`, `drgnx-plan`, `drgnx-build`, `drgnx-debug`, `drgnx-review`, `drgnx-finish` and \
`drgnx-remember`. The hub enforces the gates; the skills say what to do and what a refusal means.";

/// The text the hook prints to give the agent the memory brief or a recall at EVENT (`SessionStart`,
/// `UserPromptSubmit`, `PreCompact`): the agent CLI puts it in the model's context.
pub fn context_output(event: &str, text: &str) -> String {
    json!({"hookSpecificOutput": {"hookEventName": event, "additionalContext": text}}).to_string()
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
pub(super) fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) -> Option<String> {
    let out = stofn::proc::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output(b)
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn modified(b: &saman::Blocking, p: &Path) -> Option<SystemTime> {
    eitri::fs::metadata(b, p).and_then(|m| m.modified()).ok()
}

/// The files of the git work tree around CWD that changed since STAMP's time: the tracked ones modified and the new
/// ones git does not ignore. None without a stamp (the session's first call), or outside a repository.
pub fn changed_since(b: &saman::Blocking, cwd: &Path, stamp: &Path) -> Vec<Changed> {
    let Some(since) = modified(b, stamp) else {
        return Vec::new();
    };
    let Some(top) = git(b, cwd, &["rev-parse", "--show-toplevel"]) else {
        return Vec::new();
    };
    let top = PathBuf::from(top.trim());
    let mut out = Vec::new();
    for (args, tracked) in [
        (&["ls-files", "-m"][..], true),
        (&["ls-files", "-o", "--exclude-standard"][..], false),
    ] {
        for f in git(b, &top, args).unwrap_or_default().lines() {
            let p = top.join(f);
            if modified(b, &p).is_some_and(|t| t > since) {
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
pub fn touch(b: &saman::Blocking, p: &Path) -> villa::Result<()> {
    if let Some(dir) = p.parent() {
        eitri::fs::create_dir_all(b, dir)?;
    }
    eitri::fs::write(b, p, b"")?;
    Ok(())
}

/// What the Stop hook asks the main session.
pub const ASK: &str = "Before you stop: did the user decide anything in this session (a rule, a direction, a choice between options)? For each decision not yet recorded, call `work op=decide` with origin needs-user, the user's own words as a source ({\"said\": \"...\"}) and the paths it is about; it stays proposed until the user accepts it. If there is none, stop.";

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
