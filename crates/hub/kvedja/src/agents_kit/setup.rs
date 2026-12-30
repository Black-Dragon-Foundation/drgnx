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
//! | opencode, P | `P/opencode.json` | `P/.opencode/plugin/drgnx-hook.js` | `P/.agents/skills/NAME/SKILL.md` | `P/AGENTS.md` |
//! | opencode, user | `~/.config/opencode/opencode.json` | `…/plugin/drgnx-hook.js` | `~/.agents/skills/…` | `…/AGENTS.md` |
//! | zed, P | `P/.zed/settings.json` | none (Zed has no hooks) | `P/.agents/skills/…` | `P/AGENTS.md` |
//! | zed, user | `~/.config/zed/settings.json` | none | `~/.agents/skills/…` | none (Zed keeps user rules in its library) |
//!
//! The texts are the kit's own and the eight process skills (with the files beside two of them); every block lists the
//! skills by name and description. opencode and Zed both read `AGENTS.md` and `.agents/skills`, so a project holds one
//! block and one set of skill files for both, the same text from either setup; a removal leaves them while the other
//! kind is still set up.

use std::path::{Path, PathBuf};

use runstav::methods::mcp::ToolTier;
use serde_json::{Map, Value, json};

use super::hook::Served;
use super::process::{EXTRAS, PROCESS};
use super::texts::TEXTS;

/// How the managed block's first line in an instructions file starts; the line goes on with the block's name.
pub const BEGIN: &str = "<!-- drgnx:begin";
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
    /// The id of the text that the plan was made from; none when there was no file.
    pub seen: Option<eitri::safe::Id>,
    /// The file holds comments or trailing commas (JSONC, as Zed's settings): a rewrite would lose them, so the change
    /// is the user's to make by hand and [`apply`] writes nothing.
    pub by_hand: bool,
}

/// What a hook's command runs: the mark of drgnx's own hook entry, whatever binary it names or event it answers.
const HOOK_MARK: &str = " agents hook ";

/// The hook entries Claude Code gets: the agent's event, the tools it applies to (none: no matcher) and the hook event
/// that answers it (`ratatoskr agents hook EVENT`).
const CLAUDE_HOOKS: &[(&str, Option<&str>, &str)] = &[
    ("PreToolUse", Some("Bash"), "pre-bash"),
    ("PreToolUse", Some("Monitor"), "pre-monitor"),
    ("PreToolUse", Some("Grep|Glob|Read"), "pre-grep"),
    ("PreToolUse", Some("mcp__drgnx__.*"), "pre-mcp"),
    (
        "PreToolUse",
        Some("Edit|Write|MultiEdit|NotebookEdit"),
        "pre-edit",
    ),
    ("PostToolUse", Some("Bash"), "post-bash"),
    ("PostToolUse", Some("Edit|Write|MultiEdit"), "post-edit"),
    ("Stop", None, "stop"),
    ("SessionEnd", None, "session-end"),
    ("SessionStart", None, "session-start"),
    ("UserPromptSubmit", None, "prompt"),
    ("PreCompact", None, "pre-compact"),
];

/// The hook events opencode's plugin answers: the ones its tool hooks reach (a shell command and a file edit).
const OPENCODE_HOOKS: &[&str] = &["pre-bash", "post-bash", "pre-edit", "post-edit"];

/// The name of the one MCP server setup writes.
pub const SERVER: &str = "drgnx";

/// Whether KEY names a server of an older setup (`drgnx-search`, `drgnx-work`, `drgnx-code…`): the setup takes it out, as
/// `--remove` does, so no agent starts a server that no longer exists.
fn older_server(key: &str) -> bool {
    key == "drgnx-search" || key == "drgnx-work" || key.starts_with("drgnx-code")
}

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

/// The tier as the bridge's `--tier` takes it (`core`, `process`, `full`).
fn tier_word(t: ToolTier) -> Option<String> {
    serde_json::to_value(t)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
}

/// The tier the user set on the server entry E: the word after `--tier` in its arguments (`args` for Claude and Zed,
/// `command` for opencode). None when the entry has no `--tier`, or names a tier the bridge does not know.
fn tier_of(e: &Value) -> Option<ToolTier> {
    let words: Vec<&str> = ["args", "command"]
        .iter()
        .filter_map(|k| e.get(*k).and_then(Value::as_array))
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let at = words.iter().position(|w| *w == "--tier")?;
    serde_json::from_value(json!(words.get(at + 1)?)).ok()
}

/// One hook entry of Claude's settings: the agent's event, the tool matcher if any, and the command.
type HookEntry = (&'static str, Option<&'static str>, String);

/// What one setup writes, before it is compared with what is there.
struct Wanted {
    /// The servers: name and entry, in the kind's own shape.
    servers: Vec<(String, Value)>,
    /// The file that holds them, and the key (`mcpServers`, `mcp`, `context_servers`).
    servers_file: PathBuf,
    servers_key: &'static str,
    /// Text files written whole: path and text (skills, the opencode plugin).
    files: Vec<(PathBuf, String)>,
    /// Claude's settings file and the hook entries `(agent event, matcher, command)`, if the kind has hooks in settings.
    hook: Option<(PathBuf, Vec<HookEntry>)>,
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

    /// The command of the hook that answers EVENT.
    fn hook_command(&self, event: &str) -> String {
        let mut c = format!(
            "{} agents hook {event} --kind {}",
            sh(&self.bin.display().to_string()),
            self.kind.name()
        );
        if let Some(p) = self.project() {
            c.push_str(&format!(" --project {}", sh(&p.display().to_string())));
        }
        c
    }

    /// The servers: name, then its arguments to the binary. One server, `drgnx`: the outside bridge, whose `code`,
    /// `work`, `memory` and the other tools answer for the folder the agent works in. TIER is the one the entry
    /// already has (`--tier`); none: the bridge's default.
    fn server_list(&self, tier: Option<ToolTier>) -> Vec<(String, Vec<String>)> {
        let mut args: Vec<String> = ["mcp-bridge", "--outside", "--kind", self.kind.name()]
            .iter()
            .map(|s| s.to_string())
            .collect();
        // every kind gets the debugger's tools unless the user set another tier
        if let Some(word) = tier_word(tier.unwrap_or(ToolTier::Full)) {
            args.extend(["--tier".to_owned(), word]);
        }
        vec![(SERVER.to_owned(), args)]
    }

    /// What the setup writes when the servers file holds no tier of the user's.
    fn wanted(&self) -> Wanted {
        self.wanted_with(None)
    }

    fn wanted_with(&self, tier: Option<ToolTier>) -> Wanted {
        let bin = self.bin.display().to_string();
        let base = self.project().map(Path::to_path_buf);
        let servers_of = |shape: fn(&str, Vec<String>) -> Value| {
            self.server_list(tier)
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
                    files: skill_files(&dot.join("skills")),
                    hook: Some((
                        dot.join("settings.json"),
                        CLAUDE_HOOKS
                            .iter()
                            .map(|(agent_event, matcher, event)| {
                                (*agent_event, *matcher, self.hook_command(event))
                            })
                            .collect(),
                    )),
                    block: Some((block_file, block(CLAUDE_BLOCK, &names_block()))),
                }
            }
            Kind::Opencode => {
                let dir = match &base {
                    Some(p) => p.join(".opencode"),
                    None => self.home.join(".config/opencode"),
                };
                let (servers_file, block_file) = match &base {
                    Some(p) => (p.join("opencode.json"), p.join("AGENTS.md")),
                    None => (dir.join("opencode.json"), dir.join("AGENTS.md")),
                };
                Wanted {
                    servers: servers_of(|bin, args| {
                        let mut command = vec![bin.to_owned()];
                        command.extend(args);
                        json!({"type": "local", "command": command, "enabled": true})
                    }),
                    servers_file,
                    servers_key: "mcp",
                    files: std::iter::once((
                        dir.join("plugin").join("drgnx-hook.js"),
                        opencode_plugin(
                            &OPENCODE_HOOKS
                                .iter()
                                .map(|e| (*e, self.hook_command(e)))
                                .collect::<Vec<_>>(),
                        ),
                    ))
                    .chain(skill_files(&self.agents_skills()))
                    .collect(),
                    hook: None,
                    block: Some((block_file, block(AGENTS_BLOCK, &skills_block()))),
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
                    files: skill_files(&self.agents_skills()),
                    hook: None,
                    block: base
                        .as_ref()
                        .map(|p| (p.join("AGENTS.md"), block(AGENTS_BLOCK, &skills_block()))),
                }
            }
        }
    }

    /// The folder of the open skill format that opencode and Zed (and the other `.agents` readers) share:
    /// `P/.agents/skills`, or `~/.agents/skills` for the user.
    fn agents_skills(&self) -> PathBuf {
        match self.project() {
            Some(p) => p.join(".agents/skills"),
            None => self.home.join(".agents/skills"),
        }
    }

    /// The files this kind's setup shares with the other `.agents` reader (opencode and Zed), when that one is set up
    /// in the same scope: a removal keeps them.
    fn files_kept_by_the_other(&self, b: &saman::Blocking) -> villa::Result<Vec<PathBuf>> {
        let other = match self.kind {
            Kind::Opencode => Kind::Zed,
            Kind::Zed => Kind::Opencode,
            Kind::Claude => return Ok(Vec::new()),
        };
        let o = Setup {
            kind: other,
            ..self.clone()
        };
        if !serves(b, &o)? {
            return Ok(Vec::new());
        }
        let ours = skill_files(&self.agents_skills());
        Ok(ours
            .into_iter()
            .map(|(p, _)| p)
            .filter(|p| o.wanted().files.iter().any(|(q, _)| q == p))
            .collect())
    }

    /// The other kind that reads this one's block, when it is set up in the same scope: opencode and Zed share a
    /// project's `AGENTS.md`.
    fn shares_block_with(&self, b: &saman::Blocking) -> villa::Result<bool> {
        let other = match self.kind {
            Kind::Opencode => Kind::Zed,
            Kind::Zed => Kind::Opencode,
            Kind::Claude => return Ok(false),
        };
        let o = Setup {
            kind: other,
            ..self.clone()
        };
        let file = |w: Wanted| w.block.map(|(p, _)| p);
        if file(o.wanted()) != file(self.wanted()) {
            return Ok(false);
        }
        serves(b, &o)
    }
}

/// The skill files under DIR: each of drgnx's skills (`TEXTS` and the eight process skills) as `NAME/SKILL.md`, and the
/// files that sit beside a process skill's.
fn skill_files(dir: &Path) -> Vec<(PathBuf, String)> {
    TEXTS
        .iter()
        .chain(PROCESS.iter())
        .map(|t| (dir.join(t.name).join("SKILL.md"), t.source.to_owned()))
        .chain(
            EXTRAS
                .iter()
                .map(|(skill, file, text)| (dir.join(skill).join(file), (*text).to_owned())),
        )
        .collect()
}

/// The kinds set up in SCOPE (HOME, BIN as a setup's): the ones whose servers file holds drgnx's search server.
pub fn kinds_set_up(
    b: &saman::Blocking,
    home: &Path,
    scope: &Scope,
    bin: &Path,
) -> villa::Result<Vec<Kind>> {
    let mut out = Vec::new();
    for kind in [Kind::Claude, Kind::Opencode, Kind::Zed] {
        let s = Setup {
            kind,
            scope: scope.clone(),
            home: home.to_path_buf(),
            bin: bin.to_path_buf(),
            code: Vec::new(),
        };
        if serves(b, &s)? {
            out.push(kind);
        }
    }
    Ok(out)
}

/// Whether the agent of KIND (the hook's `--kind` word) has drgnx's server for the session in PROJECT: in the user's files
/// or in the project's own. A kind the setup does not know has none.
pub fn serves_kind(b: &saman::Blocking, home: &Path, project: &Path, kind: &str) -> bool {
    let Ok(kind) = Kind::parse(kind) else {
        return false;
    };
    [Scope::User, Scope::Project(project.to_path_buf())]
        .into_iter()
        .any(|scope| {
            let s = Setup {
                kind,
                scope,
                home: home.to_path_buf(),
                bin: PathBuf::new(),
                code: Vec::new(),
            };
            serves(b, &s).unwrap_or(false)
        })
}

/// Whether S's kind is set up in its scope: drgnx's server is in the kind's servers file.
fn serves(b: &saman::Blocking, s: &Setup) -> villa::Result<bool> {
    let w = s.wanted();
    let (_, m, _) = read_json(b, &w.servers_file)?;
    Ok(m.get(w.servers_key).and_then(|v| v.get(SERVER)).is_some())
}

/// The block Claude Code reads (`CLAUDE.md`).
const CLAUDE_BLOCK: &str = "claude";
/// The block opencode and Zed both read (`AGENTS.md`): one text, whichever of them writes it.
const AGENTS_BLOCK: &str = "agents, for opencode and Zed";

/// TEXT between the markers, each on its own line; the first names the block.
fn block(name: &str, text: &str) -> String {
    format!(
        "{BEGIN} {name} (drgnx agents setup writes this block; --remove takes it out) -->\n{}\n{END}\n",
        text.trim_end()
    )
}

const SERVED: &str = "## drgnx\n\nThis project's code and docs, and its work, are served by drgnx's one MCP server `drgnx`: \
the tool `code` answers about the code, and `work`, `memory` and `hub` are the rest (each takes `op` and `args`). \
A shell hook refuses a grep, sed or cat lookup that one of these tools answers better, and names the call to make \
instead. Ask for several places, names or edits in one call. Give work to an agent that already knows the part before \
you start a new one, and start none for a few calls. Keep tasks, plans, designs, research and progress as records in \
the hub (`work`, `memory`), never in a file of your own.";

/// The block of Claude Code, which lists each skill with its description by itself: only their names.
fn names_block() -> String {
    let names: Vec<String> = TEXTS
        .iter()
        .chain(PROCESS)
        .map(|t| format!("`{}`", t.name))
        .collect();
    format!(
        "{SERVED} Before a lookup, an edit, a wait, a design or a new agent, read the skill that fits: {}.\n",
        names.join(", ")
    )
}

fn skills_block() -> String {
    let mut s = format!(
        "{SERVED}\n\nBefore a lookup, an edit, a wait, a design or a new agent, read the skill that fits:\n\n"
    );
    for t in TEXTS.iter().chain(PROCESS) {
        s.push_str(&format!("- `{}`: {}\n", t.name, t.description()));
    }
    s
}

/// opencode's plugin: the hooks of its events (a shell command and a file edit, before and after). A refusal before a
/// call throws its reason; the calls after only report. The commands are HOOKS: the event and what runs for it.
fn opencode_plugin(hooks: &[(&str, String)]) -> String {
    let map: Map<String, Value> = hooks
        .iter()
        .map(|(event, command)| ((*event).to_owned(), Value::String(command.clone())))
        .collect();
    PLUGIN.replace("HOOKS_JSON", &Value::Object(map).to_string())
}

const PLUGIN: &str = r#"// drgnx's agent hooks for opencode: `drgnx agents setup` writes this file; --remove takes it out.
import { spawnSync } from "node:child_process";

const HOOKS = HOOKS_JSON;
const EDITS = new Set(["edit", "write", "patch", "multiedit"]);
const calls = new Map();

// the hook's answer to one event: the reason of a refusal, if it gave one
function run(event, payload) {
  const r = spawnSync("/bin/sh", ["-c", HOOKS[event]], {
    input: JSON.stringify(payload),
    encoding: "utf8",
    timeout: 6000,
  });
  if (r.status !== 0 || !r.stdout || !r.stdout.trim()) return undefined;
  try {
    return JSON.parse(r.stdout).hookSpecificOutput.permissionDecisionReason;
  } catch {
    return undefined;
  }
}

export const DrgnxHook = async ({ directory }) => ({
  "tool.execute.before": async (input, output) => {
    const base = { cwd: directory, session_id: input.sessionID };
    let call;
    let before;
    if (input.tool === "bash" && output.args?.command) {
      call = { tool_name: "Bash", tool_input: { command: output.args.command } };
      before = "pre-bash";
    } else if (EDITS.has(input.tool) && output.args?.filePath) {
      call = { tool_name: input.tool === "write" ? "Write" : "Edit", tool_input: { file_path: output.args.filePath } };
      before = "pre-edit";
    } else {
      return;
    }
    calls.set(input.callID, call);
    const reason = run(before, { ...base, ...call });
    if (reason) throw new Error(reason);
  },
  "tool.execute.after": async (input) => {
    const call = calls.get(input.callID);
    if (!call) return;
    calls.delete(input.callID);
    run(call.tool_name === "Bash" ? "post-bash" : "post-edit", { cwd: directory, session_id: input.sessionID, ...call });
  },
});
"#;

// ---------------------------------------------------------------- reading what is there

/// The file at P as text; none when it is not there. Another failure stops the plan, naming the file.
fn read(b: &saman::Blocking, p: &Path) -> villa::Result<Option<String>> {
    match eitri::fs::read_to_string(b, p) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(villa::Error::io(format!("{} does not read", p.display())).with_source(e)),
    }
}

/// The JSON object at P (an empty one when the file is not there), and whether the file is JSONC: comments or trailing
/// commas, as Zed's settings and VS Code's files allow. Such a file reads, but a rewrite would lose its comments, so
/// its changes are the user's ([`Change::by_hand`]).
fn read_json(
    b: &saman::Blocking,
    p: &Path,
) -> villa::Result<(Option<String>, Map<String, Value>, bool)> {
    let Some(text) = read(b, p)? else {
        return Ok((None, Map::new(), false));
    };
    let not = |why: String| {
        villa::Error::invalid(format!(
            "{} does not read as a JSON object ({why}); fix it or add drgnx's entries by hand",
            p.display()
        ))
    };
    if let Ok(v) = serde_json::from_str::<Value>(&text) {
        return match v {
            Value::Object(m) => Ok((Some(text), m, false)),
            _ => Err(not("not an object".into())),
        };
    }
    // comments and trailing commas, nothing looser: the one JSONC reader (the one Zed and VS Code files need)
    match skyggna::launch::jsonc(&text) {
        Ok(Value::Object(m)) => Ok((Some(text), m, true)),
        Ok(_) => Err(not("not an object".into())),
        Err(e) => Err(not(format!("line {e}"))),
    }
}

/// The JSON files of W that read as JSONC: its servers file when SERVERS, its hook file when HOOK.
fn jsonc_files(w: &Wanted, servers: bool, hook: bool) -> Vec<&Path> {
    let mut out = vec![];
    if servers {
        out.push(w.servers_file.as_path());
    }
    if let (true, Some((p, _))) = (hook, &w.hook) {
        out.push(p.as_path());
    }
    out
}

/// CHANGES with those of the JSONC files JSONC marked as the user's to make by hand, each saying why.
fn by_hand(mut changes: Vec<Change>, jsonc: &[&Path]) -> Vec<Change> {
    for c in &mut changes {
        if jsonc.contains(&c.path.as_path()) {
            c.by_hand = true;
            c.what.push(
                "make this change by hand: the file holds comments or trailing commas, which a rewrite would lose"
                    .into(),
            );
        }
    }
    changes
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

/// Whether the hook entry E of Claude's settings holds drgnx's own hook.
fn has_our_hook(e: &Value) -> bool {
    e["hooks"].as_array().is_some_and(|h| {
        h.iter()
            .any(|h| h["command"].as_str().is_some_and(|c| c.contains(HOOK_MARK)))
    })
}

/// The hook entries of one of Claude's event lists without drgnx's own.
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
        seen: old.map(|o| eitri::safe::id(o.as_bytes())),
        by_hand: false,
    })
}

// ---------------------------------------------------------------- the plans

/// The changes a setup makes: none when everything is in place and current.
pub fn plan(b2: &saman::Blocking, s: &Setup) -> villa::Result<Vec<Change>> {
    plan_with(b2, s, None)
}

/// [`plan`] with the tier the user asked for (`agents setup --tier`); none: the entry's own tier is kept.
pub fn plan_with(
    b2: &saman::Blocking,
    s: &Setup,
    tier: Option<ToolTier>,
) -> villa::Result<Vec<Change>> {
    let mut out = Vec::new();
    // every file is read before any change is planned: one that does not read stops the setup
    let first = s.wanted();
    let (old, mut m, servers_jsonc) = read_json(b2, &first.servers_file)?;
    // the tier the user set on drgnx's entry is theirs: a rewrite keeps it
    let kept = tier.or_else(|| {
        m.get(first.servers_key)
            .and_then(|v| v.get(SERVER))
            .and_then(tier_of)
    });
    let w = s.wanted_with(kept);
    let hook = match &w.hook {
        Some((p, _)) => Some(read_json(b2, p)?),
        None => None,
    };
    let jsonc = jsonc_files(&w, servers_jsonc, hook.as_ref().is_some_and(|h| h.2));
    let block_old = match &w.block {
        Some((p, _)) => read(b2, p)?,
        None => None,
    };
    let mut files_old = Vec::new();
    for (p, _) in &w.files {
        files_old.push(read(b2, p)?);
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
        // the servers of an older setup go: one server, `drgnx`, serves every tool
        let older: Vec<String> = servers
            .keys()
            .filter(|k| older_server(k))
            .cloned()
            .collect();
        for n in older {
            servers.remove(&n);
            what.push(format!("remove the older MCP server {n}"));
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

    if let (Some((p, entries)), Some((old, mut st, _))) = (&w.hook, hook) {
        let hooks = object(&mut st, "hooks");
        let mut what = Vec::new();
        let mut events: Vec<&str> = Vec::new();
        for (agent_event, _, _) in entries {
            if !events.contains(agent_event) {
                events.push(*agent_event);
            }
        }
        for agent_event in events {
            let wanted: Vec<Value> = entries
                .iter()
                .filter(|(e, _, _)| *e == agent_event)
                .map(|(_, matcher, command)| {
                    let mut entry = Map::new();
                    if let Some(m) = matcher {
                        entry.insert("matcher".into(), json!(m));
                    }
                    let mut hook = json!({"type": "command", "command": command});
                    // each drgnx call waits for this hook: the CLI itself ends it after a second, should the hook's
                    // own 100 ms deadline ever fail
                    if command.contains(" agents hook pre-mcp") {
                        hook["timeout"] = json!(1);
                    }
                    entry.insert("hooks".into(), json!([hook]));
                    Value::Object(entry)
                })
                .collect();
            let list = hooks
                .entry(agent_event.to_owned())
                .or_insert_with(|| json!([]));
            if !list.is_array() {
                *list = json!([]);
            }
            let list = list.as_array_mut().expect("a list");
            let ours: Vec<Value> = list.iter().filter(|e| has_our_hook(e)).cloned().collect();
            if ours != wanted {
                what.push(format!(
                    "{} the shell hooks of {agent_event} (drgnx agents hook)",
                    if ours.is_empty() { "add" } else { "update" },
                ));
                without_our_hook(list);
                list.extend(wanted);
            }
        }
        if !what.is_empty() {
            out.extend(change(p, old.as_deref(), Some(json_text(&st)), what));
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
    Ok(by_hand(out, &jsonc))
}

/// The changes `--remove` makes: drgnx's entries out, the user's own kept.
pub fn plan_remove(b: &saman::Blocking, s: &Setup) -> villa::Result<Vec<Change>> {
    let w = s.wanted();
    let mut out = Vec::new();
    let (old, mut m, servers_jsonc) = read_json(b, &w.servers_file)?;
    let hook = match &w.hook {
        Some((p, _)) => Some(read_json(b, p)?),
        None => None,
    };
    let jsonc = jsonc_files(&w, servers_jsonc, hook.as_ref().is_some_and(|h| h.2));
    let block_old = match &w.block {
        Some((p, _)) => read(b, p)?,
        None => None,
    };
    let mut files_old = Vec::new();
    for (p, _) in &w.files {
        files_old.push(read(b, p)?);
    }
    // the other kind still reads the shared block: it stays
    let block_shared = s.shares_block_with(b)?;

    if let Some(old) = &old {
        let mut what = Vec::new();
        if let Some(servers) = m.get_mut(w.servers_key).and_then(Value::as_object_mut) {
            let names: Vec<String> = servers
                .keys()
                .filter(|k| k.as_str() == SERVER || older_server(k))
                .cloned()
                .collect();
            for n in names {
                servers.remove(&n);
                what.push(format!("remove the MCP server {n}"));
            }
        }
        drop_empty(&mut m, w.servers_key);
        if !what.is_empty() {
            let new = (!m.is_empty()).then(|| json_text(&m));
            out.extend(change(&w.servers_file, Some(old), new, what));
        }
    }

    if let (Some((p, _)), Some((Some(old), mut st, _))) = (&w.hook, hook) {
        let mut changed = false;
        if let Some(hooks) = st.get_mut("hooks").and_then(Value::as_object_mut) {
            let events: Vec<String> = hooks.keys().cloned().collect();
            for event in events {
                if let Some(list) = hooks.get_mut(&event).and_then(Value::as_array_mut) {
                    let before = list.clone();
                    without_our_hook(list);
                    changed = changed || *list != before;
                    if *list != before {
                        drop_empty(hooks, &event);
                    }
                }
            }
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

    let kept = s.files_kept_by_the_other(b)?;
    for ((p, _), old) in w.files.iter().zip(&files_old) {
        if old.is_some() && !kept.contains(p) {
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
        && !block_shared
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
    Ok(by_hand(out, &jsonc))
}

/// Writes CHANGES, each by the safe write over the text that the plan was made from (a file with no text is removed):
/// what to tell of the texts that the writes set aside.
pub fn apply(b: &saman::Blocking, changes: &[Change]) -> villa::Result<Vec<String>> {
    // a JSONC file is never rewritten: nothing is written at all, so a setup is never half done
    if let Some(c) = changes.iter().find(|c| c.by_hand) {
        return Err(villa::Error::invalid(format!(
            "{} holds comments or trailing commas, which a rewrite would lose: make its changes by hand ({}); nothing was written",
            c.path.display(),
            c.what
                .iter()
                .filter(|w| !w.starts_with("make this change by hand"))
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    let mut kept = Vec::new();
    for c in changes {
        if let (Some(_), Some(dir)) = (&c.text, c.path.parent()) {
            eitri::fs::create_dir_all(b, dir)?;
        }
        let note = write_over(b, c)?;
        kept.extend(note.map(|note| format!("{}: {note}", c.path.display())));
        // drgnx's own folder (a skill's, `.opencode/drgnx`) goes when it is left empty
        if c.text.is_none()
            && let Some(dir) = c.path.parent()
            && dir
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("drgnx"))
        {
            annall::done(eitri::fs::remove_dir(b, dir), "an emptied drgnx folder");
        }
    }
    Ok(kept)
}

/// The file of change C written, when it still holds what the plan was made from: what to tell of a text set aside.
fn write_over(b: &saman::Blocking, c: &Change) -> villa::Result<Option<String>> {
    let new = c.text.as_deref().map(str::as_bytes);
    let request = eitri::safe::Request {
        path: &c.path,
        expected: c.seen,
        new,
        mode: None,
        op: "agents-setup",
        // a settings file can be a link into another folder of the user's
        root: Some(Path::new("/")),
    };
    match eitri::safe::write(b, &request) {
        Ok(done) => Ok(eitri::safe::kept_note(&done.into_parts().1)),
        Err(r) if new.is_some_and(|n| r.is_saved_already(eitri::safe::id(n))) => Ok(None),
        Err(r) if new.is_none() && r.why == eitri::safe::Why::Gone && r.kept.is_empty() => Ok(None),
        Err(r) => Err((*r).into()),
    }
}

/// The program of drgnx's server entry in S's servers file, when it is an absolute path.
fn entry_program(b: &saman::Blocking, s: &Setup) -> Option<PathBuf> {
    let w = s.wanted();
    let (_, m, _) = read_json(b, &w.servers_file).ok()?;
    let command = m.get(w.servers_key)?.get(SERVER)?.get("command")?;
    // the program, or (opencode) the list that starts with it
    let program = command.get(0).unwrap_or(command).as_str()?;
    Some(PathBuf::from(program)).filter(|p| p.is_absolute())
}

/// Each kind's user files that drgnx wrote, with the program FROM in them made TO: only the path of drgnx's own
/// entries changes. A kind with nothing to change is not in the answer.
pub fn repoint(
    b: &saman::Blocking,
    home: &Path,
    from: &Path,
    to: &Path,
) -> Vec<(Kind, villa::Result<Vec<Change>>)> {
    [Kind::Claude, Kind::Opencode, Kind::Zed]
        .into_iter()
        .map(|kind| {
            let s = Setup {
                kind,
                scope: Scope::User,
                home: home.to_path_buf(),
                bin: to.to_path_buf(),
                code: Vec::new(),
            };
            (kind, repoint_kind(b, &s, from))
        })
        .filter(|(_, changes)| !matches!(changes, Ok(c) if c.is_empty()))
        .collect()
}

/// [`repoint`] of one kind: S is its user setup with the new program.
fn repoint_kind(b: &saman::Blocking, s: &Setup, from: &Path) -> villa::Result<Vec<Change>> {
    let w = s.wanted();
    let (from, to) = (from.display().to_string(), s.bin.display().to_string());
    let mut out = Vec::new();
    let mut jsonc = Vec::new();

    let (old, mut m, commented) = read_json(b, &w.servers_file)?;
    let mut what = Vec::new();
    if let Some(servers) = m.get_mut(w.servers_key).and_then(Value::as_object_mut) {
        for (name, entry) in servers.iter_mut() {
            if name != SERVER && !older_server(name) {
                continue;
            }
            let Some(command) = entry.get_mut("command") else {
                continue;
            };
            // the program, or (opencode) the list that starts with it
            let program = match command {
                Value::Array(words) => words.first_mut(),
                word => Some(word),
            };
            if let Some(program) = program.filter(|p| p.as_str() == Some(from.as_str())) {
                *program = json!(to);
                what.push(format!("the MCP server {name}: run {to}"));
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
        jsonc.extend(commented.then_some(w.servers_file.as_path()));
    }

    // drgnx's hook is the command that starts with the program and `agents hook`: a hook of the user's that only
    // holds those words somewhere stays
    let mark = |program: &str| format!("{} agents hook ", sh(program));
    let (from_mark, to_mark) = (mark(&from), mark(&to));
    if let Some((path, _)) = &w.hook {
        let (old, mut settings, commented) = read_json(b, path)?;
        let mut what = Vec::new();
        if let Some(hooks) = settings.get_mut("hooks").and_then(Value::as_object_mut) {
            for (event, list) in hooks.iter_mut() {
                let entries = list.as_array_mut().into_iter().flatten();
                for hook in entries
                    .filter_map(|e| e.get_mut("hooks").and_then(Value::as_array_mut))
                    .flatten()
                {
                    let moved = hook
                        .get("command")
                        .and_then(Value::as_str)
                        .and_then(|c| c.strip_prefix(&from_mark))
                        .map(|rest| format!("{to_mark}{rest}"));
                    if let Some(command) = moved {
                        hook["command"] = json!(command);
                        what.push(format!("the hook of {event}: run {to}"));
                    }
                }
            }
        }
        if !what.is_empty() {
            out.extend(change(
                path,
                old.as_deref(),
                Some(json_text(&settings)),
                what,
            ));
            jsonc.extend(commented.then_some(path.as_path()));
        }
    }

    // opencode's plugin holds the same commands, each a JSON string
    let quoted = |mark: &str| {
        let text = json!(mark).to_string();
        text[..text.len() - 1].to_owned()
    };
    for (path, _) in &w.files {
        if !path.ends_with("plugin/drgnx-hook.js") {
            continue;
        }
        let Some(old) = read(b, path)?.filter(|t| t.starts_with("// drgnx's agent hooks")) else {
            continue;
        };
        let new = old.replace(&quoted(&from_mark), &quoted(&to_mark));
        let what = vec![format!("the hooks: run {to}")];
        out.extend(change(path, Some(&old), Some(new), what));
    }
    Ok(by_hand(out, &jsonc))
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
pub fn report(
    b2: &saman::Blocking,
    home: &Path,
    project: Option<&Path>,
    bin: &Path,
) -> Vec<String> {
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
            let set_up = match serves(b2, &s) {
                Ok(b) => b,
                Err(_) => {
                    out.push(format!(
                        "agents: {} in {where_}: {} does not read (drgnx agents setup --kind {} {flag} --check)",
                        kind.name(),
                        s.wanted().servers_file.display(),
                        kind.name()
                    ));
                    continue;
                }
            };
            if !set_up {
                continue;
            }
            if let Some(program) = entry_program(b2, &s).filter(|p| !eitri::fs::present(b2, p)) {
                out.push(format!(
                    "agents: {} in {where_}: the program of its entry is missing: {} (drgnx agents setup --kind {} {flag})",
                    kind.name(),
                    program.display(),
                    kind.name()
                ));
            }
            let stale = plan(b2, &s).map(|c| {
                c.into_iter()
                    .filter(|c| c.what.iter().any(|w| !w.starts_with("remove")))
                    .count()
            });
            out.push(match stale {
                Ok(0) => format!("agents: {} in {where_}: current", kind.name()),
                _ => format!(
                    "agents: {} in {where_}: out of date (drgnx agents setup --kind {} {flag} --check)",
                    kind.name(),
                    kind.name()
                ),
            });
        }
    }
    if out.is_empty() {
        out.push(
            "agents: no agent CLI is set up to use drgnx's tools (drgnx agents setup)".to_owned(),
        );
    }
    out
}

#[cfg(test)]
mod tests;
