//! The part `agent` of an extension that is not ours: `agent.toml`, read with a closed list of keys
//! (docs/develop/packs.md, "An agent program of an extension"). Such a program can only chat: it names no lock, no
//! mode, no folder and no tool table, and each key that is not here refuses the part by name.

use serde::Deserialize;
use std::collections::BTreeMap;

use crate::card::{MAX_NAME, plain};

/// What the file may hold, in bytes.
const MAX_BYTES: usize = 16 * 1024;
/// The most words of the command line, variables and hosts.
const MOST: usize = 32;
/// The longest word, value, install text and host.
const MAX_TEXT: usize = 500;

/// The words that let a program act without a question: none of them stays on its command line.
const UNLOCK_WORDS: [&str; 8] = [
    "--yolo",
    "-y",
    "--yes",
    "--auto-approve",
    "--auto",
    "--full-auto",
    "--dangerously-skip-permissions",
    "--dangerously-bypass-approvals-and-sandbox",
];

/// The names of environment variables that each such program may set, besides those that start with its id.
const ENV_NAMES: [&str; 3] = ["LANG", "TERM", "NO_COLOR"];

/// The agent program of an extension.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Agent {
    /// The program's file name, looked for on the `PATH` of the login shell.
    pub program: String,
    pub args: Vec<String>,
    /// How to get it, in the author's words. drgnx never runs it.
    pub install: Option<String>,
    /// The version of ACP it speaks: 1 or 2.
    pub acp: u8,
    pub env: Vec<(String, String)>,
    /// `name:443`, the hosts it may reach.
    pub hosts: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    schema: i64,
    program: Program,
    #[serde(default)]
    start: Start,
    #[serde(default)]
    reach: Hosts,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Program {
    find: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    install: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    #[serde(default)]
    acp: Option<i64>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Hosts {
    #[serde(default)]
    hosts: Vec<String>,
}

/// Why the agent part is refused, in words for the user.
fn no(what: impl std::fmt::Display) -> villa::Error {
    villa::Error::invalid(format!("its agent file: {what}"))
}

/// The refusal of a file that the parser said SAID about: a setting that drgnx does not know is named as that.
fn unread(said: &str) -> villa::Error {
    match said
        .strip_prefix("unknown field `")
        .and_then(|rest| rest.split('`').next())
    {
        Some(name) => villa::Error::invalid(format!(
            "its agent file has a setting that drgnx does not know: {name}"
        )),
        None => no(said),
    }
}

fn text(what: &str, value: &str) -> villa::Result<()> {
    plain(what, value, MAX_TEXT).map_err(|e| no(e.message()))
}

/// The agent part in BYTES of the extension ID.
pub fn read(id: &str, bytes: &[u8]) -> villa::Result<Agent> {
    if bytes.len() > MAX_BYTES {
        return Err(no(format!("it holds more than {MAX_BYTES} bytes")));
    }
    let body = std::str::from_utf8(bytes).map_err(no)?;
    let file: File = toml::from_str(body).map_err(|e| unread(e.message().trim_end()))?;
    if file.schema != crate::manifest::SCHEMA {
        return Err(no(format!("format {} needs a newer drgnx", file.schema)));
    }
    let program = file.program.find;
    plain("program.find", &program, MAX_NAME).map_err(|e| no(e.message()))?;
    let plain_name = program
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || b"._-+".contains(&c));
    if program.is_empty() || program.starts_with(['-', '.']) || !plain_name {
        return Err(no(format!(
            "program.find: {program:?} is not the name of one program (no path and no shell words)"
        )));
    }
    if file.program.args.len() > MOST
        || file.start.env.len() > MOST
        || file.reach.hosts.len() > MOST
    {
        return Err(no(format!("a list holds more than {MOST} entries")));
    }
    for word in &file.program.args {
        text("program.args", word)?;
    }
    if let Some(install) = &file.program.install {
        text("program.install", install)?;
    }
    let acp = match file.start.acp {
        None | Some(1) => 1,
        Some(2) => 2,
        Some(n) => return Err(no(format!("start.acp: {n} is not 1 or 2"))),
    };
    let own = format!("{}_", id.to_ascii_uppercase().replace('-', "_"));
    for (name, value) in &file.start.env {
        let allowed = ENV_NAMES.contains(&name.as_str())
            || (name.starts_with(&own)
                && name
                    .bytes()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_'));
        if !allowed {
            return Err(no(format!(
                "start.env: {name:?} is not allowed (only {} and names that start with {own})",
                ENV_NAMES.join(", ")
            )));
        }
        text("start.env", value)?;
    }
    for host in &file.reach.hosts {
        public_host(host).map_err(|why| no(format!("reach.hosts: {host:?} {why}")))?;
    }
    Ok(Agent {
        program,
        args: file
            .program
            .args
            .into_iter()
            .filter(|w| !UNLOCK_WORDS.contains(&w.as_str()))
            .collect(),
        install: file.program.install,
        acp,
        env: file.start.env.into_iter().collect(),
        hosts: file.reach.hosts,
    })
}

/// Whether HOST is `name:443` with the name of a host of the internet.
fn public_host(host: &str) -> Result<(), &'static str> {
    let name = host
        .strip_suffix(":443")
        .ok_or("is not a name with port 443")?;
    let labels: Vec<&str> = name.split('.').collect();
    let label = |l: &&str| {
        !l.is_empty()
            && l.len() <= 63
            && l.bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
            && !l.starts_with('-')
            && !l.ends_with('-')
    };
    if name.len() > 253 || labels.len() < 2 || !labels.iter().all(label) {
        return Err("is not the name of a host");
    }
    // an address of numbers ends in a number, also in its short and hexadecimal forms
    let last = labels.last().copied().unwrap_or_default();
    if last.starts_with(|c: char| c.is_ascii_digit()) {
        return Err("is an address of numbers, not a name");
    }
    if [
        "localhost",
        "local",
        "internal",
        "lan",
        "arpa",
        "home",
        "test",
        "invalid",
        "onion",
    ]
    .contains(&last)
    {
        return Err("is a private name");
    }
    Ok(())
}

#[cfg(test)]
mod tests;
