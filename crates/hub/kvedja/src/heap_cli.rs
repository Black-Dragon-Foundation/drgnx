//! `drgnx debug memory`: what the hub and its two services say of their memory (`draugr::heap`), each asked on its own
//! control socket. A process that does not answer has its reason in its place. The report holds names and sizes only.

use runstav::paths::{self, Env};
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::time::Duration;

/// How long one process may take: its owners count when asked, and one of them may wait for its lock.
const WITHIN: Duration = Duration::from_secs(30);

/// `12.3 MiB`; `unknown` for null (no such number on this system, or an owner whose lock was busy).
fn mib(bytes: &Value) -> String {
    bytes.as_u64().map_or_else(
        || "unknown".to_owned(),
        |b| format!("{:.1} MiB", b as f64 / f64::from(1u32 << 20)),
    )
}

/// The lines of one process's ANSWER.
fn text(name: &str, answer: &Value) -> String {
    if let Some(why) = answer["error"].as_str() {
        return format!("{name}: {why}\n");
    }
    let mut out = format!(
        "{name} (pid {}): private {} (swap {}, peak {}), in use {}\n",
        answer["pid"],
        mib(&answer["private"]),
        mib(&answer["swap"]),
        mib(&answer["peak"]),
        mib(&answer["in_use"]),
    );
    let owners = answer["owners"].as_array().into_iter().flatten();
    let rows = owners
        .map(|o| (o["name"].as_str().unwrap_or("?"), &o["bytes"]))
        .chain([
            ("not named", &answer["not_named"]),
            ("outside the allocator", &answer["outside"]),
        ]);
    for (row, bytes) in rows {
        writeln!(out, "  {row:<24} {:>14}", mib(bytes)).expect("writing to a String cannot fail");
    }
    out
}

/// The command: the exit code (0 the hub answered, 1 it did not).
pub fn run(b: &saman::Blocking, env: &Env, as_json: bool) -> i32 {
    let socket = paths::socket_path(b, env);
    let processes = [
        ("hub", socket.clone()),
        ("index", paths::service_socket(&socket, "index")),
        ("runners", paths::service_socket(&socket, "runners")),
    ];
    let mut hub_answered = false;
    let mut all = serde_json::Map::new();
    for (name, socket) in processes {
        let ctl = crate::control::client::ctl_of(&socket);
        let answer = match crate::control::client::ask(b, &ctl, "memory", WITHIN) {
            Ok(answer) => {
                hub_answered |= name == "hub";
                answer
            }
            Err(e) => json!({"error": e.to_string()}),
        };
        if !as_json {
            annall::out_line(text(name, &answer).trim_end());
        }
        all.insert(name.to_owned(), answer);
    }
    if as_json {
        annall::out_line(&Value::Object(all).to_string());
    }
    i32::from(!hub_answered)
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (D): an answer as a value; no socket, no clock.
    use super::*;

    #[test]
    fn a_process_that_did_not_answer_has_its_reason() {
        assert_eq!(
            text("index", &json!({"error": "no socket"})),
            "index: no socket\n"
        );
        let answer = json!({"pid": 7, "private": 1 << 20, "swap": 0, "peak": 2 << 20, "in_use": null,
            "owners": [{"name": "sqlite", "bytes": 3 << 19}], "not_named": null, "outside": null});
        let said = text("hub", &answer);
        assert!(
            said.starts_with(
                "hub (pid 7): private 1.0 MiB (swap 0.0 MiB, peak 2.0 MiB), in use unknown\n"
            ),
            "{said}"
        );
        assert!(
            said.contains("sqlite") && said.contains("1.5 MiB"),
            "{said}"
        );
    }
}
