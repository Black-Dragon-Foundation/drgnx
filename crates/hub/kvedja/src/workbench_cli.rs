//! `ratatoskr change edit|patch` and `ratatoskr tx check|commit|discard|rebase|status`: the user's door, from a terminal, to the
//! overlay of an agent session (docs/guide/workbench.md). A user client of the running hub, `ensure`d first: each subcommand is
//! one hub method (`change/edit`, `change/patch`, `tx/check`, …), so the checks are the hub's.
//!
//! The session is named with `--session KEY` (an outside agent's `ext:KIND:PID-HASH`); the folder is `--root DIR` (default:
//! the current folder). Output is the text the agent reads. Exit 0 when the op did what was asked, 1 when it was refused, 2 for
//! arguments that do not parse.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use runstav::paths::Env;
use serde_json::{Value, json};

use crate::client::Client;
use crate::supervise::ENSURE_TIMEOUT;

/// How long one call to the hub may take (a check may run the project's commands).
const CALL: Duration = Duration::from_secs(120);

pub const USAGE: &str = "usage: drgnx change edit --session KEY [--root DIR] CHANGES.json\n\
    \x20      drgnx change patch --session KEY [--root DIR] PATCH.txt\n\
    \x20      drgnx change replace|rename|imports|signature|move --session KEY [--root DIR] ARGS.json\n\
    \x20      drgnx tx check|rebase|discard|status --session KEY [--root DIR] [--path FILE]...\n\
    \x20      drgnx tx commit --session KEY [--root DIR] --token TOKEN [--message TEXT] [--path FILE]...";

#[derive(Debug, PartialEq)]
pub struct WorkbenchCommand {
    /// `change` or `tx`.
    pub tool: &'static str,
    pub op: String,
    pub session: String,
    pub root: PathBuf,
    /// The op's arguments (`change edit`: the file's JSON; `change patch`: the file's text; `tx commit`: token and message).
    pub args: Value,
    /// A file to read first: its text is the `changes` (edit) or the `patch` (patch).
    pub file: Option<PathBuf>,
}

/// The arguments after `change` (TOOL `change`) or `tx` (TOOL `tx`).
pub fn parse(
    tool: &'static str,
    args: impl IntoIterator<Item = OsString>,
) -> villa::Result<WorkbenchCommand> {
    use lexopt::Arg::{Long, Value as Word};
    use lexopt::ValueExt;
    let mut p = lexopt::Parser::from_args(args);
    let e = |e: lexopt::Error| villa::Error::invalid(e.to_string());
    let ops: &[&str] = if tool == "change" {
        &[
            "edit",
            "patch",
            "replace",
            "rename",
            "imports",
            "signature",
            "move",
        ]
    } else {
        &["check", "commit", "discard", "rebase", "status"]
    };
    let op = match p.next().map_err(e)? {
        Some(Word(v)) => v.string().map_err(e)?,
        Some(other) => return Err(villa::Error::invalid(other.unexpected().to_string())),
        None => {
            return Err(villa::Error::invalid(format!(
                "{tool} needs a subcommand\n{USAGE}"
            )));
        }
    };
    if !ops.contains(&op.as_str()) {
        return Err(villa::Error::invalid(format!(
            "unknown {tool} subcommand {op:?}\n{USAGE}"
        )));
    }
    let (mut session, mut root, mut token, mut message, mut file) = (None, None, None, None, None);
    let mut paths = Vec::new();
    while let Some(arg) = p.next().map_err(e)? {
        match arg {
            Long("session") => session = Some(p.value().map_err(e)?.string().map_err(e)?),
            Long("root") => root = Some(PathBuf::from(p.value().map_err(e)?)),
            Long("token") if op == "commit" => {
                token = Some(p.value().map_err(e)?.string().map_err(e)?)
            }
            Long("message") if op == "commit" => {
                message = Some(p.value().map_err(e)?.string().map_err(e)?)
            }
            Long("path") if ["check", "commit", "discard"].contains(&op.as_str()) => {
                paths.push(p.value().map_err(e)?.string().map_err(e)?)
            }
            Word(v) if tool == "change" && file.is_none() => file = Some(PathBuf::from(v)),
            other => return Err(villa::Error::invalid(other.unexpected().to_string())),
        }
    }
    let session =
        session.ok_or_else(|| villa::Error::invalid(format!("{tool} {op} needs --session")))?;
    let mut args = if op == "commit" {
        let token = token.ok_or_else(|| villa::Error::invalid("tx commit needs --token"))?;
        let mut a = json!({"token": token});
        if let Some(m) = message {
            a["message"] = json!(m);
        }
        a
    } else {
        json!({})
    };
    if !paths.is_empty() {
        args["paths"] = json!(paths);
    }
    if tool == "change" && file.is_none() {
        return Err(villa::Error::invalid(format!(
            "change {op} needs a file\n{USAGE}"
        )));
    }
    Ok(WorkbenchCommand {
        tool,
        op,
        session,
        root: root.unwrap_or_default(),
        args,
        file,
    })
}

impl WorkbenchCommand {
    /// The method and its params; a relative or no `--root` is taken from CWD. FILE_TEXT is the text of the file that the
    /// command names, when it names one.
    pub fn call(
        &self,
        cwd: &std::path::Path,
        file_text: Option<&str>,
    ) -> villa::Result<(String, Value)> {
        let mut args = self.args.clone();
        if let Some(text) = file_text {
            if self.op == "edit" {
                let changes: Value = serde_json::from_str(text)
                    .map_err(|e| villa::Error::invalid(format!("the changes file: {e}")))?;
                args = json!({"changes": changes});
            } else if ["replace", "rename", "imports", "signature", "move"]
                .contains(&self.op.as_str())
            {
                args = serde_json::from_str(text)
                    .map_err(|e| villa::Error::invalid(format!("the {} file: {e}", self.op)))?;
            } else {
                args = json!({"patch": text});
            }
        }
        // the method takes the op's arguments as keys of its own params
        let root = if self.root.as_os_str().is_empty() {
            cwd.to_path_buf()
        } else {
            cwd.join(&self.root)
        };
        let mut params = json!({"root": root, "session": self.session});
        if let (Some(into), Some(from)) = (params.as_object_mut(), args.as_object()) {
            into.extend(from.clone());
        }
        Ok((format!("{}/{}", self.tool, self.op), params))
    }
}

/// `change …` or `tx …`: the exit code.
pub fn run(b: &saman::Blocking, env: &Env, cmd: WorkbenchCommand) -> i32 {
    let cwd = std::env::current_dir().unwrap_or_default();
    let text = match &cmd.file {
        Some(f) => match eitri::read_string(b, &cwd.join(f), 1 << 20) {
            Ok(t) => Some(t),
            Err(e) => {
                annall::err_line(&format!("ratatoskr {}: {}: {e}", cmd.tool, f.display()));
                return 1;
            }
        },
        None => None,
    };
    let (method, params) = match cmd.call(&cwd, text.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            annall::err_line(&format!("ratatoskr {}: {e}", cmd.tool));
            return 2;
        }
    };
    let hub = crate::supervise::ensure_quiet(b, env, ENSURE_TIMEOUT);
    if hub != 0 {
        return hub;
    }
    match Client::user(b, env, Duration::from_secs(5))
        .and_then(|mut c| c.call(&method, params, CALL))
    {
        Ok(a) => {
            annall::out_line(a["text"].as_str().unwrap_or_default());
            i32::from(a["refused"].as_bool().unwrap_or(false))
        }
        Err(e) => {
            annall::err_line(&format!("ratatoskr {}: {e}", cmd.tool));
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(tool: &'static str, args: &[&str]) -> villa::Result<WorkbenchCommand> {
        parse(tool, args.iter().map(OsString::from))
    }

    #[test]
    fn the_commands_parse_to_their_methods_and_params() {
        let c = p(
            "change",
            &["edit", "--session", "ext:claude:1-ab", "c.json"],
        )
        .unwrap();
        let (method, params) = c
            .call(
                std::path::Path::new("/w"),
                Some(r#"[{"path":"a.rs","create":true,"new":"x\n"}]"#),
            )
            .unwrap();
        assert_eq!(method, "change/edit");
        assert_eq!(params["session"], "ext:claude:1-ab");
        assert_eq!(params["changes"][0]["path"], "a.rs");
        let c = p(
            "tx",
            &["commit", "--session", "s", "--token", "t", "--message", "m"],
        )
        .unwrap();
        let (method, params) = c.call(std::path::Path::new("/w"), None).unwrap();
        assert_eq!(method, "tx/commit");
        assert_eq!(params["token"], "t");
        assert_eq!(params["message"], "m");
        assert_eq!(params["root"], "/w");
    }

    #[test]
    fn a_command_without_its_parts_is_refused() {
        for (tool, args) in [
            ("tx", vec!["check"]),
            ("tx", vec!["commit", "--session", "s"]),
            ("tx", vec!["push", "--session", "s"]),
            ("change", vec!["edit", "--session", "s"]),
            ("change", vec![]),
        ] {
            assert!(p(tool, &args).is_err(), "{tool} {args:?}");
        }
    }
}
