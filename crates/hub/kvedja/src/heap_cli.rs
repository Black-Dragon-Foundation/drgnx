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
    // a part of `outside`, and no more than this goes back: a trim leaves the blocks on the free list
    writeln!(
        out,
        "  free in the allocator, at most {}",
        mib(&answer["free"])
    )
    .expect("writing to a String cannot fail");
    out
}

/// The processes of the hub that answers at SOCKET, each with its control socket.
fn processes(socket: &std::path::Path) -> [(&'static str, std::path::PathBuf); 3] {
    [
        ("hub", socket.to_path_buf()),
        ("index", paths::service_socket(socket, "index")),
        ("runners", paths::service_socket(socket, "runners")),
    ]
}

/// What `drgnx doctor` says of each process's memory: its own, the part in swap and the three largest owners. It asks
/// `memory-own`, which does not ask the allocator.
#[must_use]
pub fn own_section(b: &saman::Blocking, env: &Env) -> Value {
    let socket = paths::socket_path(b, env);
    let mut all = serde_json::Map::new();
    for (name, socket) in processes(&socket) {
        let ctl = crate::control::client::ctl_of(&socket);
        let answer = crate::control::client::ask(b, &ctl, "memory-own", WITHIN)
            .unwrap_or_else(|e| json!({"error": e.to_string()}));
        all.insert(name.to_owned(), answer);
    }
    Value::Object(all)
}

/// The lines of [`own_section`], each with a newline before it.
#[must_use]
pub fn own_lines(section: &Value) -> String {
    let mut out = String::new();
    for name in ["hub", "index", "runners"] {
        let answer = &section[name];
        if let Some(why) = answer["error"].as_str() {
            write!(out, "\nmemory of the {name}: {why}").expect("writing to a String cannot fail");
            continue;
        }
        if !answer.is_object() {
            continue;
        }
        let mut owners: Vec<(&str, u64)> = answer["owners"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|o| Some((o["name"].as_str()?, o["bytes"].as_u64()?)))
            .collect();
        owners.sort_by_key(|(_, bytes)| std::cmp::Reverse(*bytes));
        let largest: Vec<String> = owners
            .iter()
            .take(3)
            .map(|(owner, bytes)| format!("{owner} {}", mib(&json!(bytes))))
            .collect();
        write!(
            out,
            "\nmemory of the {name}: {} of its own, {} in swap; largest: {}",
            mib(&answer["private"]),
            mib(&answer["swap"]),
            largest.join(", ")
        )
        .expect("writing to a String cannot fail");
    }
    if !out.is_empty() {
        out.push_str("\nwhat is used and what is kept: `drgnx debug memory`");
    }
    out
}

/// The command: the exit code (0 the hub answered, 1 it did not).
pub fn run(b: &saman::Blocking, env: &Env, as_json: bool) -> i32 {
    let socket = paths::socket_path(b, env);
    let processes = processes(&socket);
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
            "owners": [{"name": "sqlite", "bytes": 3 << 19}], "not_named": null, "outside": null,
            "free": 5 << 19});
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
        assert!(
            said.contains("free in the allocator, at most 2.5 MiB"),
            "{said}"
        );
    }

    #[test]
    fn the_doctor_names_the_three_largest_owners_of_each_process() {
        let mib = |n: u64| n << 20;
        let section = json!({
            "hub": {"private": mib(90), "swap": mib(5), "owners": [
                {"name": "bus", "bytes": mib(1)}, {"name": "sqlite", "bytes": mib(20)},
                {"name": "edit streams", "bytes": mib(30)}, {"name": "busy", "bytes": null},
                {"name": "other", "bytes": mib(2)}]},
            "index": {"error": "no socket"},
        });
        assert_eq!(
            own_lines(&section),
            "\nmemory of the hub: 90.0 MiB of its own, 5.0 MiB in swap; largest: edit streams 30.0 MiB, \
             sqlite 20.0 MiB, other 2.0 MiB\n\
             memory of the index: no socket\n\
             what is used and what is kept: `drgnx debug memory`"
        );
    }
}
