//! `ratatoskr agents setup`: what an agent CLI gets so it uses drgnx's tools (docs/guide/agents.md, "Set up your
//! agent"). A plan of file changes, shown before it is written; a second run plans nothing; `--remove` plans the way
//! back. Only drgnx's own entries are touched: the `drgnx-*` MCP servers, the hook whose command runs `ratatoskr agents
//! hook`, the `drgnx-*` skills and the block between [`BEGIN`] and [`END`].
//!
//! Per kind and scope (project folder P, or the user's HOME):
//!
//! | | servers | hook | texts | block |
//! |---|---|---|---|---|
//! | claude, P | `P/.mcp.json` | `P/.claude/settings.json` | `P/.claude/skills/NAME/SKILL.md` | `P/CLAUDE.md` |
//! | claude, user | `~/.claude.json` | `~/.claude/settings.json` | `~/.claude/skills/…` | `~/.claude/CLAUDE.md` |
//! | opencode, P | `P/opencode.json` | `P/.opencode/plugin/drgnx-hook.js` | `P/.opencode/drgnx/NAME.md` (its `instructions`) | `P/AGENTS.md` |
//! | opencode, user | `~/.config/opencode/opencode.json` | `…/plugin/drgnx-hook.js` | `…/drgnx/NAME.md` | `…/AGENTS.md` |
//! | zed, P | `P/.zed/settings.json` | none (Zed has no hooks) | in the block | `P/AGENTS.md` |
//! | zed, user | `~/.config/zed/settings.json` | none | none (Zed keeps user rules in its library) | none |

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use super::hook::Served;
use super::texts::TEXTS;

/// The managed block's first line in an instructions file.
pub const BEGIN: &str =
    "<!-- drgnx:begin (ratatoskr agents setup writes this block; --remove takes it out) -->";
/// Its last line.
pub const END: &str = "<!-- drgnx:end -->";

/// The agent CLI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Claude,
    Opencode,
    Zed,
}

impl Kind {
    pub fn parse(s: &str) -> villa::Result<Kind> {
        match s {
            "claude" => Ok(Kind::Claude),
            "opencode" => Ok(Kind::Opencode),
            "zed" => Ok(Kind::Zed),
            other => Err(villa::Error::invalid(format!(
                "--kind is claude, opencode or zed, not {other:?}"
            ))),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Claude => "claude",
            Kind::Opencode => "opencode",
            Kind::Zed => "zed",
        }
    }
}

/// Where the kit goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    /// A project's folder: its own files.
    Project(PathBuf),
    /// The user's files in HOME: every project.
    User,
}

/// What a setup is for.
#[derive(Clone, Debug)]
pub struct Setup {
    pub kind: Kind,
    pub scope: Scope,
    pub home: PathBuf,
    /// The installed `ratatoskr` the entries run.
    pub bin: PathBuf,
    /// The repositories inside the project the hub serves, each with its server (`drgnx-code`); none for the user
    /// scope.
    pub code: Vec<Served>,
}

/// One file change of a plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub path: PathBuf,
    /// What changes, as the plan shows it ("add the MCP server drgnx-search").
    pub what: Vec<String>,
    /// The file's new text; none: the file goes (it held only drgnx's entries).
    pub text: Option<String>,
}

/// What a hook's command runs: the mark of drgnx's own hook entry, whatever binary it names.
const HOOK_MARK: &str = " agents hook pre-bash";

/// A word for a shell command: as it is when it is plain, else in single quotes.
fn sh(word: &str) -> String {
    let plain = !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+=:,@".contains(c));
    if plain {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

/// What one setup writes, before it is compared with what is there.
struct Wanted {
    /// The servers: name and entry, in the kind's own shape.
    servers: Vec<(String, Value)>,
    /// The file that holds them, and the key (`mcpServers`, `mcp`, `context_servers`).
    servers_file: PathBuf,
    servers_key: &'static str,
    /// Text files written whole: path and text (skills, instructions, the opencode plugin).
    files: Vec<(PathBuf, String)>,
    /// Claude's settings file and the hook command, if the kind has a hook in settings.
    hook: Option<(PathBuf, String)>,
    /// opencode's `instructions` entries.
    instructions: Vec<String>,
    /// The instructions file and the block, if any.
    block: Option<(PathBuf, String)>,
}

impl Setup {
    fn project(&self) -> Option<&Path> {
        match &self.scope {
            Scope::Project(p) => Some(p),
            Scope::User => None,
        }
    }

    /// `search mcp [P]`'s arguments.
    fn search_args(&self, root: Option<&Path>) -> Vec<String> {
        let mut a = vec!["search".to_owned(), "mcp".to_owned()];
        if let Some(r) = root {
            a.push(r.display().to_string());
        }
        a
    }

    fn hook_command(&self) -> String {
        let mut c = format!(
            "{} agents hook pre-bash --kind {}",
            sh(&self.bin.display().to_string()),
            self.kind.name()
        );
        if let Some(p) = self.project() {
            c.push_str(&format!(" --project {}", sh(&p.display().to_string())));
        }
        c
    }

    /// The servers: name, then its arguments to the binary.
    fn server_list(&self) -> Vec<(String, Vec<String>)> {
        let mut out = vec![("drgnx-search".to_owned(), self.search_args(self.project()))];
        if self.project().is_some() {
            for c in &self.code {
                out.push((c.server.clone(), self.search_args(Some(&c.root))));
            }
        }
        out.push((
            "drgnx-work".to_owned(),
            ["mcp-bridge", "--outside", "--kind", self.kind.name()]
                .iter()
                .map(|s| s.to_string())
                .collect(),
        ));
        out
    }

    fn wanted(&self) -> Wanted {
        let bin = self.bin.display().to_string();
        let base = self.project().map(Path::to_path_buf);
        let servers_of = |shape: fn(&str, Vec<String>) -> Value| {
            self.server_list()
                .into_iter()
                .map(|(n, args)| (n, shape(&bin, args)))
                .collect::<Vec<_>>()
        };
        match self.kind {
            Kind::Claude => {
                let (servers_file, dot) = match &base {
                    Some(p) => (p.join(".mcp.json"), p.join(".claude")),
                    None => (self.home.join(".claude.json"), self.home.join(".claude")),
                };
                let block_file = match &base {
                    Some(p) => p.join("CLAUDE.md"),
                    None => dot.join("CLAUDE.md"),
                };
                Wanted {
                    servers: servers_of(|bin, args| json!({"command": bin, "args": args})),
                    servers_file,
                    servers_key: "mcpServers",
                    files: TEXTS
                        .iter()
                        .map(|t| {
                            (
                                dot.join("skills").join(t.name).join("SKILL.md"),
                                t.source.to_owned(),
                            )
                        })
                        .collect(),
                    hook: Some((dot.join("settings.json"), self.hook_command())),
                    instructions: Vec::new(),
                    block: Some((block_file, block(&skills_block()))),
                }
            }
            Kind::Opencode => {
                let dir = match &base {
                    Some(p) => p.join(".opencode"),
                    None => self.home.join(".config/opencode"),
                };
                let texts_dir = dir.join("drgnx");
                let (servers_file, block_file) = match &base {
                    Some(p) => (p.join("opencode.json"), p.join("AGENTS.md")),
                    None => (dir.join("opencode.json"), dir.join("AGENTS.md")),
                };
                let entry = |t: &str| match &base {
                    Some(_) => format!(".opencode/drgnx/{t}.md"),
                    None => texts_dir.join(format!("{t}.md")).display().to_string(),
                };
                let mut files: Vec<(PathBuf, String)> = TEXTS
                    .iter()
                    .map(|t| {
                        (
                            texts_dir.join(format!("{}.md", t.name)),
                            t.body().to_owned(),
                        )
                    })
                    .collect();
                files.push((
                    dir.join("plugin").join("drgnx-hook.js"),
                    opencode_plugin(&self.hook_command()),
                ));
                let where_ = match &base {
                    Some(_) => "`.opencode/drgnx/`".to_owned(),
                    None => format!("`{}`", texts_dir.display()),
                };
                Wanted {
                    servers: servers_of(|bin, args| {
                        let mut command = vec![bin.to_owned()];
                        command.extend(args);
                        json!({"type": "local", "command": command, "enabled": true})
                    }),
                    servers_file,
                    servers_key: "mcp",
                    files,
                    hook: None,
                    instructions: TEXTS.iter().map(|t| entry(t.name)).collect(),
                    block: Some((block_file, block(&texts_block(&where_)))),
                }
            }
            Kind::Zed => {
                let servers_file = match &base {
                    Some(p) => p.join(".zed/settings.json"),
                    None => self.home.join(".config/zed/settings.json"),
                };
                Wanted {
                    servers: servers_of(
                        |bin, args| json!({"source": "custom", "command": bin, "args": args}),
                    ),
                    servers_file,
                    servers_key: "context_servers",
                    files: Vec::new(),
                    hook: None,
                    instructions: Vec::new(),
                    block: base
                        .as_ref()
                        .map(|p| (p.join("AGENTS.md"), block(&bodies_block()))),
                }
            }
        }
    }
}

/// TEXT between the markers, each on its own line.
fn block(text: &str) -> String {
    format!("{BEGIN}\n{}\n{END}\n", text.trim_end())
}

const BLOCK_HEAD: &str = "## drgnx\n\nThis project's code and docs are served by drgnx's search (the MCP servers `drgnx-search` \
and `drgnx-code`) and its work tools (`drgnx-work`). A shell hook refuses a grep, sed or cat lookup that one of these \
tools answers better, and names the call to make instead.";

fn skills_block() -> String {
    let mut s = format!(
        "{BLOCK_HEAD}\n\nBefore a lookup, an edit or a wait, read the skill that fits:\n\n"
    );
    for t in TEXTS {
        s.push_str(&format!("- `{}`: {}\n", t.name, t.description()));
    }
    s
}

fn texts_block(dir: &str) -> String {
    let mut s = format!("{BLOCK_HEAD}\n\nThe rules are in {dir}, one file each:\n\n");
    for t in TEXTS {
        s.push_str(&format!("- `{}`: {}\n", t.name, t.description()));
    }
    s
}

fn bodies_block() -> String {
    let mut s = format!("{BLOCK_HEAD}\n");
    for t in TEXTS {
        s.push('\n');
        s.push_str(t.body().trim());
        s.push('\n');
    }
    s
}

/// opencode's plugin: before a `bash` call, the hook judges the command; a refusal throws its reason.
fn opencode_plugin(command: &str) -> String {
    let cmd = Value::String(command.to_owned()).to_string();
    format!(
        r#"// drgnx's search-and-edit hook for opencode: `ratatoskr agents setup` writes this file; --remove takes it out.
import {{ spawnSync }} from "node:child_process";

const HOOK = {cmd};

export const DrgnxHook = async ({{ directory }}) => ({{
  "tool.execute.before": async (input, output) => {{
    if (input.tool !== "bash" || !output.args?.command) return;
    const r = spawnSync("/bin/sh", ["-c", HOOK], {{
      input: JSON.stringify({{ tool_input: {{ command: output.args.command }}, cwd: directory, session_id: input.sessionID }}),
      encoding: "utf8",
      timeout: 6000,
    }});
    if (r.status !== 0 || !r.stdout || !r.stdout.trim()) return;
    let reason;
    try {{
      reason = JSON.parse(r.stdout).hookSpecificOutput.permissionDecisionReason;
    }} catch {{
      return;
    }}
    if (reason) throw new Error(reason);
  }},
}});
"#
    )
}

// ---------------------------------------------------------------- reading what is there

/// The file at P as text; none when it is not there. Another failure stops the plan, naming the file.
fn read(p: &Path) -> villa::Result<Option<String>> {
    match crate::fsio::read_to_string(p) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(villa::Error::io(format!("{} does not read", p.display())).with_source(e)),
    }
}

/// The JSON object at P (an empty one when the file is not there).
fn read_json(p: &Path) -> villa::Result<(Option<String>, Map<String, Value>)> {
    let Some(text) = read(p)? else {
        return Ok((None, Map::new()));
    };
    let not = |why: String| {
        villa::Error::invalid(format!(
            "{} does not read as a JSON object ({why}); fix it or add drgnx's entries by hand",
            p.display()
        ))
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(m)) => Ok((Some(text), m)),
        Ok(_) => Err(not("not an object".into())),
        Err(e) => Err(not(e.to_string())),
    }
}

fn json_text(m: &Map<String, Value>) -> String {
    let mut t = serde_json::to_string_pretty(&Value::Object(m.clone())).expect("JSON writes");
    t.push('\n');
    t
}

/// The object under KEY in M, made when missing (a value that is not an object is replaced).
fn object<'a>(m: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
    let v = m.entry(key.to_owned()).or_insert_with(|| json!({}));
    if !v.is_object() {
        *v = json!({});
    }
    v.as_object_mut().expect("an object")
}

/// KEY out of M when it holds an empty object or list.
fn drop_empty(m: &mut Map<String, Value>, key: &str) {
    let empty = match m.get(key) {
        Some(Value::Object(o)) => o.is_empty(),
        Some(Value::Array(a)) => a.is_empty(),
        _ => false,
    };
    if empty {
        m.remove(key);
    }
}

/// The hook entries of Claude's PreToolUse list without drgnx's own.
fn without_our_hook(list: &mut Vec<Value>) {
    for e in list.iter_mut() {
        if let Some(hooks) = e.get_mut("hooks").and_then(Value::as_array_mut) {
            hooks.retain(|h| !h["command"].as_str().is_some_and(|c| c.contains(HOOK_MARK)));
        }
    }
    list.retain(|e| {
        e.get("hooks")
            .and_then(Value::as_array)
            .is_none_or(|h| !h.is_empty())
    });
}

/// TEXT without the managed block (and the blank line before it).
fn without_block(text: &str) -> String {
    let (Some(a), Some(b)) = (text.find(BEGIN), text.find(END)) else {
        return text.to_owned();
    };
    if b < a {
        return text.to_owned();
    }
    let mut end = b + END.len();
    if text[end..].starts_with('\n') {
        end += 1;
    }
    let mut start = a;
    if text[..start].ends_with("\n\n") {
        start -= 1;
    }
    format!("{}{}", &text[..start], &text[end..])
}

/// TEXT with BLOCK in it: in the old block's place, else after the text and a blank line.
fn with_block(text: &str, block: &str) -> String {
    if let (Some(a), Some(b)) = (text.find(BEGIN), text.find(END))
        && a < b
    {
        let mut end = b + END.len();
        if text[end..].starts_with('\n') {
            end += 1;
        }
        return format!("{}{block}{}", &text[..a], &text[end..]);
    }
    if text.is_empty() {
        return block.to_owned();
    }
    let sep = if text.ends_with('\n') { "\n" } else { "\n\n" };
    format!("{text}{sep}{block}")
}

/// A change of P from OLD to NEW (none when they are equal); NEW none removes the file.
fn change(p: &Path, old: Option<&str>, new: Option<String>, what: Vec<String>) -> Option<Change> {
    (old != new.as_deref()).then(|| Change {
        path: p.to_path_buf(),
        what,
        text: new,
    })
}

// ---------------------------------------------------------------- the plans

/// The changes a setup makes: none when everything is in place and current.
pub fn plan(s: &Setup) -> villa::Result<Vec<Change>> {
    let w = s.wanted();
    let mut out = Vec::new();
    // every file is read before any change is planned: one that does not read stops the setup
    let (old, mut m) = read_json(&w.servers_file)?;
    let hook = match &w.hook {
        Some((p, _)) => Some(read_json(p)?),
        None => None,
    };
    let block_old = match &w.block {
        Some((p, _)) => read(p)?,
        None => None,
    };
    let mut files_old = Vec::new();
    for (p, _) in &w.files {
        files_old.push(read(p)?);
    }

    let mut what = Vec::new();
    {
        let servers = object(&mut m, w.servers_key);
        for (name, entry) in &w.servers {
            match servers.get(name) {
                Some(v) if v == entry => {}
                Some(_) => what.push(format!("update the MCP server {name}")),
                None => what.push(format!("add the MCP server {name}")),
            }
            servers.insert(name.clone(), entry.clone());
        }
    }
    if !w.instructions.is_empty() {
        let list = m
            .entry("instructions".to_owned())
            .or_insert_with(|| json!([]));
        if !list.is_array() {
            *list = json!([]);
        }
        let list = list.as_array_mut().expect("a list");
        for i in &w.instructions {
            if !list.iter().any(|v| v.as_str() == Some(i)) {
                what.push(format!("add the instructions {i}"));
                list.push(json!(i));
            }
        }
    }
    if !what.is_empty() {
        out.extend(change(
            &w.servers_file,
            old.as_deref(),
            Some(json_text(&m)),
            what,
        ));
    }

    if let (Some((p, command)), Some((old, mut st))) = (&w.hook, hook) {
        let wanted = json!({"matcher": "Bash", "hooks": [{"type": "command", "command": command}]});
        let hooks = object(&mut st, "hooks");
        let list = hooks
            .entry("PreToolUse".to_owned())
            .or_insert_with(|| json!([]));
        if !list.is_array() {
            *list = json!([]);
        }
        let list = list.as_array_mut().expect("a list");
        let ours: Vec<&Value> = list
            .iter()
            .filter(|e| {
                e["hooks"].as_array().is_some_and(|h| {
                    h.iter()
                        .any(|h| h["command"].as_str().is_some_and(|c| c.contains(HOOK_MARK)))
                })
            })
            .collect();
        if ours != [&wanted] {
            let what = if ours.is_empty() {
                "add the shell hook (ratatoskr agents hook pre-bash)"
            } else {
                "update the shell hook (ratatoskr agents hook pre-bash)"
            };
            without_our_hook(list);
            list.push(wanted);
            out.extend(change(
                p,
                old.as_deref(),
                Some(json_text(&st)),
                vec![what.into()],
            ));
        }
    }

    for ((p, text), old) in w.files.iter().zip(&files_old) {
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default();
        let what = if old.is_some() {
            format!("update {name}")
        } else {
            format!("add {name}")
        };
        out.extend(change(p, old.as_deref(), Some(text.clone()), vec![what]));
    }

    if let Some((p, b)) = &w.block {
        let old_text = block_old.as_deref().unwrap_or("");
        let what = if old_text.contains(BEGIN) {
            "update drgnx's block"
        } else {
            "add drgnx's block"
        };
        out.extend(change(
            p,
            block_old.as_deref(),
            Some(with_block(old_text, b)),
            vec![what.into()],
        ));
    }
    Ok(out)
}

/// The changes `--remove` makes: drgnx's entries out, the user's own kept.
pub fn plan_remove(s: &Setup) -> villa::Result<Vec<Change>> {
    let w = s.wanted();
    let mut out = Vec::new();
    let (old, mut m) = read_json(&w.servers_file)?;
    let hook = match &w.hook {
        Some((p, _)) => Some(read_json(p)?),
        None => None,
    };
    let block_old = match &w.block {
        Some((p, _)) => read(p)?,
        None => None,
    };
    let mut files_old = Vec::new();
    for (p, _) in &w.files {
        files_old.push(read(p)?);
    }

    if let Some(old) = &old {
        let mut what = Vec::new();
        if let Some(servers) = m.get_mut(w.servers_key).and_then(Value::as_object_mut) {
            let names: Vec<String> = servers
                .keys()
                .filter(|k| {
                    k.as_str() == "drgnx-search"
                        || k.as_str() == "drgnx-work"
                        || k.starts_with("drgnx-code")
                })
                .cloned()
                .collect();
            for n in names {
                servers.remove(&n);
                what.push(format!("remove the MCP server {n}"));
            }
        }
        drop_empty(&mut m, w.servers_key);
        if let Some(list) = m.get_mut("instructions").and_then(Value::as_array_mut) {
            let before = list.len();
            list.retain(|v| {
                !v.as_str()
                    .is_some_and(|i| w.instructions.iter().any(|x| x == i))
            });
            if list.len() != before {
                what.push("remove drgnx's instructions".into());
            }
        }
        if !w.instructions.is_empty() {
            drop_empty(&mut m, "instructions");
        }
        if !what.is_empty() {
            let new = (!m.is_empty()).then(|| json_text(&m));
            out.extend(change(&w.servers_file, Some(old), new, what));
        }
    }

    if let (Some((p, _)), Some((Some(old), mut st))) = (&w.hook, hook) {
        let mut changed = false;
        if let Some(hooks) = st.get_mut("hooks").and_then(Value::as_object_mut) {
            if let Some(list) = hooks.get_mut("PreToolUse").and_then(Value::as_array_mut) {
                let before = list.clone();
                without_our_hook(list);
                changed = *list != before;
            }
            drop_empty(hooks, "PreToolUse");
        }
        drop_empty(&mut st, "hooks");
        if changed {
            let new = (!st.is_empty()).then(|| json_text(&st));
            out.extend(change(
                p,
                Some(&old),
                new,
                vec!["remove the shell hook".into()],
            ));
        }
    }

    for ((p, _), old) in w.files.iter().zip(&files_old) {
        if old.is_some() {
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy())
                .unwrap_or_default();
            out.extend(change(
                p,
                old.as_deref(),
                None,
                vec![format!("remove {name}")],
            ));
        }
    }

    if let (Some((p, _)), Some(old)) = (&w.block, &block_old)
        && old.contains(BEGIN)
    {
        let rest = without_block(old);
        let new = (!rest.trim().is_empty()).then_some(rest);
        out.extend(change(
            p,
            Some(old),
            new,
            vec!["remove drgnx's block".into()],
        ));
    }
    Ok(out)
}

/// Writes CHANGES (each file replaced whole, through a rename; a file with no text removed).
pub fn apply(changes: &[Change]) -> villa::Result<()> {
    for c in changes {
        match &c.text {
            Some(t) => {
                if let Some(dir) = c.path.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                crate::fsio::write_atomic(&c.path, t)?;
            }
            None => {
                match std::fs::remove_file(&c.path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
                // drgnx's own folder (a skill's, `.opencode/drgnx`) goes when it is left empty
                if let Some(dir) = c.path.parent()
                    && dir
                        .file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with("drgnx"))
                {
                    crate::soft::done(std::fs::remove_dir(dir), "an emptied drgnx folder");
                }
            }
        }
    }
    Ok(())
}

/// CHANGES as the plan's text: each file, then what changes in it.
pub fn render(changes: &[Change]) -> String {
    let mut out = String::new();
    for c in changes {
        let verb = if c.text.is_none() { " (removed)" } else { "" };
        out.push_str(&format!("{}{verb}\n", c.path.display()));
        for w in &c.what {
            out.push_str(&format!("  - {w}\n"));
        }
    }
    out
}

/// What `ratatoskr doctor` says of the kit: for each kind set up in the user scope or in PROJECT, whether it is
/// current or what is out of date, and a hint when none is.
pub fn report(home: &Path, project: Option<&Path>, bin: &Path) -> Vec<String> {
    let mut scopes = vec![Scope::User];
    if let Some(p) = project {
        scopes.insert(0, Scope::Project(p.to_path_buf()));
    }
    let mut out = Vec::new();
    for scope in scopes {
        for kind in [Kind::Claude, Kind::Opencode, Kind::Zed] {
            let s = Setup {
                kind,
                scope: scope.clone(),
                home: home.to_path_buf(),
                bin: bin.to_path_buf(),
                code: Vec::new(),
            };
            let where_ = match &scope {
                Scope::Project(p) => p.display().to_string(),
                Scope::User => "your user files".to_owned(),
            };
            let flag = match &scope {
                Scope::Project(p) => format!("--project {}", sh(&p.display().to_string())),
                Scope::User => "--user".to_owned(),
            };
            // set up = drgnx's search server is in the kind's file (opencode and Zed share AGENTS.md, so the block
            // says nothing); the code servers come from the hub, so only the rest is compared
            let w = s.wanted();
            let set_up = match read_json(&w.servers_file) {
                Ok((_, m)) => m
                    .get(w.servers_key)
                    .and_then(|v| v.get("drgnx-search"))
                    .is_some(),
                Err(_) => {
                    out.push(format!(
                        "agents: {} in {where_}: {} does not read (ratatoskr agents setup --kind {} {flag} --check)",
                        kind.name(),
                        w.servers_file.display(),
                        kind.name()
                    ));
                    continue;
                }
            };
            if !set_up {
                continue;
            }
            let stale = plan(&s).map(|c| {
                c.into_iter()
                    .filter(|c| c.what.iter().any(|w| !w.starts_with("remove")))
                    .count()
            });
            out.push(match stale {
                Ok(0) => format!("agents: {} in {where_}: current", kind.name()),
                _ => format!(
                    "agents: {} in {where_}: out of date (ratatoskr agents setup --kind {} {flag} --check)",
                    kind.name(),
                    kind.name()
                ),
            });
        }
    }
    if out.is_empty() {
        out.push(
            "agents: no agent CLI is set up to use drgnx's tools (ratatoskr agents setup)"
                .to_owned(),
        );
    }
    out
}
