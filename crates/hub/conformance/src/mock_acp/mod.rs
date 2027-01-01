//! `ratatoskr-mock acp --as claude|codex|kimi|dsh|agy [--script FILE] [--log FILE] [--llm URL]`: a scripted ACP agent
//! (JSON-RPC 2.0, one object per line on stdin/stdout) that stands in for the outside agents' CLIs.  Std only.
//! The wire is `agent-client-protocol-schema =1.19.0`'s (camelCase fields, `session/*` methods).  A client that asks for
//! `protocolVersion: 2` gets it from the Claude and Codex personalities (`v2.rs`: the turn ends at `state_update idle`,
//! background work is listed, `bg:*` words); every other personality answers 1.
//!
//! A prompt's text is a program, one word-line per step:
//!
//! | line | what the turn does |
//! |---|---|
//! | `tool:edit PATH N` | an edit that adds N lines: a completed tool call whose content is the diff (nothing is written) |
//! | `tool:read PATH` / `tool:edit PATH` / `tool:exec CMD` | a tool call (pending, then completed) that does it in the session's cwd (edit appends a line) |
//! | `tool:run CMD` | an execute call announced pending, then CMD runs in the cwd, then completed: the call lasts as long as CMD |
//! | `provider:read FILE [OFFSET LIMIT]` / `provider:grep PAT` / `provider:web-search Q` / `provider:web-fetch URL` / `provider:write FILE` | a tool call in the personality's own shape (Claude: `_meta.claudeCode.toolName`, `locations`, `rawInput`; Codex: kind and `action`); nothing runs |
//! | `provider:bash CMD` (Claude) | a `Bash` call: pending, then CMD run as Claude Code runs it (through `$CLAUDE_CODE_SHELL_PREFIX` with CMD as its one argument, else `sh -c`), then completed with its output |
//! | `provider:edit-stream PATH OLD NEW` (Claude) | an `Edit`: the path first, then `rawInput` field by field, then completed with a `Diff` (quote an argument to keep its spaces) |
//! | `provider:pending-edit PATH OLD NEW` | `session/request_permission` for an edit whose content is the `Diff`; when allowed the edit is reported and completed; says `permission: OPTION` |
//! | `provider:diff-hunks PATH OLD NEW [OLD NEW ...]` (Codex) | one edit call whose content has one `Diff` per hunk |
//! | `provider:whole-diff PATH` (Antigravity CLI, Claude) | `fs/read_text_file`, an edit call with the whole file as old and new text, `fs/write_text_file`, completed |
//! | `provider:native-edit PATH` | the personality's own edit tool is tried: pending, then failed (nothing is written) |
//! | `moves N [SECONDS]` | one read call whose `locations` line advances N times per second for SECONDS (default 1) |
//! | `fs:read PATH` | the client reads PATH in the cwd (`fs/read_text_file`), a completed tool call whose output is `read: TEXT` or `refused: …`; the output is also added to `fs-read.log` in the cwd |
//! | `tool:write N` | a tool call (pending, then completed) whose raw input is a Write of N bytes (nothing is written) |
//! | `fs:write PATH TEXT` | an edit tool call during which the client writes TEXT (`\n` a line break) to PATH in the cwd (`fs/write_text_file`); its output says `written` or `refused: …` |
//! | `ask:write PATH TEXT` | an edit tool call that asks first, as Claude's Write does; when allowed the agent itself writes TEXT (`\n` a line break) to PATH in the cwd, and the call ends; says `permission: OPTION` |
//! | `ask:memory TEXT` | as `ask:write`, of `memory/note.md` in Claude Code's own folder of the project |
//! | `ask:permission KIND` | `session/request_permission` for a tool call of KIND (read, edit, execute, ...); says `permission: OPTION` |
//! | `ask:tool JSON` | `session/request_permission` for the tool call JSON (`kind`, `title`, `rawInput`, `locations`, `_meta` …; its id is added); says `permission: OPTION` |
//! | `ask:burst N JSON` | N `session/request_permission` requests for the tool call JSON, all sent before the first answer is read (Claude's parallel tool calls; a JSON array: the calls in turn); says `burst: A/N allowed` |
//! | `ask:announced JSON` | as `ask:tool`, after a pending `tool_call` of that shape (the request keeps its `kind`: Claude) |
//! | `ask:id JSON` | as `ask:tool`, after a pending `tool_call` of that shape, and the request has the call's id only (Codex, for a tool of a server) |
//! | `ask:folded JSON` | as `ask:tool`, after a pending `tool_call` of that shape, and the request itself has no `kind` (Kimi Code, DeepSeek Harness) |
//! | `call:TOOL op=OP args=JSON`, `call:TOOL args=JSON`, `call:TOOL` | calls the hub's MCP tool TOOL in the text an agent sees (`runstav::call`'s grammar, the surface's own): a tool of ops gets `{op, args}`, a tool without an op gets JSON as its arguments. It goes through the first stdio server of `mcpServers`, after `tools op=load` for a rare tool; says `call: TEXT`, and shows as a tool step of `mcp__drgnx__TOOL` with `rawInput` as sent, so the hub can stamp the step. The mock has no table: the hub's surface resolves or refuses |
//! | `callbg:TOOL …` | as `call:`, but the agent does not wait for the answer (a thread of the mock waits for it); says `call: started, not waited for`. The word of an agent that goes on while the hub holds its tool call (a `job_start` the hub answers late) |
//! | `decide TEXT` | `call:record_decision args={"text": TEXT}` |
//! | `commit MSG` | `git add -A && git commit -m MSG` in the cwd |
//! | `sleep-loop` | asks permission (execute) to run `sleep 30; pgrep -f ratatoskr-mock-sleep-loop`, runs it when allowed |
//! | `silent N` | N seconds with no output (a `session/cancel` ends the turn, `cancelled`) |
//! | `linger FILE` | like `hold`, but a `session/cancel` is answered (`cancelled`) only once FILE exists: a late answer placed by the scenario |
//! | `hold FILE` | no output until FILE exists (the scenario's handshake: it writes the file when it has seen what it waits for; a `session/cancel` ends the turn, `cancelled`) |
//! | `crash [TEXT]` | exits 3, "mock crashed[: TEXT]" on stderr (a provider at its limit: `crash 429 rate limit`) |
//! | `say TEXT` | says TEXT and a line break (a reviewer's `VERDICT: pass` is its last line) |
//! | `mode MODE` (Kimi Code) | a `current_mode_update` to MODE, as Kimi Code sends for a switch |
//! | `--gate-new FILE`, `--gate-close FILE` | `session/new`, `session/close` answered only once FILE exists (the scenario's handshake; `gated` in the log says it waits) |
//! | `--no-close` (Antigravity CLI, Kimi Code) | the session capabilities lack `close`, and `session/close` is not found |
//! | `agy:WORD ARGS` (Antigravity CLI) | one update kind each, with every field ACP v1 has: thinking, plan, a tool call with raw input and output, usage with cost, title, commands, mode, options, an update kind of the future, an own extension, an elicitation request; the list is in `agy.rs`. `--no-resume`: loads a session (replaying its history) and does not resume it |
//! | `error CODE TEXT` | the turn ends with the JSON-RPC error CODE, TEXT (a provider at its limit: `error 429 rate limit`) |
//! | anything else | "You said: ..." in two chunks |
//!
//! `--script FILE`: its non-empty lines are programs (a literal `\n` in a line is a line break: several words); the n-th prompt of the process runs line n (a prompt after
//! the last line runs its own words).  `--log FILE`: JSONL of `{"initialize"|"session/new"|"session/fork"|
//! "session/load"|"session/resume"|"session/close"|"gated"|"authenticate"|"prompt"|"permission"|"llm"|"claude_options"|"codex_config"|"kimi"|"dsh"|"ran": ...}`.
//! Kimi Code's and DeepSeek Harness's `provider:WHAT ARG` tools ask or run as their locks say (`kimi.rs`, `dsh.rs`).  `--llm URL`: each turn first
//! POSTs a small JSON body to URL (a `ratatoskr-mock llm`), so its log counts one request per turn; `--llm env` POSTs
//! it to the agent's own gateway (`$ANTHROPIC_BASE_URL/v1/messages`, `$ANTHROPIC_AUTH_TOKEN` as its bearer); `--llm
//! gateway` (Codex) POSTs a Responses body to `{baseUrl}/responses` with the headers of its `gateway` sign-in.
//! Codex offers that sign-in (`authenticate` with `methodId: gateway`, logged without its headers) to a client whose
//! capabilities say `auth._meta.gateway`, and writes the headers to `$CODEX_HOME/log/gateway.json`, as Codex may log
//! its provider's headers (`codex.rs`).
//!
//! `--replay DIR` makes it the ACP replayer of a recorded run instead (`replay.rs`; docs/develop/recordings.md).
//! `--refuse-mode MODE`: `session/set_mode` to MODE is refused (a lock that does not hold); other modes are accepted
//! (Codex: only the four codex-acp knows, `codex.rs`; Kimi Code: only its four, each switch told by a
//! `current_mode_update`, `kimi.rs`).  `--start-mode MODE` (Kimi Code): sessions open in MODE, not `default`.
//! `--config-options`: `session/set_config_option` is answered and logged as `{"config_option": {configId, value}}`;
//! without it the method is not found, as in an older agent (`set_mode` and `set_model` are logged as `{"set_mode": ...}`
//! and `{"set_model": ...}`).
//! `--state DIR`: each session's history is kept in `DIR/<sessionId>.json` (written at its start and after every turn),
//! and `session/fork` and `session/resume` read it there for a session this process does not hold, so a second process
//! forks or resumes what the first left; session ids then skip the ones the folder holds.  Without it, history lives
//! in the process only.
//! Claude's `session/resume` of an id the process neither holds nor finds in `--state` is, as in claude-agent-acp
//! (`resumeSession` hands `{resume: sessionId}` to Claude Code), Claude Code's own conversation: the file
//! `<$CLAUDE_CONFIG_DIR or $HOME/.claude>/projects/<cwd, non-alphanumerics as ->/<sessionId>.jsonl`; without it the answer is
//! the error -32002 "Resource not found".
//!
//! `--panel FEATURES`: the personality also speaks drgnx's `_drgnx/panel` extension (src/mock_acp/panel.rs: its
//! `panel:*` words and the client's `_drgnx/*` requests). With `before-tool`, every confirmation it asks for is
//! preceded by the fork's `_drgnx/before_tool` for the same tool call, and a `deny` answer vetoes the step (logged
//! `{"vetoed": KIND}`, no permission request), as the forks' listeners do.
//!
//! Every prompt answer carries `_meta.turnId` ("t1", "t2", ...).  Messages have ids (`messageId` of chunks); a
//! fork's `_meta.jetbrains.air.fork.messageId` cuts the history: Claude after that message, Codex after its turn.
//! The terminal capability is never used (commands run in the agent's own process).

mod agy;
mod claude;
mod codex;
mod dsh;
mod kimi;
mod panel;
mod replay;
mod style;
mod v2;

use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::{BufRead, Read, Write};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::Duration;
use stofn::proc::{Command, Io};
use stund::Instant;

/// Whether Claude Code's conversation SID is where it reads it for the session's `cwd`: `$CLAUDE_CONFIG_DIR` (else
/// `$HOME/.claude`) `/projects/<cwd, every character that is not an ASCII letter or digit as `-`>/<SID>.jsonl`.
fn claude_conversation_exists(b: &saman::Blocking, sid: &str, params: &Value) -> bool {
    let Some(cwd) = params["cwd"].as_str() else {
        return false;
    };
    claude_project_dir(cwd)
        .is_some_and(|dir| eitri::fs::is_file(b, dir.join(format!("{sid}.jsonl"))))
}

/// Claude Code's folder of the project at CWD, under its config dir.
fn claude_project_dir(cwd: &str) -> Option<PathBuf> {
    let dir = stig::var_os("CLAUDE_CONFIG_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| stig::var_os(stig::HOME_VAR).map(|h| PathBuf::from(h).join(".claude")))?;
    let mut folder = String::new();
    for c in cwd.chars() {
        if c.is_ascii_alphanumeric() {
            folder.push(c);
        } else {
            folder.extend(std::iter::repeat_n('-', c.len_utf16()));
        }
    }
    Some(dir.join("projects").join(folder))
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Claude,
    Codex,
    Kimi,
    Dsh,
    Agy,
}

/// How a permission request carries its tool call: whole; without its `kind`, after a pending `tool_call` of its
/// shape (Kimi Code); or as its id only, after that `tool_call` (DeepSeek Harness). `Announced`: whole, after a pending
/// `tool_call` of its shape (Claude sends the tool call first, so the step exists when the request comes).
#[derive(Clone, Copy, PartialEq)]
enum Fold {
    No,
    Announced,
    NoKind,
    IdOnly,
}

struct Session {
    cwd: PathBuf,
    mcp: Vec<Value>,
    turns: u64,
    /// `(turn, message id)` of every user and agent message.
    history: Vec<(u64, String)>,
    /// ACP v2: what runs in the background (the personality that speaks it).
    bg: Vec<v2::Item>,
    /// What the client answered `allow_always` to ([`lasting_of`]): not asked again, as the real agents do.
    lasting: HashSet<String>,
}

/// What an `allow_always` on a tool call of KIND and TITLE covers from then on. Claude Code changes to `acceptEdits`
/// for a change of a file, so it covers every edit, and reports no mode (claude-agent-acp 0.93.0); Codex and Kimi Code
/// keep the approval of the same call for the session.
fn lasting_of(who: Kind, kind: &Value, title: &Value) -> String {
    if who == Kind::Claude && kind == "edit" {
        "edit".to_owned()
    } else {
        format!("{kind} {title}")
    }
}

struct Agent {
    kind: Kind,
    argv: Vec<String>,
    rx: Receiver<Value>,
    queue: VecDeque<Value>,
    cancelled: HashSet<String>,
    sessions: HashMap<String, Session>,
    next_session: u64,
    next_out_id: u64,
    /// What the next compaction preview answers, when a turn set it (`panel:preview`).
    next_preview: Option<serde_json::Value>,
    log: Option<File>,
    llm: Option<String>,
    script: Vec<String>,
    prompts: usize,
    /// Set by the `error` word: the turn answers this JSON-RPC error instead of a result.
    fail: Option<(i64, String)>,
    /// `--state DIR`: where each session's history is kept.
    state: Option<PathBuf>,
    /// The client asked for ACP v2 and this personality speaks it (Claude, Codex): see `v2.rs`.
    v2: bool,
    /// Antigravity CLI's session options as the client set them (`id` → value; unset: [`agy`]'s start values).
    agy: HashMap<String, String>,
    /// Antigravity CLI with `GEMINI_API_KEY`: it opens a session only after `authenticate` with `gemini-api-key`.
    agy_signed_in: bool,
    /// Codex: the client said it can sign in through a gateway (`auth._meta.gateway`), so `gateway` is offered.
    gateway_offered: bool,
    /// Codex: the `_meta.gateway` of the `gateway` sign-in (`baseUrl`, `headers`, `providerName`), for `--llm gateway`.
    gateway: Option<Value>,
}

fn flag(args: &[String], name: &str) -> Option<String> {
    let i = args.iter().position(|a| a == name)?;
    match args.get(i + 1) {
        Some(v) => Some(v.clone()),
        None => crate::die(&format!("{name} needs a value")),
    }
}

pub fn run(b: &saman::Blocking, args: &[String]) -> ! {
    if args.iter().any(|a| a == "--replay") {
        replay::run(b, args);
    }
    let kind = match flag(args, "--as").as_deref() {
        Some("claude") => Kind::Claude,
        Some("codex") => Kind::Codex,
        Some("kimi") => Kind::Kimi,
        Some("dsh") => Kind::Dsh,
        Some("agy") => Kind::Agy,
        _ => crate::die(
            "usage: ratatoskr-mock acp --as claude|codex|kimi|dsh|agy [--script FILE] [--log FILE] [--llm URL] [--refuse-mode MODE] [--state DIR]",
        ),
    };
    // DeepSeek Harness refuses an overlay that is not a patch list at boot, before it speaks ACP
    if kind == Kind::Dsh
        && let Err(why) = dsh::check(b, args)
    {
        crate::die(&format!("dsh: {why}"));
    }
    let script = flag(args, "--script")
        .map(|p| {
            eitri::fs::read_to_string(b, &p)
                .unwrap_or_else(|e| crate::die(&format!("cannot read the script {p}: {e}")))
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(|l| l.replace("\\n", "\n"))
                .collect()
        })
        .unwrap_or_default();
    let log = flag(args, "--log").map(|p| {
        crate::append_to(b, &p)
            .unwrap_or_else(|e| crate::die(&format!("cannot open the log {p}: {e}")))
    });
    let (tx, rx) = channel();
    crate::go(move |_b| {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if let Ok(v) = serde_json::from_str::<Value>(&line)
                && tx.send(v).is_err()
            {
                break;
            }
        }
    });
    let mut a = Agent {
        kind,
        argv: args.to_vec(),
        rx,
        queue: VecDeque::new(),
        cancelled: HashSet::new(),
        sessions: HashMap::new(),
        next_session: 1,
        next_out_id: 1000,
        next_preview: None,
        log,
        llm: flag(args, "--llm"),
        script,
        prompts: 0,
        fail: None,
        state: flag(args, "--state").map(PathBuf::from),
        v2: false,
        agy: HashMap::new(),
        agy_signed_in: false,
        gateway_offered: false,
        gateway: None,
    };
    a.serve(b);
    std::process::exit(0)
}

fn send(v: &Value) {
    let mut out = annall::raw_out();
    // a client that is gone ends the agent at its next read
    annall::done(
        out.write_all(format!("{v}\n").as_bytes())
            .and_then(|()| out.flush()),
        "a message to the client",
    );
}

fn rpc_error(id: &Value, code: i64, message: &str) {
    send(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}));
}

/// A word-line's arguments split on whitespace; a double-quoted argument keeps its spaces.
fn words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let (mut quoted, mut started) = (false, false);
    for c in s.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    out.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            c => {
                cur.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(cur);
    }
    out
}

/// ACP `Diff` content items for PATH, one per `(old, new)` hunk.
fn diff_content(path: &str, hunks: &[(&str, &str)]) -> Value {
    Value::Array(
        hunks
            .iter()
            .map(|(o, n)| json!({"type": "diff", "path": path, "oldText": o, "newText": n}))
            .collect(),
    )
}

fn completed_diffs(tid: &str, path: &str, hunks: &[(&str, &str)]) -> Value {
    json!({"sessionUpdate": "tool_call_update", "toolCallId": tid, "status": "completed",
        "content": diff_content(path, hunks)})
}

fn text_of(prompt: &Value) -> String {
    prompt
        .as_array()
        .map(|bs| {
            bs.iter()
                .filter(|b| b["type"] == "text")
                .filter_map(|b| b["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

impl Agent {
    fn log(&mut self, key: &str, v: Value) {
        if let Some(f) = &mut self.log {
            annall::done(
                f.write_all(format!("{}\n", json!({ key: v })).as_bytes()),
                "a log line",
            );
        }
    }

    /// The next message: the queue first, then stdin.  `None` at end of input.
    fn next_message(&mut self, b: &saman::Blocking) -> Option<Value> {
        self.queue
            .pop_front()
            .or_else(|| saman::recv(b, &self.rx).ok())
    }

    fn serve(&mut self, b: &saman::Blocking) {
        while let Some(m) = self.next_message(b) {
            self.handle(b, m);
        }
    }

    /// A message seen while a turn waits: cancels are noted, the rest waits its turn.
    fn stash(&mut self, m: Value) {
        if m["method"] == "session/cancel" {
            if let Some(s) = m["params"]["sessionId"].as_str() {
                // where the cancel stands among the prompts: a scenario reads their order in the log
                self.log(
                    "cancel",
                    json!({"sessionId": s, "after_prompts": self.prompts}),
                );
                self.cancelled.insert(s.into());
            }
        } else {
            self.queue.push_back(m);
        }
    }

    /// Wait for the client's answer to our request `id`.
    fn response(&mut self, b: &saman::Blocking, id: u64) -> Option<Value> {
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            match saman::recv_timeout(b, &self.rx, Duration::from_millis(50)) {
                Ok(m) if m["id"] == json!(id) && m.get("method").is_none() => return Some(m),
                Ok(m) => self.stash(m),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return None,
            }
        }
        None
    }

    /// Sleep `d`, watching for a cancel of `sid`; true when cancelled.
    fn sleep(&mut self, b: &saman::Blocking, sid: &str, d: Duration) -> bool {
        let end = Instant::now() + d;
        while Instant::now() < end {
            if self.cancelled.remove(sid) {
                return true;
            }
            match saman::recv_timeout(b, &self.rx, Duration::from_millis(50)) {
                Ok(m) => self.stash(m),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        self.cancelled.remove(sid)
    }

    fn request(&mut self, method: &str, params: Value) -> u64 {
        self.next_out_id += 1;
        let id = self.next_out_id;
        send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        id
    }

    fn update(&self, sid: &str, mut update: Value) {
        // v2 has one upsert for a tool call: the first update of an id creates it
        if self.v2 && update["sessionUpdate"] == "tool_call" {
            update["sessionUpdate"] = json!("tool_call_update");
        }
        send(&json!({"jsonrpc": "2.0", "method": "session/update",
            "params": {"sessionId": sid, "update": update}}));
    }

    fn session_caps(&self) -> Value {
        match self.kind {
            Kind::Claude => claude::session_caps(),
            Kind::Codex => codex::session_caps(),
            Kind::Kimi => {
                let mut caps = kimi::session_caps();
                if let Some(caps) = caps.as_object_mut() {
                    for (flag, cap) in [("--no-resume", "resume"), ("--no-close", "close")] {
                        if self.argv.iter().any(|a| a == flag) {
                            caps.remove(cap);
                        }
                    }
                }
                caps
            }
            Kind::Dsh => dsh::session_caps(),
            Kind::Agy => agy::session_caps(&self.argv),
        }
    }

    /// Session SID's file in the state folder.
    fn state_file(&self, sid: &str) -> Option<PathBuf> {
        self.state.as_ref().map(|d| d.join(format!("{sid}.json")))
    }

    /// Session SID's history into its state file (with `--state`).
    fn save(&self, b: &saman::Blocking, sid: &str) {
        let (Some(path), Some(s)) = (self.state_file(sid), self.sessions.get(sid)) else {
            return;
        };
        let bg: Vec<Value> =
            s.bg.iter()
                .map(|i| json!({"kind": i.kind, "id": i.id, "announce": i.announce}))
                .collect();
        let body = json!({"cwd": s.cwd, "turns": s.turns, "history": s.history, "bg": bg});
        // the state folder is made with the first session kept in it
        if let Some(dir) = path.parent() {
            annall::done(eitri::fs::create_dir_all(b, dir), "make the state folder");
        }
        if let Ok(path) = std::path::absolute(&path) {
            annall::done(
                eitri::replace_file(b, &path, body.to_string().as_bytes()),
                "a session's state",
            );
        }
    }

    /// Session SID as its state file kept it (with `--state`), with the tools PARAMS give it now.
    fn load(&self, b: &saman::Blocking, sid: &str, params: &Value) -> Option<Session> {
        let v: Value =
            serde_json::from_str(&eitri::fs::read_to_string(b, self.state_file(sid)?).ok()?)
                .ok()?;
        let history = v["history"]
            .as_array()?
            .iter()
            .filter_map(|h| Some((h[0].as_u64()?, h[1].as_str()?.to_string())))
            .collect();
        Some(Session {
            cwd: v["cwd"].as_str().map(PathBuf::from)?,
            mcp: params["mcpServers"].as_array().cloned().unwrap_or_default(),
            turns: v["turns"].as_u64().unwrap_or(0),
            history,
            bg: v["bg"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|i| {
                    Some(v2::Item {
                        kind: match i["kind"].as_str()? {
                            "terminal" => "terminal",
                            "tool_call" => "tool_call",
                            _ => "subagent",
                        },
                        id: i["id"].as_str()?.to_string(),
                        announce: i["announce"].clone(),
                    })
                })
                .collect(),
            // an approval "for the session" is the process's: it is not kept with the conversation
            lasting: HashSet::new(),
        })
    }

    fn open(&mut self, b: &saman::Blocking, params: &Value) -> String {
        let mut sid = format!("s{}", self.next_session);
        self.next_session += 1;
        // another process's sessions in the state folder keep their ids
        while self.sessions.contains_key(&sid)
            || self
                .state_file(&sid)
                .is_some_and(|p| eitri::fs::present(b, &p))
        {
            sid = format!("s{}", self.next_session);
            self.next_session += 1;
        }
        let session = Session {
            cwd: params["cwd"]
                .as_str()
                .map(PathBuf::from)
                .unwrap_or_else(|| ".".into()),
            mcp: params["mcpServers"].as_array().cloned().unwrap_or_default(),
            turns: 0,
            history: Vec::new(),
            bg: Vec::new(),
            lasting: HashSet::new(),
        };
        self.sessions.insert(sid.clone(), session);
        self.personality_log(b, params);
        sid
    }

    /// The standing instruction the session got, in whatever way its CLI takes one: the ACP `systemPrompt`, the Claude
    /// adapter's `_meta.systemPrompt`, its subagents' flag, Kimi's `AGENTS.md`, DeepSeek Harness's persona suffix,
    /// Antigravity's rule file.  Null when it got none.
    fn style_seen(&self, b: &saman::Blocking, params: &Value) -> Value {
        let text = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_owned);
        let blocks = params
            .pointer("/systemPrompt/content")
            .and_then(Value::as_array)
            .map(|b| {
                b.iter()
                    .filter_map(|b| b["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            });
        let seen = json!({
            "systemPrompt": blocks,
            "mode": params.pointer("/systemPrompt/mode"),
            "meta": text(params.pointer("/_meta/systemPrompt/append")),
            "subagents": text(params.pointer(
                "/_meta/claudeCode/options/extraArgs/append-subagent-system-prompt")),
            "file": style::file_text(b, &self.kind, &self.argv),
        });
        if seen
            .as_object()
            .is_some_and(|o| o.values().all(Value::is_null))
        {
            Value::Null
        } else {
            seen
        }
    }

    fn personality_log(&mut self, b: &saman::Blocking, params: &Value) {
        let seen = self.style_seen(b, params);
        if !seen.is_null() {
            self.log("style", seen);
        }
        match self.kind {
            Kind::Claude => self.log("claude_options", claude::options(params)),
            Kind::Codex => {
                let c = codex::config(&self.argv);
                self.log("codex_config", c);
            }
            Kind::Kimi => {
                let n = kimi::note(b, &self.argv);
                self.log("kimi", n);
            }
            Kind::Dsh => {
                let n = dsh::note(b, &self.argv);
                self.log("dsh", n);
            }
            Kind::Agy => {
                let n = agy::note(&self.argv);
                self.log("agy", n);
            }
        }
    }

    fn handle(&mut self, b: &saman::Blocking, m: Value) {
        let Some(method) = m["method"].as_str().map(String::from) else {
            return; // a stray response
        };
        let id = m.get("id").cloned();
        let params = m["params"].clone();
        let Some(id) = id else {
            if method == "session/cancel" {
                // v2: a child session of a session this process holds is cancelled as such
                if self.v2
                    && let Some(child) = params["sessionId"].as_str()
                    && self.cancel_child(child)
                {
                    return;
                }
                self.stash(m);
            }
            return;
        };
        let reply = |result: Value| send(&json!({"jsonrpc": "2.0", "id": id, "result": result}));
        let gate = match method.as_str() {
            "session/new" => flag(&self.argv, "--gate-new"),
            "session/close" => flag(&self.argv, "--gate-close"),
            _ => None,
        };
        if let Some(path) = gate
            && !eitri::fs::present(b, std::path::Path::new(&path))
        {
            self.log("gated", json!({"method": method}));
            while !eitri::fs::present(b, std::path::Path::new(&path)) {
                self.sleep(b, "", Duration::from_millis(50));
            }
        }
        let opens = matches!(
            method.as_str(),
            "session/new" | "session/load" | "session/resume" | "session/fork"
        );
        if opens && self.kind == Kind::Agy && agy::reads_keyring(&self.argv) && !self.agy_signed_in
        {
            match crate::mock_keyring::sign_in() {
                Ok(secret) if secret == crate::mock_keyring::SECRET.as_bytes() => {
                    self.agy_signed_in = true;
                    self.log("keyring", json!("signed in"));
                }
                Ok(_) => self.log("keyring", json!("another secret")),
                Err(why) => self.log("keyring", json!(why.to_string())),
            }
        }
        if method == "session/prompt" && self.kind == Kind::Agy && agy::reads_keyring(&self.argv) {
            let door = if crate::mock_keyring::door_open() {
                "open at the prompt"
            } else {
                "closed at the prompt"
            };
            self.log("keyring", json!(door));
        }
        if opens
            && self.kind == Kind::Agy
            && !self.agy_signed_in
            && (agy::has_key() || agy::reads_keyring(&self.argv))
        {
            return rpc_error(&id, -32000, "Authentication required");
        }
        match method.as_str() {
            "authenticate" if self.kind == Kind::Agy && params["methodId"] == "gemini-api-key" => {
                self.agy_signed_in = true;
                self.log("authenticate", json!({"methodId": "gemini-api-key"}));
                reply(json!({}));
            }
            // `--exit-on-init FILE`: exits at every initialize, one `{"attempt":N}` line in FILE per start
            "initialize" if self.argv.iter().any(|a| a == "--exit-on-init") => {
                if let Some(path) = flag(&self.argv, "--exit-on-init") {
                    let n =
                        eitri::fs::read_to_string(b, &path).map_or(0, |t| t.lines().count()) + 1;
                    if let Ok(mut f) = crate::append_to(b, &path) {
                        annall::done(writeln!(f, "{{\"attempt\":{n}}}"), "an attempt line");
                    }
                }
                annall::err_line("mock: exiting at initialize");
                std::process::exit(3)
            }
            // `--v2-init-error`: the ask for v2 is refused with an error, a v1 ask is answered
            "initialize"
                if params["protocolVersion"] == json!(2)
                    && self.argv.iter().any(|a| a == "--v2-init-error") =>
            {
                rpc_error(&id, -32602, "unsupported protocol version 2")
            }
            // `--v2-init-exit`: the agent exits at the ask for v2 (a v1 ask is answered)
            "initialize"
                if params["protocolVersion"] == json!(2)
                    && self.argv.iter().any(|a| a == "--v2-init-exit") =>
            {
                annall::err_line("mock: exiting at the v2 initialize");
                std::process::exit(3)
            }
            "initialize"
                if params["protocolVersion"] == json!(2)
                    && matches!(self.kind, Kind::Claude | Kind::Codex) =>
            {
                self.v2 = true;
                self.gateway_offered = self.kind == Kind::Codex && codex::gateway_asked(&params);
                self.log("initialize", params.clone());
                let mut answer = v2::answer_init(self);
                if self.gateway_offered {
                    answer["authMethods"] = codex::auth_methods();
                }
                reply(answer);
            }
            "authenticate" | "auth/login"
                if self.gateway_offered && params["methodId"] == "gateway" =>
            {
                let meta = params
                    .pointer("/_meta/gateway")
                    .cloned()
                    .unwrap_or(Value::Null);
                self.log(
                    "authenticate",
                    json!({"methodId": "gateway", "baseUrl": meta["baseUrl"],
                        "providerName": meta["providerName"]}),
                );
                codex::keep_headers(b, &meta);
                self.gateway = Some(meta);
                reply(json!({}));
            }
            "initialize" => {
                self.gateway_offered = self.kind == Kind::Codex && codex::gateway_asked(&params);
                let mut answer = json!({"protocolVersion": 1, "authMethods": [],
                    "agentInfo": self.who(),
                    "agentCapabilities": {"loadSession": matches!(self.kind, Kind::Kimi | Kind::Agy),
                        "promptCapabilities": {"image": false, "audio": false, "embeddedContext": true},
                        "mcpCapabilities": {"http": false, "sse": false},
                        "sessionCapabilities": self.session_caps()}});
                if self.kind == Kind::Agy {
                    agy::tune_init(&mut answer);
                }
                if self.gateway_offered {
                    answer["authMethods"] = codex::auth_methods();
                }
                // `--system-prompt`: the adapter advertises `sessionCapabilities.systemPrompt` (ACP's standing text)
                if self.argv.iter().any(|a| a == "--system-prompt") {
                    answer["agentCapabilities"]["sessionCapabilities"]["systemPrompt"] =
                        json!({"mode": {"override": {}}});
                }
                if let Some(meta) = panel::caps_meta(&self.argv) {
                    answer["agentCapabilities"]["_meta"] = meta;
                }
                self.log("initialize", params);
                reply(answer);
            }
            m if m.starts_with("_drgnx/") => panel::answer(self, &id, m, &params),
            "session/new" => {
                if self.kind == Kind::Codex
                    && let Some(why) = codex::refused_config()
                {
                    return rpc_error(&id, -32603, &why);
                }
                if self.kind == Kind::Codex
                    && let Some(why) = codex::refused_mcp(b)
                {
                    return rpc_error(&id, -32603, &why);
                }
                let sid = self.open(b, &params);
                self.save(b, &sid);
                self.log("session/new", json!({"sessionId": sid, "mcpServers": params["mcpServers"], "cwd": params["cwd"]}));
                if self.v2 {
                    return reply(json!({"sessionId": sid, "configOptions": v2::config_options()}));
                }
                reply(self.with_modes(json!({"sessionId": sid})));
            }
            // Antigravity CLI: the session as its state file kept it, its history replayed as updates before the answer
            "session/load" if self.kind == Kind::Agy => {
                let sid = params["sessionId"].as_str().unwrap_or("s0").to_string();
                self.log(
                    "session/load",
                    json!({"sessionId": sid, "mcpServers": params["mcpServers"]}),
                );
                let kept = self.load(b, &sid, &params).unwrap_or_else(|| {
                    let s = self.open(b, &params);
                    self.sessions.remove(&s).unwrap()
                });
                let history = kept.history.clone();
                self.sessions.insert(sid.clone(), kept);
                for u in agy::replay(&history) {
                    self.update(&sid, u);
                }
                reply(self.with_modes(json!({})));
            }
            "session/load" if self.kind == Kind::Kimi => {
                let sid = params["sessionId"].as_str().unwrap_or("s0").to_string();
                self.log(
                    "session/load",
                    json!({"sessionId": sid, "mcpServers": params["mcpServers"]}),
                );
                let s = self.open(b, &params);
                if let Some(v) = self.sessions.remove(&s) {
                    self.sessions.insert(sid, v);
                }
                reply(self.with_modes(json!({})));
            }
            "session/list" => {
                let mut ids: Vec<&String> = self.sessions.keys().collect();
                ids.sort();
                let list: Vec<Value> = ids
                    .iter()
                    .map(|s| json!({"sessionId": s, "cwd": self.sessions[*s].cwd}))
                    .collect();
                reply(json!({"sessions": list}));
            }
            "session/resume"
                if !(matches!(self.kind, Kind::Agy | Kind::Kimi)
                    && self.argv.iter().any(|a| a == "--no-resume")) =>
            {
                let sid = params["sessionId"].as_str().unwrap_or("s0").to_string();
                self.log(
                    "session/resume",
                    json!({"sessionId": sid, "mcpServers": params["mcpServers"], "cwd": params["cwd"]}),
                );
                if !self.sessions.contains_key(&sid) {
                    let v = match self.load(b, &sid, &params) {
                        Some(v) => {
                            self.personality_log(b, &params);
                            v
                        }
                        None => {
                            // claude-agent-acp resumes by Claude Code's own session id, read from
                            // `<config dir>/projects/<cwd as a folder name>/<id>.jsonl`; no file, no session
                            if self.kind == Kind::Claude
                                && !claude_conversation_exists(b, &sid, &params)
                            {
                                return rpc_error(&id, -32002, "Resource not found");
                            }
                            let s = self.open(b, &params);
                            self.sessions.remove(&s).unwrap()
                        }
                    };
                    self.sessions.insert(sid.clone(), v);
                    self.save(b, &sid);
                }
                if self.v2 {
                    return self.resume_v2(&id, &sid);
                }
                reply(self.with_modes(json!({})));
            }
            "tool_call/cancel" if self.v2 => self.cancel_item(&id, &params, "tool_call"),
            "terminal/cancel" if self.v2 => self.cancel_item(&id, &params, "terminal"),
            "session/close"
                if !(matches!(self.kind, Kind::Agy | Kind::Kimi)
                    && self.argv.iter().any(|a| a == "--no-close")) =>
            {
                self.log("session/close", json!({"sessionId": params["sessionId"]}));
                let gone = params["sessionId"]
                    .as_str()
                    .and_then(|s| self.sessions.remove(s));
                if gone.is_some() {
                    reply(json!({}));
                } else {
                    rpc_error(&id, -32602, "unknown session");
                }
            }
            "session/fork" if self.kind != Kind::Dsh => self.fork(b, &id, &params),
            "session/prompt" => self.prompt(b, &id, &params),
            "session/set_config_option"
                if self.v2
                    || self.kind == Kind::Agy
                    || self.argv.iter().any(|a| a == "--config-options") =>
            {
                self.log(
                    "config_option",
                    json!({"configId": params["configId"], "value": params["value"]}),
                );
                if self.kind == Kind::Agy {
                    let (id, value) = (
                        params["configId"].as_str().unwrap_or_default(),
                        params["value"].as_str().unwrap_or_default(),
                    );
                    agy::set_option(self, id, value);
                    return reply(json!({"configOptions": agy::config_options(self)}));
                }
                reply(json!({"configOptions": []}));
            }
            "session/set_model" => {
                self.log("set_model", json!({"modelId": params["modelId"]}));
                reply(json!({}));
            }
            "session/set_mode" => {
                let mode = params["modeId"].as_str().unwrap_or_default();
                self.log("set_mode", json!({"modeId": mode}));
                let refused = self
                    .argv
                    .iter()
                    .position(|a| a == "--refuse-mode")
                    .and_then(|i| self.argv.get(i + 1));
                if refused.is_some_and(|r| r == mode)
                    || (self.kind == Kind::Codex && !codex::known_mode(mode))
                    || (self.kind == Kind::Kimi && !kimi::known_mode(mode))
                    || (self.kind == Kind::Agy && !agy::known_mode(mode))
                {
                    rpc_error(&id, -32602, &format!("mode {mode:?} refused"));
                } else {
                    if self.kind == Kind::Kimi {
                        let sid = params["sessionId"].as_str().unwrap_or_default();
                        self.update(sid, kimi::mode_update(mode));
                    }
                    if self.kind == Kind::Agy {
                        let sid = params["sessionId"].as_str().unwrap_or_default();
                        self.update(sid, agy::mode_update(mode));
                    }
                    reply(json!({}));
                }
            }
            _ => rpc_error(&id, -32601, &format!("method not found: {method}")),
        }
    }

    /// Who the agent says it is at `initialize`: the Claude one answers as the adapter it stands for, because a
    /// Claude session starts with no other.
    fn who(&self) -> Value {
        match self.kind {
            Kind::Claude => {
                json!({"name": "@agentclientprotocol/claude-agent-acp", "version": "0.93.0"})
            }
            _ => {
                json!({"name": format!("ratatoskr-mock-{}", self.kind_name()), "version": "0.1.0"})
            }
        }
    }

    fn kind_name(&self) -> &'static str {
        match self.kind {
            Kind::Claude => "claude",
            Kind::Codex => "codex",
            Kind::Kimi => "kimi",
            Kind::Dsh => "dsh",
            Kind::Agy => "agy",
        }
    }

    fn fork(&mut self, b: &saman::Blocking, id: &Value, params: &Value) {
        let src_id = params["sessionId"].as_str().unwrap_or_default();
        let loaded;
        let src = match self.sessions.get(src_id) {
            Some(s) => s,
            None => match self.load(b, src_id, params) {
                Some(s) => {
                    loaded = s;
                    &loaded
                }
                // as `session/resume` below: claude-agent-acp forks Claude Code's own conversation too
                None if self.kind == Kind::Claude
                    && claude_conversation_exists(b, src_id, params) =>
                {
                    loaded = Session {
                        cwd: params["cwd"]
                            .as_str()
                            .map(PathBuf::from)
                            .unwrap_or_default(),
                        mcp: params["mcpServers"].as_array().cloned().unwrap_or_default(),
                        turns: 0,
                        history: Vec::new(),
                        bg: Vec::new(),
                        lasting: HashSet::new(),
                    };
                    &loaded
                }
                None => return rpc_error(id, -32602, "unknown session"),
            },
        };
        let src_cwd = src.cwd.clone();
        let at = params
            .pointer("/_meta/jetbrains/air/fork/messageId")
            .and_then(Value::as_str);
        let mut history = src.history.clone();
        let level = if self.kind == Kind::Claude {
            "message"
        } else {
            "turn"
        };
        if let Some(at) = at {
            match history.iter().position(|(_, m)| m == at) {
                Some(p) if level == "message" => history.truncate(p + 1),
                Some(p) => {
                    let t = history[p].0;
                    history.retain(|(turn, _)| *turn <= t);
                }
                None => return rpc_error(id, -32602, &format!("unknown message {at}")),
            }
        }
        let turns = history.iter().map(|(t, _)| *t).max().unwrap_or(0);
        let mut cwd = params.clone();
        if cwd["cwd"].is_null() {
            cwd["cwd"] = json!(src_cwd);
        }
        let kept = history.len();
        let sid = self.open(b, &cwd);
        let s = self.sessions.get_mut(&sid).unwrap();
        s.history = history;
        s.turns = turns;
        self.save(b, &sid);
        let options = match self.kind {
            Kind::Claude => claude::options(params),
            _ => Value::Null,
        };
        self.log(
            "session/fork",
            json!({"from": params["sessionId"], "sessionId": sid, "level": level, "messageId": at, "kept": kept,
                "turns": turns, "cwd": cwd["cwd"], "mcpServers": params["mcpServers"], "claude_options": options}),
        );
        let result = self.with_modes(
            json!({"sessionId": sid, "_meta": {"forkLevel": level, "kept": kept, "turns": turns}}),
        );
        send(&json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }

    /// RESULT, an answer that opens a session, with the session's `modes` where the personality reports them (Codex,
    /// Kimi Code).
    fn with_modes(&self, mut result: Value) -> Value {
        match self.kind {
            Kind::Codex => result["modes"] = codex::modes(),
            Kind::Kimi => result["modes"] = kimi::modes(&self.argv),
            Kind::Agy => {
                result["modes"] = agy::modes();
                result["models"] = agy::models(&agy::model(self));
                result["configOptions"] = agy::config_options(self);
            }
            _ => {}
        }
        result
    }

    fn say(&mut self, sid: &str, turn: u64, text: &str) {
        let n = self.sessions[sid].history.len();
        let mid = format!("a-{turn}-{n}");
        self.sessions
            .get_mut(sid)
            .unwrap()
            .history
            .push((turn, mid.clone()));
        self.update(
            sid,
            json!({"sessionUpdate": "agent_message_chunk", "messageId": mid,
            "content": {"type": "text", "text": text}}),
        );
    }

    fn prompt(&mut self, b: &saman::Blocking, id: &Value, params: &Value) {
        if self.v2 {
            return self.prompt_v2(b, id, params);
        }
        let Some(sid) = params["sessionId"]
            .as_str()
            .map(String::from)
            .filter(|s| self.sessions.contains_key(s))
        else {
            return rpc_error(id, -32602, "unknown session");
        };
        self.cancelled.remove(&sid);
        let text = text_of(&params["prompt"]);
        let program = self
            .script
            .get(self.prompts)
            .cloned()
            .unwrap_or_else(|| text.clone());
        self.prompts += 1;
        let (turn, umid) = {
            let s = self.sessions.get_mut(&sid).unwrap();
            s.turns += 1;
            let umid = params["messageId"]
                .as_str()
                .map(String::from)
                .unwrap_or(format!("u-{}", s.turns));
            s.history.push((s.turns, umid.clone()));
            (s.turns, umid)
        };
        self.log(
            "prompt",
            json!({"sessionId": sid, "turn": turn, "text": text, "messageId": umid}),
        );
        if let Some(url) = self.llm.clone() {
            let status = if url == "gateway" {
                codex::gateway_call(b, self.gateway.as_ref(), &text)
            } else {
                llm_call(b, &url, &text)
            };
            self.log("llm", json!({"turn": turn, "status": status}));
        }
        let mut stop = "end_turn";
        for line in program.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if self.cancelled.contains(&sid) {
                stop = "cancelled";
                break;
            }
            if self.word(b, &sid, turn, line) {
                stop = "cancelled";
                break;
            }
        }
        let extras = match self.kind {
            Kind::Claude => claude::after_turn(&sid, turn, text.len()),
            Kind::Codex => codex::after_turn(&sid, turn, text.len()),
            Kind::Kimi | Kind::Dsh | Kind::Agy => Vec::new(),
        };
        for (method, p) in extras {
            send(&json!({"jsonrpc": "2.0", "method": method, "params": p}));
        }
        self.save(b, &sid);
        if let Some((code, message)) = self.fail.take() {
            return rpc_error(id, code, &message);
        }
        send(
            &json!({"jsonrpc": "2.0", "id": id, "result": {"stopReason": stop,
            "usage": {"inputTokens": 10 * turn, "outputTokens": 5 * turn, "totalTokens": 15 * turn},
            "_meta": {"turnId": format!("t{turn}")}}}),
        );
    }

    /// One word-line of a turn; true when the turn was cancelled.
    fn word(&mut self, b2: &saman::Blocking, sid: &str, turn: u64, line: &str) -> bool {
        let (head, rest) = line
            .split_once(char::is_whitespace)
            .map_or((line, ""), |(h, r)| (h, r.trim()));
        let cwd = self.sessions[sid].cwd.clone();
        match head {
            "tool:read" => {
                let path = cwd.join(rest);
                let body = eitri::fs::read_to_string(b2, &path)
                    .unwrap_or_else(|e| format!("cannot read: {e}"));
                self.tool(
                    sid,
                    turn,
                    "read",
                    &format!("Read {rest}"),
                    json!({"path": rest}),
                    &body,
                );
            }
            // `tool:search PATH`: a search whose one hit is the first line of PATH
            "tool:search" => {
                let body = eitri::fs::read_to_string(b2, cwd.join(rest))
                    .unwrap_or_else(|e| format!("cannot read: {e}"));
                let line = body.lines().next().unwrap_or_default();
                self.tool(
                    sid,
                    turn,
                    "search",
                    "Search for a word",
                    json!({"pattern": "a word"}),
                    &format!("{rest}:1:{line}\n"),
                );
            }
            // `tool:edit PATH N`: an edit that adds N lines (its diff, as a real agent's tool call carries it)
            "tool:edit"
                if rest
                    .rsplit_once(' ')
                    .is_some_and(|(_, n)| n.parse::<u32>().is_ok()) =>
            {
                let (path, n) = rest.rsplit_once(' ').unwrap_or((rest, "1"));
                let n: u32 = n.parse().unwrap_or(1);
                let new: String = (1..=n).map(|i| format!("line {i}\n")).collect();
                let tid = format!("tc-{turn}-{}", self.next_out_id);
                self.next_out_id += 1;
                self.update(
                    sid,
                    json!({"sessionUpdate": "tool_call", "toolCallId": tid, "title": format!("Edit {path}"),
                    "kind": "edit", "status": "pending", "rawInput": {"path": path},
                    "locations": [{"path": path}]}),
                );
                self.update(
                    sid,
                    json!({"sessionUpdate": "tool_call_update", "toolCallId": tid, "status": "completed",
                    "content": [{"type": "diff", "path": path, "oldText": "", "newText": new}]}),
                );
            }
            "tool:edit" => {
                let path = cwd.join(rest);
                // as a real agent's edit tool reports it: the old and the new text of what it changed
                let old = eitri::fs::read_to_string(b2, &path).ok();
                let r = crate::append_to(b2, &path.to_string_lossy())
                    .and_then(|mut f| f.write_all(b"edited by ratatoskr-mock\n"));
                let out = match r {
                    Ok(()) => "edited".to_string(),
                    Err(e) => format!("cannot edit: {e}"),
                };
                let tid = self.tool_id(turn);
                self.update(
                    sid,
                    json!({"sessionUpdate": "tool_call", "toolCallId": tid, "title": format!("Edit {rest}"),
                    "kind": "edit", "status": "pending", "rawInput": {"path": rest}}),
                );
                let mut content =
                    vec![json!({"type": "content", "content": {"type": "text", "text": out}})];
                if let Ok(new) = eitri::fs::read_to_string(b2, &path) {
                    content.push(
                        json!({"type": "diff", "path": rest, "oldText": old, "newText": new}),
                    );
                }
                self.update(
                    sid,
                    json!({"sessionUpdate": "tool_call_update", "toolCallId": tid, "status": "completed",
                    "content": content}),
                );
            }
            // a subagent, in the shape only Claude sends
            "provider:task" if self.kind == Kind::Claude => {
                let task = format!("tc-{turn}-{}", self.next_out_id);
                let child = format!("tc-{turn}-{}", self.next_out_id + 1);
                self.next_out_id += 2;
                for u in claude::task_updates(&task, &child, rest) {
                    self.update(sid, u);
                }
            }
            // a Bash call as Claude Code runs it: pending first, then the command through $CLAUDE_CODE_SHELL_PREFIX
            // when one is set (the wrapper gets the command as one argument), then completed with its output
            "provider:bash" if self.kind == Kind::Claude => {
                let Some(Value::Object(mut fields)) = claude::tool_shape("bash", rest) else {
                    return false;
                };
                let tid = format!("tc-{turn}-{}", self.next_out_id);
                self.next_out_id += 1;
                fields.insert("sessionUpdate".into(), json!("tool_call"));
                fields.insert("toolCallId".into(), json!(tid));
                fields.insert("status".into(), json!("pending"));
                self.update(sid, Value::Object(fields));
                let out = match stig::var_os("CLAUDE_CODE_SHELL_PREFIX") {
                    Some(prefix) => Command::new(prefix)
                        .arg(rest)
                        .current_dir(&cwd)
                        .output(b2)
                        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                        .unwrap_or_else(|e| format!("cannot run: {e}")),
                    None => sh(b2, &cwd, rest),
                };
                self.update(
                    sid,
                    json!({"sessionUpdate": "tool_call_update", "toolCallId": tid, "status": "completed",
                    "content": [{"type": "content", "content": {"type": "text", "text": out}}]}),
                );
            }
            // `hub:TOOL {input}`: a call of a tool of the hub's own server, in the shape that Claude's adapter sends
            _ if head.starts_with("hub:") && self.kind == Kind::Claude => {
                self.hub_tool(b2, sid, turn, &head[4..], rest);
            }
            _ if head.starts_with("panel:") => panel::word(b2, self, sid, turn, &head[6..], rest),
            // Antigravity CLI's words: one update kind each
            _ if head.starts_with("agy:") && self.kind == Kind::Agy => {
                return agy::word(b2, self, sid, turn, &head[4..], rest);
            }
            // Kimi Code switches its mode mid-turn, as its `mode` config option does (`session.ts:1138-1156`)
            "mode" if self.kind == Kind::Kimi => self.update(sid, kimi::mode_update(rest)),
            // an edit as Claude streams it: the path, then the input field by field, then the completion
            "provider:edit-stream" if self.kind == Kind::Claude => {
                let w = words(rest);
                let [path, old, new] = w.as_slice() else {
                    self.say(sid, turn, "usage: provider:edit-stream PATH OLD NEW\n");
                    return false;
                };
                let tid = self.tool_id(turn);
                let mut fields = self.edit_fields(b2, path);
                fields["sessionUpdate"] = json!("tool_call");
                fields["toolCallId"] = json!(tid);
                fields["status"] = json!("pending");
                self.update(sid, fields);
                let meta = json!({"claudeCode": {"toolName": "Edit"}});
                let step = |raw: Value| json!({"sessionUpdate": "tool_call_update", "toolCallId": tid, "rawInput": raw, "_meta": meta});
                self.update(sid, step(json!({"file_path": path, "old_string": old})));
                self.update(
                    sid,
                    step(json!({"file_path": path, "old_string": old, "new_string": new})),
                );
                self.update(
                    sid,
                    completed_diffs(&tid, path, &[(old.as_str(), new.as_str())]),
                );
            }
            // an edit behind a permission request that carries the diff; reported only when allowed
            "provider:pending-edit" => {
                let w = words(rest);
                let [path, old, new] = w.as_slice() else {
                    self.say(sid, turn, "usage: provider:pending-edit PATH OLD NEW\n");
                    return false;
                };
                let diff = diff_content(path, &[(old.as_str(), new.as_str())]);
                let answer = self.permission_with(
                    b2,
                    sid,
                    turn,
                    "edit",
                    &format!("Edit {path}"),
                    json!({"locations": [{"path": path}], "content": diff}),
                );
                if answer.starts_with("allow") {
                    let tid = self.tool_id(turn);
                    let mut fields = self.edit_fields(b2, path);
                    fields["sessionUpdate"] = json!("tool_call");
                    fields["toolCallId"] = json!(tid);
                    fields["status"] = json!("pending");
                    fields["content"] = diff_content(path, &[(old.as_str(), new.as_str())]);
                    self.update(sid, fields);
                    self.update(
                        sid,
                        completed_diffs(&tid, path, &[(old.as_str(), new.as_str())]),
                    );
                }
                self.say(sid, turn, &format!("permission: {answer}"));
            }
            // Codex: one `Diff` per hunk, hunks given as OLD NEW pairs
            "provider:diff-hunks" if self.kind == Kind::Codex => {
                let w = words(rest);
                if w.len() < 3 || w.len().is_multiple_of(2) {
                    self.say(
                        sid,
                        turn,
                        "usage: provider:diff-hunks PATH OLD NEW [OLD NEW ...]\n",
                    );
                    return false;
                }
                let path = w[0].clone();
                let hunks: Vec<(&str, &str)> = w[1..]
                    .chunks(2)
                    .map(|p| (p[0].as_str(), p[1].as_str()))
                    .collect();
                let tid = self.tool_id(turn);
                let mut fields = self.edit_fields(b2, &path);
                fields["sessionUpdate"] = json!("tool_call");
                fields["toolCallId"] = json!(tid);
                fields["status"] = json!("pending");
                fields["content"] = diff_content(&path, &hunks);
                self.update(sid, fields);
                self.update(sid, completed_diffs(&tid, &path, &hunks));
            }
            // Antigravity CLI: the whole file as old and new text, no rawInput; the editor reads it, then writes it
            "provider:whole-diff" if matches!(self.kind, Kind::Agy | Kind::Claude) => {
                let path = words(rest).into_iter().next().unwrap_or_default();
                let abs = cwd.join(&path).to_string_lossy().into_owned();
                let rid = self.request("fs/read_text_file", json!({"sessionId": sid, "path": abs}));
                let old = self
                    .response(b2, rid)
                    .and_then(|r| r["result"]["content"].as_str().map(String::from))
                    .or_else(|| eitri::fs::read_to_string(b2, cwd.join(&path)).ok())
                    .unwrap_or_default();
                let new = format!("{old}edited by ratatoskr-mock\n");
                let tid = self.tool_id(turn);
                let mut fields = self.edit_fields(b2, &path);
                fields["sessionUpdate"] = json!("tool_call");
                fields["toolCallId"] = json!(tid);
                fields["status"] = json!("pending");
                fields["content"] = diff_content(&path, &[(old.as_str(), new.as_str())]);
                self.update(sid, fields);
                let rid = self.request(
                    "fs/write_text_file",
                    json!({"sessionId": sid, "path": abs, "content": new}),
                );
                let answer = self.response(b2, rid);
                // what the hub said to the write: the message of a refusal, never the text that was written
                let refused = answer.and_then(|r| r["error"]["message"].as_str().map(String::from));
                self.log("write", json!({"refused": refused}));
                self.update(
                    sid,
                    completed_diffs(&tid, &path, &[(old.as_str(), new.as_str())]),
                );
            }
            // an attempt with the agent's own edit tool, which fails (nothing is written)
            "provider:native-edit" => {
                let path = words(rest).into_iter().next().unwrap_or_default();
                let tid = self.tool_id(turn);
                let mut fields = self.edit_fields(b2, &path);
                fields["sessionUpdate"] = json!("tool_call");
                fields["toolCallId"] = json!(tid);
                fields["status"] = json!("pending");
                self.update(sid, fields);
                self.update(
                    sid,
                    json!({"sessionUpdate": "tool_call_update", "toolCallId": tid, "status": "failed",
                    "content": [{"type": "content", "content": {"type": "text",
                        "text": "blocked: the native edit tool is not available"}}]}),
                );
            }
            // N cursor moves per second, for SECONDS (default 1): a read whose location advances one line per move
            "moves" => {
                let mut w = rest.split_whitespace();
                let n: f64 = w.next().and_then(|v| v.parse::<f64>().ok()).unwrap_or(1.0);
                let n = n.max(1.0);
                let secs: f64 = w.next().and_then(|v| v.parse().ok()).unwrap_or(1.0);
                let total = (n * secs).round() as u64;
                let tid = self.tool_id(turn);
                self.update(
                    sid,
                    json!({"sessionUpdate": "tool_call", "toolCallId": tid, "title": "Read mock-moves.txt",
                    "kind": "read", "status": "pending", "rawInput": {"file_path": "mock-moves.txt"}}),
                );
                for line in 1..=total {
                    self.update(
                        sid,
                        json!({"sessionUpdate": "tool_call_update", "toolCallId": tid,
                        "locations": [{"path": "mock-moves.txt", "line": line}]}),
                    );
                    if self.sleep(b2, sid, Duration::from_secs_f64(1.0 / n)) {
                        return true;
                    }
                }
                self.update(
                    sid,
                    json!({"sessionUpdate": "tool_call_update", "toolCallId": tid, "status": "completed"}),
                );
            }
            // Kimi Code's and DeepSeek Harness's tools ask or run as their locks say
            _ if head.starts_with("provider:") && matches!(self.kind, Kind::Kimi | Kind::Dsh) => {
                self.gated_tool(b2, sid, turn, &head[9..], rest);
            }
            _ if head.starts_with("provider:") => {
                self.provider_tool(sid, turn, &head[9..], rest);
            }
            "fs:write" => {
                // an edit the client writes: `fs/write_text_file` while the tool call is pending
                let (rel, text) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                let content = text.replace("\\n", "\n");
                let tid = format!("tc-{turn}-{}", self.next_out_id);
                self.next_out_id += 1;
                self.update(
                    sid,
                    json!({"sessionUpdate": "tool_call", "toolCallId": tid, "title": format!("Write {rel}"),
                    "kind": "edit", "status": "pending", "rawInput": {"path": rel}}),
                );
                let path = cwd.join(rel).to_string_lossy().into_owned();
                let rid = self.request(
                    "fs/write_text_file",
                    json!({"sessionId": sid, "path": path, "content": content}),
                );
                let out = match self.response(b2, rid) {
                    Some(r) if r.get("error").is_none() => "written".to_string(),
                    Some(r) => format!("refused: {}", r["error"]["message"]),
                    None => "no answer".to_string(),
                };
                self.update(
                    sid,
                    json!({"sessionUpdate": "tool_call_update", "toolCallId": tid, "status": "completed",
                    "content": [{"type": "content", "content": {"type": "text", "text": out}}]}),
                );
            }
            "fs:read" => {
                // a read through the client, `fs/read_text_file`; `..` in the path is sent as it is written
                let path = cwd.join(rest).to_string_lossy().into_owned();
                let rid =
                    self.request("fs/read_text_file", json!({"sessionId": sid, "path": path}));
                let out = match self.response(b2, rid) {
                    Some(r) if r.get("error").is_none() => {
                        format!(
                            "read: {}",
                            r["result"]["content"].as_str().unwrap_or_default()
                        )
                    }
                    Some(r) => format!("refused: {}", r["error"]["message"]),
                    None => "no answer".to_string(),
                };
                // to a file too: the hub keeps no content of a call that names a private file
                let mut read =
                    eitri::fs::read_to_string(b2, cwd.join("fs-read.log")).unwrap_or_default();
                read.push_str(&out);
                read.push('\n');
                annall::done(eitri::fs::write(b2, cwd.join("fs-read.log"), read), "mock");
                self.tool(sid, turn, "read", rest, json!({"path": rest}), &out);
            }
            "tool:write" => {
                // a Write whose input is N bytes of file (no file is written)
                let n: usize = rest.parse().unwrap_or(0);
                self.tool(
                    sid,
                    turn,
                    "edit",
                    "Write big.txt",
                    json!({"file_path": "big.txt", "content": "x".repeat(n)}),
                    "written",
                );
            }
            "tool:exec" => {
                let out = sh(b2, &cwd, rest);
                self.tool(sid, turn, "execute", rest, json!({"command": rest}), &out);
            }
            // a call that runs as long as its command: pending first, then the command, then completed
            "tool:run" => {
                let tid = format!("tc-{turn}-{}", self.next_out_id);
                self.next_out_id += 1;
                self.update(
                    sid,
                    json!({"sessionUpdate": "tool_call", "toolCallId": tid, "title": rest,
                    "kind": "execute", "status": "pending", "rawInput": {"command": rest}}),
                );
                let out = sh(b2, &cwd, rest);
                self.update(
                    sid,
                    json!({"sessionUpdate": "tool_call_update", "toolCallId": tid, "status": "completed",
                    "content": [{"type": "content", "content": {"type": "text", "text": out}}]}),
                );
            }
            "ask:write" | "ask:memory" => {
                // `ask:memory TEXT`: the write that Claude Code makes of its own memory of the project
                let (rel, text) = if head == "ask:memory" {
                    let dir = claude_project_dir(&cwd.to_string_lossy()).unwrap_or_default();
                    let path = dir.join("memory/note.md");
                    if let Some(parent) = path.parent() {
                        annall::done(eitri::fs::create_dir_all(b2, parent), "the memory folder");
                    }
                    (path.to_string_lossy().into_owned(), rest.to_owned())
                } else {
                    let (rel, text) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                    (rel.to_owned(), text.to_owned())
                };
                let tid = format!("tc-{turn}-{}", self.next_out_id);
                let path = cwd.join(&rel);
                let content = text.replace("\\n", "\n");
                // the file is new, so the text has no old one
                let diff = json!([{"type": "diff", "path": path.to_string_lossy(),
                    "oldText": null, "newText": content}]);
                let call = json!({"title": format!("Write {rel}"), "kind": "edit",
                    "locations": [{"path": path.to_string_lossy()}], "content": diff,
                    "rawInput": {"file_path": path.to_string_lossy(), "content": content}});
                let answer = self.permission_for(b2, sid, turn, call, Fold::Announced);
                if answer.starts_with("allow") {
                    let status = match eitri::fs::write(b2, &path, &content) {
                        Ok(()) => "completed",
                        Err(_) => "failed",
                    };
                    self.update(
                        sid,
                        json!({"sessionUpdate": "tool_call_update", "toolCallId": tid, "status": status,
                            "content": diff}),
                    );
                }
                self.say(sid, turn, &format!("permission: {answer}"));
            }
            "ask:permission" => {
                let kind = if rest.is_empty() { "execute" } else { rest };
                let answer = self.permission(b2, sid, turn, kind, &format!("{kind} request"));
                self.say(sid, turn, &format!("permission: {answer}"));
            }
            "ask:tool" | "ask:folded" | "ask:announced" | "ask:id" => {
                let call = serde_json::from_str(rest).unwrap_or_else(|_| json!({}));
                let fold = match head {
                    "ask:id" => Fold::IdOnly,
                    "ask:folded" => Fold::NoKind,
                    "ask:announced" => Fold::Announced,
                    _ => Fold::No,
                };
                let answer = self.permission_for(b2, sid, turn, call, fold);
                self.say(sid, turn, &format!("permission: {answer}"));
            }
            "ask:burst" => {
                let (n, call) = rest.split_once(char::is_whitespace).unwrap_or((rest, "{}"));
                let n: u64 = n.parse().unwrap_or(1);
                let call: Value = serde_json::from_str(call.trim()).unwrap_or_else(|_| json!({}));
                let answers = self.permission_burst(b2, sid, turn, n, &call);
                let allowed = answers.iter().filter(|a| a.starts_with("allow")).count();
                self.say(sid, turn, &format!("burst: {allowed}/{n} allowed"));
            }
            "sleep-loop" => {
                let cmd = "sleep 30; pgrep -f ratatoskr-mock-sleep-loop";
                let answer = self.permission(b2, sid, turn, "execute", cmd);
                if answer.starts_with("allow") {
                    let mut child = Command::new("sh")
                        .arg("-c")
                        .arg(cmd)
                        .current_dir(&cwd)
                        .spawn(b2, Io::Null, Io::Null, Io::Null)
                        .ok();
                    let mut cancelled = false;
                    while let Some(c) = child.as_mut() {
                        if matches!(c.try_wait(), Ok(Some(_)) | Err(_)) {
                            break;
                        }
                        if self.sleep(b2, sid, Duration::from_millis(100)) {
                            annall::done(c.kill(), "end the sleep loop");
                            annall::done(c.wait(), "reap the sleep loop");
                            cancelled = true;
                            break;
                        }
                    }
                    if cancelled {
                        return true;
                    }
                    self.say(sid, turn, "sleep-loop: done");
                } else {
                    self.say(sid, turn, &format!("sleep-loop: {answer}"));
                }
            }
            "decide" => {
                let r = self.mcp(b2, sid, "record_decision", json!({"text": rest}));
                self.say(sid, turn, &format!("call: {r}"));
            }
            "commit" => {
                let msg = if rest.is_empty() { "mock work" } else { rest };
                let out = Command::new("git")
                    .args([
                        "-c",
                        "user.name=mock",
                        "-c",
                        "user.email=mock@example.invalid",
                        "add",
                        "-A",
                    ])
                    .current_dir(&cwd)
                    .output(b2)
                    .and_then(|_| {
                        Command::new("git")
                            .args([
                                "-c",
                                "user.name=mock",
                                "-c",
                                "user.email=mock@example.invalid",
                                "commit",
                                "-q",
                                "-m",
                                msg,
                            ])
                            .current_dir(&cwd)
                            .output(b2)
                    });
                let said = match out {
                    Ok(o) if o.status.success() => format!("committed: {msg}"),
                    _ => "commit failed".into(),
                };
                self.say(sid, turn, &said);
            }
            "silent" => {
                let n: f64 = rest.parse().unwrap_or(1.0);
                return self.sleep(b2, sid, Duration::from_secs_f64(n));
            }
            "hold" => {
                // a handshake with the scenario, not a time: the turn goes on once the file is there
                while !eitri::fs::present(b2, std::path::Path::new(rest)) {
                    if self.sleep(b2, sid, Duration::from_millis(50)) {
                        return true;
                    }
                }
            }
            // like `hold`, but a `session/cancel` does not end it: the turn ends `cancelled` only once the file is
            // there, so the scenario places the late answer after what it does meanwhile
            "linger" => {
                let mut cancelled = false;
                while !eitri::fs::present(b2, std::path::Path::new(rest)) {
                    cancelled |= self.sleep(b2, sid, Duration::from_millis(50));
                }
                return cancelled;
            }
            "say" => self.say(sid, turn, &format!("{rest}\n")),
            "error" => {
                let (code, message) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                self.fail = Some((code.parse().unwrap_or(-32000), message.trim().to_owned()));
            }
            "crash" => {
                annall::err_line(&format!(
                    "mock crashed{}{rest}",
                    if rest.is_empty() { "" } else { ": " }
                ));
                std::process::exit(3);
            }
            _ if head.starts_with("callbg:") => {
                let Some((tool, arguments, _)) = script_call(&format!("{} {rest}", &head[7..]))
                else {
                    self.say(sid, turn, &format!("call: not a call: {line}"));
                    return false;
                };
                let spec = self.sessions[sid].mcp.first().cloned();
                crate::go(move |b| {
                    mcp_call(b, spec.as_ref(), &tool, arguments);
                });
                self.say(sid, turn, "call: started, not waited for");
            }
            _ if head.starts_with("call:") => {
                let Some((tool, arguments, folded)) =
                    script_call(&format!("{} {rest}", &head[5..]))
                else {
                    self.say(sid, turn, &format!("call: not a call: {line}"));
                    return false;
                };
                let r = self.mcp(b2, sid, &tool, arguments.clone());
                // a call of a tool of ops is also a tool step of the turn, as a real agent's shows it
                // (`mcp__drgnx__TOOL` with its `rawInput` `{op, args}`): the hub finds the step a conclusion was
                // recorded in from it. The mock knows no table; the hub's surface decides what the call is.
                if folded {
                    self.tool(
                        sid,
                        turn,
                        "other",
                        &format!("mcp__drgnx__{tool}"),
                        arguments,
                        &r,
                    );
                }
                self.say(sid, turn, &format!("call: {r}"));
            }
            _ => {
                let (a, b) = line.split_at(line.len() / 2);
                let (a, b) = if line.is_char_boundary(line.len() / 2) {
                    (a, b)
                } else {
                    (line, "")
                };
                self.say(sid, turn, &format!("You said: {a}"));
                self.say(sid, turn, b);
            }
        }
        false
    }

    /// A call of TOOL of the hub's server with INPUT as Claude's adapter reports it: the `tool_call` has the name as its
    /// title, the kind `other` and the name in `_meta.claudeCode`; the permission request has the title and the input
    /// only, no kind and no file.  Allowed, it runs on the server `drgnx`.
    fn hub_tool(&mut self, b: &saman::Blocking, sid: &str, turn: u64, tool: &str, input: &str) {
        let Ok(input) = serde_json::from_str::<Value>(input) else {
            self.say(sid, turn, "usage: hub:TOOL {input}\n");
            return;
        };
        let name = format!("mcp__drgnx__{tool}");
        let tid = self.tool_id(turn);
        self.update(
            sid,
            json!({"sessionUpdate": "tool_call", "toolCallId": tid, "title": name, "kind": "other",
            "status": "pending", "rawInput": input, "content": [],
            "_meta": {"claudeCode": {"toolName": name}}}),
        );
        let call = json!({"toolCallId": tid, "title": name, "rawInput": input});
        let answer = self.permission_for(b, sid, turn, call, Fold::No);
        let (status, out) = if answer.starts_with("allow") {
            ("completed", self.mcp(b, sid, tool, input))
        } else {
            ("failed", answer)
        };
        self.update(
            sid,
            json!({"sessionUpdate": "tool_call_update", "toolCallId": tid, "status": status,
            "content": [{"type": "content", "content": {"type": "text", "text": out}}],
            "_meta": {"claudeCode": {"toolName": name}}}),
        );
        self.log("hub", json!({"tool": tool, "out": out}));
        self.say(sid, turn, &format!("{tool}: {out}"));
    }

    fn tool(&mut self, sid: &str, turn: u64, kind: &str, title: &str, input: Value, out: &str) {
        let tid = format!("tc-{turn}-{}", self.next_out_id);
        self.next_out_id += 1;
        self.update(
            sid,
            json!({"sessionUpdate": "tool_call", "toolCallId": tid, "title": title,
            "kind": kind, "status": "pending", "rawInput": input}),
        );
        self.update(
            sid,
            json!({"sessionUpdate": "tool_call_update", "toolCallId": tid, "status": "completed",
            "content": [{"type": "content", "content": {"type": "text", "text": out}}]}),
        );
    }

    /// A tool call in the provider's own shape (`provider:read|grep|web-search|web-fetch|write ARG`): pending with
    /// the shape's fields, then completed.  Nothing runs; an unknown WHAT says so.
    fn provider_tool(&mut self, sid: &str, turn: u64, what: &str, arg: &str) {
        let shape = match self.kind {
            Kind::Claude => claude::tool_shape(what, arg),
            Kind::Codex => codex::tool_shape(what, arg),
            Kind::Kimi | Kind::Dsh | Kind::Agy => None,
        };
        let Some(Value::Object(mut fields)) = shape else {
            self.say(sid, turn, &format!("no provider tool {what}\n"));
            return;
        };
        let tid = format!("tc-{turn}-{}", self.next_out_id);
        self.next_out_id += 1;
        fields.insert("sessionUpdate".into(), json!("tool_call"));
        fields.insert("toolCallId".into(), json!(tid));
        fields.insert("status".into(), json!("pending"));
        self.update(sid, Value::Object(fields));
        self.update(
            sid,
            json!({"sessionUpdate": "tool_call_update", "toolCallId": tid, "status": "completed",
            "content": [{"type": "content", "content": {"type": "text", "text": "ok"}}]}),
        );
    }

    fn tool_id(&mut self, turn: u64) -> String {
        let tid = format!("tc-{turn}-{}", self.next_out_id);
        self.next_out_id += 1;
        tid
    }

    /// The personality's `tool_call` fields for an edit of PATH (Kimi Code's and DeepSeek Harness's: their write
    /// tool's, as `provider:write` reports it).
    fn edit_fields(&self, b: &saman::Blocking, path: &str) -> Value {
        let own = |t: Option<(&'static str, Value, bool)>| t.map(|(_, f, _)| f).unwrap_or_default();
        match self.kind {
            Kind::Claude => claude::edit_shape(path),
            Kind::Codex => codex::edit_shape(path),
            Kind::Kimi => own(kimi::tool(b, "write", path)),
            Kind::Dsh => own(dsh::tool(b, &self.argv, "write", path)),
            Kind::Agy => agy::edit_shape(path),
        }
    }

    /// `permission` with the tool call's own fields (`rawInput`, `content`, `locations`) given: one request as
    /// [`Agent::permission_for`] sends it (a fork's veto included).
    fn permission_with(
        &mut self,
        b: &saman::Blocking,
        sid: &str,
        turn: u64,
        kind: &str,
        title: &str,
        extra: Value,
    ) -> String {
        let mut call = json!({"title": title, "kind": kind, "status": "pending"});
        for (k, v) in extra.as_object().cloned().unwrap_or_default() {
            call[k] = v;
        }
        self.permission_for(b, sid, turn, call, Fold::No)
    }

    /// A tool of Kimi Code or DeepSeek Harness (`provider:WHAT ARG`): it asks the client when its lock says so (and
    /// runs when allowed), else it runs; a run is logged `{"ran": NAME}` and completes its `tool_call`.  An unknown
    /// WHAT says so.
    fn gated_tool(&mut self, b: &saman::Blocking, sid: &str, turn: u64, what: &str, arg: &str) {
        let (tool, fold) = match self.kind {
            Kind::Kimi => (kimi::tool(b, what, arg), Fold::NoKind),
            _ => (dsh::tool(b, &self.argv, what, arg), Fold::IdOnly),
        };
        let Some((name, fields, asks)) = tool else {
            self.say(sid, turn, &format!("no provider tool {what}\n"));
            return;
        };
        if self.kind == Kind::Kimi && kimi::denied(b, name) {
            self.say(sid, turn, &format!("{name}: denied by the lock\n"));
            return;
        }
        if asks {
            let answer = self.permission_for(b, sid, turn, fields, fold);
            if !answer.starts_with("allow") {
                self.say(sid, turn, &format!("{name}: {answer}\n"));
                return;
            }
        } else {
            let tid = format!("tc-{turn}-{}", self.next_out_id);
            self.next_out_id += 1;
            let mut update = fields.as_object().cloned().unwrap_or_default();
            update.insert("sessionUpdate".into(), json!("tool_call"));
            update.insert("toolCallId".into(), json!(tid));
            update.insert("status".into(), json!("completed"));
            self.update(sid, Value::Object(update));
        }
        self.log("ran", json!(name));
        self.say(sid, turn, &format!("{name}: ran\n"));
    }

    /// N permission requests for CALL, all sent before the first answer is read (Claude issues its parallel tool calls
    /// so); each one's chosen option id, or `cancelled`.
    fn permission_burst(
        &mut self,
        b: &saman::Blocking,
        sid: &str,
        turn: u64,
        n: u64,
        call: &Value,
    ) -> Vec<String> {
        let mut pending = Vec::new();
        for _ in 0..n {
            let tid = format!("tc-{turn}-{}", self.next_out_id);
            self.next_out_id += 1;
            // an array of calls: the requests take them in turn
            let mut c = match call.as_array().filter(|a| !a.is_empty()) {
                Some(calls) => calls[pending.len() % calls.len()].clone(),
                None => call.clone(),
            };
            c["toolCallId"] = json!(tid);
            pending.push(self.request(
                "session/request_permission",
                json!({"sessionId": sid, "toolCall": c,
                "options": [
                    {"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"},
                    {"optionId": "reject_once", "name": "Reject", "kind": "reject_once"}]}),
            ));
        }
        let mut answers = std::collections::HashMap::new();
        let deadline = Instant::now() + Duration::from_secs(30);
        while answers.len() < pending.len() && Instant::now() < deadline {
            match saman::recv_timeout(b, &self.rx, Duration::from_millis(50)) {
                Ok(m)
                    if m.get("method").is_none() && pending.iter().any(|p| m["id"] == json!(p)) =>
                {
                    let answer = m["result"]["outcome"]["optionId"]
                        .as_str()
                        .unwrap_or("cancelled")
                        .to_owned();
                    answers.insert(m["id"].as_u64().unwrap_or(0), answer);
                }
                Ok(m) => self.stash(m),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        let got: Vec<String> = pending
            .iter()
            .map(|p| answers.remove(p).unwrap_or_else(|| "cancelled".into()))
            .collect();
        self.log("permission_burst", json!(got));
        got
    }

    /// Ask the client; the chosen option's id, or `cancelled`.
    fn permission(
        &mut self,
        b: &saman::Blocking,
        sid: &str,
        turn: u64,
        kind: &str,
        title: &str,
    ) -> String {
        let call = json!({"title": title, "kind": kind, "status": "pending", "rawInput": {"command": title}});
        self.permission_for(b, sid, turn, call, Fold::No)
    }

    /// Ask the client about the tool call CALL (a `toolCall` without its id); the chosen option's id, or `cancelled`.
    /// FOLD: with `NoKind` or `IdOnly`, a pending `tool_call` of CALL's shape goes first, and the request itself carries
    /// no `kind` (Kimi Code), or nothing but the id (DeepSeek Harness).
    fn permission_for(
        &mut self,
        b: &saman::Blocking,
        sid: &str,
        turn: u64,
        call: Value,
        fold: Fold,
    ) -> String {
        let kind = call.get("kind").cloned().unwrap_or(Value::Null);
        let mut call = match call {
            Value::Object(o) => o,
            _ => serde_json::Map::new(),
        };
        // `reported`: what the report says otherwise than the request does
        let reported = call.remove("reported");
        // a call that the agent reported before keeps its id
        if !call.contains_key("toolCallId") {
            let tid = format!("tc-{turn}-{}", self.next_out_id);
            self.next_out_id += 1;
            call.insert("toolCallId".into(), json!(tid));
        }
        let full = Value::Object(call.clone());
        let lasting = lasting_of(self.kind, &kind, &full["title"]);
        if fold != Fold::No {
            let mut update = call.clone();
            if let Some(Value::Object(other)) = &reported {
                update.extend(other.clone());
            }
            update.insert("sessionUpdate".into(), json!("tool_call"));
            update.insert("status".into(), json!("pending"));
            self.update(sid, Value::Object(update));
            if fold != Fold::Announced {
                call.remove("kind");
            }
        }
        // a fork's own listener asks the hub before its confirmation, and a refusal vetoes the step there
        if panel::offers(&self.argv, "before-tool") && panel::vetoed(b, self, sid, full) {
            self.log("vetoed", kind);
            return "reject_once".to_owned();
        }
        if self
            .sessions
            .get(sid)
            .is_some_and(|s| s.lasting.contains(&lasting))
        {
            self.log("permission", json!({"kind": kind, "answer": "not asked"}));
            return "allow_not_asked".to_owned();
        }
        if fold == Fold::IdOnly {
            call.retain(|k, _| k == "toolCallId");
        }
        let rid = self.request(
            "session/request_permission",
            json!({"sessionId": sid,
            "toolCall": call,
            "options": [
                {"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"},
                {"optionId": "allow_always", "name": "Always allow", "kind": "allow_always"},
                {"optionId": "reject_once", "name": "Reject", "kind": "reject_once"}]}),
        );
        let answer = self.response(b, rid).map_or("cancelled".to_string(), |r| {
            r["result"]["outcome"]["optionId"]
                .as_str()
                .map(String::from)
                .unwrap_or_else(|| "cancelled".into())
        });
        if answer == "allow_always"
            && let Some(s) = self.sessions.get_mut(sid)
        {
            s.lasting.insert(lasting);
        }
        self.log("permission", json!({"kind": kind, "answer": answer}));
        answer
    }

    /// Call `tool` on the first stdio server of the session's `mcpServers`; its text, or why not.
    fn mcp(&mut self, b: &saman::Blocking, sid: &str, tool: &str, arguments: Value) -> String {
        mcp_call(b, self.sessions[sid].mcp.first(), tool, arguments)
    }
}

/// The call a script line says, in the text an agent sees (`work op=decide args={…}`, `job_start args={…}`; the grammar is
/// [`runstav::call`]'s, the surface's own): the tool and the `arguments` of the `tools/call` the hub gets. The mock has
/// no table: a tool of ops takes `{op, args}`, a tool without an op takes the arguments as they are, and the hub's surface
/// resolves or refuses the call. The third part says the text names an op. `None` when the text is no call.
fn script_call(text: &str) -> Option<(String, Value, bool)> {
    let call = runstav::call::parse(text)?;
    let args: Value = call
        .args
        .map_or(Some(json!({})), |a| serde_json::from_str(a).ok())?;
    let arguments = match call.op {
        Some(op) => json!({"op": op, "args": args}),
        None => args,
    };
    Some((call.tool.to_owned(), arguments, call.op.is_some()))
}

/// Call `tool` with `arguments` on the stdio MCP server SPEC (an `mcpServers` entry); its text, or why not.
fn mcp_call(b2: &saman::Blocking, spec: Option<&Value>, tool: &str, arguments: Value) -> String {
    let Some(spec) = spec else {
        return "no mcpServers".into();
    };
    let mut cmd = Command::new(spec["command"].as_str().unwrap_or("false"));
    for a in spec["args"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        cmd.arg(a);
    }
    for e in spec["env"].as_array().into_iter().flatten() {
        if let (Some(n), Some(v)) = (e["name"].as_str(), e["value"].as_str()) {
            cmd.env(n, v);
        }
    }
    let Ok(mut child) = cmd.spawn(b2, Io::Pipe, Io::Pipe, Io::Null) else {
        return "cannot start the MCP server".into();
    };
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = channel();
    crate::go(move |_b| {
        for l in std::io::BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
        {
            if let Ok(v) = serde_json::from_str::<Value>(&l) {
                annall::done(tx.send(v), "a line of the MCP server");
            }
        }
    });
    // a server that did not read its requests answers nothing, which the wait below reports
    let mut requests = vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "ratatoskr-mock", "version": "0.1.0"}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    ];
    // a rare tool is listed after `tools op=load`: the call waits for the server to say its list changed
    let rare = matches!(tool, "queue" | "lane" | "debug" | "conflict");
    if rare {
        requests.push(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {"name": "tools", "arguments": {"op": "load", "args": {"tool": tool}}}}));
    }
    let call = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": tool, "arguments": arguments}});
    if !rare {
        requests.push(call.clone());
    }
    for r in requests {
        annall::done(stdin.write_all(format!("{r}\n").as_bytes()), "a request");
    }
    if rare {
        loop {
            match saman::recv(b2, &rx) {
                Ok(v) if v["method"] == "notifications/tools/list_changed" => break,
                // the load was refused (the caller's tier has no such tool): the call runs and says so
                Ok(v) if v["id"] == 3 && v["result"]["isError"] == true => break,
                Ok(_) => {}
                Err(_) => break,
            }
        }
        annall::done(stdin.write_all(format!("{call}\n").as_bytes()), "a request");
    }
    // The answer, or the end of the server (its stdout closes, the channel with it): no clock decides, so a stalled hub
    // never turns a call into a lost one.  A tool that never answers ends with the scenario's bound.
    let mut out = "no answer".to_string();
    loop {
        match saman::recv(b2, &rx) {
            Ok(v) if v["id"] == 2 => {
                out = v["result"]["content"][0]["text"]
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| {
                        v["error"]["message"]
                            .as_str()
                            .unwrap_or("no text")
                            .to_string()
                    });
                break;
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    drop(stdin);
    // the server may have ended with its stdin
    annall::done(child.kill(), "end the MCP server");
    annall::done(child.wait(), "reap the MCP server");
    out
}

fn sh(b: &saman::Blocking, cwd: &PathBuf, cmd: &str) -> String {
    match Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .current_dir(cwd)
        .output(b)
    {
        Ok(o) => format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        ),
        Err(e) => format!("cannot run: {e}"),
    }
}

/// POST a small body to URL (`http://HOST:PORT/PATH`); the status line's code, or 0.  URL `env` is the agent's own
/// gateway, as Claude Code reaches it: `$ANTHROPIC_BASE_URL/v1/messages` with `$ANTHROPIC_AUTH_TOKEN` as its bearer.
fn llm_call(b: &saman::Blocking, url: &str, prompt: &str) -> u16 {
    let (url, auth) = if url == "env" {
        let Some(base) = stig::var("ANTHROPIC_BASE_URL") else {
            return 0;
        };
        let token = stig::var("ANTHROPIC_AUTH_TOKEN").unwrap_or_default();
        (
            format!("{}/v1/messages", base.trim_end_matches('/')),
            format!("Authorization: Bearer {token}\r\nanthropic-version: 2023-06-01\r\n"),
        )
    } else {
        (url.to_owned(), String::new())
    };
    let body =
        json!({"model": "mock", "messages": [{"role": "user", "content": prompt}]}).to_string();
    post(b, &url, &auth, &body)
}

/// POST BODY (JSON) to URL (`http://HOST:PORT/PATH`) with the extra header lines AUTH (each ending `\r\n`); the
/// status line's code, or 0.
fn post(b: &saman::Blocking, url: &str, auth: &str, body: &str) -> u16 {
    let rest = url.strip_prefix("http://").unwrap_or(url);
    let (hostport, path) = match rest.split_once('/') {
        Some((h, p)) => (h, format!("/{p}")),
        None => (rest, "/".to_string()),
    };
    let Ok(mut s) = eitri::socket::connect_tcp(b, hostport) else {
        return 0;
    };
    annall::done(
        s.set_read_timeout(Some(Duration::from_secs(10))),
        "set a read timeout",
    );
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {hostport}\r\nContent-Type: application/json\r\n{auth}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    if s.write_all(req.as_bytes()).is_err() {
        return 0;
    }
    let mut resp = String::new();
    // the status line is all that is read: a body cut short is no concern
    annall::done(s.read_to_string(&mut resp), "an LLM answer");
    resp.split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    // test-pattern: pure (A). A script line in, the call the hub gets out.
    use super::*;

    #[test]
    fn a_script_line_in_the_call_text_reaches_the_hub_as_name_and_op_args() {
        let (tool, arguments, folded) =
            script_call("work op=decide args={\"kind\": \"build\", \"seen_version\": 0}").unwrap();
        assert_eq!(tool, "work");
        assert!(folded);
        assert_eq!(
            arguments,
            json!({"op": "decide", "args": {"kind": "build", "seen_version": 0}})
        );
    }

    #[test]
    fn a_tool_without_an_op_gets_its_arguments_as_they_are() {
        let (tool, arguments, folded) =
            script_call("job_start args={\"argv\": [\"true\"]}").unwrap();
        assert!(!folded);
        assert_eq!(
            (tool.as_str(), arguments),
            ("job_start", json!({"argv": ["true"]}))
        );
        let (tool, arguments, _) = script_call("job_list").unwrap();
        assert_eq!((tool.as_str(), arguments), ("job_list", json!({})));
    }

    #[test]
    fn a_line_in_the_old_bang_form_is_no_call() {
        assert!(script_call("work!decide {}").is_none());
        assert!(script_call("work op=decide args=not json").is_none());
    }
}
