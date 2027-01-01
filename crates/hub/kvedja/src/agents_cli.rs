//! `ratatoskr agents hook EVENT|stats` and `ratatoskr agents setup` (docs/guide/agents.md): the agent kit from a
//! terminal and from an agent CLI's hook.
//!
//! - `hook EVENT` (`pre-bash`, `post-bash`, `pre-edit`, `post-edit`, `pre-monitor`, `pre-grep`, `stop`, `session-end`) reads the
//!   agent's hook JSON on stdin and prints the refusal (or the stop's question), or nothing. It asks the running hub
//!   over its socket (the roots it serves, the settings, the mirrors; claims, releases and edit reports) and never
//!   starts one; any error allows the call (fail open) and is logged.
//! - `hook stats` counts the log's refusals.
//! - `setup` is the user's command: it shows what it will write and asks first (`--yes` skips the question).

use std::ffi::OsString;
use std::io::{IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use runstav::methods::mcp::ToolTier;
use runstav::methods::workbench::{AnswerOp, CanAnswer};
use runstav::paths::Env;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::agents_kit::events;
use crate::agents_kit::hook::{self, Context, Exempt, Served};
use crate::agents_kit::late;
use crate::agents_kit::log::{self, Entry};
use crate::agents_kit::setup::{self, Kind, Scope, Setup};
use crate::agents_kit::strays;
use crate::client::{Client, Wait};

pub const USAGE: &str = "usage: drgnx agents hook pre-bash|post-bash|pre-edit|post-edit|pre-monitor|pre-grep|pre-mcp|stop|session-end|session-start|prompt|pre-compact [--kind claude|opencode] [--project DIR] [--record DIR]\n\
    \x20      drgnx agents hook record-only --kind kimi|codex --record DIR\n\
    \x20      drgnx agents run --script TURNS.toml [--profile P] [--root DIR] [--keys-fd N] [--json]\n\
    \x20      drgnx agents hook stats [--since DAY|Nh|Nd] [--json]\n\
    \x20      drgnx agents setup [--kind claude|opencode|zed] [--project DIR | --user] [--tier core|process|full] [--check] [--remove] [--yes]";

/// How long the hook waits to connect to the hub's socket (a connect that cannot be made is no hub).
const HOOK_WAIT: Duration = Duration::from_secs(1);
/// How long one of its calls waits before it asks the hub's watchdog whether the hub is held alive: a slice, never a
/// budget. A busy hub (a starved machine, a project's settings that read git) answers late, and a late answer is still
/// the answer; the agent CLI's own hook timeout bounds the hook, and a hub that is gone ends the wait at once (its
/// connection closes).
const HOOK_SLICE: Duration = Duration::from_secs(1);

/// The agent CLI's events the hook answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookEvent {
    PreBash,
    PostBash,
    PreEdit,
    PostEdit,
    PreMonitor,
    /// Before the agent's own Grep or Glob tool.
    PreGrep,
    Stop,
    SessionEnd,
    /// The session starts (or resumes, or restarts after a compaction): the memory brief goes into its context.
    SessionStart,
    /// The user's prompt: what memory recalls for it goes into the turn's context.
    Prompt,
    /// The agent is about to compact: the transcript's end is the boundary of the next recap.
    PreCompact,
    /// Before a call of a drgnx tool: it is counted for `hook stats`, never judged.
    PreMcp,
    /// Any event of a recording hub's Kimi or Codex: the payload is written to the run (`--record DIR`) and nothing
    /// is judged. It is not in [`HookEvent::ALL`]: no setup writes it.
    RecordOnly,
}

impl HookEvent {
    pub const ALL: [HookEvent; 12] = [
        HookEvent::PreBash,
        HookEvent::PostBash,
        HookEvent::PreEdit,
        HookEvent::PostEdit,
        HookEvent::PreMonitor,
        HookEvent::PreGrep,
        HookEvent::Stop,
        HookEvent::SessionEnd,
        HookEvent::SessionStart,
        HookEvent::Prompt,
        HookEvent::PreCompact,
        HookEvent::PreMcp,
    ];

    pub fn word(self) -> &'static str {
        match self {
            HookEvent::PreBash => "pre-bash",
            HookEvent::PostBash => "post-bash",
            HookEvent::PreEdit => "pre-edit",
            HookEvent::PostEdit => "post-edit",
            HookEvent::PreMonitor => "pre-monitor",
            HookEvent::PreGrep => "pre-grep",
            HookEvent::Stop => "stop",
            HookEvent::SessionEnd => "session-end",
            HookEvent::SessionStart => "session-start",
            HookEvent::Prompt => "prompt",
            HookEvent::PreCompact => "pre-compact",
            HookEvent::PreMcp => log::PRE_MCP,
            HookEvent::RecordOnly => "record-only",
        }
    }

    pub fn parse(word: &str) -> Option<HookEvent> {
        HookEvent::ALL.into_iter().find(|e| e.word() == word)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum AgentsCommand {
    Hook {
        event: HookEvent,
        kind: String,
        project: Option<PathBuf>,
        /// A recording hub's run folder for the payloads (`hooks`): each is written there, scrubbed, before it is judged.
        record: Option<PathBuf>,
    },
    /// `agents run`: a scripted session through a hub ([`crate::agents_run`]).
    Run(crate::agents_run::RunArgs),
    Stats {
        since: Option<String>,
        json: bool,
    },
    Setup {
        kind: crate::agents_kit::setup::Kind,
        /// None: the user scope.
        project: Option<PathBuf>,
        check: bool,
        remove: bool,
        yes: bool,
        /// `--tier`: the tool tier the server entry gets; none keeps the entry's own.
        tier: Option<ToolTier>,
    },
}

fn usage(what: impl std::fmt::Display) -> villa::Error {
    villa::Error::invalid(format!("{what}\n{USAGE}"))
}

/// The arguments after `agents`.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> villa::Result<AgentsCommand> {
    use lexopt::Arg::{Long, Value as Word};
    use lexopt::ValueExt;
    let mut p = lexopt::Parser::from_args(args);
    let e = |e: lexopt::Error| usage(e);
    let word = |p: &mut lexopt::Parser| -> villa::Result<Option<String>> {
        match p.next().map_err(e)? {
            Some(Word(v)) => Ok(Some(v.string().map_err(e)?)),
            Some(other) => Err(usage(other.unexpected())),
            None => Ok(None),
        }
    };
    let value = |p: &mut lexopt::Parser| -> villa::Result<String> {
        p.value().map_err(e)?.string().map_err(e)
    };
    match word(&mut p)?.as_deref() {
        Some("hook") => match word(&mut p)?.as_deref() {
            Some(w) if HookEvent::parse(w).is_some() || w == "record-only" => {
                let event = HookEvent::parse(w).unwrap_or(HookEvent::RecordOnly);
                let (mut kind, mut project, mut record) = ("claude".to_owned(), None, None);
                while let Some(arg) = p.next().map_err(e)? {
                    match arg {
                        Long("kind") => {
                            kind = value(&mut p)?;
                            if !["claude", "opencode", "kimi", "codex"].contains(&kind.as_str()) {
                                return Err(usage(format!(
                                    "the hook's --kind is claude, opencode, kimi or codex, not {kind:?}"
                                )));
                            }
                        }
                        Long("project") => project = Some(PathBuf::from(value(&mut p)?)),
                        Long("record") => record = Some(PathBuf::from(value(&mut p)?)),
                        other => return Err(usage(other.unexpected())),
                    }
                }
                if event == HookEvent::RecordOnly && record.is_none() {
                    return Err(usage("record-only needs --record DIR"));
                }
                Ok(AgentsCommand::Hook {
                    event,
                    kind,
                    project,
                    record,
                })
            }
            Some("stats") => {
                let (mut since, mut json) = (None, false);
                while let Some(arg) = p.next().map_err(e)? {
                    match arg {
                        Long("since") => since = Some(value(&mut p)?),
                        Long("json") => json = true,
                        other => return Err(usage(other.unexpected())),
                    }
                }
                Ok(AgentsCommand::Stats { since, json })
            }
            Some(other) => Err(usage(format!("unknown hook subcommand {other:?}"))),
            None => Err(usage("agents hook needs an event or stats")),
        },
        Some("setup") => {
            let (mut kind, mut project, mut user) = (Kind::Claude, None, false);
            let (mut check, mut remove, mut yes) = (false, false, false);
            let mut tier = None;
            while let Some(arg) = p.next().map_err(e)? {
                match arg {
                    Long("tier") => {
                        let word = value(&mut p)?;
                        tier = Some(serde_json::from_value(json!(word)).map_err(|_| {
                            usage(format!("--tier is core, process or full, not {word:?}"))
                        })?);
                    }
                    Long("kind") => kind = Kind::parse(&value(&mut p)?)?,
                    Long("project") => project = Some(PathBuf::from(value(&mut p)?)),
                    Long("user") => user = true,
                    Long("check") => check = true,
                    Long("remove") => remove = true,
                    Long("yes") => yes = true,
                    other => return Err(usage(other.unexpected())),
                }
            }
            if user && project.is_some() {
                return Err(usage("--user and --project name two places: pick one"));
            }
            if check && remove {
                return Err(usage(
                    "--check looks at a setup and --remove takes it out: pick one",
                ));
            }
            if remove && tier.is_some() {
                return Err(usage(
                    "--tier sets a tier and --remove takes the entry out: pick one",
                ));
            }
            Ok(AgentsCommand::Setup {
                kind,
                project: if user {
                    None
                } else {
                    Some(project.unwrap_or_else(|| PathBuf::from(".")))
                },
                check,
                remove,
                yes,
                tier,
            })
        }
        Some("run") => {
            let (mut profile, mut script, mut root, mut keys_fd, mut json) =
                (None, None, None, None, false);
            while let Some(arg) = p.next().map_err(e)? {
                match arg {
                    Long("profile") => profile = Some(value(&mut p)?),
                    Long("script") => script = Some(PathBuf::from(value(&mut p)?)),
                    Long("root") => root = Some(PathBuf::from(value(&mut p)?)),
                    Long("keys-fd") => {
                        let text = value(&mut p)?;
                        keys_fd = Some(text.parse::<i32>().ok().filter(|n| *n >= 0).ok_or_else(
                            || usage(format!("--keys-fd is a descriptor number, not {text:?}")),
                        )?);
                    }
                    Long("json") => json = true,
                    other => return Err(usage(other.unexpected())),
                }
            }
            Ok(AgentsCommand::Run(crate::agents_run::RunArgs {
                profile,
                script: script.ok_or_else(|| usage("agents run needs --script FILE"))?,
                root,
                keys_fd,
                json,
            }))
        }
        Some(other) => Err(usage(format!("unknown agents subcommand {other:?}"))),
        None => Err(usage("agents needs a subcommand (hook, setup, run)")),
    }
}

/// `agents …`: the exit code.
pub fn run(b: &saman::Blocking, env: &Env, cmd: AgentsCommand) -> i32 {
    match cmd {
        AgentsCommand::Hook {
            event,
            kind,
            project,
            record,
        } => hook_call(b, env, event, &kind, project.as_deref(), record.as_deref()),
        AgentsCommand::Run(args) => crate::agents_run::run(b, env, args),
        AgentsCommand::Stats { since, json } => stats(b, env, since.as_deref(), json),
        AgentsCommand::Setup {
            kind,
            project,
            check,
            remove,
            yes,
            tier,
        } => run_setup(
            b,
            env,
            kind,
            project.as_deref(),
            SetupOpts {
                check,
                remove,
                yes,
                tier,
            },
        ),
    }
}

pub(crate) fn now_ms() -> i64 {
    stund::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

/// The folder a relative path names, from this process's folder.
pub(crate) fn absolute(b: &saman::Blocking, p: &Path) -> PathBuf {
    let p = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(p)
    };
    eitri::fs::canonicalize(b, &p).unwrap_or(p)
}

/// What one hook call came to: the rule that decided it, every rule that fired, and what to print.
struct Done {
    rule: String,
    fired: Vec<String>,
    out: Option<String>,
}

impl Done {
    fn allow() -> Done {
        Done {
            rule: "allow".into(),
            fired: Vec::new(),
            out: None,
        }
    }

    fn of(v: hook::Verdict, out: Option<String>) -> Done {
        Done {
            rule: v.rule,
            fired: v.fired,
            out,
        }
    }
}

/// The folder of the agent's project: what its CLI says, since a shell that moved to a subfolder leaves the project
/// where it was; else CWD.
fn project_of(env: &Env, kind: &str, cwd: &str) -> PathBuf {
    env.vars
        .get("CLAUDE_PROJECT_DIR")
        .filter(|dir| kind == "claude" && !dir.is_empty())
        .map_or_else(|| PathBuf::from(cwd), PathBuf::from)
}

/// `hook EVENT`: always exit 0 (a hook that fails must not block the agent); a refusal is printed.
fn hook_call(
    b: &saman::Blocking,
    env: &Env,
    event: HookEvent,
    kind: &str,
    project: Option<&Path>,
    record: Option<&Path>,
) -> i32 {
    let mut text = String::new();
    let input: Value = match std::io::stdin().read_to_string(&mut text) {
        Ok(_) => serde_json::from_str(&text).unwrap_or(Value::Null),
        Err(_) => Value::Null,
    };
    if let Some(dir) = record {
        let word = if event == HookEvent::RecordOnly {
            payload_event(&input)
        } else {
            event.word().to_owned()
        };
        annall::done(
            record_payload(b, dir, kind, &word, &text),
            "the hook's recorded payload",
        );
    }
    if event == HookEvent::RecordOnly {
        return 0;
    }
    // a native Grep call has no command: its pattern is what the log shows (a native Read's: its file)
    let cmd = if event == HookEvent::PreGrep {
        let ti = &input["tool_input"];
        ti["pattern"].as_str().or(ti["file_path"].as_str())
    } else {
        input["tool_input"]["command"].as_str()
    }
    .unwrap_or_default()
    .to_owned();
    let cwd = input["cwd"].as_str().unwrap_or_default().to_owned();
    let mut entry = Entry {
        ts_ms: now_ms(),
        event: event.word().to_owned(),
        kind: kind.to_owned(),
        agent_type: input["agent_type"].as_str().map(str::to_owned),
        session: input["session_id"].as_str().map(str::to_owned),
        cwd: cwd.clone(),
        cmd: cmd.clone(),
        tool: input["tool_name"].as_str().map(str::to_owned),
        ..Entry::default()
    };
    // a drgnx call is counted by its name and nothing is judged; the hub is only told which agent makes it
    if event == HookEvent::PreMcp {
        entry.rule = "allow".into();
        if let Some(params) = mark_params(kind, &input) {
            let socket = runstav::paths::socket_path(b, env);
            let asked = eykt::clock::real_now();
            entry.mark = Some(send_mark(b, &socket, params).into());
            let took = eykt::clock::real_now().saturating_duration_since(asked);
            entry.mark_us = u64::try_from(took.as_micros()).ok();
        }
        annall::done(
            log::append(b, &log::path(&runstav::paths::state_dir(env)), &entry),
            "the hook's log line",
        );
        return 0;
    }
    let shell_event = matches!(
        event,
        HookEvent::PreBash | HookEvent::PostBash | HookEvent::PreMonitor
    );
    if shell_event && cmd.is_empty() {
        return 0;
    }
    let project = project.map_or_else(|| project_of(env, kind, &cwd), Path::to_path_buf);
    match handle(b, env, event, kind, &project, &input) {
        Ok(d) => {
            entry.rule = d.rule;
            entry.fired = d.fired;
            if let Some(out) = d.out {
                annall::out_line(&out);
            }
        }
        Err(e) => {
            // the hub could not be asked: a write of a memory or research file goes through and is logged by its name
            let unrouted = event == HookEvent::PreEdit
                && events::edited_path(&input).is_some_and(|f| events::looks_like_memory(&f));
            let late = e.kind() == villa::Kind::Timeout;
            entry.rule = if unrouted {
                "unrouted-memory-write"
            } else if late {
                log::LATE
            } else {
                "allow-error"
            }
            .into();
            // a late answer is counted as late, not as a failure of the hook
            entry.error = (!late).then(|| e.to_string());
        }
    }
    annall::done(
        log::append(b, &log::path(&runstav::paths::state_dir(env)), &entry),
        "the hook's log line",
    );
    0
}

/// The whole time the mark of a drgnx call may take, connect, handshake and answer together: the call waits for its
/// hook.
const MARK_WITHIN: Duration = Duration::from_millis(100);

/// The `agents/hook-call` of the drgnx call in INPUT: which agent of KIND makes it. None when the CLI numbers no call.
fn mark_params(kind: &str, input: &Value) -> Option<Value> {
    let number = input["tool_use_id"].as_str().filter(|n| !n.is_empty())?;
    let mut params = json!({
        "kind": kind,
        "pids": events::agent_pids(),
        "session": input["session_id"].as_str().unwrap_or_default(),
        "tool_use_id": number,
    });
    for key in ["agent_id", "agent_type"] {
        if let Some(v) = input[key].as_str().filter(|v| !v.is_empty()) {
            params[key] = json!(v);
        }
    }
    Some(params)
}

/// Sends the mark PARAMS to the hub at SOCKET within [`MARK_WITHIN`], and says what became of it. Nothing is printed and
/// nothing changes the call: a hub that is not there, or slow, only loses the mark.
fn send_mark(b: &saman::Blocking, socket: &Path, params: Value) -> &'static str {
    mark_by(b, socket, params, eykt::clock::real_now() + MARK_WITHIN)
}

/// [`send_mark`] with its one limit: the connect and every wait end at DEADLINE, and none starts after it.
fn mark_by(
    b: &saman::Blocking,
    socket: &Path,
    params: Value,
    deadline: stund::real::Instant,
) -> &'static str {
    let left = deadline.saturating_duration_since(eykt::clock::real_now());
    let mut wait = Wait::Until(deadline);
    let sent = Client::user_waiting(b, socket, left, &mut wait)
        .and_then(|mut c| c.call_waiting("agents/hook-call", params, &mut wait, &mut |_, _| {}));
    match sent {
        Ok(v) if v["bridge"].is_string() => "sent",
        Ok(_) => "dropped",
        Err(e) if e.kind() == villa::Kind::Timeout => log::LATE,
        Err(_) => "failed",
    }
}

/// The hub, as a hook asks it: one call of a wire method, waited for in slices of SLICE. The running hub's client is the
/// one implementation; the wiring tests hold a hub that records what it was asked.
trait Calls {
    fn call(&mut self, method: &str, params: Value, slice: Duration) -> villa::Result<Value>;

    /// A call that guards text: a write of a record, or a question of which files others hold. It has its own longer
    /// deadline, and it is made after another call was late too.
    fn guard(&mut self, method: &str, params: Value) -> villa::Result<Value> {
        self.call(method, params, HOOK_SLICE)
    }

    /// One call with WITHIN as its whole time: no answer by then is an error.
    fn ask(&mut self, method: &str, params: Value, within: Duration) -> villa::Result<Value> {
        self.call(method, params, within)
    }
}

/// The user's `setup`, which asks for the served roots once: the call is bounded by SLICE, and a wait that ran out is a
/// timeout error, which `setup` reports as it is.
impl Calls for Client {
    fn call(&mut self, method: &str, params: Value, slice: Duration) -> villa::Result<Value> {
        Client::call(self, method, params, slice)
    }
}

/// The running hub's client as one hook call uses it. A call has WITHIN to answer (a deadline and no event: a busy hub
/// is alive and answers late, and the hook holds the agent's step until then); after one miss the hub is asked nothing
/// more, except by [`Calls::guard`], which has GUARD to answer each time.
struct Patient {
    client: Client,
    within: Duration,
    guard: Duration,
    missed: bool,
}

impl Calls for Patient {
    fn call(&mut self, method: &str, params: Value, _slice: Duration) -> villa::Result<Value> {
        if self.missed {
            return Err(villa::Error::timeout(
                "the hub answered late before, so it is not asked again",
            ));
        }
        let said = self.client.call(method, params, self.within);
        self.missed = said
            .as_ref()
            .is_err_and(|e| e.kind() == villa::Kind::Timeout);
        said
    }

    fn guard(&mut self, method: &str, params: Value) -> villa::Result<Value> {
        self.client.call(method, params, self.guard)
    }

    fn ask(&mut self, method: &str, params: Value, within: Duration) -> villa::Result<Value> {
        // not a timeout: this question is never put, so no late mark stands for it
        if self.missed {
            return Err(villa::Error::unavailable("the hub answered late before"));
        }
        self.client.call(method, params, within)
    }
}

/// The most one call of a tool step's hook waits for the hub. A hub that misses it for the question before a refusal is
/// asked nothing more by the session until its late answer is ready ([`late`]).
const ANSWER_WITHIN: Duration = Duration::from_millis(100);

/// The same for the events that come once in a turn or a session, where the hub may only now open the project.
const TURN_WITHIN: Duration = Duration::from_secs(1);

/// The deadline of the calls that guard text ([`Calls::guard`]): a write takes longer than a question.
const GUARD_WITHIN: Duration = Duration::from_secs(1);

/// DEADLINE, or what `DRGNX_HOOK_ANSWER_MS` says: a test of the rules on a loaded machine sets it.
fn deadline(env: &Env, deadline: Duration) -> Duration {
    env.vars
        .get("DRGNX_HOOK_ANSWER_MS")
        .and_then(|v| v.parse().ok())
        .map_or(deadline, Duration::from_millis)
}

/// The deadline of EVENT's calls.
fn within(env: &Env, event: HookEvent) -> Duration {
    deadline(
        env,
        match event {
            HookEvent::SessionStart
            | HookEvent::Prompt
            | HookEvent::PreCompact
            | HookEvent::Stop => TURN_WITHIN,
            _ => ANSWER_WITHIN,
        },
    )
}

/// The call that a refusal of RULE names; none for a refusal that names no call of the hub.
fn call_of(rule: &str) -> Option<AnswerOp> {
    Some(match rule {
        "deny-def" => AnswerOp::Symbols,
        "deny-name" => AnswerOp::Usages,
        "deny-regex" => AnswerOp::Search,
        "deny-body" | "deny-headings" | "deny-pipe" => AnswerOp::Outline,
        "deny-read-file" => AnswerOp::Read,
        "deny-edit-file" => AnswerOp::Edit,
        _ => return None,
    })
}

/// Why a refusal does not stand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unanswered {
    /// The hub says no, or cannot be asked.
    No,
    /// The hub did not answer by the deadline.
    Late,
    /// The hub still owes the session an answer, so it was not asked.
    NotAsked,
}

/// Where the hook keeps what one session is owed, and the clock's thread.
struct Owed<'a> {
    b: &'a saman::Blocking,
    state: &'a Path,
    session: &'a str,
    within: Duration,
}

/// Whether the hub says that the call which the refusal V names answers now. A refusal that names no call needs no word
/// of the hub.
fn answered(
    owed: &Owed,
    c: &mut dyn Calls,
    kind: &str,
    v: &hook::Verdict,
) -> Result<Option<CanAnswer>, Unanswered> {
    let Some(op) = call_of(&v.rule) else {
        return Ok(None);
    };
    let Owed {
        b,
        state,
        session,
        within,
    } = *owed;
    let marked = !session.is_empty();
    if marked {
        if late::is_late(b, state, session) {
            return Err(Unanswered::NotAsked);
        }
        annall::done(late::asking(b, state, session), "the hook's question mark");
    }
    let params = json!({
        "kind": kind, "session": session, "pids": events::agent_pids(), "op": op,
        "paths": v.paths, "names": v.names,
    });
    let said = c.ask("agents/can-answer", params, within).map_err(|e| {
        if e.kind() != villa::Kind::Timeout {
            return Unanswered::No;
        }
        if marked {
            annall::done(late::missed(b, state, session), "the hook's late mark");
        }
        Unanswered::Late
    })?;
    match serde_json::from_value::<CanAnswer>(said) {
        Ok(answer) if answer.answers => Ok(Some(answer)),
        _ => Err(Unanswered::No),
    }
}

/// Whether FILE is in the overlay of this agent.
fn held(c: &mut dyn Calls, kind: &str, file: &str) -> bool {
    let asked = json!({"path": file, "kind": kind, "pids": events::agent_pids()});
    c.call("tx/holds", asked, HOOK_SLICE)
        .is_ok_and(|v| v["held"] == true)
}

/// The `worktree` and the path that `change` takes for the file of the answer A.
fn written_as(a: CanAnswer) -> Option<(Option<String>, String)> {
    let path = a.paths.into_iter().next()?;
    Some((a.worktree, path))
}

/// The kind of the record whose mirror PATH is, as the hub says; none for no record or no answer.
fn record_kind(c: &mut dyn Calls, path: &str) -> Option<String> {
    c.call("records/mirror-kind", json!({"path": path}), HOOK_SLICE)
        .ok()
        .and_then(|v| v["kind"].as_str().map(str::to_owned))
}

/// The refusal of a write of one of FILES that is in a folder that holds only records, as the hub says
/// (`records/write-refusal`, the one owner of the rule). No answer of the hub is no refusal.
fn records_refusal(
    c: &mut dyn Calls,
    kind: &str,
    session: &str,
    files: impl IntoIterator<Item = String>,
) -> Option<Done> {
    let actors = actors_of(kind, session);
    for file in files {
        if !Path::new(&file)
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case("md"))
        {
            continue;
        }
        let asked = json!({"path": file, "actors": actors});
        let why = c
            .guard("records/write-refusal", asked)
            .ok()
            .and_then(|v| v["why"].as_str().map(hook::deny_output));
        if why.is_some() {
            return Some(Done {
                rule: "deny-records".into(),
                fired: vec!["deny-records".into()],
                out: why,
            });
        }
    }
    None
}

/// `pre-edit` of a file that is no record's mirror: refused when Hrafn holds it and `change` answers for it. CX then has
/// the names that `change` takes. The last value says why the hub did not answer: the edit is then allowed.
fn index_edit(
    owed: &Owed,
    c: &mut dyn Calls,
    kind: &str,
    cx: &mut Context,
    input: &Value,
) -> (hook::Verdict, Option<String>, Option<Unanswered>) {
    let (mut v, mut out) = hook::decide_edit(input, cx);
    if out.is_some()
        && let Some(file) =
            events::edited_path(input).map(|f| cx.norm(input["cwd"].as_str().unwrap_or("/"), &f))
    {
        cx.unheld = unheld_of(owed.b, c, cx, &[file]);
        if !cx.unheld.is_empty() {
            (v, out) = hook::decide_edit(input, cx);
        }
    }
    if out.is_some() {
        match answered(owed, c, kind, &v) {
            Ok(found) => {
                cx.writes = found.and_then(written_as);
                (v, out) = hook::decide_edit(input, cx);
            }
            Err(why) => return (v, out, Some(why)),
        }
    }
    (v, out, None)
}

/// The words of a refused shell write say what the edit hook does with an edit of each of FILES, those that the rule
/// guards. A file in the overlay or a record's mirror refuses a write as it refuses an edit: that refusal is returned.
/// Else the first file that the edit hook refuses names the `change` call, and when there is none the agent's own tools
/// write. CWD is the command's folder; WRITES is false for a read, which is refused as it was.
fn by_edit_hook(
    owed: &Owed,
    c: &mut dyn Calls,
    kind: &str,
    cx: &mut Context,
    cwd: &str,
    files: &[PathBuf],
    writes: bool,
) -> Option<Done> {
    let files: Vec<String> = files
        .iter()
        .map(|f| f.to_string_lossy().into_owned())
        .collect();
    if writes && let Some(file) = files.iter().find(|f| held(c, kind, f)) {
        let (v, out) = hook::overlay_refusal(file, cx);
        return Some(Done::of(v, out));
    }
    // a hub that gives no mirrors leaves the question to `change`, which refuses a mirror itself
    let mirrors = live_mirrors(c).unwrap_or_default();
    let unheld = std::mem::take(&mut cx.unheld);
    cx.edit_free = true;
    for file in &files {
        if matches!(record_kind(c, file).as_deref(), Some("memory" | "research")) {
            continue;
        }
        let edit = json!({"tool_name": "Edit", "cwd": cwd, "tool_input": {"file_path": file}});
        let (verdict, refusal) = events::guard(&edit, cx, &mirrors);
        if refusal.is_some() {
            if writes {
                return Some(Done::of(verdict, refusal));
            }
            cx.mirror = Some(file.clone());
            break;
        }
        let (_, refusal, why) = index_edit(owed, c, kind, cx, &edit);
        if refusal.is_some() && why.is_none() {
            cx.edit_free = false;
            // a hub that names no path: the words are about this file, not about the command's first
            if cx.writes.is_none() {
                cx.writes = cx.root_of(file).and_then(|s| {
                    let rel = Path::new(file).strip_prefix(&s.root).ok()?;
                    Some((None, rel.display().to_string()))
                });
            }
            break;
        }
    }
    cx.unheld = unheld;
    None
}

/// The refusal DONE, or an allow that names why.
fn unanswerable(mut done: Done, why: Unanswered) -> Done {
    let (rule, fired) = match why {
        Unanswered::No => ("allow-unanswerable", "unanswerable"),
        Unanswered::Late => (log::LATE, "late"),
        Unanswered::NotAsked => (log::LATE, "late-not-asked"),
    };
    done.rule = rule.into();
    done.fired.push(fired.into());
    done.out = None;
    done
}

/// An Edit or Write while the hub is late to say which files are mirrors of its records. A markdown file of a served
/// project may be one that another agent holds: it is refused once, and a second late answer lets it go, since the
/// mirror's writer keeps a hand edit beside the file.
fn mirrors_late(
    b: &saman::Blocking,
    c: &mut dyn Calls,
    state: &Path,
    session: &str,
    input: &Value,
    cx: &Context,
) -> Done {
    let cwd = input["cwd"].as_str().unwrap_or("/");
    let file = events::edited_path(input).map(|f| PathBuf::from(cx.norm(cwd, &f)));
    let may_be_one = file.as_ref().is_some_and(|f| {
        f.extension().is_some_and(|x| x == "md")
            // no list of the served projects either: taken as served, since the refusal comes once
            && roots(c.guard("search/list", json!({"counts": false})))
                .is_none_or(|roots| roots.iter().any(|r| f.starts_with(r)))
    });
    let fired = |rule: &str, out| Done {
        rule: rule.into(),
        fired: vec![rule.into()],
        out,
    };
    match file {
        Some(f) if may_be_one && late::first_late(b, state, session) => fired(
            "deny-mirror-late",
            Some(hook::deny_output(&format!(
                "Refused: drgnx's hub is late, and {} may be the mirror of a record that another agent holds. Try \
                 again. Rule: the search-and-edit hook (docs/guide/agents.md).",
                f.display()
            ))),
        ),
        _ => fired(log::LATE, None),
    }
}

/// The setting KEY as the hub holds it for PROJECT.
fn setting<T: DeserializeOwned>(c: &mut dyn Calls, key: &str, project: &Path) -> villa::Result<T> {
    let v = c.call(
        "settings/get",
        json!({"key": key, "project": project}),
        HOOK_SLICE,
    )?;
    serde_json::from_value(v["value"].clone()).map_err(|e| {
        villa::Error::invalid(format!("{key} is not what the hook expects")).with_source(e)
    })
}

/// What the stop asks the agent to record (`agents.hook-stop-decisions`, and what it learned).
fn stop_asks(
    b: &saman::Blocking,
    c: &mut dyn Calls,
    state: &Path,
    project: &Path,
    session: &str,
    input: &Value,
) -> villa::Result<Done> {
    let listed: Vec<String> = setting(c, "agents.hook-stop-decisions", project)?;
    let transcript = input["transcript_path"].as_str().unwrap_or_default();
    if session.is_empty() || transcript.is_empty() || !events::stop_asked(input, &listed) {
        return Ok(Done::allow());
    }
    let text = eitri::fs::read_to_string(b, transcript)?;
    let counted = |kind: &str| -> (PathBuf, u64) {
        let stamp = events::stamp_path(state, kind, session);
        let n = eitri::fs::read_to_string(b, &stamp)
            .ok()
            .and_then(|t| t.trim().parse().ok())
            .unwrap_or(0);
        (stamp, n)
    };
    let (stamp, was) = counted("stop");
    let (capture_stamp, was_captured) = counted("capture");
    let decisions = events::stop(input, &text, was).map(|(n, _)| n);
    let capture = events::capture(input, &text, was_captured);
    if decisions.is_none() && capture.is_none() {
        return Ok(Done::allow());
    }
    let mut fired = Vec::new();
    for (path, n, word) in [
        (&stamp, decisions, "stop-asked"),
        (&capture_stamp, capture, "capture-asked"),
    ] {
        if let Some(n) = n {
            if let Some(dir) = path.parent() {
                eitri::fs::create_dir_all(b, dir)?;
            }
            eitri::fs::write(b, path, n.to_string())?;
            fired.push(word.to_owned());
        }
    }
    Ok(Done {
        rule: fired[0].clone(),
        fired,
        out: Some(events::stop_block(decisions.is_some(), capture.is_some())),
    })
}

/// The record folders of the repositories of DIRS, as the hub holds the setting; a repository that names none is left out.
fn record_folders(b: &saman::Blocking, c: &mut dyn Calls, dirs: &[&Path]) -> Vec<strays::Folders> {
    strays::tops(b, dirs)
        .into_iter()
        .filter_map(|top| {
            let folders: Vec<String> = setting(c, "agents.record-folders", &top).ok()?;
            (!folders.is_empty()).then_some(strays::Folders { top, folders })
        })
        .collect()
}

/// What a session is told of the md files that a command left in a record folder ([`strays`]); STOP: at the stop. The
/// hub says which files the agent may not write. With no answer, nothing is told and the next look finds them again.
fn stray_words(
    b: &saman::Blocking,
    c: &mut dyn Calls,
    kind: &str,
    session: &str,
    at: &Path,
    all: &[strays::Folders],
    stop: bool,
) -> Option<String> {
    let mut was = strays::State::load(b, at)?;
    let seen = strays::look(b, all);
    let found = if stop {
        was.at_stop(&seen)
    } else {
        was.after(&seen)
    };
    let found = strays::without_git_writes(b, all, was.since(), found);
    let mut told = Vec::new();
    if !found.is_empty() {
        let mirrors = live_mirrors(c).ok()?;
        for file in found.into_iter().filter(|f| !mirrors.contains(f)) {
            let asked = json!({"path": file, "actors": actors_of(kind, session)});
            let answer = c.guard("records/write-refusal", asked).ok()?;
            if let Some(why) = answer["why"].as_str() {
                told.push((file, why.to_owned()));
            }
        }
    }
    let files: Vec<PathBuf> = told.iter().map(|(f, _)| f.clone()).collect();
    was.took(seen, &files, stop);
    annall::done(was.save(b, at), "the hook's list of files");
    (!told.is_empty()).then(|| strays::words(&told))
}

/// The ids by which the hub knows the agent of KIND that makes a call.
fn actors_of(kind: &str, session: &str) -> Vec<String> {
    let mut actors: Vec<String> = events::agent_pids()
        .iter()
        .map(|pid| format!("ext:{kind}:{pid}"))
        .collect();
    if !session.is_empty() {
        actors.push(session.to_owned());
    }
    actors
}

/// The mirrors of the hub's records that are not detached (`records/mirrors`).
fn live_mirrors(c: &mut dyn Calls) -> villa::Result<Vec<PathBuf>> {
    let v = c.guard("records/mirrors", json!({}))?;
    Ok(v["mirrors"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|m| m["state"] != "detached")
                .filter_map(|m| m["path"].as_str())
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default())
}

/// The settings the shell rules read besides the search rule's: the check command and the remote commands.
fn policy(c: &mut dyn Calls, home: PathBuf, project: &Path) -> villa::Result<Context> {
    Ok(Context {
        home,
        check_command: setting(c, "agents.check-command", project)?,
        remote: setting(c, "agents.remote-commands", project)?,
        ..Context::default()
    })
}

/// The home `~` stands for in a path the agent names.
fn home_of(env: &Env) -> PathBuf {
    env.home().map(PathBuf::from).unwrap_or_default()
}

/// One hook call: what EVENT decides from INPUT and the hub's answers.
fn handle(
    b: &saman::Blocking,
    env: &Env,
    event: HookEvent,
    kind: &str,
    project: &Path,
    input: &Value,
) -> villa::Result<Done> {
    let socket = runstav::paths::socket_path(b, env);
    let ctl = crate::control::client::ctl_of(&socket);
    let mut alive = || crate::client::hub_listens(b, &ctl);
    let client = {
        let mut wait = Wait::While {
            slice: HOOK_SLICE,
            alive: &mut alive,
        };
        Client::user_waiting(b, &socket, HOOK_WAIT, &mut wait)?
    };
    let mut c = Patient {
        client,
        within: within(env, event),
        guard: deadline(env, GUARD_WITHIN),
        missed: false,
    };
    let mut done = handle_with(b, &mut c, env, event, kind, project, input)?;
    // a late call that the event did without
    if c.missed && done.out.is_none() {
        done.rule = log::LATE.into();
        done.fired.push("late".into());
    }
    Ok(done)
}

/// `agents/hook-session`: tells the hub that the hook session SESSION of an agent of KIND started (SOURCE is the CLI's own
/// word) or ended (`end`), in CWD. The hub joins it to the bridge of the agent process, by the hook's parent chain. The
/// answer is only a word for the hook's log: a hub that does not answer, or a session with no bridge, changes nothing.
fn hook_session(
    c: &mut dyn Calls,
    kind: &str,
    session: &str,
    source: &str,
    cwd: &str,
    agent: (Option<&str>, Option<&str>),
) -> &'static str {
    if session.is_empty() {
        return "session-unjoined";
    }
    let mut params = json!({
        "kind": kind, "session": session, "source": source, "cwd": cwd, "pids": events::agent_pids(),
    });
    for (key, v) in [("agent_id", agent.0), ("agent_type", agent.1)] {
        if let Some(v) = v.filter(|v| !v.is_empty()) {
            params[key] = json!(v);
        }
    }
    match c.call("agents/hook-session", params, HOOK_SLICE) {
        Ok(v) if v["key"].is_string() => "session-joined",
        Ok(_) => "session-unjoined",
        Err(_) => "session-dropped",
    }
}

/// [`handle`] over the hub C.
fn handle_with(
    b: &saman::Blocking,
    c: &mut dyn Calls,
    env: &Env,
    event: HookEvent,
    kind: &str,
    project: &Path,
    input: &Value,
) -> villa::Result<Done> {
    let state = runstav::paths::state_dir(env);
    let cmd = input["tool_input"]["command"].as_str().unwrap_or_default();
    let cwd = input["cwd"].as_str().unwrap_or("/");
    let session = input["session_id"].as_str().unwrap_or_default();
    let agent = events::agent_id(kind, input);
    let owed = Owed {
        b,
        state: &state,
        session,
        within: within(env, event),
    };
    if matches!(event, HookEvent::SessionStart | HookEvent::PreCompact) {
        annall::done(late::clear(b, &state, session), "the hook's late mark");
    }
    match event {
        HookEvent::PreBash => {
            let mut cx = context(b, c, env, kind, project)?;
            let (mut v, mut out) = hook::decide(input, &cx);
            // a write into a folder that holds only records outranks every other verdict on the command
            let mut written = hook::written_files(cmd, cwd, &cx);
            written.extend(hook::copied_files(cmd, cwd, &cx));
            if v.rule == "deny-edit" {
                written.extend(v.paths.iter().map(|p| p.to_string_lossy().into_owned()));
            }
            if let Some(done) = records_refusal(c, kind, session, written) {
                return Ok(done);
            }
            // what the record folders hold before the command, so that post-bash sees what any program left there
            let all = record_folders(b, c, &[Path::new(cwd), project]);
            if !all.is_empty() && !session.is_empty() {
                let at = events::stamp_path(&state, "records", session);
                let background = input["tool_input"]["run_in_background"].as_bool() == Some(true);
                let since = u64::try_from(now_ms() / 1000).unwrap_or_default();
                let was = strays::State::load(b, &at);
                let now = strays::State::before(was, strays::look(b, &all), since, background);
                annall::done(now.save(b, &at), "the hook's list of files");
            }
            // a refusal stands only for files Hrafn holds: ask about the files the command searches
            if out.is_some() {
                let files = hook::command_files(cmd, cwd, &cx);
                cx.unheld = unheld_of(b, c, &cx, &files);
                cx.dirs = folders_of(b, &files);
                if !(cx.unheld.is_empty() && cx.dirs.is_empty()) {
                    (v, out) = hook::decide(input, &cx);
                }
            }
            // the words of a refused shell write are the edit hook's decision for its files
            if out.is_some()
                && matches!(v.rule.as_str(), "deny-heredoc" | "deny-edit" | "deny-read")
            {
                let writes = v.rule != "deny-read";
                if let Some(done) = by_edit_hook(&owed, c, kind, &mut cx, cwd, &v.paths, writes) {
                    return Ok(done);
                }
                (v, out) = hook::decide(input, &cx);
            }
            let why = out
                .is_some()
                .then(|| answered(&owed, c, kind, &v).err())
                .flatten();
            let mut done = Done::of(v, out);
            if let Some(why) = why {
                done = unanswerable(done, why);
            }
            // the command will run: the mirrors it names are claimed before it does
            if done.out.is_none()
                && let Some(a) = &agent
            {
                let named = events::named_mirrors(cmd, project, &live_mirrors(c)?);
                if !named.is_empty()
                    && c.guard("records/claim", json!({"paths": named, "agent": a}))
                        .is_err()
                {
                    done.fired.push("claim-dropped".into());
                }
            }
            Ok(done)
        }
        HookEvent::PostBash => {
            let cx = policy(c, home_of(env), project)?;
            let generators: Vec<String> = setting(c, "agents.hook-generators", project)?;
            let mut done = Done::allow();
            if let Some(a) = &agent {
                let named = events::named_mirrors(cmd, project, &live_mirrors(c)?);
                if !named.is_empty() {
                    let n = named.len();
                    done.fired.push(
                        match c.call(
                            "records/release",
                            json!({"paths": named, "agent": a}),
                            HOOK_SLICE,
                        ) {
                            Ok(v) => events::claim_end(n, v["mirrors"].as_u64().unwrap_or(0)),
                            Err(_) => "claim-dropped",
                        }
                        .into(),
                    );
                }
            }
            let stamp = events::stamp_path(&state, "edit", session);
            let changed = events::changed_since(b, Path::new(cwd), &stamp);
            if let Some(r) = events::bash_report(cmd, &changed, &generators, &cx) {
                let mut params = json!({"paths": r.paths, "tool": r.tool});
                if let Some(a) = &agent {
                    params["agent"] = json!(a);
                }
                if let Some(note) = r.note {
                    params["note"] = json!(note);
                }
                done.fired
                    .push(match c.call("records/edited", params, HOOK_SLICE) {
                        Ok(_) => format!("report-{}", r.tool),
                        Err(_) => "report-dropped".into(),
                    });
            }
            annall::done(events::touch(b, &stamp), "the hook's edit stamp");
            let all = record_folders(b, c, &[Path::new(cwd), project]);
            let at = events::stamp_path(&state, "records", session);
            if !all.is_empty()
                && let Some(words) = stray_words(b, c, kind, session, &at, &all, false)
            {
                done.fired.push("tell-records".into());
                done.out = Some(json!({"decision": "block", "reason": words}).to_string());
            }
            Ok(done)
        }
        HookEvent::PreEdit => {
            let cx = Context {
                home: home_of(env),
                kind: kind.to_owned(),
                ..Context::default()
            };
            // a file in the agent's overlay is written by `tx commit`: this outranks every other verdict
            if let Some(file) = events::edited_path(input).map(|f| cx.norm(cwd, &f))
                && held(c, kind, &file)
            {
                let (v, out) = hook::overlay_refusal(&file, &cx);
                return Ok(Done::of(v, out));
            }
            // a write of a memory or research file becomes a record write, made by the hub as this agent
            if let Some(route) = events::route_of(input, &cx) {
                let kind = record_kind(c, &route.path);
                if matches!(kind.as_deref(), Some("memory" | "research")) {
                    let mut params = json!({
                        "op": "hook-write", "path": route.path, "content": route.content,
                        "old": route.old, "new": route.new, "replace_all": route.replace_all,
                    });
                    if let Some(a) = &agent {
                        params["agent"] = json!(a);
                    }
                    return Ok(match c.guard("memory/write", params) {
                        Ok(v) => Done {
                            rule: "route-memory".into(),
                            fired: vec!["route-memory".into()],
                            out: Some(events::routed_output(
                                v["saved"].as_str().unwrap_or("saved as a record"),
                                kind.as_deref().unwrap_or("memory"),
                            )),
                        },
                        // late is not "not written": the file must not be written over the record's mirror
                        Err(e) if e.kind() == villa::Kind::Timeout => Done {
                            rule: "deny-memory-late".into(),
                            fired: vec!["deny-memory-late".into()],
                            out: Some(events::route_refused_output(
                                "the hub did not answer in time, and the record write may still be under way. \
                                 Send the same write again: if it is written, you are told",
                            )),
                        },
                        Err(e) => Done {
                            rule: "deny-memory".into(),
                            fired: vec!["deny-memory".into()],
                            out: Some(events::route_refused_output(&e.to_string())),
                        },
                    });
                }
            }
            let mirrors = match live_mirrors(c) {
                Ok(mirrors) => {
                    annall::done(late::in_time(b, &state, session), "the hook's mirror mark");
                    mirrors
                }
                Err(e) if e.kind() == villa::Kind::Timeout => {
                    return Ok(mirrors_late(b, c, &state, session, input, &cx));
                }
                Err(e) => return Err(e),
            };
            let (v, out) = events::guard(input, &cx, &mirrors);
            if out.is_some() {
                return Ok(Done::of(v, out));
            }
            let file = events::edited_path(input).map(|f| cx.norm(cwd, &f));
            if let Some(done) = records_refusal(c, kind, session, file) {
                return Ok(done);
            }
            // a file that the index holds is changed with `change`
            let mut full = context(b, c, env, kind, project)?;
            let (v, out, why) = index_edit(&owed, c, kind, &mut full, input);
            let done = Done::of(v, out);
            Ok(match why {
                Some(why) => unanswerable(done, why),
                None => done,
            })
        }
        HookEvent::SessionStart => {
            // the agent session joins its bridge first; a hub that cannot join changes nothing for the brief
            let agent = (input["agent_id"].as_str(), input["agent_type"].as_str());
            let joined = hook_session(c, kind, session, events::start_source(input), cwd, agent);
            let v = c.call(
                "memory/read",
                json!({"op": "brief", "home": cwd}),
                HOOK_SLICE,
            )?;
            // the process bootstrap first, then the memory index (the brief). The bootstrap names the `work` tool, so it
            // goes in only for an agent that has drgnx's server (the setup's own record of what it wrote).
            let bootstrap = setup::serves_kind(b, &home_of(env), project, kind);
            let index = v["text"].as_str().filter(|t| !t.is_empty());
            let text = match (bootstrap, index) {
                (true, Some(index)) => format!("{}\n\n{index}", events::BOOTSTRAP),
                (true, None) => events::BOOTSTRAP.to_owned(),
                (false, Some(index)) => index.to_owned(),
                (false, None) => String::new(),
            };
            if text.is_empty() {
                return Ok(Done {
                    rule: "session-brief".into(),
                    fired: vec!["session-brief".into(), joined.into()],
                    out: None,
                });
            }
            Ok(Done {
                rule: "session-brief".into(),
                fired: vec!["session-brief".into(), joined.into()],
                out: Some(events::context_output("SessionStart", &text)),
            })
        }
        HookEvent::Prompt => {
            let prompt = input["prompt"].as_str().unwrap_or_default();
            if prompt.chars().count() < events::PROMPT_MIN {
                return Ok(Done::allow());
            }
            let v = c.call(
                "memory/read",
                json!({"op": "recall", "home": cwd, "query": prompt, "k": 3}),
                HOOK_SLICE,
            )?;
            let mut text = events::recalled_text(&v["rows"][0]["hits"]);
            if let Some(note) = v["rows"][0]["kept_out"].as_str() {
                text = Some(match text {
                    Some(t) => format!("{t}\n{note}"),
                    None => note.to_owned(),
                });
            }
            Ok(Done {
                rule: "prompt-recall".into(),
                fired: vec!["prompt-recall".into()],
                out: text.map(|t| events::context_output("UserPromptSubmit", &t)),
            })
        }
        HookEvent::PreCompact => {
            let entries = input["transcript_path"]
                .as_str()
                .filter(|p| !p.is_empty())
                .and_then(|p| eitri::fs::read_to_string(b, p).ok())
                .map_or(0, |t| t.lines().count() as u64);
            let fired = match c.call(
                "memory/write",
                json!({"op": "boundary", "session": session, "entry": entries}),
                HOOK_SLICE,
            ) {
                Ok(_) => "boundary-recorded",
                Err(_) => "boundary-dropped",
            };
            Ok(Done {
                rule: fired.into(),
                fired: vec![fired.into()],
                out: None,
            })
        }
        HookEvent::PostEdit => {
            let mut done = Done::allow();
            let stamp = events::stamp_path(&state, "edit", session);
            if let (Some(tool), Some(file)) = (
                events::edit_tool(input["tool_name"].as_str().unwrap_or_default()),
                events::edited_path(input),
            ) {
                let cx = Context {
                    home: home_of(env),
                    ..Context::default()
                };
                let mut params = json!({"paths": [cx.norm(cwd, &file)], "tool": tool});
                if let Some(a) = &agent {
                    params["agent"] = json!(a);
                }
                done.fired
                    .push(match c.call("records/edited", params, HOOK_SLICE) {
                        Ok(_) => format!("report-{tool}"),
                        Err(_) => "report-dropped".into(),
                    });
            }
            annall::done(events::touch(b, &stamp), "the hook's edit stamp");
            // a plan written outside the record folders: a hint, never a refusal
            if input["tool_input"]["content"]
                .as_str()
                .is_some_and(strays::reads_as_plan)
                && events::edited_path(input).is_some_and(|f| f.ends_with(".md"))
                && !record_folders(b, c, &[project]).is_empty()
            {
                done.fired.push("hint-plan".into());
                done.out = Some(events::context_output(
                    "PostToolUse",
                    "This file reads as a plan. A plan is a record of the hub, not a file: write it with `work \
                     op=plan_write`, and progress with `work op=note`.",
                ));
            }
            Ok(done)
        }
        HookEvent::PreMonitor => {
            let cx = policy(c, home_of(env), project)?;
            let (v, out) = hook::decide_monitor(input, &cx);
            Ok(Done::of(v, out))
        }
        HookEvent::PreGrep => {
            let mut cx = context(b, c, env, kind, project)?;
            let (mut v, mut out) = hook::decide_grep(input, &cx);
            if out.is_some() {
                let files = hook::grep_files(input, &cx);
                cx.unheld = unheld_of(b, c, &cx, &files);
                cx.dirs = folders_of(b, &files);
                if !(cx.unheld.is_empty() && cx.dirs.is_empty()) {
                    (v, out) = hook::decide_grep(input, &cx);
                }
            }
            if out.is_some()
                && let Err(why) = answered(&owed, c, kind, &v)
            {
                return Ok(unanswerable(Done::of(v, out), why));
            }
            Ok(Done::of(v, out))
        }
        HookEvent::Stop => {
            let all = record_folders(b, c, &[Path::new(cwd), project]);
            let at = events::stamp_path(&state, "records", session);
            let stray = match all.is_empty() {
                true => None,
                false => stray_words(b, c, kind, session, &at, &all, true),
            };
            let asked = stop_asks(b, c, &state, project, session, input);
            let Some(words) = stray else {
                return asked;
            };
            let mut done = asked.unwrap_or_else(|_| Done::allow());
            let reason = done
                .out
                .as_deref()
                .and_then(|o| serde_json::from_str::<Value>(o).ok())
                .and_then(|v| v["reason"].as_str().map(|asks| format!("{words} {asks}")))
                .unwrap_or(words);
            done.rule = "tell-records".into();
            done.fired.push("tell-records".into());
            done.out = Some(json!({"decision": "block", "reason": reason}).to_string());
            Ok(done)
        }
        HookEvent::SessionEnd => {
            let mut done = Done::allow();
            done.fired
                .push(hook_session(c, kind, session, "end", cwd, (None, None)).into());
            if let Some(a) = &agent {
                done.fired.push(
                    match c.call("records/release", json!({"agent": a}), HOOK_SLICE) {
                        Ok(_) => "claims-ended",
                        Err(_) => "claim-dropped",
                    }
                    .into(),
                );
            }
            Ok(done)
        }
        // written by the caller before it asks anything; nothing to judge
        HookEvent::RecordOnly | HookEvent::PreMcp => Ok(Done::allow()),
    }
}

/// Writes the hook payload RAW of EVENT (of agent KIND) into DIR as `KIND/NNNNNN-EVENT.json`, scrubbed, and tells
/// where. NNNNNN is the first number whose marker `KIND/.NNNNNN` this call could create (`eitri::create_new` is
/// atomic): two hooks at once never share one.
pub(crate) fn record_payload(
    b: &saman::Blocking,
    dir: &Path,
    kind: &str,
    event: &str,
    raw: &str,
) -> villa::Result<PathBuf> {
    let word = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect()
    };
    let folder = dir.join(word(kind));
    eitri::fs::create_dir_all(b, &folder)?;
    let mut n = 1u32;
    while !eitri::create_new(b, &folder.join(format!(".{n:06}")), 0o600)
        .map_err(|e| villa::Error::invalid(e.to_string()))?
    {
        n += 1;
        if n > 999_999 {
            return Err(villa::Error::invalid("a hook folder holds 999999 payloads"));
        }
    }
    let at = folder.join(format!("{n:06}-{}.json", word(event)));
    eitri::fs::write(b, &at, runstav::recording::Scrub::default().payload(raw))?;
    Ok(at)
}

/// The event a `record-only` payload names (`hook_event_name`, or `event`), as a file-name word.
fn payload_event(input: &Value) -> String {
    let named = ["hook_event_name", "event"]
        .into_iter()
        .find_map(|k| input[k].as_str())
        .unwrap_or_default();
    if named.is_empty() {
        HookEvent::RecordOnly.word().to_owned()
    } else {
        named.to_owned()
    }
}

/// What the hook knows, from the running hub: the roots it serves (with their worktrees), the exempt paths and the
/// settings of the shell rules.
fn context(
    b: &saman::Blocking,
    c: &mut dyn Calls,
    env: &Env,
    kind: &str,
    project: &Path,
) -> villa::Result<Context> {
    let roots = roots_of(c)?;
    let globs: Vec<String> = setting(c, "agents.hook-exempt", project)?;
    let relaxed: String = setting(c, "agents.hook-search", project)?;
    let builds: String = setting(c, "agents.local-builds", project)?;
    let shell = policy(c, home_of(env), project)?;
    let mut served = hook::served(project, &roots);
    let worktrees: Vec<Served> = served
        .iter()
        .flat_map(|s| {
            hook::worktrees_of(b, &s.root)
                .into_iter()
                .filter(|w| w != &s.root)
                .map(|w| Served {
                    root: w,
                    server: s.server.clone(),
                    worktree: true,
                })
        })
        .collect();
    served.extend(worktrees);
    Ok(Context {
        home: shell.home,
        served,
        exempt: Exempt::new(&globs)?,
        unheld: Vec::new(),
        dirs: Vec::new(),
        writes: None,
        edit_free: false,
        mirror: None,
        kind: kind.to_owned(),
        search_relaxed: relaxed == "relaxed",
        local_builds_denied: builds == "deny",
        check_command: shell.check_command,
        remote: shell.remote,
    })
}

/// The files of FILES that Hrafn does not hold, by its open index (`search/why` with `held`: the verdict `ignored`; an
/// index that is not ready says `unknown`, and `agents/can-answer` then judges the refusal). A folder is not held when
/// the list of the files names none below it (git ignores it). A hub that answers with something else holds the file or
/// folder: the refusal then stands. A hub that fails the question about a file is no Hrafn to call, so the file counts
/// as not held and the call is allowed.
fn unheld_of(
    b: &saman::Blocking,
    c: &mut dyn Calls,
    cx: &Context,
    files: &[String],
) -> Vec<String> {
    let mut out = Vec::new();
    for f in files {
        let Some(root) = cx.root_of(f).map(|s| s.root.clone()) else {
            continue;
        };
        let Ok(rel) = Path::new(f).strip_prefix(&root) else {
            continue;
        };
        if eitri::fs::is_dir(b, f) {
            if !rel.as_os_str().is_empty() && folder_unheld(c, &root, rel) {
                out.push(f.clone());
            }
            continue;
        }
        let params = json!({"root": root, "path": rel, "held": true});
        match c.call("search/why", params, HOOK_SLICE) {
            Ok(v) if v["verdict"] == "ignored" => out.push(f.clone()),
            Ok(_) => {}
            // Hrafn cannot be asked: the search rules fail open (the refusal names a call that cannot be served)
            Err(_) => out.push(f.clone()),
        }
    }
    out
}

/// Whether the hub lists files of ROOT and none of them is below the folder REL.
fn folder_unheld(c: &mut dyn Calls, root: &Path, rel: &Path) -> bool {
    let below = format!("{}/", rel.display());
    let params = json!({"root": root, "query": below, "n": 200});
    c.call("search/files", params, HOOK_SLICE).is_ok_and(|v| {
        v["files"].as_array().is_some_and(|files| {
            !files
                .iter()
                .any(|f| f.as_str().is_some_and(|f| f.starts_with(&below)))
        })
    })
}

/// The folders among FILES.
fn folders_of(b: &saman::Blocking, files: &[String]) -> Vec<String> {
    files
        .iter()
        .filter(|f| eitri::fs::is_dir(b, f))
        .cloned()
        .collect()
}

/// The roots the hub serves (`search/list`).
fn roots_of(c: &mut dyn Calls) -> villa::Result<Vec<PathBuf>> {
    let list = c.call("search/list", json!({"counts": false}), HOOK_SLICE)?;
    Ok(roots(Ok(list)).unwrap_or_default())
}

/// The roots in an answer of `search/list`; none for no answer.
fn roots(said: villa::Result<Value>) -> Option<Vec<PathBuf>> {
    let list = said.ok()?;
    Some(
        list["roots"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|r| r["root"].as_str())
                    .map(PathBuf::from)
                    .collect()
            })
            .unwrap_or_default(),
    )
}

/// `hook stats`.
fn stats(b: &saman::Blocking, env: &Env, since: Option<&str>, as_json: bool) -> i32 {
    let since_ms = match since.map(|s| log::since(s, now_ms())).transpose() {
        Ok(t) => t,
        Err(e) => {
            annall::err_line(&format!("drgnx agents: {e}"));
            return 2;
        }
    };
    let marks = log::marks_path(&runstav::paths::state_dir(env));
    let path = log::path(&runstav::paths::state_dir(env));
    let text = match log::read(b, &path) {
        Ok(t) => t,
        Err(e) => {
            annall::err_line(&format!("drgnx agents: {}: {e}", path.display()));
            return 1;
        }
    };
    let mut s = log::stats(&text, since_ms);
    let calls = log::calls_path(&runstav::paths::state_dir(env));
    match log::read(b, &calls) {
        Ok(t) => log::add_calls(&mut s, &t, since_ms),
        Err(e) => {
            annall::err_line(&format!("drgnx agents: {}: {e}", calls.display()));
            return 1;
        }
    }
    match log::read(b, &marks) {
        Ok(t) => log::add_marks(&mut s, &t, since_ms),
        Err(e) => {
            annall::err_line(&format!("drgnx agents: {}: {e}", marks.display()));
            return 1;
        }
    }
    s.record_faults = record_faults(b, env);
    if as_json {
        annall::out_line(&json!(s).to_string());
    } else {
        annall::out_text(&log::render(&s));
    }
    0
}

/// The faults of the records of outside agents, as the running hub reads them now; none with no hub (it is not started).
fn record_faults(b: &saman::Blocking, env: &Env) -> Option<Vec<String>> {
    let within = Duration::from_secs(5);
    let answer = Client::user(b, env, within)
        .and_then(|mut c| c.call("agents/id-check", json!({}), within))
        .ok()?;
    let mut faults: Vec<String> = serde_json::from_value(answer["faults"].clone()).ok()?;
    if let Some(more) = answer["omitted"].as_u64() {
        faults.push(format!("and {more} more"));
    }
    Some(faults)
}

/// What the user asked of one `setup` run, besides the kind and the place.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SetupOpts {
    pub check: bool,
    pub remove: bool,
    pub yes: bool,
    /// `--tier`; none keeps the entry's own.
    pub tier: Option<ToolTier>,
}

/// `setup`: the plan shown, asked, then written; `--check` only says whether it is current (exit 1 when not).
pub(crate) fn run_setup(
    b2: &saman::Blocking,
    env: &Env,
    kind: Kind,
    project: Option<&Path>,
    opts: SetupOpts,
) -> i32 {
    let SetupOpts {
        check,
        remove,
        yes,
        tier,
    } = opts;
    let fail = |e: &dyn std::fmt::Display| {
        annall::err_line(&format!("drgnx agents setup: {e}"));
        1
    };
    let Some(home) = env.home().filter(|h| h.starts_with('/')) else {
        return fail(&"HOME is not set to an absolute folder");
    };
    // the install's stable path, never the running version's (`update` deletes old versions)
    let bin = crate::update::links::layout_of(env).stable_of(b2);
    let (scope, code) = match project {
        None => (Scope::User, Vec::new()),
        Some(p) => {
            let p = absolute(b2, p);
            let code = if remove {
                Vec::new()
            } else {
                code_roots(b2, env, &p)
            };
            (Scope::Project(p), code)
        }
    };
    if !remove
        && let Scope::Project(p) = &scope
        && let Some(note) = records_note(b2, env, p, Duration::from_secs(5))
    {
        annall::out_line(&note);
    }
    let s = Setup {
        kind,
        scope,
        home: PathBuf::from(home),
        bin,
        code,
    };
    let planned = if remove {
        setup::plan_remove(b2, &s)
    } else {
        setup::plan_with(b2, &s, tier)
    };
    let changes = match planned {
        Ok(c) => c,
        Err(e) => return fail(&e),
    };
    if changes.is_empty() {
        annall::out_line(&format!(
            "the {} kit is {}",
            kind.name(),
            if remove { "not set up here" } else { "current" }
        ));
        return 0;
    }
    annall::out_text(&setup::render(&changes));
    if check {
        annall::out_line("out of date: run `drgnx agents setup` to write it");
        return 1;
    }
    let stdin = std::io::stdin();
    match spurn::terminal::confirm(yes, stdin.is_terminal()) {
        spurn::terminal::Confirm::Go => {}
        spurn::terminal::Confirm::Refuse => {
            annall::err_line("drgnx agents setup: run it in a terminal to confirm, or pass --yes");
            return 2;
        }
        spurn::terminal::Confirm::Ask => {
            if !spurn::terminal::ask(
                "Write these changes?",
                &mut stdin.lock(),
                &mut annall::raw_err(),
            ) {
                annall::err_line("nothing changed");
                return 1;
            }
        }
    }
    match setup::apply(b2, &changes) {
        Ok(kept) => {
            for note in kept {
                annall::out_line(&note);
            }
            annall::out_line("done");
            0
        }
        Err(e) => fail(&e),
    }
}

/// The line for the user when the project of DIR keeps records as files and `agents.record-folders` names no folder
/// (`agents setup` and `doctor` print it); none with no hub to say what the setting is.
pub fn records_note(
    b: &saman::Blocking,
    env: &Env,
    dir: &Path,
    within: Duration,
) -> Option<String> {
    let top = strays::tops(b, &[dir]).pop()?;
    let mut c = Client::user(b, env, within).ok()?;
    let asked = json!({"key": "agents.record-folders", "project": top});
    let v = c.call("settings/get", asked, within).ok()?;
    v["value"]
        .as_array()
        .is_some_and(Vec::is_empty)
        .then(|| strays::unguarded(b, &top))
        .flatten()
}

/// The repositories inside PROJECT the hub serves, each with its server; none, with a note, when the hub does not
/// answer.
fn code_roots(b: &saman::Blocking, env: &Env, project: &Path) -> Vec<Served> {
    let roots = match crate::supervise::ensure_quiet(b, env, crate::supervise::ENSURE_TIMEOUT) {
        0 => Client::user(b, env, Duration::from_secs(5)).and_then(|mut c| roots_of(&mut c)),
        _ => Err(villa::Error::unavailable("the hub did not start")),
    };
    match roots {
        Ok(roots) => hook::served(project, &roots)
            .into_iter()
            .filter(|s| s.server != "drgnx-search")
            .collect(),
        Err(e) => {
            annall::err_line(&format!(
                "drgnx agents setup: no code servers: the hub's roots are not known ({e})"
            ));
            Vec::new()
        }
    }
}

#[cfg(test)]
mod wiring_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents_kit::setup::Kind;

    /// A private folder with the cap of a hub at `hub-x.sock`.
    fn hub_dir(b: &saman::Blocking) -> (tempfile::TempDir, std::path::PathBuf) {
        let d = tempfile::tempdir().unwrap();
        crate::client::tests::private(b, d.path());
        let socket = d.path().join("hub-x.sock");
        eitri::fs::write(b, runstav::paths::cap_path(&socket), "ab".repeat(32)).unwrap();
        (d, socket)
    }

    /// The call waits for its hook: a hub that takes the connection and never says a word costs it [`MARK_WITHIN`]. No
    /// upper bound on the clock here: it would measure the load of the machine; the next test proves the limit.
    #[test]
    fn a_hub_that_does_not_answer_ends_the_hook_as_late() {
        saman::entry(|b| {
            let (_d, socket) = hub_dir(b);
            let _silent = eitri::socket::listen_unix(b, &socket).unwrap();
            let asked = eykt::clock::real_now();
            let said = send_mark(b, &socket, json!({}));
            let took = eykt::clock::real_now().saturating_duration_since(asked);
            assert_eq!(said, log::LATE);
            assert!(took >= MARK_WITHIN, "{took:?}");
        })
        .unwrap();
    }

    #[test]
    fn no_wait_of_a_mark_starts_after_its_deadline() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            crate::client::tests::private(b, d.path());
            let (socket, _) = crate::client::tests::stub_at(
                b,
                d.path().join("hub-x.sock"),
                None,
                Duration::ZERO,
                |v| {
                    (v["method"] == "agents/hook-call")
                        .then(|| vec![json!({"id": v["id"], "result": {"bridge": "b"}})])
                },
            );
            let now = eykt::clock::real_now();
            // the hub answers at once: only the deadline can make the mark late
            assert_eq!(mark_by(b, &socket, json!({}), now), log::LATE);
            let far = now + Duration::from_secs(60);
            assert_eq!(mark_by(b, &socket, json!({}), far), "sent");
        })
        .unwrap();
    }

    /// A hub that accepts nothing and whose queue is full holds a plain connect for ever. Linux: macOS refuses such a
    /// connect at once.
    #[test]
    fn a_mark_to_a_hub_that_takes_no_connection_is_late() {
        if !crate::platform::A_FULL_QUEUE_HOLDS {
            return;
        }
        saman::entry(|b| {
            let (_d, socket) = hub_dir(b);
            let listener = eitri::socket::listen_unix(b, &socket).unwrap();
            rustix::net::listen(&listener, 0).unwrap();
            let mut queued = Vec::new();
            loop {
                match eitri::socket::connect_unix_timeout(b, &socket, Duration::from_millis(10)) {
                    Ok(s) => queued.push(s),
                    Err(e) => {
                        assert_eq!(e.kind(), std::io::ErrorKind::TimedOut, "{e}");
                        break;
                    }
                }
                assert!(queued.len() < 8, "the queue does not fill");
            }
            assert_eq!(send_mark(b, &socket, json!({})), log::LATE);
        })
        .unwrap();
    }

    #[test]
    fn a_call_is_marked_with_its_number_and_its_helper() {
        let input = json!({
            "tool_use_id": "toolu_1", "session_id": "s1", "agent_id": "a1", "agent_type": "builder",
        });
        let mut params = mark_params("claude", &input).unwrap();
        assert!(params["pids"].as_array().is_some_and(|p| !p.is_empty()));
        params["pids"] = json!([]);
        assert_eq!(
            params,
            json!({
                "kind": "claude", "pids": [], "session": "s1", "tool_use_id": "toolu_1",
                "agent_id": "a1", "agent_type": "builder",
            })
        );
        assert_eq!(mark_params("claude", &json!({"session_id": "s1"})), None);
    }

    fn p(args: &[&str]) -> villa::Result<AgentsCommand> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn agents_cli_parses_the_hook_and_setup() {
        assert_eq!(
            p(&["hook", "pre-bash"]).unwrap(),
            AgentsCommand::Hook {
                event: HookEvent::PreBash,
                kind: "claude".into(),
                project: None,
                record: None
            }
        );
        assert_eq!(
            p(&[
                "hook",
                "session-end",
                "--kind",
                "opencode",
                "--project",
                "/w/p"
            ])
            .unwrap(),
            AgentsCommand::Hook {
                event: HookEvent::SessionEnd,
                kind: "opencode".into(),
                project: Some("/w/p".into()),
                record: None
            }
        );
        for event in HookEvent::ALL {
            assert_eq!(HookEvent::parse(event.word()), Some(event));
            assert!(p(&["hook", event.word()]).is_ok(), "{}", event.word());
        }
        assert_eq!(
            p(&["hook", "stats", "--since", "2d", "--json"]).unwrap(),
            AgentsCommand::Stats {
                since: Some("2d".into()),
                json: true
            }
        );
        assert_eq!(
            p(&["setup"]).unwrap(),
            AgentsCommand::Setup {
                kind: Kind::Claude,
                project: Some(".".into()),
                check: false,
                remove: false,
                yes: false,
                tier: None
            }
        );
        assert_eq!(
            p(&["setup", "--kind", "zed", "--user", "--remove", "--yes"]).unwrap(),
            AgentsCommand::Setup {
                kind: Kind::Zed,
                project: None,
                check: false,
                remove: true,
                yes: true,
                tier: None
            }
        );
        assert_eq!(
            p(&["setup", "--project", "/w/p", "--check"]).unwrap(),
            AgentsCommand::Setup {
                kind: Kind::Claude,
                project: Some("/w/p".into()),
                check: true,
                remove: false,
                yes: false,
                tier: None
            }
        );
        assert_eq!(
            p(&["setup", "--user", "--tier", "full"]).unwrap(),
            AgentsCommand::Setup {
                kind: Kind::Claude,
                project: None,
                check: false,
                remove: false,
                yes: false,
                tier: Some(ToolTier::Full)
            }
        );
        for bad in [
            &[][..],
            &["hook"],
            &["hook", "post-commit"],
            &["hook", "pre-bash", "--kind", "zed"],
            &["hook", "stats", "--project", "/x"],
            &["setup", "--kind", "vim"],
            &["setup", "--user", "--project", "/x"],
            &["setup", "--check", "--remove"],
            &["setup", "--tier", "huge"],
            &["setup", "--tier", "full", "--remove"],
            &["frobnicate"],
        ] {
            assert!(p(bad).is_err(), "{bad:?} should not parse");
        }
    }

    // Pattern D (pure): `--record DIR` on any hook, the `record-only` event for the two CLIs that have no setup of
    // ours, and `run` with its flags.
    #[test]
    fn the_record_flag_the_record_only_event_and_run_parse() {
        assert_eq!(
            p(&["hook", "pre-bash", "--record", "/r/hooks"]).unwrap(),
            AgentsCommand::Hook {
                event: HookEvent::PreBash,
                kind: "claude".into(),
                project: None,
                record: Some("/r/hooks".into())
            }
        );
        for kind in ["kimi", "codex"] {
            assert_eq!(
                p(&[
                    "hook",
                    "record-only",
                    "--kind",
                    kind,
                    "--record",
                    "/r/hooks"
                ])
                .unwrap(),
                AgentsCommand::Hook {
                    event: HookEvent::RecordOnly,
                    kind: kind.into(),
                    project: None,
                    record: Some("/r/hooks".into())
                }
            );
        }
        assert!(
            !HookEvent::ALL.contains(&HookEvent::RecordOnly),
            "no setup writes record-only"
        );
        assert_eq!(
            p(&[
                "run",
                "--profile",
                "kimi",
                "--script",
                "/s/turns.toml",
                "--root",
                "/r/root",
                "--keys-fd",
                "3",
                "--json"
            ])
            .unwrap(),
            AgentsCommand::Run(crate::agents_run::RunArgs {
                profile: Some("kimi".into()),
                script: "/s/turns.toml".into(),
                root: Some("/r/root".into()),
                keys_fd: Some(3),
                json: true
            })
        );
        for bad in [
            &["run"][..],
            &["run", "--script"],
            &["run", "--script", "/s", "--keys-fd", "x"],
            &["run", "--script", "/s", "--keys-fd", "-1"],
            &["hook", "record-only", "--kind", "zed"],
        ] {
            assert!(p(bad).is_err(), "{bad:?} should not parse");
        }
    }

    fn fake(prefix: &str, rest: &str) -> String {
        format!("{prefix}{rest}")
    }

    // Pattern D (files in a temp dir): the payload on disk has no key, no env value outside the list and no
    // authorization value, and the recording lint finds nothing in the folder.
    #[test]
    fn a_recorded_payload_is_scrubbed_before_it_is_written() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let bearer = fake("Bearer ", &"aB3dE6gH9k".repeat(4));
            let raw = json!({
                "hook_event_name": "PreToolUse",
                "tool_input": {
                    "command": format!("curl -H 'Authorization: {bearer}' https://example.com"),
                    "env": {"PATH": "/usr/bin", "MY_PRIVATE_THING": "hunter2hunter2hunter2"},
                },
            })
            .to_string();
            let at = record_payload(b, dir.path(), "kimi", "pre-bash", &raw).unwrap();
            assert_eq!(at, dir.path().join("kimi").join("000001-pre-bash.json"));
            let text = eitri::fs::read_to_string(b, &at).unwrap();
            assert!(text.contains("$SECRET"), "{text}");
            assert!(!text.contains("aB3dE6gH9k"), "{text}");
            assert!(!text.contains("hunter2"), "{text}");
            let v: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(v["tool_input"]["env"]["PATH"], "/usr/bin");
            let found = runstav::recording::lint_run(b, dir.path()).unwrap();
            assert!(found.is_empty(), "{found:?}");
        })
        .unwrap();
    }

    // Pattern D (files in a temp dir): a folder that cannot be written is an error of the recorder; the hook itself
    // goes on and exits 0 (an agent's hook never fails the agent).
    #[test]
    fn a_hook_that_cannot_record_still_judges_and_exits_0() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            // a file where the folder should be: no folder can be made under it, whoever runs the test
            let ro = dir.path().join("hooks");
            eitri::fs::write(b, &ro, "not a folder").unwrap();
            assert!(
                record_payload(b, &ro, "kimi", "stop", "{}").is_err(),
                "a folder that cannot be made is refused"
            );
            let home = dir.path().join("home");
            let state = dir.path().join("state");
            let env = Env::new(
                &[
                    (stig::HOME_VAR, home.to_str().unwrap()),
                    (stig::Xdg::State.var(), state.to_str().unwrap()),
                ],
                1000,
            );
            assert_eq!(
                hook_call(b, &env, HookEvent::PreBash, "claude", None, Some(&ro)),
                0
            );
            assert_eq!(
                hook_call(b, &env, HookEvent::RecordOnly, "kimi", None, Some(&ro)),
                0
            );
        })
        .unwrap();
    }

    // Pattern D (two threads): hooks that run at the same moment each get a number of their own.
    #[test]
    fn two_hooks_at_once_get_two_sequence_numbers() {
        saman::entry(|b2| {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().to_path_buf();
            let workers: Vec<_> = (0..2)
                .map(|w| {
                    let root = root.clone();
                    saman::spawn_thread(&format!("rec-hook-{w}"), move |b| {
                        (0..20)
                            .map(|_| record_payload(b, &root, "codex", "stop", "{}").unwrap())
                            .collect::<Vec<_>>()
                    })
                    .unwrap()
                })
                .collect();
            let mut all: Vec<PathBuf> = workers
                .into_iter()
                .flat_map(|h| saman::join(b2, h).unwrap())
                .collect();
            assert_eq!(all.len(), 40);
            all.sort();
            all.dedup();
            assert_eq!(all.len(), 40, "no two hooks share a name");
            assert!(all[0].ends_with("000001-stop.json"));
            assert!(all[39].ends_with("000040-stop.json"));
        })
        .unwrap();
    }
}
