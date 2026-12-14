//! The control plane's wire (docs/develop/hub.md, "The control plane"): the hub's second socket, `hub-HASH.ctl.sock`,
//! served by a thread of its own, so that `ping`, `status`, `stop`, `restart` and `stacks` answer while the main
//! socket's runtime is blocked.
//!
//! These are not the hub's methods: the main socket never serves them, and the registry ([`crate::registry`]) lists
//! the main socket's methods only. This table is the control plane's own: the six methods, and the two MCP tools
//! (`hub_status`, `hub_stacks`) that an outside agent's bridge answers itself, from this socket.
//!
//! One request per line, `{"id": N, "method": M}`, and one answer per line, `{"id": N, "result": …}` or
//! `{"id": N, "error": {"code": …, "message": …}}`. A line is at most [`MAX_LINE`] bytes. No `hello`: the socket is
//! 0600 in the private folder, and the peer's uid is checked.

use std::time::Duration;

use serde_json::{Value, json};

/// The longest request line.
pub const MAX_LINE: usize = 4096;

/// The most clients served at once.
pub const MAX_CLIENTS: usize = 8;

/// How long a client has to send a whole line before it is closed.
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
        doc: "Whether every critical beat is live: `ok`, and the beats that are late or dead.",
        params: "{}",
        result: "{ok: boolean, late: string[]}",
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
        doc: "What the owners publish: pid, uptime, build, each beat's age, label and state, the queue length, the session count, the open fds and the fd limit.",
        params: "{}",
        result: "{pid: integer, uptime_ms: integer, build: string, beats: Beat[], runners_queue: integer, sessions: integer, fds: integer, fd_limit: integer}",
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

/// The answer line for ID: RESULT, or the refusal `(code, message)` (no newline).
pub fn answer_line(id: &Value, result: Result<Value, (&str, String)>) -> String {
    match result {
        Ok(v) => json!({"id": id, "result": v}).to_string(),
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

/// The markdown table of [`ROWS`], as `docs/develop/hub.md` holds it between its `hub-control` markers.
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

    // the table is the contract: six methods and two tools, sorted inside each group, no name twice
    #[test]
    fn the_table_holds_six_methods_and_two_tools() {
        let methods: Vec<&str> = ROWS
            .iter()
            .filter(|r| r.kind == Kind::Method)
            .map(|r| r.name)
            .collect();
        assert_eq!(
            methods,
            ["health", "ping", "restart", "stacks", "status", "stop"]
        );
        assert_eq!(tool_names(), ["hub_stacks", "hub_status"]);
        assert!(is_method("ping") && !is_method("hub_status") && !is_method("shutdown"));
    }

    // the docs page holds this table between its markers (`UPDATE_METHODS_JSON=1` rewrites it, as for the registry's)
    #[test]
    fn the_docs_table_is_the_control_table() {
        saman::entry(|b2| {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../docs/develop/hub.md");
        let (begin, end) = ("<!-- hub-control:begin -->\n", "<!-- hub-control:end -->");
        let text = crate::testfs::read(b2, &path).unwrap();
        let (b, e) = (text.find(begin), text.find(end));
        assert!(
            b.is_some() && e.is_some(),
            "hub.md has no {begin:?} … {end:?}"
        );
        let (b, e) = (b.unwrap() + begin.len(), e.unwrap());
        let table = markdown_table();
        if std::env::var_os("UPDATE_METHODS_JSON").is_some_and(|v| v == "1") && text[b..e] != table
        {
            crate::testfs::write(b2, &path, format!("{}{table}{}", &text[..b], &text[e..])).unwrap();
            return;
        }
        assert!(
            text[b..e] == table,
            "the table in {} is out of date: UPDATE_METHODS_JSON=1 cargo test -p runstav control\n{table}",
            path.display()
        );
    }).unwrap();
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
