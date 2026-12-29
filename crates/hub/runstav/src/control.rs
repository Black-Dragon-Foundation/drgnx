//! The control plane's wire (docs/develop/hub.md, "The control plane"): the hub's second socket, `hub-HASH.ctl.sock`,
//! served by a thread of its own, so that `ping`, `memory`, `status`, `stop`, `restart` and `stacks` answer while the main
//! socket's runtime is blocked.
//!
//! These are not the hub's methods: the main socket never serves them, and the registry ([`crate::registry`]) lists
//! the main socket's methods only. This table is the control plane's own: the nine methods, and the two MCP tools
//! (`hub_status`, `hub_stacks`) that an outside agent's bridge answers itself, from this socket.
//!
//! One request per line, `{"id": N, "method": M}` (`"params"` too, for a method that has some), and one answer per line,
//! `{"id": N, "result": …}` or `{"id": N, "error": {"code": …, "message": …}}`. A line is at most [`MAX_LINE`] bytes. No `hello`: the socket is
//! 0600 in the private folder, and the peer's uid is checked.

use std::time::Duration;

use crate::line::MAX_HUB_LINE;
use serde_json::{Value, json};

/// The longest request line.
pub const MAX_LINE: usize = 4096;

/// The most clients served at once.
pub const MAX_CLIENTS: usize = 8;

/// How long a client has to send a whole line before its place goes to another client that needs one.
pub const LINE_WITHIN: Duration = Duration::from_secs(2);

/// What a row is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A method of the control socket.
    Method,
    /// An MCP tool that the outside bridge answers from the control socket.
    Tool,
}

/// One row of the control plane's table.
#[derive(Clone, Copy, Debug)]
pub struct Row {
    pub name: &'static str,
    pub kind: Kind,
    pub doc: &'static str,
    /// The params, as a JSON schema text (`{}`: none).
    pub params: &'static str,
    /// The result, as a JSON schema text.
    pub result: &'static str,
}

/// Every method and tool of the control plane, methods first, each group sorted.
pub const ROWS: &[Row] = &[
    Row {
        name: "health",
        kind: Kind::Method,
        doc: "Whether every `process` beat is live: `ok`, and the beats that are late or dead.",
        params: "{}",
        result: "{ok: boolean, late: string[]}",
    },
    Row {
        name: "memory",
        kind: Kind::Method,
        doc: "The memory of the process: what is its own, what its allocator has given out and holds free, and the large owners by name, with their sizes. One report at a time, counted on a thread of its own.",
        params: "{}",
        result: "{pid: integer, private: integer, swap: integer, peak: integer, in_use: integer|null, free: integer|null, owners: {name: string, bytes: integer|null}[], not_named: integer|null, outside: integer|null}",
    },
    Row {
        name: "memory-own",
        kind: Kind::Method,
        doc: "The process's own memory and its large owners, with no question to the allocator, which can hold every thread for a moment when the heap is in swap.",
        params: "{}",
        result: "{pid: integer, private: integer, swap: integer, peak: integer, owners: {name: string, bytes: integer|null}[]}",
    },
    Row {
        name: "note",
        kind: Kind::Method,
        doc: "Lines of a client for the hub's log, which only the hub writes: `ensure` says here what its waits were for and how each ended. The lines that are text are kept; `noted` counts them.",
        params: "{lines: string[]}",
        result: "{noted: integer}",
    },
    Row {
        name: "ping",
        kind: Kind::Method,
        doc: "The hub's pid. Answers while the runtime is blocked.",
        params: "{}",
        result: "{pong: true, pid: integer}",
    },
    Row {
        name: "restart",
        kind: Kind::Method,
        doc: "Restart the hub (exit 75). When the normal stop does not end within 10 s, the forced end runs.",
        params: "{}",
        result: "{restarting: true}",
    },
    Row {
        name: "stacks",
        kind: Kind::Method,
        doc: "Ask for one dump of the hub's threads and beats. Answers at once with the path the dump will have.",
        params: "{}",
        result: "{path: string}",
    },
    Row {
        name: "status",
        kind: Kind::Method,
        doc: "What the owners publish: pid, uptime, build, each beat's age, label and state, the length of its runners queue (null in a process that has none: the jobs service has it), the session count, the open fds and the fd limit. A beat row has a `health` (`process`, `service` or `shown`); `degraded` names the `service` beats that stand still now.",
        params: "{}",
        result: "{pid: integer, uptime_ms: integer, build: string, beats: Beat[], runners_queue: integer|null, sessions: integer, fds: integer, fd_limit: integer, degraded: string[]}",
    },
    Row {
        name: "stop",
        kind: Kind::Method,
        doc: "Stop the hub (exit 0). When the normal stop does not end within 10 s, the forced end runs.",
        params: "{}",
        result: "{stopping: true}",
    },
    Row {
        name: "hub_stacks",
        kind: Kind::Tool,
        doc: "Ask the hub for one dump of its threads and beats; answers the path and, when the file is written within 5 s, its text. Read-only.",
        params: "{}",
        result: "text: the path and the dump",
    },
    Row {
        name: "hub_status",
        kind: Kind::Tool,
        doc: "The control plane's status (each beat's age, label and state; the queue, the sessions, the fds). Answers while the hub is stalled. Read-only.",
        params: "{}",
        result: "text: the status as JSON",
    },
];

/// The row NAME, if the control plane has one.
pub fn find(name: &str) -> Option<&'static Row> {
    ROWS.iter().find(|r| r.name == name)
}

/// Whether NAME is a method of the control socket.
pub fn is_method(name: &str) -> bool {
    find(name).is_some_and(|r| r.kind == Kind::Method)
}

/// The names of the MCP tools the outside bridge answers itself.
pub fn tool_names() -> Vec<&'static str> {
    ROWS.iter()
        .filter(|r| r.kind == Kind::Tool)
        .map(|r| r.name)
        .collect()
}

/// The request line for METHOD as ID (no newline).
pub fn request_line(id: u64, method: &str) -> String {
    json!({"id": id, "method": method}).to_string()
}

/// The request line for the method `note` as ID, with LINES (no newline).
pub fn note_line(id: u64, lines: &[String]) -> String {
    json!({"id": id, "method": "note", "params": {"lines": lines}}).to_string()
}

/// The answer line for ID: RESULT, or the refusal `(code, message)` (no newline).  The control rows have text params
/// and results and no schema, so the walker of [`crate::cap`] cannot cut them: a result whose line passes
/// [`MAX_HUB_LINE`] is answered as the refusal `too-large` (with the size), never sent, so no reader gets a line it
/// must drop.
pub fn answer_line(id: &Value, result: Result<Value, (&str, String)>) -> String {
    match result {
        Ok(v) => {
            let line = json!({"id": id, "result": v}).to_string();
            if line.len() <= MAX_HUB_LINE {
                return line;
            }
            let message = format!(
                "the answer is {} bytes; a line is at most {MAX_HUB_LINE}",
                line.len()
            );
            json!({"id": id, "error": {"code": "too-large", "message": message}}).to_string()
        }
        Err((code, message)) => {
            json!({"id": id, "error": {"code": code, "message": message}}).to_string()
        }
    }
}

/// The refusal in an answer line, as `code: message`; none for an answer with a result.
pub fn answer_error(answer: &Value) -> Option<String> {
    let e = answer.get("error")?;
    Some(format!(
        "{}: {}",
        e["code"].as_str().unwrap_or("error"),
        e["message"].as_str().unwrap_or("")
    ))
}

/// The markdown table of [`ROWS`] (the docs keep no copy: the rows are the source).
pub fn markdown_table() -> String {
    let mut out =
        String::from("| Name | Kind | Params | Result | What it does |\n|---|---|---|---|---|\n");
    for r in ROWS {
        let (kind, shown) = match r.kind {
            Kind::Method => ("control method", r.name.to_owned()),
            // the bridge's one tool `hub` has an op for each row
            Kind::Tool => (
                "MCP tool (bridge)",
                format!("hub op={}", r.name.trim_start_matches("hub_")),
            ),
        };
        out.push_str(&format!(
            "| `{shown}` | {kind} | `{}` | `{}` | {} |\n",
            r.params, r.result, r.doc
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // the table is the contract: nine methods and two tools, sorted inside each group, no name twice
    #[test]
    fn the_table_holds_nine_methods_and_two_tools() {
        let methods: Vec<&str> = ROWS
            .iter()
            .filter(|r| r.kind == Kind::Method)
            .map(|r| r.name)
            .collect();
        assert_eq!(
            methods,
            [
                "health",
                "memory",
                "memory-own",
                "note",
                "ping",
                "restart",
                "stacks",
                "status",
                "stop"
            ]
        );
        assert_eq!(tool_names(), ["hub_stacks", "hub_status"]);
        assert!(is_method("ping") && !is_method("hub_status") && !is_method("shutdown"));
    }

    // the rows are the source (the docs keep no copy of the table): the markdown made from them has one line for each
    #[test]
    fn the_markdown_table_has_a_line_for_each_row() {
        let table = markdown_table();
        assert!(table.starts_with("| Name | Kind | Params | Result | What it does |\n"));
        assert_eq!(table.lines().count(), 2 + ROWS.len());
        for r in ROWS {
            assert!(table.contains(r.doc), "{}", r.name);
        }
    }

    // a result that would pass the line limit is the refusal `too-large`, on its id
    #[test]
    fn an_answer_over_the_line_limit_is_a_too_large_refusal() {
        let big = json!({"text": "x".repeat(MAX_HUB_LINE)});
        let line = answer_line(&json!(9), Ok(big));
        assert!(line.len() < 1024, "{}", line.len());
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["id"], json!(9));
        assert_eq!(v["error"]["code"], "too-large");
        assert!(v.get("result").is_none());
    }

    // the answer lines carry the id and exactly one of `result` and `error`
    #[test]
    fn answer_lines_carry_the_id_and_one_outcome() {
        let ok: Value = serde_json::from_str(&answer_line(&json!(7), Ok(json!({"a": 1})))).unwrap();
        assert_eq!(
            (ok["id"].clone(), ok["result"]["a"].clone()),
            (json!(7), json!(1))
        );
        assert!(ok.get("error").is_none());
        let bad: Value = serde_json::from_str(&answer_line(
            &json!(8),
            Err(("unknown-method", "no".into())),
        ))
        .unwrap();
        assert_eq!(bad["error"]["code"], "unknown-method");
        assert!(bad.get("result").is_none());
    }
}
