//! The Codex personality (codex-acp 2.x): `resume, list, close, fork`; what it reads of its lock is its environment
//! (`CODEX_CONFIG`, `INITIAL_AGENT_MODE`; logged, with the argv `-c` overrides it ignores), the mode it picks from
//! `INITIAL_AGENT_MODE` (reported in the answers that open a session), forks at a turn (a message id keeps its whole
//! turn), `usage_update {used,size}` and a rate-limit window.

use serde_json::{Value, json};

/// codex-acp 2.5.0's modes, `(id, name)`, in `AgentMode.all()`'s order (`src/AgentMode.ts:135-137`; ids and names at
/// `:39-93`): the only ids `AgentMode.find` (`:139-142`) knows.
const MODES: [(&str, &str); 4] = [
    ("read-only", "Read-only"),
    ("workspace-write", "Workspace access"),
    ("agent", "Auto review"),
    ("agent-full-access", "Full access"),
];

/// `AgentMode.DEFAULT_AGENT_MODE` (`src/AgentMode.ts:95`): Auto review, whose approvals a reviewer model gives.
const DEFAULT_MODE: &str = "agent";

pub fn session_caps() -> Value {
    json!({"resume": {}, "list": {}, "close": {}, "fork": {}})
}

/// Whether ID is a mode codex-acp knows (`AgentMode.find`): `session/set_mode` to another is invalid params
/// (`src/CodexAcpServer.ts:2752-2756`).
pub fn known_mode(id: &str) -> bool {
    MODES.iter().any(|(m, _)| *m == id)
}

/// The mode a session opens in, as `AgentMode.getInitialAgentMode` (`src/AgentMode.ts:144-151`) picks it:
/// `INITIAL_AGENT_MODE` when set and known, else the default, silently.
pub fn initial_mode() -> &'static str {
    let asked = std::env::var("INITIAL_AGENT_MODE").unwrap_or_default();
    MODES
        .iter()
        .map(|(m, _)| *m)
        .find(|m| *m == asked)
        .unwrap_or(DEFAULT_MODE)
}

/// The `modes` of an answer that opens a session (`AgentMode.toSessionModeState`, `src/AgentMode.ts:108-113`).
pub fn modes() -> Value {
    let available: Vec<Value> = MODES
        .iter()
        .map(|(id, name)| json!({"id": id, "name": name}))
        .collect();
    json!({"currentModeId": initial_mode(), "availableModes": available})
}

/// Why Codex refuses to start a thread on `CODEX_CONFIG`, if it does: Codex 0.165 refuses `approval_policy =
/// "untrusted"` in a config (`core/src/config/mod.rs:232-233`, `:3898-3903`).
pub fn refused_config() -> Option<String> {
    let c: Value = serde_json::from_str(&std::env::var("CODEX_CONFIG").ok()?).ok()?;
    (c["approval_policy"] == "untrusted").then(|| {
        "approval_policy = \"untrusted\" is no longer supported; remove this setting".to_string()
    })
}

/// Where Codex reads its managed layer (a stand-in for the system's `/etc/codex/config.toml`; the lock binds the hub's
/// file there, read-only).
const MANAGED: &str = "/etc/codex/config.toml";

/// Why Codex fails to load its configuration for `session/new`, if it does: Codex checks every layer on its own, and
/// a `mcp_servers` table with no transport (`command` or `url`) in any layer, `CODEX_CONFIG` or the managed file, is
/// "invalid transport" (its error names the layer's file and line, `Error: /etc/codex/config.toml:3:1`); a layer
/// is never merged into another first.  (The names a layer defines are the ones codex-acp 2.13 skips in the request
/// (`createSessionConfig`, `shouldDeduplicateMcpConflicts`), so a requested server of such a name is not an entry.)
pub fn refused_mcp(b: &saman::Blocking) -> Option<String> {
    let invalid = |file: &str, line: usize, name: &str| {
        format!(
            "Error: {file}:{line}:1: invalid transport\n\nCaused by:\n    invalid transport\n    in `mcp_servers.{name}`"
        )
    };
    if let Some(c) = std::env::var("CODEX_CONFIG")
        .ok()
        .and_then(|c| serde_json::from_str::<Value>(&c).ok())
        && let Some(defined) = c.get("mcp_servers").and_then(Value::as_object)
        && let Some(name) = defined
            .iter()
            .find(|(_, e)| e.get("command").is_none() && e.get("url").is_none())
            .map(|(n, _)| n)
    {
        return Some(invalid("CODEX_CONFIG", 1, name));
    }
    let managed = eitri::fs::read_to_string(b, MANAGED).ok()?;
    // (name, its line, whether a `command` or `url` line follows before the next table)
    let mut tables: Vec<(String, usize, bool)> = Vec::new();
    let mut open = false;
    for (i, l) in managed.lines().enumerate() {
        if let Some(name) = l
            .strip_prefix("[mcp_servers.")
            .and_then(|r| r.strip_suffix(']'))
        {
            tables.push((name.to_string(), i + 1, false));
            open = true;
        } else if l.starts_with('[') {
            open = false;
        } else if open
            && (l.starts_with("command = ") || l.starts_with("url = "))
            && let Some(t) = tables.last_mut()
        {
            t.2 = true;
        }
    }
    tables
        .iter()
        .find(|t| !t.2)
        .map(|(name, line, _)| invalid(MANAGED, *line, name))
}

/// The `-c key=value` pairs of argv, as the strings after each `-c`.
pub fn overrides(argv: &[String]) -> Vec<String> {
    argv.windows(2)
        .filter(|w| w[0] == "-c")
        .map(|w| w[1].clone())
        .collect()
}

/// What `session/new` logs for Codex (`codex_config`): `CODEX_CONFIG` as JSON (null when unset or not JSON),
/// `INITIAL_AGENT_MODE`, the argv overrides codex-acp 2.x ignores, the home it runs in (`CODEX_HOME`, null: `~/.codex`)
/// and `NO_BROWSER`.
pub fn config(argv: &[String]) -> Value {
    let config = std::env::var("CODEX_CONFIG")
        .ok()
        .and_then(|c| serde_json::from_str::<Value>(&c).ok());
    json!({"config": config, "mode": std::env::var("INITIAL_AGENT_MODE").ok(),
        "argv_overrides": overrides(argv), "home": std::env::var("CODEX_HOME").ok(),
        "no_browser": std::env::var("NO_BROWSER").ok()})
}

/// Whether the client's `initialize` PARAMS say it can sign in through a gateway (`auth._meta.gateway: true` in its
/// capabilities, v1 `clientCapabilities` or v2 `capabilities`): codex-acp then offers its `gateway` method.
pub fn gateway_asked(params: &Value) -> bool {
    [
        "/clientCapabilities/auth/_meta/gateway",
        "/capabilities/auth/_meta/gateway",
    ]
    .iter()
    .any(|p| params.pointer(p) == Some(&json!(true)))
}

/// codex-acp's auth methods for a client that can sign in through a gateway (README, "Custom gateway"); with
/// `NO_BROWSER` set the ChatGPT method is not offered.
pub fn auth_methods() -> Value {
    let mut methods = vec![json!({"id": "gateway", "name": "Custom gateway",
        "description": "Use a custom gateway to authenticate and access models"})];
    if std::env::var_os("NO_BROWSER").is_none() {
        methods.push(json!({"id": "chatgpt", "name": "Login with ChatGPT"}));
    }
    Value::Array(methods)
}

/// Codex keeps the gateway's headers as its provider's `http_headers` and may write them in its log: the mock writes
/// them to `$CODEX_HOME/log/gateway.json` (`{"headers": …}`), so a row can see where they land.
pub fn keep_headers(b: &saman::Blocking, meta: &Value) {
    let Some(home) = std::env::var_os("CODEX_HOME") else {
        return;
    };
    let log = std::path::PathBuf::from(home).join("log");
    annall::done(eitri::fs::create_dir_all(b, &log), "the Codex log folder");
    annall::done(
        eitri::fs::write(
            b,
            log.join("gateway.json"),
            json!({"headers": meta["headers"]}).to_string(),
        ),
        "the gateway headers",
    );
}

/// One Responses request through the gateway the client signed in with (META: `baseUrl`, `headers`), as Codex sends
/// it: `POST {baseUrl}/responses`; the status, or 0 with no sign-in.
pub fn gateway_call(b: &saman::Blocking, meta: Option<&Value>, prompt: &str) -> u16 {
    let Some(meta) = meta else { return 0 };
    let Some(base) = meta["baseUrl"].as_str() else {
        return 0;
    };
    let headers: String = meta["headers"]
        .as_object()
        .map(|h| {
            h.iter()
                .filter_map(|(k, v)| v.as_str().map(|v| format!("{k}: {v}\r\n")))
                .collect()
        })
        .unwrap_or_default();
    let body = json!({"model": "mock", "input": prompt, "stream": false}).to_string();
    super::post(
        b,
        &format!("{}/responses", base.trim_end_matches('/')),
        &headers,
        &body,
    )
}

pub fn after_turn(sid: &str, turn: u64, prompt_len: usize) -> Vec<(&'static str, Value)> {
    vec![
        (
            "session/update",
            json!({"sessionId": sid, "update": {"sessionUpdate": "usage_update",
                "used": 800 * turn + prompt_len as u64, "size": 258_400}}),
        ),
        (
            "_codex/rateLimits",
            json!({"sessionId": sid, "primary": {"usedPercent": 42.0, "windowMinutes": 300,
                "resetsAt": 4_102_444_800u64}}),
        ),
    ]
}

/// The `tool_call` fields of an edit of PATH: a kind, a title and `locations`; the changes come as `Diff` content.
pub fn edit_shape(path: &str) -> Value {
    json!({"title": format!("Edit {path}"), "kind": "edit", "locations": [{"path": path}]})
}

/// The `tool_call` fields codex-acp sends for WHAT (see the Claude personality): parsed reads and searches are kind
/// `read`/`search` with a path and no line; a web search is kind `fetch` with `rawInput {query, action}`.  No tool name.
pub fn tool_shape(what: &str, arg: &str) -> Option<Value> {
    let file = arg.split_whitespace().next().unwrap_or("");
    Some(match what {
        "read" => {
            json!({"title": format!("Read {file}"), "kind": "read", "locations": [{"path": file}]})
        }
        "grep" => {
            json!({"title": format!("Search {arg}"), "kind": "search", "rawInput": {"query": arg}})
        }
        "web-search" => json!({"title": "Searching the web", "kind": "fetch",
            "rawInput": {"query": arg, "action": {"type": "search", "query": arg}}}),
        "web-fetch" => json!({"title": "Opening a page", "kind": "fetch",
            "rawInput": {"action": {"type": "open_page", "url": arg}}}),
        "write" => {
            json!({"title": format!("Edit {arg}"), "kind": "edit", "locations": [{"path": arg}]})
        }
        _ => return None,
    })
}
