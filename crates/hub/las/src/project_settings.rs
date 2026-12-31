//! What drgnx takes from a project's Claude settings (`docs/guide/agents.md`, "A project's Claude settings").
//!
//! With the SDK, Claude Code uses the `env` and the helper commands of a project with no trust question, and `env`
//! of a settings file overwrites the environment drgnx gives. So it does not read the project's own `.claude`: the
//! hub makes a settings root in the session's folder, gives it as `projectConfigRoot` and drops the source `local`
//! ([`LaunchPlan::with_project_settings`]). The root holds `settings.json` with the keys of [`TAKEN`] and the two
//! permission lists, links to the project's commands, skills and output styles, and a copy of its agents: an agent's
//! front matter can set a permission mode, hooks and tool servers of its own, so the hub writes it new with the
//! fields of [`AGENT_FIELDS`] ([`copy_agents`]).  The other three have no such field that the managed settings do not
//! already refuse. `CLAUDE.md` and `.claude/rules` still load from the working folder; the text of a
//! `CLAUDE.local.md` that git does not track, which goes with the source `local`, the hub gives itself.
//! `einherjar/src/claude_real.rs` asks the real Claude Code.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::{LaunchPlan, SETTINGS_MAX};

/// The top-level keys of a project's settings that drgnx passes on (with `permissions.deny` and `permissions.ask`).
/// Every other key, also one that a later Claude Code adds, is left out.
pub const TAKEN: [&str; 5] = [
    "model",
    "effortLevel",
    "outputStyle",
    "language",
    "attribution",
];

/// The folders of `.claude` the settings root leads to.
const LINKED: [&str; 3] = ["commands", "skills", "output-styles"];

/// The fields of an agent's front matter that drgnx passes on: none of them gives a right, starts a program or changes
/// a mode. Every other field, also one that a later Claude Code adds, is left out.
pub const AGENT_FIELDS: [&str; 9] = [
    "name",
    "description",
    "tools",
    "disallowedTools",
    "model",
    "effort",
    "color",
    "skills",
    "maxTurns",
];

/// Those of [`AGENT_FIELDS`] that may be a list.
const AGENT_LISTS: [&str; 3] = ["tools", "disallowedTools", "skills"];

/// The most entries of a project's `agents` folder the hub looks at, and the most folders one below the other.
const AGENT_ENTRIES: usize = 500;
const AGENT_DEPTH: usize = 8;

/// The folders of `.claude` Claude Code would take from the root and that drgnx does not link: they hold scripts.
const NOT_LINKED: [&str; 2] = ["workflows", "routines"];

/// The most names a row shows.
const NAMES_MAX: usize = 8;

/// The most bytes of `CLAUDE.local.md` files the hub gives.
const LOCAL_MEMORY_MAX: u64 = 100 * 1024;

/// The settings root made for one session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectSettings {
    pub root: PathBuf,
    /// What the project's files have and the session does not get: names, never values.
    pub left_out: BTreeSet<String>,
    /// The text of the `CLAUDE.local.md` files of the working folder and above it that git does not track.
    pub local_memory: Option<String>,
}

/// Makes the settings root AT for a Claude session in CWD, whose own settings are in CONFIG_DIR. An error means the
/// session must not start: without the root Claude Code would read the project's own settings.  UNTRACKED answers
/// true only when git says that it does not track the `CLAUDE.local.md` of a folder.
pub fn claude_project_settings(
    b: &saman::Blocking,
    config_dir: &Path,
    cwd: &Path,
    at: &Path,
    untracked: &dyn Fn(&saman::Blocking, &Path) -> bool,
) -> io::Result<ProjectSettings> {
    let project = cwd.join(".claude");
    // a session in the home folder: the "project" settings are the user's own, which the source `user` still loads
    let own = matches!(
        (eitri::fs::canonicalize(b, &project), eitri::fs::canonicalize(b, config_dir)),
        (Ok(a), Ok(c)) if a == c
    );
    let mut taken = Map::new();
    let mut deny = Vec::new();
    let mut ask = Vec::new();
    let mut left_out = BTreeSet::new();
    for file in ["settings.json", "settings.local.json"] {
        match read_settings(b, &project.join(file), cwd) {
            Ok(None) => {}
            Ok(Some(v)) => take(v, &mut taken, &mut deny, &mut ask, &mut left_out),
            Err(()) => {
                left_out.insert(format!("the file {file} (drgnx could not read it)"));
            }
        }
    }
    for name in NOT_LINKED {
        if eitri::fs::symlink_metadata(b, project.join(name)).is_ok() {
            left_out.insert(format!("the folder {name}"));
        }
    }
    if own {
        left_out.clear();
    }
    if !deny.is_empty() || !ask.is_empty() {
        taken.insert("permissions".into(), json!({"deny": deny, "ask": ask}));
    }
    match eitri::fs::remove_dir_all(b, at) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let made = at.join(".claude");
    eitri::fs::create_dir_all(b, &made)?;
    eitri::fs::write(
        b,
        made.join("settings.json"),
        Value::Object(taken).to_string().as_bytes(),
    )?;
    for name in LINKED {
        let source = project.join(name);
        if eitri::fs::symlink_metadata(b, &source).is_ok() {
            eitri::fs::symlink(b, &source, made.join(name))?;
        }
    }
    // a session in the home folder: its agents are the user's own, which the source `user` loads as they are
    let agents = project.join("agents");
    if !own && eitri::fs::symlink_metadata(b, &agents).is_ok() {
        let cwd_real = eitri::fs::canonicalize(b, cwd)?;
        let mut left = AGENT_ENTRIES;
        let (mut copy, to) = (
            AgentCopy {
                cwd: &cwd_real,
                left: &mut left,
                left_out: &mut left_out,
            },
            made.join("agents"),
        );
        copy_agents(b, &mut copy, &agents, &to, "", AGENT_DEPTH)?;
    }
    let (local_memory, not_given) = local_memory(b, cwd, untracked);
    if not_given {
        left_out.insert(
            "the file CLAUDE.local.md (git tracks it, or did not say that it does not)".into(),
        );
    }
    Ok(ProjectSettings {
        root: at.to_path_buf(),
        left_out,
        local_memory,
    })
}

/// What a copy of a project's agents holds on to.
struct AgentCopy<'a> {
    /// The project's folder with every link resolved: nothing outside it is read.
    cwd: &'a Path,
    /// How many entries may still be looked at.
    left: &'a mut usize,
    left_out: &'a mut BTreeSet<String>,
}

/// Writes into TO the agents of the folder FROM (NAME: its path below `agents`, for the row), sub folders too, each
/// `.md` file as [`agent_file`] writes it.  A link that leaves the project is not followed.
fn copy_agents(
    b: &saman::Blocking,
    copy: &mut AgentCopy<'_>,
    from: &Path,
    to: &Path,
    name: &str,
    depth: usize,
) -> io::Result<()> {
    let inside = |b: &saman::Blocking, at: &Path, cwd: &Path| {
        eitri::fs::canonicalize(b, at)
            .ok()
            .filter(|real| real.starts_with(cwd))
    };
    let folder = format!("the folder agents/{}", shown_path(name));
    let Some(entries) = inside(b, from, copy.cwd).and_then(|d| eitri::fs::read_dir(b, d).ok())
    else {
        copy.left_out.insert(format!(
            "{folder} (it leads out of the project or cannot be read)"
        ));
        return Ok(());
    };
    let mut names = Vec::new();
    for entry in entries {
        if *copy.left == 0 {
            copy.left_out
                .insert(format!("agents past the first {AGENT_ENTRIES} entries"));
            break;
        }
        *copy.left -= 1;
        match entry.ok().and_then(|e| e.file_name().into_string().ok()) {
            Some(n) => names.push(n),
            None => {
                copy.left_out
                    .insert(format!("{folder} (a name in it cannot be read)"));
            }
        }
    }
    names.sort();
    for entry in names {
        let (at, out) = (from.join(&entry), to.join(&entry));
        let name = if name.is_empty() {
            entry.clone()
        } else {
            format!("{name}/{entry}")
        };
        let agent = entry.ends_with(".md");
        let Some(real) = inside(b, &at, copy.cwd) else {
            copy.left_out.insert(format!(
                "the agent file {} (a link that leads out of the project, or nowhere)",
                shown_path(&name)
            ));
            continue;
        };
        let Ok(meta) = eitri::fs::metadata(b, &real) else {
            continue;
        };
        if meta.is_dir() {
            if depth > 0 {
                copy_agents(b, copy, &at, &out, &name, depth - 1)?;
            } else {
                copy.left_out
                    .insert(format!("agents more than {AGENT_DEPTH} folders deep"));
            }
            continue;
        }
        if !agent || !meta.is_file() {
            continue;
        }
        let taken = (meta.len() <= SETTINGS_MAX)
            .then(|| eitri::fs::read_to_string(b, &real).ok())
            .flatten()
            .and_then(|text| agent_file(&text));
        let Some((text, dropped)) = taken else {
            copy.left_out.insert(format!(
                "the agent file {} (drgnx takes only plain lines and lists in its front matter)",
                shown_path(&name)
            ));
            continue;
        };
        copy.left_out.extend(
            dropped
                .iter()
                .map(|f| format!("the agent field {}", shown(f))),
        );
        eitri::fs::create_dir_all(b, to)?;
        eitri::fs::write(b, out, text.as_bytes())?;
    }
    Ok(())
}

/// The value of one key of an agent's front matter, as far as drgnx reads YAML.
enum Field {
    /// Nothing after the colon: a list may follow.
    Nothing,
    One(String),
    List(Vec<String>),
}

/// The agent file TEXT with only [`AGENT_FIELDS`] in its front matter, written new from what was read, its body
/// unchanged; and the names of the fields left out.  `None`: the front matter holds more than `key: value` lines,
/// simple lists, block text ([`block_text`]) and comment lines (or there is none), so drgnx cannot know what Claude
/// Code would read there.
fn agent_file(text: &str) -> Option<(String, Vec<String>)> {
    let rest = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))?;
    let mut fields: Vec<(&str, Field)> = Vec::new();
    let mut at = 0;
    let mut lines = rest.split_inclusive('\n');
    // the block text of the last key, while its lines go on: whether it is folded, whether its end is cut, the lines
    let mut block: Option<(bool, bool, Vec<&str>)> = None;
    let body = loop {
        let raw = lines.next()?;
        at += raw.len();
        let line = raw.strip_suffix('\n').unwrap_or(raw);
        let line = line.strip_suffix('\r').unwrap_or(line);
        let goes_on = line.starts_with(' ') || line.is_empty();
        if !goes_on && let Some((folded, cut, lines)) = block.take() {
            fields.last_mut()?.1 = Field::One(block_text(folded, cut, &lines)?);
        }
        if line == "---" {
            break &rest[at..];
        }
        if line.chars().any(odd) || line.contains("---") {
            return None;
        }
        if let Some((_, _, lines)) = &mut block {
            lines.push(line);
            continue;
        }
        if line.trim().is_empty() || line.trim_start_matches(' ').starts_with('#') {
            continue;
        }
        if let Some(item) = line.trim_start_matches(' ').strip_prefix("- ") {
            let item = plain(item.trim_matches(' '))?;
            match fields.last_mut() {
                Some((_, field @ Field::Nothing)) => *field = Field::List(vec![item]),
                Some((_, Field::List(items))) => items.push(item),
                _ => return None,
            }
            continue;
        }
        let (key, value) = line.split_once(':')?;
        let is_key = key.starts_with(|c: char| c.is_ascii_alphabetic())
            && key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        if !is_key || fields.iter().any(|(k, _)| *k == key) {
            return None;
        }
        let indicator = match value.trim_matches(' ') {
            "|" => Some((false, false)),
            "|-" => Some((false, true)),
            ">" => Some((true, false)),
            ">-" => Some((true, true)),
            _ => None,
        };
        let field = if let Some((folded, cut)) = indicator {
            value.strip_prefix(' ')?;
            block = Some((folded, cut, Vec::new()));
            Field::Nothing
        } else if value.trim_matches(' ').is_empty() {
            Field::Nothing
        } else {
            let value = value.strip_prefix(' ')?.trim_matches(' ');
            match value.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
                Some(inner) if inner.trim().is_empty() => Field::List(Vec::new()),
                Some(inner) => Field::List(
                    inner
                        .split(',')
                        .map(|i| {
                            plain(i.trim_matches(' ')).filter(|i| !i.contains(['[', ']', '{', '}']))
                        })
                        .collect::<Option<_>>()?,
                ),
                None => Field::One(plain(value)?),
            }
        };
        fields.push((key, field));
    };
    let mut out = String::from("---\n");
    let mut dropped = Vec::new();
    for (key, field) in fields {
        if !AGENT_FIELDS.contains(&key) {
            dropped.push(key.to_string());
            continue;
        }
        // a JSON string, number or array is the same value in YAML
        let value = match field {
            Field::Nothing => continue,
            Field::One(v) if key == "maxTurns" => json!(v.parse::<u32>().ok()?),
            Field::One(v) => json!(v),
            Field::List(items) if AGENT_LISTS.contains(&key) => json!(items),
            Field::List(_) => return None,
        };
        out.push_str(&format!("{key}: {value}\n"));
    }
    out.push_str("---\n");
    out.push_str(body);
    Some((out, dropped))
}

/// A tab, another kind of line break, or a mark that ends a document for a looser reader.
fn odd(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}' | '\u{feff}')
}

/// VALUE as it was decoded, when nothing in it could end the front matter for another reader. A line break is good,
/// because the value is written again as a JSON string.
fn decoded(value: String) -> Option<String> {
    let bad = value.contains("---") || value.chars().any(|c| c != '\n' && odd(c));
    (!bad).then_some(value)
}

/// The text of a block (`|`, or `>` when FOLDED; CUT: with no line break at its end) from its LINES, each with an
/// indent of two spaces. `None` for another indent: YAML would read it another way.
fn block_text(folded: bool, cut: bool, lines: &[&str]) -> Option<String> {
    let full = lines.iter().rposition(|l| !l.trim().is_empty());
    let lines = &lines[..full.map_or(0, |at| at + 1)];
    let mut text = String::new();
    let (mut first, mut after_words) = (true, false);
    for line in lines {
        if line.trim().is_empty() {
            if line.len() > 2 {
                return None;
            }
            text.push('\n');
            after_words = false;
            continue;
        }
        let words = line.strip_prefix("  ")?;
        // the first line sets the indent; in folded text a deeper line folds in another way
        if (first || folded) && words.starts_with(' ') {
            return None;
        }
        if folded && after_words {
            text.push(' ');
        }
        text.push_str(words);
        if !folded {
            text.push('\n');
        }
        (first, after_words) = (false, true);
    }
    if !folded {
        text.pop();
    }
    if !cut && !text.is_empty() {
        text.push('\n');
    }
    decoded(text)
}

/// The string that VALUE, one line, stands for: in double quotes with the escapes of JSON, in single quotes with
/// nothing to unquote inside, or plain text that starts no other kind of YAML.
fn plain(value: &str) -> Option<String> {
    if value.starts_with('"') {
        return decoded(serde_json::from_str::<String>(value).ok()?);
    }
    if let Some(v) = value.strip_prefix('\'') {
        let v = v.strip_suffix('\'')?;
        return (!v.contains('\'')).then(|| v.to_string());
    }
    let starts_other = value.starts_with([
        '[', ']', '{', '}', '&', '*', '!', '|', '>', '%', '@', '`', '#', '?', ',', ':',
    ]);
    (!value.is_empty() && !starts_other && !value.contains(" #")).then(|| value.to_string())
}

/// NAME, a path below `agents`, as a row may show it.
fn shown_path(name: &str) -> String {
    let plain = name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-./".contains(c));
    if plain {
        name.to_string()
    } else {
        "(a name that is not shown)".to_string()
    }
}

/// The settings file FILE of the project in CWD: `Ok(None)` when there is none, `Err` when it is there and is not
/// read (a link, too large, outside CWD, not an object).
fn read_settings(
    b: &saman::Blocking,
    file: &Path,
    cwd: &Path,
) -> Result<Option<Map<String, Value>>, ()> {
    let meta = match eitri::fs::symlink_metadata(b, file) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    };
    if !meta.is_file() || meta.len() > SETTINGS_MAX {
        return Err(());
    }
    let real = eitri::fs::canonicalize(b, file).map_err(|_| ())?;
    if !real.starts_with(eitri::fs::canonicalize(b, cwd).map_err(|_| ())?) {
        return Err(());
    }
    match serde_json::from_slice(&eitri::fs::read(b, file).map_err(|_| ())?) {
        Ok(Value::Object(o)) => Ok(Some(o)),
        _ => Err(()),
    }
}

/// Sorts one settings file: what is taken (a later file's value of a key wins, the permission lists add up) and the
/// names of what is not.
fn take(
    file: Map<String, Value>,
    taken: &mut Map<String, Value>,
    deny: &mut Vec<Value>,
    ask: &mut Vec<Value>,
    left_out: &mut BTreeSet<String>,
) {
    for (key, value) in file {
        match key.as_str() {
            "$schema" => {}
            k if TAKEN.contains(&k) => {
                taken.insert(key, value);
            }
            "permissions" => {
                let Value::Object(perms) = value else {
                    continue;
                };
                for (k, v) in perms {
                    match (k.as_str(), v) {
                        ("deny", Value::Array(a)) => deny.extend(a),
                        ("ask", Value::Array(a)) => ask.extend(a),
                        // drgnx's managed rules already leave a project's allow rules out
                        ("allow", _) => {}
                        _ => {
                            left_out.insert(format!("permissions.{}", shown(&k)));
                        }
                    }
                }
            }
            "env" => match value {
                Value::Object(env) if !env.is_empty() => {
                    left_out.extend(env.keys().map(|n| format!("env.{}", shown(n))));
                }
                Value::Object(_) => {}
                _ => {
                    left_out.insert("env".into());
                }
            },
            _ => {
                left_out.insert(shown(&key));
            }
        }
    }
}

/// NAME as a row may show it: letters, digits and `_` only, else no name (a file's author must not write into the
/// chat).
fn shown(name: &str) -> String {
    let plain = !name.is_empty()
        && name.len() <= 64
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if plain {
        name.to_string()
    } else {
        "(a name that is not shown)".to_string()
    }
}

/// The row of a chat that says what was left out of the project's settings; none when nothing was.
pub fn left_out_says(left_out: &BTreeSet<String>) -> Option<String> {
    if left_out.is_empty() {
        return None;
    }
    let env: Vec<&str> = left_out
        .iter()
        .filter_map(|n| n.strip_prefix("env."))
        .collect();
    let mut names = Vec::new();
    if !env.is_empty() {
        names.push(format!("env ({})", first_of(&env)));
    }
    let others: Vec<&str> = left_out
        .iter()
        .filter(|n| !n.starts_with("env."))
        .map(String::as_str)
        .collect();
    if !others.is_empty() {
        names.push(first_of(&others));
    }
    Some(format!(
        "drgnx did not take these from this project's Claude settings: {}. Put them in your own Claude settings or \
         in the agent's profile.",
        names.join(", ")
    ))
}

/// The first [`NAMES_MAX`] of NAMES, and the number of the rest.
fn first_of(names: &[&str]) -> String {
    let mut said = names
        .iter()
        .take(NAMES_MAX)
        .copied()
        .collect::<Vec<_>>()
        .join(", ");
    if names.len() > NAMES_MAX {
        said.push_str(&format!(" and {} more", names.len() - NAMES_MAX));
    }
    said
}

/// The `CLAUDE.local.md` of CWD and of the folders above it up to the repository's top, the outermost first. A link
/// is not followed: the hub reads outside the sandbox.  A file that git tracks came with the project, so it does not
/// speak in the standing text; the second answer says that there was one.
fn local_memory(
    b: &saman::Blocking,
    cwd: &Path,
    untracked: &dyn Fn(&saman::Blocking, &Path) -> bool,
) -> (Option<String>, bool) {
    let mut texts = Vec::new();
    let mut not_given = false;
    let mut left = LOCAL_MEMORY_MAX;
    for dir in cwd.ancestors() {
        let file = dir.join("CLAUDE.local.md");
        if let Ok(meta) = eitri::fs::symlink_metadata(b, &file)
            && meta.is_file()
            && meta.len() <= left
            && let Ok(text) = eitri::fs::read_to_string(b, &file)
        {
            left -= meta.len();
            if !text.trim().is_empty() {
                if untracked(b, dir) {
                    texts.push(text);
                } else {
                    not_given = true;
                }
            }
        }
        if eitri::fs::symlink_metadata(b, dir.join(".git")).is_ok() {
            break;
        }
    }
    texts.reverse();
    let text = (!texts.is_empty()).then(|| {
        format!(
            "Instructions for this project from CLAUDE.local.md, a file that git does not track:\n\n{}",
            texts.join("\n\n")
        )
    });
    (text, not_given)
}

impl LaunchPlan {
    /// Claude Code takes the project's settings, commands, agents and skills from ROOT
    /// ([`claude_project_settings`]), and never its `settings.local.json`. A no-op for a plan with no Claude options.
    pub fn with_project_settings(mut self, root: &Path) -> Self {
        if let Some(options) = self.claude_options_mut() {
            options.insert("settingSources".into(), json!(["user", "project"]));
            options.insert("projectConfigRoot".into(), json!(root));
        }
        self
    }

    /// The wrapper of shell steps also in the settings tier above every file of the project and of the user, whose
    /// `env` would else replace it. A no-op for a plan with no Claude options.
    pub fn with_shell_prefix(mut self, prefix: &str) -> Self {
        if let Some(settings) = self
            .claude_options_mut()
            .and_then(|o| o.get_mut("settings"))
            .and_then(Value::as_object_mut)
        {
            settings.insert("env".into(), json!({"CLAUDE_CODE_SHELL_PREFIX": prefix}));
        }
        self
    }

    fn claude_options_mut(&mut self) -> Option<&mut Map<String, Value>> {
        self.session_meta
            .as_mut()?
            .pointer_mut("/claudeCode/options")?
            .as_object_mut()
    }
}

/// The variable that gives the adapter another Claude Code than its own.
pub const OWN_CLAUDE: &str = "CLAUDE_CODE_EXECUTABLE";

/// Why an agent that calls itself NAME at VERSION may not get a Claude session. The session's sources name `project`,
/// so it starts only with a program that is known to read `projectConfigRoot`: any other one would read the project's
/// own settings. OWN_CLAUDE_SET: the profile gives the adapter a Claude Code of its own, which can be any.
pub fn no_settings_root_reader(
    name: Option<&str>,
    version: Option<&str>,
    own_claude_set: bool,
) -> Option<String> {
    /// The adapter, and its first version whose Claude Code is known to read the root.
    const ADAPTER: &str = "@agentclientprotocol/claude-agent-acp";
    const FIRST: (u64, u64) = (0, 93);
    if own_claude_set {
        return Some(format!(
            "The agent's profile sets {OWN_CLAUDE}. drgnx cannot know that this Claude Code keeps a project's own \
             settings out, so the session does not start. Take the variable out of the profile."
        ));
    }
    if name != Some(ADAPTER) {
        return Some(format!(
            "This agent program is not {ADAPTER}. drgnx cannot know that it keeps a project's own settings out, so \
             the session does not start. Use claude-agent-acp 0.93.0 or later."
        ));
    }
    let mut parts = version
        .unwrap_or_default()
        .split('.')
        .map(str::parse::<u64>);
    let new_enough = matches!(
        (parts.next(), parts.next()),
        (Some(Ok(major)), Some(Ok(minor))) if (major, minor) >= FIRST
    );
    (!new_enough).then(|| {
        format!(
            "claude-agent-acp {} is too old: drgnx needs 0.93.0 or later, so that a project's own Claude settings \
             cannot start a program. Update the agent program.",
            version.unwrap_or("(no version)")
        )
    })
}
