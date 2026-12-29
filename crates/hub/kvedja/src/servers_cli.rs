//! `drgnx servers list|allow|start|stop|limit`: the user's door to the language servers from a terminal (docs/guide/
//! servers.md). A user client of the running hub, `ensure`d first: the list, the start and the stop are the hub's
//! `servers/*` methods, and `allow` and `limit` write the user's settings `servers.here` and `servers.each`.
//!
//! Output is text, or the answer as one JSON line with `--json`. Exit 0 when the command did what was asked, 1 when the
//! hub refused it, 2 for arguments that do not parse.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use runstav::paths::Env;
use serde_json::{Value, json};

use crate::client::Client;
use crate::supervise::ENSURE_TIMEOUT;

/// How long one call to the hub may take.
const CALL: Duration = Duration::from_secs(30);

pub const USAGE: &str = "usage: drgnx servers [list] | allow [--yes] | start ROOT SERVER | stop ROOT SERVER | limit SERVER MIB   [--json]";

#[derive(Debug, PartialEq, Eq)]
pub struct ServersCommand {
    pub sub: Sub,
    pub json: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Sub {
    List,
    Allow { yes: bool },
    Start { root: PathBuf, server: String },
    Stop { root: PathBuf, server: String },
    Limit { server: String, mib: u64 },
}

/// The arguments after `servers`.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> villa::Result<ServersCommand> {
    use lexopt::Arg::{Long, Value as Word};
    use lexopt::ValueExt;
    let mut p = lexopt::Parser::from_args(args);
    let e = |e: lexopt::Error| villa::Error::invalid(e.to_string());
    let (mut words, mut json, mut yes) = (Vec::new(), false, false);
    while let Some(arg) = p.next().map_err(e)? {
        match arg {
            Long("json") => json = true,
            Long("yes") => yes = true,
            Word(v) => words.push(v.string().map_err(e)?),
            other => return Err(villa::Error::invalid(other.unexpected().to_string())),
        }
    }
    let usage = || villa::Error::invalid(USAGE);
    let sub = match words.as_slice() {
        [] => Sub::List,
        [s] if s == "list" => Sub::List,
        [s] if s == "allow" => Sub::Allow { yes },
        [s, root, server] if s == "start" => Sub::Start {
            root: PathBuf::from(root),
            server: server.clone(),
        },
        [s, root, server] if s == "stop" => Sub::Stop {
            root: PathBuf::from(root),
            server: server.clone(),
        },
        [s, server, mib] if s == "limit" => Sub::Limit {
            server: server.clone(),
            mib: mib.parse().map_err(|_| usage())?,
        },
        _ => return Err(usage()),
    };
    if yes && !matches!(sub, Sub::Allow { .. }) {
        return Err(usage());
    }
    Ok(ServersCommand { sub, json })
}

impl ServersCommand {
    /// The method and params of a start or a stop; a relative ROOT is taken from CWD.
    pub fn call(&self, cwd: &Path) -> Option<(&'static str, Value)> {
        match &self.sub {
            Sub::Start { root, server } => Some((
                "servers/start",
                json!({"root": cwd.join(root), "server": server}),
            )),
            Sub::Stop { root, server } => Some((
                "servers/stop",
                json!({"root": cwd.join(root), "server": server}),
            )),
            Sub::List | Sub::Allow { .. } | Sub::Limit { .. } => None,
        }
    }
}

/// The `servers/list` answer A as text.
fn text(a: &Value) -> String {
    let here = if a["here"] == json!(true) {
        "on"
    } else {
        "off (`drgnx servers allow`)"
    };
    let mut out = format!(
        "language servers on this machine: {here}\nmemory: {} MiB free of {} MiB",
        a["memory"]["free"], a["memory"]["total"]
    );
    for s in a["servers"].as_array().into_iter().flatten() {
        out.push_str(&format!(
            "\n  {} (pack {}): needs {} MiB, limit {} MiB{}{}",
            s["server"].as_str().unwrap_or("?"),
            s["pack"].as_str().unwrap_or("?"),
            s["need"],
            s["limit"],
            if s["fits"] == json!(false) {
                ", does not fit now"
            } else {
                ""
            },
            if s["on"] == json!(false) {
                ", turned off"
            } else {
                ""
            },
        ));
    }
    for r in a["running"].as_array().into_iter().flatten() {
        out.push_str(&format!(
            "\n{}  {}: {}",
            r["root"].as_str().unwrap_or("?"),
            r["server"].as_str().unwrap_or("?"),
            r["state"].as_str().unwrap_or("?")
        ));
        if let Some(why) = r["why"].as_str() {
            out.push_str(&format!(" ({why})"));
        }
    }
    out
}

/// `servers.each` as EACH, with the memory of SERVER set to MIB.
fn with_limit(each: &Value, server: &str, mib: u64) -> Value {
    let mut each = each.as_object().cloned().unwrap_or_default();
    let entry = each.entry(server.to_string()).or_insert_with(|| json!({}));
    entry["memory"] = json!(mib);
    Value::Object(each)
}

fn set(c: &mut Client, key: &str, value: Value) -> villa::Result<Value> {
    c.call(
        "settings/set",
        json!({"key": key, "value": value, "level": "user"}),
        CALL,
    )
}

fn through(c: &mut Client, cmd: &ServersCommand, cwd: &Path) -> villa::Result<String> {
    if let Some((method, params)) = cmd.call(cwd) {
        let a = c.call(method, params, CALL)?;
        return Ok(if cmd.json {
            a.to_string()
        } else {
            "done".into()
        });
    }
    let list = c.call("servers/list", json!({}), CALL)?;
    let shown = |a: &Value| if cmd.json { a.to_string() } else { text(a) };
    Ok(match &cmd.sub {
        Sub::Allow { yes: false } => format!(
            "{}\nnothing was changed: `drgnx servers allow --yes` allows language servers on this machine",
            shown(&list)
        ),
        Sub::Allow { yes: true } => {
            set(c, "servers.here", json!(true))?;
            "language servers are on for this machine".into()
        }
        Sub::Limit { server, mib } => {
            let known = list["servers"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|s| s["server"] == json!(server));
            if !known {
                return Err(villa::Error::invalid(format!(
                    "no pack names a server {server:?}"
                )));
            }
            let each = c.call("settings/get", json!({"key": "servers.each"}), CALL)?;
            set(c, "servers.each", with_limit(&each["value"], server, *mib))?;
            format!("{server} is taken to need {mib} MiB")
        }
        _ => shown(&list),
    })
}

/// `servers …`: the exit code.
pub fn run(b: &saman::Blocking, env: &Env, cmd: ServersCommand) -> i32 {
    let cwd = std::env::current_dir().unwrap_or_default();
    let hub = crate::supervise::ensure_quiet(b, env, ENSURE_TIMEOUT);
    if hub != 0 {
        return hub;
    }
    match Client::user(b, env, Duration::from_secs(5)).and_then(|mut c| through(&mut c, &cmd, &cwd))
    {
        Ok(out) => {
            annall::out_line(&out);
            0
        }
        Err(e) => {
            annall::err_line(&format!("drgnx servers: {e}"));
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str]) -> villa::Result<ServersCommand> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn servers_subcommands_parse() {
        assert_eq!(p(&[]).unwrap().sub, Sub::List);
        assert_eq!(p(&["allow"]).unwrap().sub, Sub::Allow { yes: false });
        assert_eq!(
            p(&["allow", "--yes"]).unwrap().sub,
            Sub::Allow { yes: true }
        );
        let stop = p(&["stop", "w", "rust-analyzer"]).unwrap();
        assert_eq!(
            stop.call(Path::new("/r")),
            Some((
                "servers/stop",
                json!({"root": "/r/w", "server": "rust-analyzer"})
            ))
        );
        for bad in [
            &["start", "w"][..],
            &["limit", "s", "much"],
            &["list", "--yes"],
            &["log"],
        ] {
            assert!(p(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_limit_keeps_the_other_keys_of_the_server() {
        let each = json!({"a": {"command": ["/x"]}});
        assert_eq!(
            with_limit(&each, "a", 7),
            json!({"a": {"command": ["/x"], "memory": 7}})
        );
    }

    #[test]
    fn the_list_says_that_servers_are_off_and_what_each_needs() {
        let out = text(&json!({
            "here": false,
            "memory": {"total": 100, "free": 10},
            "running": [{"root": "/w", "server": "s", "state": "refused", "why": "off"}],
            "servers": [{"server": "s", "pack": "p", "need": 25, "limit": 30, "fits": false, "on": true}],
        }));
        assert!(
            out.contains("off (`drgnx servers allow`)")
                && out.contains("needs 25 MiB, limit 30 MiB, does not fit now")
                && out.contains("/w  s: refused (off)"),
            "{out}"
        );
    }
}
