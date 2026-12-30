//! What drgnx takes from a project's Claude settings (`docs/guide/agents.md`, "A project's Claude settings").
//!
//! With the SDK, Claude Code uses the `env` and the helper commands of a project with no trust question, and `env`
//! of a settings file overwrites the environment drgnx gives. So it does not read the project's own `.claude`: the
//! hub makes a settings root in the session's folder, gives it as `projectConfigRoot` and drops the source `local`
//! ([`LaunchPlan::with_project_settings`]). The root holds `settings.json` with the keys of [`TAKEN`] and the two
//! permission lists, and links to the project's commands, agents, skills and output styles. `CLAUDE.md` and
//! `.claude/rules` still load from the working folder; the text of a `CLAUDE.local.md` that git does not track,
//! which goes with the source `local`, the hub gives itself. `einherjar/src/claude_real.rs` asks the real Claude Code.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::{LaunchPlan, SETTINGS_MAX};

/// The top-level keys of a project's settings that drgnx passes on (with `permissions.deny` and `permissions.ask`).
/// Every other key, also one that a later Claude Code adds, is left out.
pub const TAKEN: [&str; 6] = [
    "model",
    "effortLevel",
    "outputStyle",
    "language",
    "claudeMdExcludes",
    "attribution",
];

/// The folders of `.claude` the settings root leads to.
const LINKED: [&str; 4] = ["commands", "agents", "skills", "output-styles"];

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
