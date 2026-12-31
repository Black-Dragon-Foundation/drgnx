//! Las, the provider locks (`docs/guide/security.md`, "What each provider obeys"; the hub reaches it as
//! `ratatoskr::agents::lock`): `lock::plan(profile, role, effective) ->
//! LaunchPlan` — the argv, environment, session `_meta`, read-only protected paths and hub-written read-only files that
//! make a provider's CLI ask the hub for every permission — `Enforced::{Yes, No(why)}`, and `lock::verify` at session
//! start (a lock that does not hold kills the session).
//!
//! - **Claude:** `_meta.claudeCode.options` (ported from `drgnx-agents-job-claude-options`), with managed ask rules
//!   for the kinds the session's hooks subscribe to ([`LaunchPlan::with_hook_asks`]).
//! - **Codex** (codex-acp 2.x reads its environment only): `INITIAL_AGENT_MODE` (its `read-only` mode, which
//!   [`verify`] checks the adapter reports) and `CODEX_CONFIG`, `/etc/codex/requirements.toml` pinning that mode's
//!   policy and `/etc/codex/config.toml` holding a managed PreToolUse hook that calls the hub's `before_tool` tool,
//!   both bound read-only by the sandbox.
//! - **Kimi Code:** a hub-owned `KIMI_CODE_HOME` whose `config.toml` (manual mode, ask rules) is bound read-only.
//! - **DeepSeek Harness:** a hub-owned `DSH_HOME`, and `--patch` with an overlay keeping `approval.policy: ask`.
//!
//! The provider-specific files that depend on the session (its worktree, its subscribed kinds) are added by
//! [`LaunchPlan::with_locks`]; [`hooked`] says which subscribed kinds reach the hooks, and [`unhooked_refusal`]
//! refuses a session that would run a subscribed kind unhooked.
//!
//! [`LaunchPlan::with_style`] adds the writing style (`ai.writing-style`, `docs/guide/writing-style.md`) the same way,
//! per provider, and says in a [`StyleApplied`] how it reaches the agent.

use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};

use norn::matrix::Effective;
use runstav::methods::matrix::Role;
use serde_json::{Value, json};

use hattr::profiles::{AgentProfile, Login, Provider};

/// Paths in the worktree that stay read-only through Gleipnir whatever the provider (relative: `launch` joins them).
pub const PROTECTED_RO: [&str; 6] = [
    ".claude",
    ".codex",
    ".gemini",
    ".envrc",
    ".git/hooks",
    "mise.toml",
];

/// What the hub never writes into an agent's tree and a runner's returned patch never touches, at any depth: the
/// lock's protected paths (with `.envrc` and `mise.toml`).  Anything under `.git` is refused beside them.
pub const NEVER_RESTORED: [&str; 6] = PROTECTED_RO;

/// Whether the hub may write REL into an agent's tree: never a path of [`NEVER_RESTORED`] (the list a runner's
/// returned patch is refused by too) at any depth, never anything with a `.git` component (`config` and
/// `config.worktree` are pinned by the sandbox but are not in the lock's list), never a secret file
/// ([`stig::secret`]) or a path of EXTRA, the settings' secret paths: the snapshots leave both out
/// (`eykt::snapshot::excludes`).  Compared component by component;
/// on macOS case-folded too, as its default volume is.  Every restore into a tree passes it to
/// `eykt::snapshot::restore_into` (the hub's history and the debugger's forks and bisects).
pub fn restorable(rel: &Path, extra: &[String]) -> bool {
    let fold = |s: &str| {
        if cfg!(target_os = "macos") {
            s.to_lowercase()
        } else {
            s.to_owned()
        }
    };
    let parts: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => Some(fold(&s.to_string_lossy())),
            _ => None,
        })
        .collect();
    if parts.is_empty() || parts.iter().any(|p| p == ".git") {
        return false;
    }
    for e in NEVER_RESTORED {
        let want: Vec<String> = e.split('/').map(fold).collect();
        if parts.windows(want.len()).any(|w| w == want.as_slice()) {
            return false;
        }
    }
    let path = parts.join("/");
    !stig::secret::named(&path)
        && !eykt::snapshot::excludes(extra)
            .iter()
            .filter_map(|x| x.strip_prefix(":(exclude,glob)"))
            .any(|g| forseti::artifact::glob_ok(&fold(g), &path))
}

/// The entries of [`PROTECTED_RO`] that are files (the others are folders): a missing one is created empty to be pinned.
pub const PROTECTED_FILES: [&str; 2] = [".envrc", "mise.toml"];

/// The largest Claude settings file read for deny/ask rules, in bytes.
const SETTINGS_MAX: u64 = 1_048_576;

/// Codex's lock was unproven until the sandboxed launch and the laundering rows passed on it. They do (2026-11-13, a
/// `ctr.sh --sandbox` container, full tier, mock agents: `pair/native-edit-blocked-codex`, `pair/proof-codex` and the
/// four `manager/laundering::*` rows): proven.
const CODEX_LOCK_PROVEN: bool = true;

/// DeepSeek Harness's lock is unproven until the drgnx ask plugin its overlay inserts ships in the installed `dsh`
/// (the fork's `@deepseek-ai/dsh-acp-drgnx-ask`, resolvable from its profile), a sandboxed launch row passes on it, and
/// the session's start can tell the plugin loaded (a patch to a row the bundle lacks is only a Loader warning): flip
/// it then.
const DSH_LOCK_PROVEN: bool = false;

/// Antigravity CLI's lock is unproven: no source states how to make each of its tools ask the ACP client (its modes, its
/// permission rules and `--sandbox` are named, not their effect on `session/request_permission`).  Flip it when a
/// sandboxed launch row shows that every subscribed kind reaches the seam.
const AGY_LOCK_PROVEN: bool = false;

/// The folder under the home where Antigravity CLI keeps its state (`~/.gemini/antigravity-cli`): the lock's login dir.
pub const AGY_LOGIN: &str = "antigravity-cli";

/// Codex's requirements layer and its managed (System) config, bound read-only inside the sandbox; the user's own
/// `/etc` is never touched.
pub const CODEX_REQUIREMENTS: &str = "/etc/codex/requirements.toml";
pub const CODEX_MANAGED: &str = "/etc/codex/config.toml";

/// The codex-acp mode Codex's lock asks for (`INITIAL_AGENT_MODE`): codex-acp 2.5.0's `read-only`
/// (`src/AgentMode.ts:39-51`), whose every turn is `on-request` approvals by the user in Codex's read-only sandbox.
/// codex-acp takes an id it does not know for its default, `agent` (auto review by a model; `:95`, `:144-151`),
/// silently, so the lock holds only when the adapter reports this mode ([`codex_mode_confirmed`]).
pub const CODEX_MODE: &str = "read-only";

/// The mode `verify` puts Claude and Kimi Code in (its `set_mode(sid, "default")` calls).
pub const DEFAULT_MODE: &str = "default";

/// The modes the user may switch a session of PROVIDER to: only ones the lock still holds in (`agents/config`).
/// Claude: `default` and `plan` (plan only reads).  Kimi Code: `default` alone (Kimi Code's plan mode is
/// refused by [`kimi_mode_refused`]).  Antigravity CLI: `default` alone (its other modes, `accept-edits`, `plan` and
/// `auto`, are not confirmed to ask the client, and its lock is not proven).  Codex: none, since its lock pins
/// [`CODEX_MODE`] and every other preset is off the lock.  DeepSeek Harness: none, since it has no modes and its lock
/// is not proven yet.
pub fn allowed_modes(provider: Provider) -> &'static [&'static str] {
    match provider {
        Provider::Claude => &[DEFAULT_MODE, "plan"],
        Provider::Kimi | Provider::Agy => &[DEFAULT_MODE],
        Provider::Codex | Provider::DeepSeek => &[],
    }
}

/// The MCP servers a session can get, whose tools Codex asks about before it runs them.
const CODEX_MCP_SERVERS: [&str; 3] = ["drgnx", "drgnx-search", "drgnx-plugins"];

/// The `drgnx` server's tool Codex's managed PreToolUse hook calls.
pub const BEFORE_TOOL: &str = "before_tool";

/// The hub-owned homes of Kimi Code (`KIMI_CODE_HOME`) and DeepSeek Harness (`DSH_HOME`), under the hub's state
/// folder's `agents/`.
pub const KIMI_HOME: &str = "kimi-code";
pub const DSH_HOME: &str = "dsh";
/// The hub-owned home of a gateway Codex profile (`CODEX_HOME`), beside them.
pub const CODEX_HUB_HOME: &str = "codex";
/// The hub-owned home of a Kimi Code profile that runs on the user's own sign-in (`login = "user"`): per session like
/// [`KIMI_HOME`], with the user's `credentials` folder bound in it ([`LoginUse::User`]).
pub const KIMI_USER_HOME: &str = "kimi-code-user";

/// Whether P is a Kimi Code profile that runs on the user's own Kimi Code sign-in (`login = "user"`): for the user's own
/// chats only, never a job ([`job_login_refusal`]).
pub fn kimi_user_login(p: &AgentProfile) -> bool {
    p.provider() == Some(Provider::Kimi) && p.login == Some(Login::User)
}

/// The name of P's hub-owned Kimi Code home: its own for a profile on the user's sign-in.
fn kimi_home_name(p: &AgentProfile) -> &'static str {
    if kimi_user_login(p) {
        KIMI_USER_HOME
    } else {
        KIMI_HOME
    }
}

/// Kimi Code's folder in the user's own home HOME (`~/.kimi-code`).
pub fn kimi_user_home(home: &Path) -> PathBuf {
    home.join(".kimi-code")
}

/// Kimi Code's credentials folder in the user's own home HOME (`~/.kimi-code/credentials`).
pub fn kimi_user_credentials(home: &Path) -> PathBuf {
    kimi_user_home(home).join("credentials")
}

/// The hosts a Kimi Code session on the user's own sign-in reaches: its model service and its sign-in host (Kimi
/// Code's `DEFAULT_KIMI_CODE_OAUTH_HOST`, `https://auth.kimi.com`; the managed provider's `base_url`,
/// `https://api.kimi.com/coding/v1`).
pub const KIMI_LOGIN_HOSTS: [&str; 2] = ["api.kimi.com:443", "auth.kimi.com:443"];

/// BASE (the hub's Kimi Code config) with the sign-in's part of the user's own `config.toml` USER added: its
/// `default_model`, every provider that has an `oauth` table (its `api_key` and `env` left out) and the models of those
/// providers.  Nothing else of the user's file (hooks, MCP servers, other providers' keys) is carried.
pub fn kimi_user_tables(user: &str, base: &str) -> String {
    let (Ok(user), Ok(mut out)) = (user.parse::<toml::Table>(), base.parse::<toml::Table>()) else {
        return base.to_string();
    };
    let table = |t: &toml::Table, key: &str| match t.get(key) {
        Some(toml::Value::Table(x)) => x.clone(),
        _ => toml::Table::new(),
    };
    let mut providers = toml::Table::new();
    for (name, p) in table(&user, "providers") {
        if let toml::Value::Table(mut p) = p
            && matches!(p.get("oauth"), Some(toml::Value::Table(_)))
        {
            p.remove("api_key");
            p.remove("env");
            providers.insert(name, toml::Value::Table(p));
        }
    }
    if providers.is_empty() {
        return base.to_string();
    }
    let models: toml::Table = table(&user, "models")
        .into_iter()
        .filter(|(_, m)| {
            m.get("provider")
                .and_then(toml::Value::as_str)
                .is_some_and(|p| providers.contains_key(p))
        })
        .collect();
    if let Some(toml::Value::String(d)) = user.get("default_model")
        && models.contains_key(d)
    {
        out.insert("default_model".into(), toml::Value::String(d.clone()));
    }
    out.insert("providers".into(), toml::Value::Table(providers));
    out.insert("models".into(), toml::Value::Table(models));
    toml::to_string(&out).unwrap_or_else(|_| base.to_string())
}

/// Whether P is a gateway Codex profile: one with an `ai` chain that is not `login = "user"`.  It signs in through
/// the hub's gateway (ACP `authenticate` with the `gateway` method) and runs in the hub-owned Codex home, never
/// `~/.codex`.
pub fn codex_gateway(p: &AgentProfile) -> bool {
    p.provider() == Some(Provider::Codex) && p.ai.is_some() && p.login != Some(Login::User)
}

/// The refusal of a job's session of P when P runs on the user's own sign-in (a user-login Codex profile): a job
/// never sees `auth.json`.  `None` for any other profile, and for a session that no job started.
pub fn job_login_refusal(p: &AgentProfile, job: bool) -> Option<String> {
    if job && kimi_user_login(p) {
        return Some(
            "a job never runs on your Kimi Code sign-in: use a gateway Kimi profile".to_string(),
        );
    }
    (job && p.provider() == Some(Provider::Codex) && !codex_gateway(p)).then(|| {
        "a job never runs on your ChatGPT sign-in: use a gateway Codex profile".to_string()
    })
}

/// What a session sees at the root of its CLI's login dir.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HomeRoot {
    /// A hub-owned home: the root is the session's own folder, with the shared entries bound inside it, so whatever
    /// the CLI makes at its root goes with the session.
    PerSession,
    /// The user's own home (`~/.codex`, `~/.claude`): only the named entries are shown.
    Hidden,
}

/// What a session sees at the root of LOGIN_DIR ([`HomeRoot`]): the hub-owned homes ([`KIMI_HOME`], [`DSH_HOME`],
/// [`CODEX_HUB_HOME`]) are per session; the user's own are hidden but for their entries.
pub fn home_root(login_dir: &Path) -> HomeRoot {
    match login_dir.file_name().and_then(|n| n.to_str()) {
        Some(KIMI_HOME | KIMI_USER_HOME | DSH_HOME | CODEX_HUB_HOME) => HomeRoot::PerSession,
        _ => HomeRoot::Hidden,
    }
}

/// The flags that put Kimi Code in a mode that does not ask.
const KIMI_NO_ASK: [&str; 5] = ["--yolo", "-y", "--yes", "--auto-approve", "--auto"];

/// Whether a lock holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Enforced {
    Yes,
    /// Not enforced, and why (shown to the user).
    No(&'static str),
}

/// What launching a session needs from its provider's lock.
#[derive(Clone, Debug, PartialEq)]
pub struct LaunchPlan {
    pub argv: Vec<OsString>,
    /// Added to the process environment (the profile's own `env` is `launch`'s).
    pub env: Vec<(String, String)>,
    /// `_meta` of `session/new` and `session/load`.
    pub session_meta: Option<Value>,
    pub protected_ro: Vec<PathBuf>,
    /// The one place under the home where the CLI keeps its login token (`~/.claude`, `~/.codex`, `~/.gemini/antigravity-cli`): the
    /// sandbox shows this CLI alone what [`login_entries`] names of it (Task 10).
    pub login_dir: Option<PathBuf>,
    pub enforced: Enforced,
    /// The session's gateway token is good on its `gateway.sock`: the sandbox relays a port to that socket and points
    /// `ANTHROPIC_BASE_URL` at it (`sandbox::session_spec`).  Set by the session's start for a gateway profile, never
    /// by a lock.
    pub gateway: bool,
    /// The session's shell steps are traced (`work::trace`): per step through Gleipnir's wrapper, or over the whole
    /// tree; the spec gets the hand-off socket (`sandbox::session_spec`).  Set by the session's start, never by a lock.
    pub trace: Option<gleipnir::trace::Scope>,
    /// Hub-written files the agent reads and never writes, `(path, content)`: one in the session's own folder is
    /// written there (the agent reads that folder and never writes it, on every target); one elsewhere (Codex's
    /// `/etc/codex` files, Kimi Code's `config.toml`) is bound read-only at its path, which only the full tier can do
    /// (`sandbox::session_spec` refuses the launch elsewhere).
    pub ro_files: Vec<(PathBuf, Vec<u8>)>,
    /// Variables that get the gateway's base URL beside `ANTHROPIC_BASE_URL` on a gateway plan (Kimi Code's
    /// `KIMI_MODEL_BASE_URL`, DeepSeek Harness's `DEEPSEEK_BASE_URL`).
    pub gateway_url_env: Vec<String>,
    /// The CLI reads its sign-in from the keyring: the session gets the bus of the guard of that one entry
    /// (`paths::SESSION_SECRETS_SOCKET`), never the user's session bus.  Antigravity CLI with no key only.
    pub secrets_bus: bool,
    /// The program starts in an empty folder of the session, not in the project: Claude's adapter runs `claude auth
    /// status` in its own folder before a session, where a project's settings would change what it says.  The session's
    /// folder goes to it by `session/new`.
    pub starts_apart: bool,
    /// The agent program's own folder, its `HOME` and writable ([`AGENT_HOMES`]): for one of an extension only.
    pub own_home: Option<PathBuf>,
}

/// The folder of the data folder that holds the homes of extensions' agent programs, one for each extension.
pub const AGENT_HOMES: &str = "agent-homes";

/// Where a session's lock puts what it writes, and what it reads of the host.
#[derive(Clone, Debug)]
pub struct LockAt {
    /// The session's working folder (Codex marks it untrusted).
    pub cwd: PathBuf,
    /// The session's own lock folder (`lock` in its session dir): DeepSeek's overlay.
    pub dir: PathBuf,
    /// A recording hub's `hooks` folder: Kimi Code's and Codex's config then run `ratatoskr agents hook record-only`
    /// on each of their events, which writes the payload there (none: the files hold no such hook).
    pub record: Option<PathBuf>,
    /// The hub's MCP servers of the session (stdio): Codex's managed file defines each one completely.
    pub mcp: Vec<McpEntry>,
}

/// One MCP server the hub gives a session, as a stdio transport.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpEntry {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
}

impl LockAt {
    /// The lock folder of the session whose dir is RUN, working in CWD.
    pub fn new(cwd: &Path, run: &Path) -> LockAt {
        LockAt {
            cwd: cwd.to_path_buf(),
            dir: run.join("lock"),
            record: None,
            mcp: Vec::new(),
        }
    }

    /// This lock for a session whose hub MCP servers are SERVERS.
    pub fn mcp(mut self, servers: Vec<McpEntry>) -> LockAt {
        self.mcp = servers;
        self
    }

    /// This lock in a recording hub, whose hook payloads go to HOOKS.
    pub fn recording(mut self, hooks: PathBuf) -> LockAt {
        self.record = Some(hooks);
        self
    }
}

/// A lock that does not hold: the session is killed.
#[derive(Debug, PartialEq, Eq)]
pub struct LockBroken(pub String);

impl fmt::Display for LockBroken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the provider's lock does not hold: {}", self.0)
    }
}

impl std::error::Error for LockBroken {}

/// The options a job session's Claude Code gets (`_meta.claudeCode.options`): the port of
/// `drgnx-agents-job-claude-options` (core/drgnx-agents.el).
fn claude_options() -> Value {
    json!({
        "allowDangerouslySkipPermissions": false,
        "managedSettings": {
            "allowManagedPermissionRulesOnly": true,
            "allowManagedHooksOnly": true,
            "permissions": {
                "disableBypassPermissionsMode": "disable",
                "disableAutoMode": "disable",
                "ask": CLAUDE_ALWAYS_ASK,
            },
        },
        "strictMcpConfig": true,
        "settings": {"sandbox": {"enabled": false}},
        // the project's own settings only through a root the hub makes (`project_settings`)
        "settingSources": ["user"],
    })
}

/// `NAME=value` strings as the agent's process sees them, as an object: the first entry of a name decides, so a bare
/// name before a value leaves it out (`drgnx-agents--env-object`).
fn env_object(env: &[String]) -> Value {
    let mut seen: Vec<&str> = Vec::new();
    let mut object = serde_json::Map::new();
    for e in env {
        let (name, value) = match e.split_once('=') {
            Some((n, v)) => (n, Some(v)),
            None => (e.as_str(), None),
        };
        if name.is_empty() || seen.contains(&name) {
            continue;
        }
        seen.push(name);
        if let Some(v) = value {
            object.insert(name.to_string(), Value::String(v.to_string()));
        }
    }
    Value::Object(object)
}

/// What Claude Code's `acceptEdits` mode lets through with no question: its edit tools and its file commands
/// (code.claude.com/docs/en/permission-modes). A project's subagent can set that mode for itself, so each is a managed
/// ask rule of every Claude session and the hub decides it in every mode. A redirect (`> file`) is no command of a
/// rule.
pub const CLAUDE_ALWAYS_ASK: [&str; 11] = [
    "Edit",
    "Write",
    "MultiEdit",
    "NotebookEdit",
    "Bash(mkdir *)",
    "Bash(touch *)",
    "Bash(rm *)",
    "Bash(rmdir *)",
    "Bash(mv *)",
    "Bash(cp *)",
    "Bash(sed *)",
];

/// The prompt cache time to live a Claude session is asked for, and its length in seconds.
pub const LONG_CACHE_TTL: &str = "1h";
pub const LONG_CACHE_SECS: f64 = 3600.0;

/// Whether a lock asks a Claude session of profile P in ROLE for the long cache: a gateway worker or manager (a chat
/// keeps the five minutes).  A subscription's main conversation gets the hour from Claude Code itself.
pub fn gateway_long_cache(p: &AgentProfile, role: Role) -> bool {
    p.ai.is_some() && matches!(role, Role::Worker | Role::Manager)
}

/// The launch plan of profile P in ROLE.  `_e` (what the session may do) does not shape a lock: every action goes
/// through the matrix at the permission seam; a lock only makes the CLI ask.
pub fn plan(p: &AgentProfile, role: Role, _e: &Effective) -> LaunchPlan {
    let protected_ro: Vec<PathBuf> = PROTECTED_RO.iter().map(PathBuf::from).collect();
    let mut argv: Vec<OsString> = p.command.iter().map(OsString::from).collect();
    let mut env = Vec::new();
    let mut session_meta = None;
    let mut ro_files = Vec::new();
    let enforced = match p.provider() {
        None => Enforced::No("drgnx has no lock for this agent's CLI"),
        Some(Provider::Claude) => {
            // no telemetry, error reports or update checks: the session's proxy denies those hosts anyway, and a
            // sandboxed CLI should not keep trying them (code.claude.com/docs/en/network-config, env-vars)
            env.push((
                "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".to_string(),
                "1".to_string(),
            ));
            if gateway_long_cache(p, role) {
                env.push((
                    "CLAUDE_CODE_PROMPT_CACHE_TTL".to_string(),
                    LONG_CACHE_TTL.to_string(),
                ));
            }
            let mut all: Vec<String> = p.env.clone();
            all.extend(env.iter().map(|(k, v)| format!("{k}={v}")));
            let mut options = claude_options();
            options["env"] = env_object(&all);
            session_meta = Some(json!({"claudeCode": {"options": options}}));
            Enforced::Yes
        }
        Some(Provider::Codex) => {
            // codex-acp 2.x reads its environment only (an argv `-c` is a no-op there, and a profile's own one is
            // dropped): every turn carries its mode's approval policy and sandbox (`CodexAcpClient.ts`, `sendPrompt`),
            // so the policy is the mode, CODEX_CONFIG says the same, and the two read-only files of /etc/codex pin it.
            argv = strip(argv, &[], &["-c", "--config"]);
            env.push(("INITIAL_AGENT_MODE".to_string(), CODEX_MODE.to_string()));
            env.push(("CODEX_CONFIG".to_string(), codex_config(None)));
            // the hub's MCP servers are complete tables of the managed file (`codex_managed`, `LockAt::mcp`); codex-acp
            // 2.13 skips a requested server whose name the config already defines, so Codex runs that one entry
            // a gateway profile: the hub-owned home, and no ChatGPT sign-in offered (it signs in through the gateway)
            if codex_gateway(p)
                && let Some(home) = hub_home(CODEX_HUB_HOME)
            {
                env.push((
                    "CODEX_HOME".to_string(),
                    home.to_string_lossy().into_owned(),
                ));
                env.push(("NO_BROWSER".to_string(), "1".to_string()));
            }
            ro_files.push((
                PathBuf::from(CODEX_REQUIREMENTS),
                CODEX_REQUIREMENTS_TOML.as_bytes().to_vec(),
            ));
            ro_files.push((
                PathBuf::from(CODEX_MANAGED),
                codex_managed(false, None, &[]),
            ));
            if CODEX_LOCK_PROVEN {
                Enforced::Yes
            } else {
                Enforced::No(
                    "Codex's lock is not proven yet (sandboxed launch and laundering rows)",
                )
            }
        }
        Some(Provider::Kimi) => {
            // no mode that does not ask; its one config file is the hub's (`with_locks` writes the ask rules)
            argv = strip(argv, &KIMI_NO_ASK, &[]);
            if let Some(home) = hub_home(kimi_home_name(p)) {
                env.push((
                    "KIMI_CODE_HOME".to_string(),
                    home.to_string_lossy().into_owned(),
                ));
                ro_files.push((home.join("config.toml"), kimi_config(&[], None)));
            }
            Enforced::Yes
        }
        Some(Provider::DeepSeek) => {
            if let Some(home) = hub_home(DSH_HOME) {
                env.push(("DSH_HOME".to_string(), home.to_string_lossy().into_owned()));
            }
            if DSH_LOCK_PROVEN {
                Enforced::Yes
            } else {
                Enforced::No(
                    "DeepSeek Harness's lock is not proven yet (the drgnx ask plugin ships with its fork)",
                )
            }
        }
        Some(Provider::Agy) => {
            // the hub answers every permission request itself: never the flag that approves them all
            argv = strip(argv, &["--dangerously-skip-permissions"], &[]);
            if AGY_LOCK_PROVEN {
                Enforced::Yes
            } else {
                Enforced::No(
                    "Antigravity CLI's lock is not proven yet (no source says how to make each tool ask the client)",
                )
            }
        }
    };
    let login_dir = p.provider().and_then(|pv| {
        let name = match pv {
            Provider::Claude => ".claude",
            Provider::Codex if codex_gateway(p) => return hub_home(CODEX_HUB_HOME),
            Provider::Codex => ".codex",
            Provider::Agy => ".gemini/antigravity-cli",
            Provider::Kimi => return hub_home(kimi_home_name(p)),
            Provider::DeepSeek => return hub_home(DSH_HOME),
        };
        stig::var_os(stig::HOME_VAR)
            .filter(|h| !h.is_empty())
            .map(|h| PathBuf::from(h).join(name))
    });
    LaunchPlan {
        argv,
        env,
        session_meta,
        protected_ro,
        login_dir,
        enforced,
        gateway: false,
        trace: None,
        ro_files,
        gateway_url_env: Vec::new(),
        secrets_bus: keyring_sign_in(p),
        starts_apart: p.provider() == Some(Provider::Claude),
        own_home: None,
    }
}

/// ARGV without the flags in DROP and the flags in DROP_WITH_VALUE with the value after each (or joined by `=`).  The
/// program itself is kept.
fn strip(argv: Vec<OsString>, drop: &[&str], drop_with_value: &[&str]) -> Vec<OsString> {
    let mut kept: Vec<OsString> = Vec::new();
    let mut skip = false;
    for (i, a) in argv.into_iter().enumerate() {
        let s = a.to_string_lossy();
        if i == 0 {
            kept.push(a);
        } else if skip {
            skip = false;
        } else if drop_with_value.contains(&s.as_ref()) {
            skip = true;
        } else if !(drop.contains(&s.as_ref())
            || drop_with_value
                .iter()
                .any(|f| s.starts_with(&format!("{f}="))))
        {
            kept.push(a);
        }
    }
    kept
}

/// The hub-owned home NAME of a CLI (`agents/NAME` in the hub's state folder).
fn hub_home(name: &str) -> Option<PathBuf> {
    let state = runstav::paths::state_dir(&runstav::paths::Env::process());
    (!state.as_os_str().is_empty()).then(|| state.join("agents").join(name))
}

/// What a session's Codex runs under (`CODEX_CONFIG`): [`CODEX_MODE`]'s policy (approvals the user's client gives,
/// never a reviewer model; Codex's read-only sandbox inside Gleipnir, so a write or a network call asks); no hosted web
/// search (it can neither ask nor be hooked); the MCP tools prompt; CWD (when known) is untrusted, so a
/// `.codex/config.toml` in it is not loaded as the user's.  Never `approval_policy = "untrusted"`: Codex 0.165 refuses
/// a config that has it (`core/src/config/mod.rs:3898-3903`).
fn codex_config(cwd: Option<&Path>) -> String {
    // No `mcp_servers` here: the hub's servers are complete tables of the managed file (`codex_managed`), one
    // definition in one place.
    let mut c = json!({
        "approval_policy": "on-request",
        "approvals_reviewer": "user",
        "sandbox_mode": "read-only",
        "web_search": "disabled",
    });
    if let Some(cwd) = cwd {
        let mut projects = serde_json::Map::new();
        projects.insert(
            cwd.to_string_lossy().into_owned(),
            json!({"trust_level": "untrusted"}),
        );
        c["projects"] = Value::Object(projects);
    }
    c.to_string()
}

/// Codex's requirements layer (`config/src/config_requirements.rs:1044-1094`): only [`CODEX_MODE`]'s policy, and only
/// managed hooks.  A turn in another codex-acp mode (`agent`: the `auto_review` reviewer; `workspace-write`: its
/// sandbox; `agent-full-access`: `never`) breaks one of them, and Codex refuses it (`core/src/session/
/// step_settings.rs:283-291`; the sandbox, `config/src/config_requirements.rs:1929-1958`).
const CODEX_REQUIREMENTS_TOML: &str = "\
# drgnx: the hub's requirements for this session's Codex (read-only inside its sandbox).
allowed_approval_policies = [\"on-request\"]
allowed_approvals_reviewers = [\"user\"]
allowed_sandbox_modes = [\"read-only\"]
allowed_web_search_modes = [\"disabled\"]
allow_managed_hooks_only = true
";

/// Codex's managed config: with HOOK, a PreToolUse hook on every tool that calls the `drgnx` server's
/// [`BEFORE_TOOL`] (Codex fails it open on a timeout or an error; its approvals still fail closed).  Each of MCP, the
/// hub's servers of the session, is one complete table (its stdio transport and the prompt mode of its tools): Codex
/// checks every layer on its own, so a table with no transport is invalid in any layer, and codex-acp 2.13 skips a
/// requested server whose name the config defines, so this is the one definition.  The strings are JSON, which is
/// TOML's basic string.
fn codex_managed(hook: bool, record: Option<&Path>, mcp: &[McpEntry]) -> Vec<u8> {
    let mut t = String::from(
        "# drgnx: the hub's managed layer for this session's Codex (read-only inside its sandbox).\n",
    );
    for s in mcp
        .iter()
        .filter(|s| CODEX_MCP_SERVERS.contains(&s.name.as_str()))
    {
        t.push_str(&format!(
            "\n[mcp_servers.{}]\ncommand = {}\nargs = {}\ndefault_tools_approval_mode = \"prompt\"\n",
            s.name,
            Value::from(s.command.as_str()),
            Value::from(s.args.clone()),
        ));
    }
    if hook {
        t.push_str(&format!(
            "\n[[hooks.PreToolUse]]\nmatcher = \".*\"\n\n[[hooks.PreToolUse.hooks]]\ntype = \"mcp_tool\"\n\
             server = \"drgnx\"\ntool = \"{BEFORE_TOOL}\"\ntimeout = 10\n"
        ));
    }
    if let Some(dir) = record {
        let command = record_command("codex", dir);
        for event in CODEX_RECORD_EVENTS {
            t.push_str(&format!(
                "\n[[hooks.{event}]]\nmatcher = \".*\"\n\n[[hooks.{event}.hooks]]\ntype = \"command\"\n\
                 command = \"{command}\"\ntimeout = 10\n"
            ));
        }
    }
    t.into_bytes()
}

/// The events of Codex's hooks a recording hub keeps the payloads of.
const CODEX_RECORD_EVENTS: [&str; 6] = [
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PermissionRequest",
    "PostToolUse",
    "Stop",
];

/// The events of Kimi Code's hooks a recording hub keeps the payloads of.
const KIMI_RECORD_EVENTS: [&str; 12] = [
    "SessionStart",
    "SessionEnd",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionRequest",
    "Stop",
    "StopFailure",
    "PreCompact",
    "PostCompact",
    "Interrupt",
];

/// The command of a record hook: it writes the payload into DIR (a recording hub's `hooks` folder) and judges nothing.
fn record_command(kind: &str, dir: &Path) -> String {
    format!(
        "drgnx agents hook record-only --kind {kind} --record {}",
        dir.display()
    )
}

/// Kimi Code's tools of each kind it approves or may approve itself; any other tool falls back to asking in manual
/// mode.
fn kimi_tools(kind: &str) -> &'static [&'static str] {
    match kind {
        "read" => &["Read", "ReadMediaFile"],
        "search" => &["Glob", "Grep"],
        "fetch" => &["FetchURL", "WebSearch"],
        "execute" => &["Bash", "TaskStop"],
        "edit" => &["Write", "Edit"],
        "think" => &["Agent"],
        _ => &[],
    }
}

/// Kimi Code's config: manual mode, no plan mode at start (`default_plan_mode` would enter it,
/// `packages/agent-core-v2/src/features/plan/configSection.ts:5-13`), and a user ask rule (which beats its default
/// approvals) for its edit tools and for each tool of KINDS. The edit tools always ask: in manual mode Kimi Code
/// approves `Write` and `Edit` in a git work tree by itself (`git-cwd-write-approve`), and a write that does not ask
/// skips the matrix and has no record.
fn kimi_config(kinds: &[&str], record: Option<&Path>) -> Vec<u8> {
    let mut t = String::from(
        "# drgnx: the hub's config for this session's Kimi Code (read-only inside its sandbox).\n\
         default_permission_mode = \"manual\"\n\
         default_plan_mode = false\n",
    );
    let others = kinds.iter().copied().filter(|k| *k != "edit");
    for tool in std::iter::once("edit").chain(others).flat_map(kimi_tools) {
        t.push_str(&format!(
            "\n[[permission.rules]]\ntool = \"{tool}\"\ndecision = \"ask\"\nscope = \"user\"\n"
        ));
    }
    if let Some(dir) = record {
        let command = record_command("kimi", dir);
        for event in KIMI_RECORD_EVENTS {
            t.push_str(&format!(
                "\n[[hooks]]\nevent = \"{event}\"\ncommand = \"{command}\"\ntimeout = 10\n"
            ));
        }
    }
    t.into_bytes()
}

/// DeepSeek Harness's overlay, as `--patch` reads it (0.2.2: a top-level YAML array of loader patches; anything else
/// stops its boot, `packages/boot/app-boot/src/index.ts:536-545`, `:571-589`): the `sandbox-policy` row's mode
/// full-access (Gleipnir is the one sandbox) and, set apart from it, the `approval` row's policy `ask` (the base bundle
/// ties that mode to `never`, which rejects every ask: `packages/bundle/base/cordis.patch.yml:243-262`); the drgnx
/// ask plugin, inserted, asks for the tools of KINDS (the fork's `packages/acp/acp-drgnx-ask`, whose fixture
/// `tests/fixtures/drgnx.overlay.yml` this is).
fn dsh_overlay(kinds: &[&str]) -> Vec<u8> {
    format!(
        "# drgnx: the hub's overlay for this session's DeepSeek Harness (read-only inside its sandbox).\n\
         - id: sandbox-policy\n  config:\n    mode: danger-full-access\n\n\
         - id: approval\n  config:\n    policy: ask\n\n\
         - insert:\n    - id: drgnx-ask\n      name: '@deepseek-ai/dsh-acp-drgnx-ask'\n      config:\n        kinds: [{}]\n",
        kinds.join(", ")
    )
    .into_bytes()
}

impl LaunchPlan {
    /// The lock's files for PROFILE's session at AT, given the KINDS its `before-tool` hooks and rules subscribe to
    /// (`drgnx` is the hub's own servers', and needs nothing of a lock): Codex's config for its worktree and, with a
    /// kind, its managed hook; Kimi Code's ask rules; DeepSeek Harness's overlay.  Claude's
    /// ask rules are [`LaunchPlan::with_hook_asks`]'s.
    pub fn with_locks(
        mut self,
        b: &saman::Blocking,
        p: &AgentProfile,
        kinds: &[String],
        at: &LockAt,
    ) -> Self {
        let mut kinds: Vec<&str> = kinds
            .iter()
            .map(String::as_str)
            .filter(|k| *k != "drgnx")
            .collect();
        kinds.sort_unstable();
        kinds.dedup();
        match p.provider() {
            Some(Provider::Codex) => {
                set_env(&mut self.env, "CODEX_CONFIG", codex_config(Some(&at.cwd)));
                self.put_file(
                    PathBuf::from(CODEX_MANAGED),
                    codex_managed(!kinds.is_empty(), at.record.as_deref(), &at.mcp),
                );
            }
            Some(Provider::Kimi) => {
                if let Some(home) = self.login_dir.clone() {
                    let mut config = kimi_config(&kinds, at.record.as_deref());
                    if kimi_user_login(p)
                        && let Some(h) = stig::var_os(stig::HOME_VAR).filter(|h| !h.is_empty())
                        && let Ok(user) = eitri::fs::read_to_string(
                            b,
                            kimi_user_home(Path::new(&h)).join("config.toml"),
                        )
                    {
                        // the sign-in's part of the user's own config only (providers with `oauth`, their models)
                        config =
                            kimi_user_tables(&user, &String::from_utf8_lossy(&config)).into_bytes();
                    }
                    self.put_file(home.join("config.toml"), config);
                }
            }
            Some(Provider::DeepSeek) => {
                let file = at.dir.join("dsh-overlay.yml");
                self.argv.push("--patch".into());
                self.argv.push(file.clone().into());
                self.put_file(file, dsh_overlay(&kinds));
            }
            _ => {}
        }
        self
    }

    /// PATH's content is BYTES (replacing what the plan had for it).
    fn put_file(&mut self, path: PathBuf, bytes: Vec<u8>) {
        self.ro_files.retain(|(p, _)| *p != path);
        self.ro_files.push((path, bytes));
    }

    /// A gateway profile of Kimi Code or DeepSeek Harness: the gateway's URL and the session's own token (from P's
    /// `ANTHROPIC_BASE_URL` and `ANTHROPIC_AUTH_TOKEN`, which the session's start put there) in the variables its CLI
    /// reads, so no provider key ever reaches it; a sandboxed plan's URL is its relay's (`gateway_url_env`).  A no-op
    /// for another provider or a profile with no gateway token.
    pub fn with_gateway_env(mut self, p: &AgentProfile) -> Self {
        let var = |name: &str| {
            p.env.iter().rev().find_map(|e| {
                e.split_once('=')
                    .filter(|(k, v)| *k == name && !v.is_empty())
                    .map(|(_, v)| v.to_string())
            })
        };
        let Some(token) = var("ANTHROPIC_AUTH_TOKEN") else {
            return self;
        };
        let url = var("ANTHROPIC_BASE_URL");
        let (url_var, mut extra) = match p.provider() {
            Some(Provider::Kimi) => (
                "KIMI_MODEL_BASE_URL",
                vec![
                    ("KIMI_MODEL_PROVIDER_TYPE", "anthropic".to_string()),
                    ("KIMI_MODEL_API_KEY", token),
                ],
            ),
            Some(Provider::DeepSeek) => ("DEEPSEEK_BASE_URL", vec![("DEEPSEEK_API_KEY", token)]),
            _ => return self,
        };
        if p.provider() == Some(Provider::Kimi)
            && let Some(m) = &p.model
        {
            extra.push(("KIMI_MODEL_NAME", m.clone()));
        }
        if let Some(u) = url {
            extra.push((url_var, u));
        }
        for (k, v) in extra {
            set_env(&mut self.env, k, v);
        }
        self.gateway_url_env = vec![url_var.to_string()];
        self
    }

    /// Makes the hub-owned home of the plan's CLI (Kimi Code's, DeepSeek Harness's, a gateway Codex's: 0700), and an
    /// empty file at each of its read-only files' paths in it, where the sandbox binds the session's copy.  A no-op
    /// for another CLI.
    pub fn make_home(&self, b: &saman::Blocking) -> std::io::Result<()> {
        let Some(home) = self
            .login_dir
            .as_ref()
            .filter(|d| home_root(d) == HomeRoot::PerSession)
        else {
            return Ok(());
        };
        eitri::fs::create_dir_all(b, home)?;
        runstav::paths::private_dir(b, home)?;
        for (path, _) in self.ro_files.iter().filter(|(p, _)| p.starts_with(home)) {
            if eitri::fs::symlink_metadata(b, path).is_err() {
                eitri::fs::write(b, path, b"")?;
            }
        }
        Ok(())
    }
}

/// How a writing style reaches a session of a provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StyleVia {
    /// The ACP `systemPrompt` field (Claude Code, Codex), when the agent advertises it.
    SystemPrompt,
    /// `_meta.systemPrompt.append`: the Claude Code adapter's own field, for an adapter that has no `systemPrompt` yet.
    Meta,
    /// A hub-written read-only instruction file the CLI reads (Kimi Code's `AGENTS.md`, Antigravity's global rule).
    File,
    /// An entry of the overlay the CLI boots with (DeepSeek Harness's persona suffix).
    Overlay,
    /// A block before the first prompt of the session: the provider has no standing instruction the hub can set.
    FirstPrompt,
}

impl StyleVia {
    /// The word the wire and the session card use.
    pub fn as_str(self) -> &'static str {
        match self {
            StyleVia::SystemPrompt => "system-prompt",
            StyleVia::Meta => "meta",
            StyleVia::File => "file",
            StyleVia::Overlay => "overlay",
            StyleVia::FirstPrompt => "first-prompt",
        }
    }

    /// The way a connection took the text ([`hermod::Conn::style_route`]).
    pub fn of_route(route: hermod::StyleRoute) -> StyleVia {
        match route {
            hermod::StyleRoute::SystemPrompt => StyleVia::SystemPrompt,
            hermod::StyleRoute::Meta => StyleVia::Meta,
            hermod::StyleRoute::FirstPrompt => StyleVia::FirstPrompt,
        }
    }
}

/// A writing style in a session's launch: its name, how it reaches the CLI, and what the connection still has to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StyleApplied {
    pub name: String,
    pub via: StyleVia,
    /// The text for the ACP connection ([`hermod::Conn::set_style`]) with the fallback for an agent that has no
    /// `systemPrompt`; none when the style goes in a file or an overlay.
    pub acp: Option<(String, hermod::StyleFallback)>,
    /// The style text is also in Claude Code's subagents' system prompt (`append-subagent-system-prompt`).
    pub subagents: bool,
}

/// Claude Code's flag for the system prompt of its subagents, as `extraArgs` carries it.
pub const CLAUDE_SUBAGENT_FLAG: &str = "append-subagent-system-prompt";

/// Antigravity CLI's global rule file of the style, relative to the home: an `always_on` rule is in the system prompt on
/// every turn (antigravity.google/docs/rules).
pub const AGY_STYLE_RULE: &str = ".gemini/config/rules/drgnx-writing-style.md";

/// The overlay entry that gives DeepSeek Harness's system prompt the style as its persona suffix (a JSON string is a
/// YAML string).
fn dsh_persona(text: &str) -> String {
    format!(
        "\n- id: system-prompt\n  config:\n    personaSuffix: {}\n",
        Value::String(text.to_string())
    )
}

impl LaunchPlan {
    /// The plan with the writing STYLE (none: the plan as it is, and nothing is added) in the way P's CLI takes a standing
    /// instruction, and what was done.  Call it after [`LaunchPlan::with_locks`] (DeepSeek Harness's entry joins the lock's
    /// overlay).
    /// - Claude Code and Codex: the connection sends the text as the ACP `systemPrompt` ([`StyleApplied::acp`]);
    ///   Claude Code adds `_meta.systemPrompt.append` for an adapter that has no `systemPrompt`, and its subagents get the
    ///   text through `extraArgs`; Codex falls back to the first prompt.
    /// - Kimi Code: a read-only `AGENTS.md` in its hub-owned home.
    /// - DeepSeek Harness: a `personaSuffix` in the `system-prompt` entry of its overlay.
    /// - Antigravity CLI: a read-only global rule bound inside its sandbox only ([`AGY_STYLE_RULE`]).
    /// - Any other CLI: a block before the first prompt.
    pub fn with_style(
        mut self,
        p: &AgentProfile,
        style: Option<&hattr::styles::Style>,
    ) -> (Self, Option<StyleApplied>) {
        let Some(style) = style else {
            return (self, None);
        };
        let text = style.text.as_str();
        let done = |via, acp, subagents| {
            Some(StyleApplied {
                name: style.name.clone(),
                via,
                acp,
                subagents,
            })
        };
        let first_prompt = || {
            done(
                StyleVia::FirstPrompt,
                Some((text.to_string(), hermod::StyleFallback::FirstPrompt)),
                false,
            )
        };
        let applied = match p.provider() {
            Some(Provider::Claude) => {
                if let Some(options) = self
                    .session_meta
                    .as_mut()
                    .and_then(|m| m.pointer_mut("/claudeCode/options"))
                {
                    let mut args = serde_json::Map::new();
                    args.insert(CLAUDE_SUBAGENT_FLAG.to_string(), Value::String(text.into()));
                    options["extraArgs"] = Value::Object(args);
                }
                done(
                    StyleVia::SystemPrompt,
                    Some((text.to_string(), hermod::StyleFallback::Meta)),
                    true,
                )
            }
            Some(Provider::Codex) => done(
                StyleVia::SystemPrompt,
                Some((text.to_string(), hermod::StyleFallback::FirstPrompt)),
                false,
            ),
            Some(Provider::Kimi) => match self.login_dir.clone() {
                Some(home) => {
                    self.put_file(home.join("AGENTS.md"), text.as_bytes().to_vec());
                    done(StyleVia::File, None, false)
                }
                None => first_prompt(),
            },
            Some(Provider::DeepSeek) => {
                let overlay = self
                    .ro_files
                    .iter_mut()
                    .find(|(path, _)| path.file_name().is_some_and(|n| n == "dsh-overlay.yml"));
                match overlay {
                    Some((_, bytes)) => {
                        bytes.extend_from_slice(dsh_persona(text).as_bytes());
                        done(StyleVia::Overlay, None, false)
                    }
                    None => first_prompt(),
                }
            }
            Some(Provider::Agy) => match stig::var_os(stig::HOME_VAR).filter(|h| !h.is_empty()) {
                Some(home) => {
                    let rule = format!("---\ntrigger: always_on\n---\n\n{text}\n");
                    self.put_file(PathBuf::from(home).join(AGY_STYLE_RULE), rule.into_bytes());
                    done(StyleVia::File, None, false)
                }
                None => first_prompt(),
            },
            None => first_prompt(),
        };
        (self, applied)
    }
}

/// Sets NAME to VALUE in ENV (the first entry of NAME, else a new one at the end).
fn set_env(env: &mut Vec<(String, String)>, name: &str, value: String) {
    match env.iter_mut().find(|(k, _)| k == name) {
        Some((_, v)) => *v = value,
        None => env.push((name.to_string(), value)),
    }
}

/// The refusal of PROFILE's session when HOOKED has a subscribed kind its agent would run unhooked: the lock can make
/// it neither ask nor withhold it.  `None` when every subscribed kind reaches the hooks or has no tool.
pub fn unhooked_refusal(
    p: &AgentProfile,
    hooked: Option<&runstav::methods::agents::Hooked>,
) -> Option<String> {
    let h = hooked.filter(|h| !h.unhooked.is_empty())?;
    let kinds = h.unhooked.join(", ");
    Some(format!(
        "{} would run {kinds} steps unhooked ({}), and a before-tool hook or rule subscribes to them: drgnx does not \
         start it",
        p.name,
        h.why.as_deref().unwrap_or("its lock cannot make them ask")
    ))
}

/// How a session's CLI uses one entry of its login dir.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginUse {
    /// It loads it (its settings, your instructions and commands): readable, never writable.
    Read,
    /// A file it rewrites in place: its token.
    File,
    /// A folder of its own state it writes (made when missing).
    Dir,
    /// The folder where it keeps every session it runs, yours too: each sandboxed session gets an empty one of its
    /// own in that place (`sandbox::login_grants`), never yours.
    Own,
    /// The user's own sign-in, in the user's own home (Kimi Code's `~/.kimi-code/credentials`): bound read-write, since
    /// the CLI refreshes its token in place, at this place of the session's home.
    User,
}

/// What a CLI uses in its login dir LOGIN_DIR during a session, relative to it: what it loads, the token file it
/// refreshes in place, and its sessions' state.  Nothing else of the login dir is shown: not the dir itself, so not
/// the keys of your own CLI's daemon and live sessions, its prompt history, shell snapshots, IDE locks or another
/// project's transcripts.  Nothing your own CLI runs or reads as instructions later (settings and their hooks,
/// commands, agents, skills, plugins, `CLAUDE.md`/`AGENTS.md`, Codex's `config.toml` and rules) is
/// writable.  Claude's project folder is [`claude_project`]'s.
pub fn login_entries(login_dir: &Path) -> &'static [(&'static str, LoginUse)] {
    use LoginUse::{Dir, File, Own, Read, User};
    match login_dir.file_name().and_then(|n| n.to_str()) {
        Some(".claude") => &[
            (".credentials.json", File),
            ("settings.json", Read),
            ("CLAUDE.md", Read),
            ("agents", Read),
            ("commands", Read),
            ("skills", Read),
            ("plugins", Read),
            ("output-styles", Read),
            ("keybindings.json", Read),
            ("todos", Dir),
        ],
        Some(".codex") => &[
            ("auth.json", File),
            ("config.toml", Read),
            ("AGENTS.md", Read),
            ("prompts", Read),
            ("skills", Read),
            ("rules", Read),
            ("sessions", Own),
            ("log", Dir),
        ],
        // the hub-owned homes: drgnx's sessions of the CLI only, never the user's own
        Some(KIMI_HOME) => &[
            ("credentials", Dir),
            ("sessions", Dir),
            ("logs", Dir),
            ("locks", Dir),
            ("config.toml", Read),
            ("mcp.json", Read),
            ("plugins", Read),
            ("skills", Read),
            ("AGENTS.md", Read),
        ],
        // Kimi Code on the user's own sign-in: the same, but `credentials` is the user's own folder, bound here
        Some(KIMI_USER_HOME) => &[
            ("credentials", User),
            ("sessions", Dir),
            ("logs", Dir),
            ("locks", Dir),
            ("config.toml", Read),
            ("mcp.json", Read),
            ("plugins", Read),
            ("skills", Read),
            ("AGENTS.md", Read),
        ],
        // `profiles` is not shared: dsh writes `profiles/acp/cordis.yml` at every boot, in the session's own root
        Some(DSH_HOME) => &[("sessions", Dir), ("logs", Dir), ("cordis.patch.yml", Read)],
        // a gateway Codex session shares nothing: its log and rollouts may hold the session's gateway token
        Some(CODEX_HUB_HOME) => &[("log", Own), ("sessions", Own)],
        // Antigravity CLI: the folder it writes its logs in (`log/acp-*.log`) and its installation id, which
        // `session/new` opens (agy 1.5.20 refuses to start without it). Its Google sign-in is in the user's keyring, not
        // here, and no session reaches the keyring
        Some(AGY_LOGIN) => &[("log", Dir), ("installation_id", Read)],
        _ => &[],
    }
}

/// The variable that signs Antigravity CLI in with a key (by the ACP call `authenticate`).
pub const AGY_KEY: &str = "GEMINI_API_KEY";
/// Keys that Antigravity CLI's pages name for no sign-in method: a profile with one of them alone is refused.
const AGY_OTHER_KEYS: [&str; 2] = ["GOOGLE_API_KEY", "GOOGLE_APPLICATION_CREDENTIALS"];

/// Whether the `env` of P gives VAR a value.
fn has_var(p: &AgentProfile, var: &str) -> bool {
    !env_object(&p.env)
        .get(var)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .is_empty()
}

/// Whether P is an Antigravity CLI profile whose `env` gives [`AGY_KEY`].
pub fn agy_key(p: &AgentProfile) -> bool {
    p.provider() == Some(Provider::Agy) && has_var(p, AGY_KEY)
}

/// Whether P is an Antigravity CLI profile that cannot sign in: it has a key of another name and no [`AGY_KEY`], or
/// no key on macOS, where no guard of the keyring exists.
pub fn no_sign_in(p: &AgentProfile) -> bool {
    p.provider() == Some(Provider::Agy)
        && !agy_key(p)
        && (cfg!(target_os = "macos") || AGY_OTHER_KEYS.iter().any(|k| has_var(p, k)))
}

/// Whether P is an Antigravity CLI profile that signs in with the user's own sign-in in the keyring, through the
/// guard of that one entry.
pub fn keyring_sign_in(p: &AgentProfile) -> bool {
    p.provider() == Some(Provider::Agy) && !agy_key(p) && !no_sign_in(p)
}

/// The longest folder name Claude Code uses as it is under `projects`; a longer one it cuts and gives a hash.
const CLAUDE_PROJECT_MAX: usize = 200;

/// The folder under Claude's login dir LOGIN_DIR (`projects/NAME`) where Claude Code keeps the sessions it runs in CWD:
/// NAME is CWD with every UTF-16 unit that is not an ASCII letter or digit made `-` (`/srv/u/p.x` →
/// `-srv-u-p-x`).  None for another CLI's login dir, a CWD that is not UTF-8, or a name over
/// [`CLAUDE_PROJECT_MAX`] (Claude Code's own hash is not repeated here: such a session keeps no transcript).
pub fn claude_project(login_dir: &Path, cwd: &Path) -> Option<PathBuf> {
    if login_dir.file_name()? != ".claude" {
        return None;
    }
    let mut name = String::new();
    for c in cwd.to_str()?.chars() {
        if c.is_ascii_alphanumeric() {
            name.push(c);
        } else {
            name.extend(std::iter::repeat_n('-', c.len_utf16()));
        }
    }
    (name.len() <= CLAUDE_PROJECT_MAX).then(|| login_dir.join("projects").join(name))
}

/// The deny and ask rules of one Claude settings file, `(deny, ask)`; none when it is not a regular file (a link is
/// not followed), is over [`SETTINGS_MAX`], is outside WITHIN (when given, links resolved) or does not parse.
fn rules_of(
    b: &saman::Blocking,
    file: &Path,
    within: Option<&Path>,
) -> Option<(Vec<String>, Vec<String>)> {
    let meta = eitri::fs::symlink_metadata(b, file).ok()?;
    if !meta.is_file() || meta.len() > SETTINGS_MAX {
        return None;
    }
    if let Some(w) = within
        && !eitri::fs::canonicalize(b, file)
            .ok()?
            .starts_with(eitri::fs::canonicalize(b, w).ok()?)
    {
        return None;
    }
    let v: Value = serde_json::from_slice(&eitri::fs::read(b, file).ok()?).ok()?;
    let perms = v.get("permissions")?.as_object()?;
    let strings = |k: &str| -> Vec<String> {
        perms
            .get(k)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|s| s.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    };
    Some((strings("deny"), strings("ask")))
}

/// The deny and ask rules of Claude's user settings (`settings.json` in CONFIG_DIR; a link there is followed, as
/// dotfile managers make one) and of CWD's `.claude/settings.json` and `.claude/settings.local.json` (never through
/// a link), without duplicates (`drgnx-agents--claude-deny-ask`).
pub fn claude_deny_ask(
    b: &saman::Blocking,
    config_dir: &Path,
    cwd: &Path,
) -> (Vec<String>, Vec<String>) {
    let user = eitri::fs::canonicalize(b, config_dir.join("settings.json"))
        .unwrap_or_else(|_| config_dir.join("settings.json"));
    let all = [
        rules_of(b, &user, None),
        rules_of(b, &cwd.join(".claude/settings.json"), Some(cwd)),
        rules_of(b, &cwd.join(".claude/settings.local.json"), Some(cwd)),
    ];
    let (mut deny, mut ask) = (Vec::<String>::new(), Vec::<String>::new());
    for (d, a) in all.into_iter().flatten() {
        for r in d {
            if !deny.contains(&r) {
                deny.push(r);
            }
        }
        for r in a {
            if !ask.contains(&r) {
                ask.push(r);
            }
        }
    }
    (deny, ask)
}

impl LaunchPlan {
    /// Adds the deny and ask rules of the user's and the worktree's Claude settings to the policy tier's
    /// permissions (`drgnx-agents--session-meta`; never an allow rule).  A no-op for a plan with no Claude options.
    pub fn with_claude_rules(mut self, deny: Vec<String>, ask: Vec<String>) -> Self {
        if let Some(perms) = self
            .session_meta
            .as_mut()
            .and_then(|m| m.pointer_mut("/claudeCode/options/managedSettings/permissions"))
            .and_then(Value::as_object_mut)
        {
            if !deny.is_empty() {
                perms.insert("deny".into(), json!(deny));
            }
            if let Some(all) = perms
                .entry("ask")
                .or_insert_with(|| json!([]))
                .as_array_mut()
            {
                for rule in ask {
                    let rule = json!(rule);
                    if !all.contains(&rule) {
                        all.push(rule);
                    }
                }
            }
        }
        self
    }

    /// A chat in a project: Claude's own edit tools are off from its start ([`PAIR_DISALLOWED`]), so its edits of the
    /// checkout go through the pair door; its `Read` stays.  A no-op for another provider's plan.
    pub fn with_project_chat(mut self) -> Self {
        if let Some(options) = self
            .session_meta
            .as_mut()
            .and_then(|m| m.pointer_mut("/claudeCode/options"))
            .and_then(Value::as_object_mut)
        {
            options.insert("disallowedTools".into(), json!(PAIR_DISALLOWED));
        }
        // Kimi Code: its Write and Edit tools are denied by a user rule of its config
        let kimi_config = self.ro_files.iter_mut().find(|(p, b)| {
            p.ends_with("config.toml")
                && b.starts_with(b"# drgnx: the hub's config for this session's Kimi")
        });
        if let Some((_, bytes)) = kimi_config {
            for tool in kimi_tools("edit") {
                bytes.extend_from_slice(
                    format!(
                        "\n[[permission.rules]]\ntool = \"{tool}\"\ndecision = \"deny\"\nscope = \"user\"\n"
                    )
                    .as_bytes(),
                );
            }
        }
        self
    }
}

/// What a Codex project chat is told when its apply_patch is refused.
pub const PAIR_NATIVE_EDIT_HINT: &str = "this chat edits your project through drgnx: use edit_file {path, old, new} or write_file {path, content}";

/// Claude Code's edit tools, off in every chat in a project (pair mode writes through the hub's door instead).
pub const PAIR_DISALLOWED: [&str; 4] = ["Edit", "Write", "MultiEdit", "NotebookEdit"];

// ------------------------------------------------------------------------------------- hooks before a tool call

/// Claude Code's built-in tools of the ACP kind KIND, the names an ask rule can give (design addendum §4.10), the
/// ones Claude runs without asking included (its subagents and to-do list are `think`, leaving plan mode is
/// `switch_mode`, its MCP resource tools are `other`; MCP tools ask by default, since only managed rules apply).
/// Claude has no tool of kind `delete` or `move`. The pinned adapter has no `mcp__acp__*` replacements to add.
pub fn claude_ask_tools(kind: &str) -> &'static [&'static str] {
    match kind {
        "read" => &["Read", "NotebookRead"],
        "search" => &["Grep", "Glob", "LS"],
        "fetch" => &["WebFetch", "WebSearch"],
        "execute" => &["Bash", "BashOutput", "KillShell"],
        "edit" => &["Edit", "Write", "MultiEdit", "NotebookEdit"],
        "think" => &["Task", "TodoWrite"],
        "switch_mode" => &["ExitPlanMode"],
        "other" => &["ListMcpResourcesTool", "ReadMcpResourceTool"],
        _ => &[],
    }
}

impl LaunchPlan {
    /// Makes the agent ask the hub for every step of KINDS (the kinds the session's `before-tool` hooks and rules
    /// subscribe to, at its launch), so those steps reach the permission seam and its hooks even where the agent
    /// would allow itself. Claude only: managed ask rules beside the user's own (Claude evaluates deny, then ask, then
    /// allow), never an allow rule. A no-op for a plan with no Claude options.
    pub fn with_hook_asks(mut self, kinds: &[String]) -> Self {
        let tools: Vec<&str> = kinds
            .iter()
            .flat_map(|k| claude_ask_tools(k).iter().copied())
            .collect();
        if tools.is_empty() {
            return self;
        }
        if let Some(perms) = self
            .session_meta
            .as_mut()
            .and_then(|m| m.pointer_mut("/claudeCode/options/managedSettings/permissions"))
            .and_then(Value::as_object_mut)
            && let Some(ask) = perms
                .entry("ask")
                .or_insert_with(|| json!([]))
                .as_array_mut()
        {
            for t in tools {
                if !ask.iter().any(|a| a == t) {
                    ask.push(json!(t));
                }
            }
        }
        self
    }
}

/// How one subscribed kind reaches a session's `before-tool` hooks.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Route {
    /// The agent asks the client, so the step reaches the permission seam.
    Seam,
    /// The adapter's own hook calls the hub (Codex's managed PreToolUse hook).
    Adapter,
    /// The agent has no tool of the kind, or the lock withholds it: nothing of it runs.
    Absent,
    /// It would run without the hooks seeing it.
    Unhooked,
}

/// Which of KINDS (the subscribed kinds; none: `None`) reach the session's `before-tool` hooks under PROFILE's lock
/// PLAN (its files already added), and which do not, and why. `drgnx` is hooked at the hub's servers whatever the
/// agent; a kind the agent has no tool of (Claude's `delete` and `move`, Codex's withheld `fetch`) is not listed.
/// `by_adapter` is Codex's managed hook here (it fails open on a timeout); a fork's `_drgnx/before_tool` adds nothing
/// to it, as a fork's steps reach the seam. A session with `unhooked` kinds is refused ([`unhooked_refusal`]).
pub fn hooked(
    p: &AgentProfile,
    kinds: &[String],
    plan: &LaunchPlan,
) -> Option<runstav::methods::agents::Hooked> {
    if kinds.is_empty() {
        return None;
    }
    let has_arg = |a: &str| plan.argv.iter().any(|x| x == a);
    let managed_hook = plan.ro_files.iter().any(|(path, bytes)| {
        path == Path::new(CODEX_MANAGED) && String::from_utf8_lossy(bytes).contains("mcp_tool")
    });
    let not_enforced = match plan.enforced {
        Enforced::No(w) => Some(w),
        Enforced::Yes => None,
    };
    let (route, why): (&dyn Fn(&str) -> Route, &str) = match p.provider() {
        Some(Provider::Claude) => (
            &|k: &str| {
                if claude_ask_tools(k).is_empty() {
                    Route::Absent
                } else {
                    Route::Seam
                }
            },
            "Claude Code runs them without asking: no ask rule can name them",
        ),
        // apply_patch and MCP tools always ask; shell steps (Codex reads and searches through them too) that its
        // policy calls safe run unasked, so they are the managed hook's; hosted web search is off
        Some(Provider::Codex) => (
            &|k: &str| match k {
                "edit" | "other" => Route::Seam,
                "fetch" => Route::Absent,
                _ if managed_hook => Route::Adapter,
                _ => Route::Unhooked,
            },
            "Codex's managed hook is not installed",
        ),
        Some(Provider::Kimi) => (&|_: &str| Route::Seam, ""),
        // no source says that each of its tools asks the client, so no kind is taken to reach the hooks until the
        // lock is proven
        Some(Provider::Agy) => (
            &|_: &str| {
                if AGY_LOCK_PROVEN {
                    Route::Seam
                } else {
                    Route::Unhooked
                }
            },
            not_enforced
                .unwrap_or("Antigravity CLI runs them without asking: its lock is not proven"),
        ),
        Some(Provider::DeepSeek) => (
            &|_: &str| {
                if has_arg("--patch") {
                    Route::Seam
                } else {
                    Route::Unhooked
                }
            },
            "DeepSeek Harness runs them without asking: its overlay is not applied",
        ),
        None => (
            &|_: &str| Route::Unhooked,
            "drgnx has no lock for this agent's CLI",
        ),
    };
    let mut h = runstav::methods::agents::Hooked::default();
    for k in kinds {
        let r = if k == "drgnx" { Route::Seam } else { route(k) };
        match r {
            Route::Seam => h.before_tool.push(k.clone()),
            Route::Adapter => h.by_adapter.push(k.clone()),
            Route::Absent => {}
            Route::Unhooked => h.unhooked.push(k.clone()),
        }
    }
    for l in [&mut h.before_tool, &mut h.by_adapter, &mut h.unhooked] {
        l.sort();
        l.dedup();
    }
    h.why = if !h.unhooked.is_empty() {
        Some(why.to_owned())
    } else if !h.by_adapter.is_empty() {
        Some("Codex's managed hook fails open on a timeout (Codex)".to_owned())
    } else {
        None
    };
    Some(h)
}

/// Whether Codex runs in the mode its lock asked for, by what the adapter REPORTED (`modes.currentModeId` of the
/// answer that opened the session), never by what was asked.
pub fn codex_mode_confirmed(reported: Option<&str>) -> Result<(), LockBroken> {
    match reported {
        Some(m) if m == CODEX_MODE => Ok(()),
        Some(m) => Err(LockBroken(format!(
            "Codex runs in mode `{m}`, not `{CODEX_MODE}`"
        ))),
        None => Err(LockBroken(format!(
            "Codex did not report its mode (`{CODEX_MODE}` was asked for)"
        ))),
    }
}

/// Kimi Code's plan mode lets the writes of its plan file through without asking its hooks (`event.allow()`,
/// `packages/agent-core-v2/src/features/plan/planService.ts:112-116`), so under Kimi's lock a session in it is refused:
/// REPORTED is the mode Kimi reported (`modes.currentModeId` of the answer that opened the session, or a
/// `current_mode_update`).
pub fn kimi_mode_refused(reported: Option<&str>) -> Result<(), LockBroken> {
    match reported {
        Some("plan") => Err(LockBroken(
            "Kimi Code runs in plan mode, whose plan-file writes skip its hooks".into(),
        )),
        _ => Ok(()),
    }
}

/// Why UPDATE, a `session/update` of a running session whose agent is PROVIDER, breaks the lock, when LOCKED (the lock
/// holds) and UPDATE is a switch to a mode the lock refuses ([`kimi_mode_refused`]).  Kimi Code tells every switch it
/// makes for the client (`packages/acp-server/src/session.ts:1138-1156`); one its engine makes alone is not told.
pub fn refused_mode_switch(
    provider: Option<Provider>,
    locked: bool,
    update: &Value,
) -> Option<LockBroken> {
    if !locked
        || provider != Some(Provider::Kimi)
        || update.get("sessionUpdate").and_then(Value::as_str) != Some("current_mode_update")
    {
        return None;
    }
    kimi_mode_refused(update.get("currentModeId").and_then(Value::as_str)).err()
}

/// Checks the lock of PLAN at session start: the mode the CLI is put in is the asking one.  Codex's mode is checked
/// whether or not its lock is proven: the one it reports must be [`CODEX_MODE`].  With an enforced lock, Kimi Code
/// must not report plan mode ([`kimi_mode_refused`]); Claude and Kimi Code are set to `default` (a refusal ends the
/// session), and DeepSeek Harness has no modes; a profile with no lock fails.
pub async fn verify(
    conn: &hermod::Conn,
    sid: &hermod::SessionId,
    p: &AgentProfile,
    plan: &LaunchPlan,
) -> Result<(), LockBroken> {
    match p.provider() {
        Some(Provider::Codex) => codex_mode_confirmed(conn.reported_mode(sid).as_deref()),
        _ if plan.enforced != Enforced::Yes => Ok(()),
        Some(Provider::Kimi) => {
            kimi_mode_refused(conn.reported_mode(sid).as_deref())?;
            conn.set_mode(sid, "default")
                .await
                .map_err(|e| LockBroken(format!("`default` mode refused: {e}")))
        }
        Some(Provider::Claude) => conn
            .set_mode(sid, "default")
            .await
            .map_err(|e| LockBroken(format!("`default` mode refused: {e}"))),
        Some(Provider::Agy) => conn
            .set_mode(sid, "default")
            .await
            .map_err(|e| LockBroken(format!("`default` mode refused: {e}"))),
        Some(Provider::DeepSeek) => Ok(()),
        None => Err(LockBroken("this agent has no lock".into())),
    }
}

pub mod project_settings;

#[cfg(test)]
mod tests;
