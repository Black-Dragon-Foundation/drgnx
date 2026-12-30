//! `drgnx transcripts clean [--apply --count N] [--json]`: the text of private files taken out of the conversations
//! that were saved before the hub did this. Without `--apply` it only counts and names. A user client of the running
//! hub, `ensure`d first: it is `agents/conversation/clean`, so the hub's one writer of the files does the work and no
//! file is deleted.
//!
//! Output is text, or the method's answer as one JSON line with `--json`. Exit 0 when the command did what was asked,
//! 1 when the hub refused it or a conversation was left as it is, 2 for arguments that do not parse.

use std::ffi::OsString;
use std::time::Duration;

use runstav::paths::Env;
use serde_json::{Value, json};

use crate::client::Client;
use crate::supervise::ENSURE_TIMEOUT;

/// The most that one run may take: every saved conversation is read.
const CALL: Duration = Duration::from_secs(600);

pub const USAGE: &str = "usage: drgnx transcripts clean [--apply --count N] [--json]";

#[derive(Debug, PartialEq, Eq)]
pub struct TranscriptsCommand {
    /// The number of files that the run without `--apply` gave; none: nothing is written.
    pub apply: Option<u32>,
    pub json: bool,
}

/// The arguments after `transcripts`.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> villa::Result<TranscriptsCommand> {
    use lexopt::Arg::{Long, Value as Word};
    use lexopt::ValueExt;
    let mut p = lexopt::Parser::from_args(args);
    let e = |e: lexopt::Error| villa::Error::invalid(e.to_string());
    let (mut words, mut json, mut apply, mut count) = (Vec::new(), false, false, None);
    while let Some(arg) = p.next().map_err(e)? {
        match arg {
            Long("json") => json = true,
            Long("apply") => apply = true,
            Long("count") => {
                count = Some(p.value().map_err(e)?.parse::<u32>().map_err(e)?);
            }
            Word(v) => words.push(v.string().map_err(e)?),
            other => return Err(villa::Error::invalid(other.unexpected().to_string())),
        }
    }
    if words != ["clean"] || apply != count.is_some() {
        return Err(villa::Error::invalid(USAGE));
    }
    Ok(TranscriptsCommand { apply: count, json })
}

impl TranscriptsCommand {
    /// The method and its params.
    pub fn call(&self) -> (&'static str, Value) {
        let params = match self.apply {
            Some(count) => json!({"apply": true, "count": count}),
            None => json!({}),
        };
        ("agents/conversation/clean", params)
    }
}

/// The answer A as text: each file with its private names, then what to run.
fn text(a: &Value) -> String {
    let count = a["count"].as_u64().unwrap_or(0);
    let applied = a["applied"].as_bool() == Some(true);
    let mut out = String::new();
    for f in a["files"].as_array().into_iter().flatten() {
        let name = f["name"].as_str().unwrap_or("(no name)");
        let private: Vec<&str> = f["private"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        out.push_str(&format!(
            "{}  {name}  steps changed: {}",
            f["session"].as_str().unwrap_or(""),
            f["steps"].as_u64().unwrap_or(0)
        ));
        if !private.is_empty() {
            out.push_str(&format!("  private files: {}", private.join(", ")));
        }
        out.push('\n');
    }
    for u in a["unreadable"].as_array().into_iter().flatten() {
        out.push_str(&format!(
            "left as it is, it cannot be read or written: {}\n",
            u.as_str().unwrap_or("")
        ));
    }
    if applied {
        out.push_str(&format!("{count} saved conversations written again"));
    } else if count == 0 {
        out.push_str("no saved conversation needs this");
    } else {
        out.push_str(&format!(
            "{count} saved conversations would be written again; nothing is changed yet.\n\
             The text of private files that is taken out cannot come back. To do it:\n\
             drgnx transcripts clean --apply --count {count}"
        ));
    }
    out
}

/// `transcripts …`: the exit code.
pub fn run(b: &saman::Blocking, env: &Env, cmd: TranscriptsCommand) -> i32 {
    let (method, params) = cmd.call();
    let hub = crate::supervise::ensure_quiet(b, env, ENSURE_TIMEOUT);
    if hub != 0 {
        return hub;
    }
    match Client::user(b, env, Duration::from_secs(5))
        .and_then(|mut c| c.call(method, params, CALL))
    {
        Ok(a) => {
            if cmd.json {
                annall::out_line(&a.to_string());
            } else {
                annall::out_line(&text(&a));
            }
            i32::from(a["unreadable"].as_array().is_some_and(|u| !u.is_empty()))
        }
        Err(e) => {
            annall::err_line(&format!("drgnx transcripts: {e}"));
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str]) -> villa::Result<TranscriptsCommand> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn a_run_without_a_count_changes_nothing() {
        let dry = p(&["clean"]).unwrap();
        assert_eq!(dry.call(), ("agents/conversation/clean", json!({})));
        let real = p(&["clean", "--apply", "--count", "3"]).unwrap();
        assert_eq!(real.call().1, json!({"apply": true, "count": 3}));
        for bad in [
            &[][..],
            &["clean", "--apply"],
            &["clean", "--count", "3"],
            &["delete"],
        ] {
            assert!(p(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_dry_run_names_the_files_and_the_next_step() {
        let out = text(
            &json!({"count": 1, "applied": false, "unreadable": ["ab12"],
            "files": [{"session": "cd34", "name": "claude 1", "steps": 2, "private": ["local.env"]}]}),
        );
        assert!(out.contains("cd34  claude 1  steps changed: 2  private files: local.env"));
        assert!(out.contains("left as it is, it cannot be read or written: ab12"));
        assert!(out.contains("drgnx transcripts clean --apply --count 1"));
    }
}
