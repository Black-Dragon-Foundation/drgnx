//! The two MCP tools the outside bridge answers itself, from the control socket: `hub_status` and `hub_stacks`. They are
//! in every tool tier (`verk::BRIDGE_TOOLS`) and the hub never serves them: a hub whose runtime is blocked cannot
//! answer a tool call, and these are what an agent asks when the hub does not answer.
//!
//! - `hub_status`: the control socket's `status`, as the tool's text (JSON), with that of the hub's jobs service.
//! - `hub_stacks`: the control socket's `stacks` (one dump a call), then the bridge waits at most [`DUMP_WITHIN`] for the
//!   file: the answer is the path and, when the file is there, its text. The dump is written whole (renamed into place),
//!   so a file that exists is complete.

use crate::folder::{Folder, Heard};
use mimir::bridge::Local;
use mimir::tool::BoxFuture;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long a call waits for the control socket to answer.
const ASK_WITHIN: Duration = Duration::from_secs(2);

/// How long `hub_stacks` waits for the dump's file.
pub const DUMP_WITHIN: Duration = Duration::from_secs(5);

/// The most of a dump the answer carries.
const DUMP_CAP: u64 = 4 << 20;

/// The tools, asking the hub's control socket CTL and that of its jobs service, JOBS.
pub struct HubTools {
    ctl: PathBuf,
    jobs: PathBuf,
}

impl HubTools {
    /// The tools of the hub whose main socket is SOCKET.
    pub fn new(socket: &Path) -> HubTools {
        let jobs = runstav::service::Service::Runners.name();
        HubTools {
            ctl: super::client::ctl_of(socket),
            jobs: super::client::ctl_of(&runstav::paths::service_socket(socket, jobs)),
        }
    }
}

fn text(t: String, error: bool) -> Value {
    json!({"content": [{"type": "text", "text": t}], "isError": error})
}

fn tool(name: &str, doc: &str) -> Value {
    json!({
        "name": name,
        "description": doc,
        "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
        "annotations": {"readOnlyHint": true},
    })
}

/// The ops of the tool `hub`: the control socket's tool rows, named without their `hub_` prefix (`status`, `stacks`).
fn ops() -> Vec<&'static str> {
    runstav::control::ROWS
        .iter()
        .filter(|r| r.kind == runstav::control::Kind::Tool)
        .filter_map(|r| r.name.strip_prefix("hub_"))
        .collect()
}

impl Local for HubTools {
    /// One tool, `hub`, with an op for each of the control socket's tool rows.
    fn tools(&self) -> Vec<Value> {
        let docs: Vec<String> = runstav::control::ROWS
            .iter()
            .filter(|r| r.kind == runstav::control::Kind::Tool)
            .map(|r| format!("{}: {}", r.name.trim_start_matches("hub_"), r.doc))
            .collect();
        let mut hub = tool(
            "hub",
            &format!(
                "The hub, from its control socket (no runtime needed). {}",
                docs.join(" ")
            ),
        );
        hub["inputSchema"] = json!({
            "type": "object",
            "properties": {
                "op": {"type": "string", "enum": ops().into_iter().chain(["help"]).collect::<Vec<_>>()},
                "args": {"type": "object"}
            },
            "required": ["op"],
            "additionalProperties": false
        });
        vec![hub]
    }

    fn call(&self, name: &str, args: &Value) -> Option<BoxFuture<'static, Value>> {
        if name != "hub" {
            return None;
        }
        let unknown = args
            .as_object()
            .and_then(|a| a.keys().find(|k| *k != "op" && *k != "args"))
            .map(|k| format!("{k}: unknown key: a call is {{op, args}}"))
            .or_else(|| {
                let inner = args["args"].as_object().and_then(|a| a.keys().next());
                inner.map(|k| format!("args.{k}: unknown key: the ops of hub take no args"))
            });
        if let Some(said) = unknown {
            return Some(Box::pin(async move { text(said, true) }));
        }
        let ctl = self.ctl.clone();
        match args["op"].as_str() {
            Some("status") => {
                let jobs = self.jobs.clone();
                Some(Box::pin(async move { status(&ctl, &jobs).await }))
            }
            Some("stacks") => Some(Box::pin(async move { stacks(&ctl).await })),
            Some("help") => Some(Box::pin(async { text(help(), false) })),
            other => {
                let said = format!(
                    "hub has no op {}; its ops are {}",
                    other.unwrap_or("(none)"),
                    ops().join(", ")
                );
                Some(Box::pin(async move { text(said, true) }))
            }
        }
    }
}

/// Each op of `hub`: what it gives. All of them read, and none takes an argument.
fn help() -> String {
    let mut lines = vec!["hub: {op}".to_owned()];
    lines.extend(
        runstav::control::ROWS
            .iter()
            .filter(|r| r.kind == runstav::control::Kind::Tool)
            .map(|r| {
                format!(
                    "{} (reads): no args. {}",
                    r.name.trim_start_matches("hub_"),
                    r.doc
                )
            }),
    );
    lines.join("\n")
}

/// The hub's status; when the runners' queue is not in the hub, with that of its jobs service (JOBS) as `jobs_service`,
/// asked after the hub's and with a bound of its own: a service that does not answer takes nothing from the hub's.
async fn status(ctl: &Path, jobs: &Path) -> Value {
    match super::client::ask_async(ctl, "status", ASK_WITHIN).await {
        Ok(mut v) => {
            if v["runners_queue"].is_null() {
                v["jobs_service"] = super::client::ask_async(jobs, "status", ASK_WITHIN)
                    .await
                    .unwrap_or_else(|e| json!({"no_answer": e.message()}));
            }
            text(
                serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string()),
                false,
            )
        }
        Err(e) => text(
            format!("the hub's control socket does not answer: {}", e.message()),
            true,
        ),
    }
}

async fn stacks(ctl: &Path) -> Value {
    let asked = super::client::ask_async(ctl, "stacks", ASK_WITHIN).await;
    let path = match asked {
        Ok(v) => match v["path"].as_str() {
            Some(p) => PathBuf::from(p),
            None => return text("the hub's answer names no dump file".into(), true),
        },
        Err(e) => {
            return text(
                format!("the hub's control socket does not answer: {}", e.message()),
                true,
            );
        }
    };
    // the OS says when the file comes into its folder (the watch is made before the first look); DUMP_WITHIN is the one
    // bound, on the real clock: the hub's dump thread is another process
    let mut watch = path.parent().and_then(|d| Folder::of(d, None).ok());
    let began = stund::real::instant();
    loop {
        let p = path.clone();
        if let Ok(Ok(dump)) =
            eykt::clock::blocking(move |b| eitri::read_string(b, &p, DUMP_CAP)).await
        {
            return text(format!("{}\n\n{dump}", path.display()), false);
        }
        let left = DUMP_WITHIN.saturating_sub(began.elapsed());
        let Some(w) = watch.take().filter(|_| !left.is_zero()) else {
            break;
        };
        // the watch goes to the blocking thread and comes back with the word
        match eykt::clock::blocking(move |b| {
            let heard = w.word(b, left);
            (w, heard)
        })
        .await
        {
            Ok((w, Heard::Word)) => watch = Some(w),
            _ => break,
        }
    }
    text(
        format!(
            "{}\n\nthe dump is not written yet (the hub's dump thread is slow); read the file in a moment",
            path.display()
        ),
        false,
    )
}

#[cfg(test)]
mod tests;
