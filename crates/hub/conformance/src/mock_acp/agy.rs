//! The Antigravity CLI personality (`agy acp`, "Antigravity ACP Server": ACP v1 over stdio).
//!
//! What its docs state is built as stated: the server's name; five auth methods (`oauth-personal`, `oauth-business`,
//! `gemini-api-key`, `agent-platform`, `terminal-login`); `loadSession` and session `list`, `resume` and `close`
//! (`--no-resume` leaves `resume` out); images in prompts; HTTP MCP servers; the modes `default`, `accept-edits`,
//! `plan` and `auto`; a model option and a thinking level (`Low`, `Medium`, `High`, `Extra`, `Max`); tool calls,
//! streamed diffs, permission requests, slash commands, a conversation title, the context-window usage.  Nothing states
//! the shape of any of them, so each has ACP v1's (not confirmed against a real `agy`).
//!
//! Its words (`agy:WORD ARGS`) send one update kind each, with every field ACP v1 has for it:
//!
//! | word | what it sends |
//! |---|---|
//! | `agy:think TEXT` | `agent_thought_chunk` |
//! | `agy:plan A \| B \| C` | `plan`: the entries, the first `in_progress`, the others `pending` |
//! | `agy:tool KIND ARG` | a call of KIND (`read`, `edit`, `execute`, …): pending with `title`, `kind`, `locations`, `rawInput` and `_meta`, then `in_progress`, then `completed` with `content` and `rawOutput` |
//! | `agy:hang KIND ARG` | a call that stays pending until the turn is cancelled, then ends `failed` |
//! | `agy:usage USED SIZE [COST]` | `usage_update`, with `cost` in USD when COST is given |
//! | `agy:title TEXT` | `session_info_update` with `title` and `updatedAt` |
//! | `agy:commands` | `available_commands_update` |
//! | `agy:mode MODE` | `current_mode_update` |
//! | `agy:option ID VALUE` | the option changes, and `config_option_update` lists every option |
//! | `agy:unknown TEXT` | an update kind that ACP v1 does not have (`agy_future_update`) |
//! | `agy:ext TEXT` | a notification of its own (`_agy/status`) |
//! | `agy:elicit TEXT` | a request of a method that ACP v1 does not have (`session/elicitation`); says how the client answered |
//! | `agy:ask TEXT` | a question in the chat (what it does when the client has no elicitation forms) |

use super::{Agent, send};
use serde_json::{Value, json};
use std::time::Duration;

const MODES: [(&str, &str); 4] = [
    ("default", "Default"),
    ("accept-edits", "Accept edits"),
    ("plan", "Plan"),
    ("auto", "Auto"),
];
const LEVELS: [&str; 5] = ["Low", "Medium", "High", "Extra", "Max"];
const MODELS: [(&str, &str); 2] = [
    ("gemini-3-pro", "Gemini 3 Pro"),
    ("gemini-3-flash", "Gemini 3 Flash"),
];

/// The session options a fresh session starts with: `(id, value)`.
const START: [(&str, &str); 2] = [("model", "gemini-3-pro"), ("thought_level", "Medium")];

/// Its sessions' capabilities: list, resume and close (`--no-resume`: no resume; `--no-close`: no close).
pub fn session_caps(argv: &[String]) -> Value {
    let has = |flag: &str| argv.iter().any(|a| a == flag);
    let mut caps = json!({"list": {}});
    if !has("--no-resume") {
        caps["resume"] = json!({});
    }
    if !has("--no-close") {
        caps["close"] = json!({});
    }
    caps
}

/// What `initialize` answers beyond the common shape: its name, its auth methods, images and HTTP MCP servers.
pub fn tune_init(answer: &mut Value) {
    answer["agentInfo"] = json!({"name": "Antigravity ACP Server", "version": "mock"});
    answer["authMethods"] = json!([
        {"id": "oauth-personal", "name": "Log in with Google"},
        {"id": "oauth-business", "name": "Gemini Enterprise"},
        {"id": "gemini-api-key", "name": "Gemini API key", "description": "reads GEMINI_API_KEY"},
        {"id": "agent-platform", "name": "Agent Platform",
            "description": "Application Default Credentials with GOOGLE_CLOUD_PROJECT and GOOGLE_CLOUD_LOCATION"},
        {"id": "terminal-login", "name": "Terminal login"},
    ]);
    answer["agentCapabilities"]["promptCapabilities"]["image"] = json!(true);
    answer["agentCapabilities"]["mcpCapabilities"]["http"] = json!(true);
}

/// Whether its environment gives it a Gemini API key, which it takes only by `authenticate`.
pub fn has_key() -> bool {
    stig::var_os("GEMINI_API_KEY").is_some_and(|v| !v.is_empty())
}

/// `--keyring`: it signs in with the entry of the keyring that its bus serves, as the real one does with no key. Only a
/// case that gives this flag reads a bus.
pub fn reads_keyring(argv: &[String]) -> bool {
    argv.iter().any(|a| a == "--keyring") && !has_key()
}

/// Whether ID is a mode it knows.
pub fn known_mode(id: &str) -> bool {
    MODES.iter().any(|(m, _)| *m == id)
}

pub fn mode_update(mode: &str) -> Value {
    json!({"sessionUpdate": "current_mode_update", "currentModeId": mode})
}

/// The answer's `modes`: every session opens in `default`.
pub fn modes() -> Value {
    let available: Vec<Value> = MODES
        .iter()
        .map(|(id, name)| json!({"id": id, "name": name}))
        .collect();
    json!({"currentModeId": "default", "availableModes": available})
}

/// The answer's `models`.
pub fn models(current: &str) -> Value {
    let available: Vec<Value> = MODELS
        .iter()
        .map(|(id, name)| json!({"modelId": id, "name": name}))
        .collect();
    json!({"currentModelId": current, "availableModels": available})
}

/// The value of option ID now.
fn value(a: &Agent, id: &str) -> String {
    a.agy
        .get(id)
        .cloned()
        .or_else(|| {
            START
                .iter()
                .find(|(k, _)| *k == id)
                .map(|(_, v)| (*v).to_string())
        })
        .unwrap_or_default()
}

/// The model option's current value.
pub fn model(a: &Agent) -> String {
    value(a, "model")
}

/// Every session option as it stands now: the model and the thinking level, as ACP v1's `select` options.
pub fn config_options(a: &Agent) -> Value {
    let models: Vec<Value> = MODELS
        .iter()
        .map(|(id, name)| json!({"value": id, "name": name}))
        .collect();
    let levels: Vec<Value> = LEVELS
        .iter()
        .map(|l| json!({"value": l, "name": l}))
        .collect();
    json!([
        {"id": "model", "name": "Model", "category": "model", "type": "select",
            "currentValue": value(a, "model"), "options": models},
        {"id": "thought_level", "name": "Thinking level", "category": "thought_level", "type": "select",
            "currentValue": value(a, "thought_level"), "options": levels},
    ])
}

/// Option ID is VALUE from now on.
pub fn set_option(a: &mut Agent, id: &str, value: &str) {
    a.agy.insert(id.to_string(), value.to_string());
}

/// What `session/new` and `session/load` log for it: the command line it started with, so a row can tell which flags the
/// hub kept and which it took out.
pub fn note(argv: &[String]) -> Value {
    json!({"argv": argv})
}

/// The `tool_call` fields of an edit of PATH.
pub fn edit_shape(path: &str) -> Value {
    json!({"title": format!("Edit {path}"), "kind": "edit", "locations": [{"path": path}],
        "rawInput": {"path": path}, "_meta": {"agy": {"toolId": "edit"}}})
}

/// What `session/load` replays of a session's HISTORY, `(turn, message id)`: its messages, as the updates they were.
pub fn replay(history: &[(u64, String)]) -> Vec<Value> {
    history
        .iter()
        .map(|(turn, mid)| {
            if mid.starts_with("a-") {
                json!({"sessionUpdate": "agent_message_chunk", "messageId": mid,
                    "content": {"type": "text", "text": format!("replayed agent message of turn {turn}")}})
            } else {
                json!({"sessionUpdate": "user_message_chunk", "messageId": mid,
                    "content": {"type": "text", "text": format!("replayed user message of turn {turn}")}})
            }
        })
        .collect()
}

/// One `agy:` word of a turn; true when the turn was cancelled.
pub(super) fn word(
    b: &saman::Blocking,
    a: &mut Agent,
    sid: &str,
    turn: u64,
    what: &str,
    rest: &str,
) -> bool {
    let (kind, arg) = rest
        .split_once(char::is_whitespace)
        .map_or((rest, ""), |(k, r)| (k, r.trim()));
    match what {
        "think" => {
            let mid = format!("th-{turn}-{}", a.next_out_id);
            a.next_out_id += 1;
            a.update(
                sid,
                json!({"sessionUpdate": "agent_thought_chunk", "messageId": mid,
                    "content": {"type": "text", "text": rest}}),
            );
        }
        "plan" => {
            let entries: Vec<Value> = rest
                .split('|')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .enumerate()
                .map(|(i, s)| {
                    json!({"content": s, "priority": "medium",
                        "status": if i == 0 { "in_progress" } else { "pending" }})
                })
                .collect();
            a.update(sid, json!({"sessionUpdate": "plan", "entries": entries}));
        }
        "tool" => {
            let tid = open_call(a, sid, turn, kind, arg);
            a.update(
                sid,
                json!({"sessionUpdate": "tool_call_update", "toolCallId": tid, "status": "in_progress"}),
            );
            a.update(
                sid,
                json!({"sessionUpdate": "tool_call_update", "toolCallId": tid, "status": "completed",
                    "content": [{"type": "content", "content": {"type": "text", "text": "ok"}}],
                    "rawOutput": {"output": "ok", "exitCode": 0}}),
            );
        }
        // a call left open: the turn's cancel ends it as failed
        "hang" => {
            let tid = open_call(a, sid, turn, kind, arg);
            // two minutes at most, so a hub that is gone does not leave it running
            for _ in 0..2400 {
                if a.sleep(b, sid, Duration::from_millis(50)) {
                    a.update(
                        sid,
                        json!({"sessionUpdate": "tool_call_update", "toolCallId": tid, "status": "failed",
                            "content": [{"type": "content", "content": {"type": "text", "text": "cancelled"}}]}),
                    );
                    return true;
                }
            }
        }
        "usage" => {
            let mut w = rest.split_whitespace();
            let mut n = || w.next().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
            let (used, size) = (n(), n());
            let mut u = json!({"sessionUpdate": "usage_update", "used": used, "size": size});
            if let Some(cost) = rest
                .split_whitespace()
                .nth(2)
                .and_then(|c| c.parse::<f64>().ok())
            {
                u["cost"] = json!({"amount": cost, "currency": "USD"});
            }
            a.update(sid, u);
        }
        "title" => a.update(
            sid,
            json!({"sessionUpdate": "session_info_update", "title": rest,
                "updatedAt": "2026-11-29T00:00:00Z"}),
        ),
        "commands" => a.update(
            sid,
            json!({"sessionUpdate": "available_commands_update", "availableCommands": [
                {"name": "compact", "description": "Compact the conversation",
                    "input": {"hint": "what to keep"}},
                {"name": "clear", "description": "Start a new conversation"}]}),
        ),
        "mode" => a.update(sid, mode_update(rest)),
        "option" => {
            set_option(a, kind, arg);
            let options = config_options(a);
            a.update(
                sid,
                json!({"sessionUpdate": "config_option_update", "configOptions": options}),
            );
        }
        "unknown" => a.update(
            sid,
            json!({"sessionUpdate": "agy_future_update", "detail": rest}),
        ),
        "ext" => send(&json!({"jsonrpc": "2.0", "method": "_agy/status",
            "params": {"sessionId": sid, "state": rest}})),
        "elicit" => {
            let rid = a.request(
                "session/elicitation",
                json!({"sessionId": sid, "message": rest,
                    "requestedSchema": {"type": "object", "properties": {"answer": {"type": "string"}}}}),
            );
            let said = match a.response(b, rid) {
                Some(r) if r.get("error").is_some() => {
                    format!("elicitation: {}", r["error"]["message"])
                }
                Some(_) => "elicitation: answered".to_string(),
                None => "elicitation: no answer".to_string(),
            };
            a.say(sid, turn, &format!("{said}\n"));
        }
        "ask" => a.say(sid, turn, &format!("{rest}\n")),
        _ => a.say(sid, turn, &format!("no agy word {what}\n")),
    }
    false
}

/// A pending call of KIND on ARG, with every field a tool call has; its id.
fn open_call(a: &mut Agent, sid: &str, turn: u64, kind: &str, arg: &str) -> String {
    let tid = a.tool_id(turn);
    let title = match kind {
        "read" => format!("Read {arg}"),
        "edit" => format!("Edit {arg}"),
        "execute" => format!("Run {arg}"),
        other => format!("{other} {arg}"),
    };
    let (input, locations) = if kind == "execute" {
        (json!({"command": arg}), json!([]))
    } else {
        (json!({"path": arg}), json!([{"path": arg, "line": 1}]))
    };
    a.update(
        sid,
        json!({"sessionUpdate": "tool_call", "toolCallId": tid, "title": title, "kind": kind,
            "status": "pending", "rawInput": input, "locations": locations,
            "_meta": {"agy": {"toolId": tid}}}),
    );
    tid
}
