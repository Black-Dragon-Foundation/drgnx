//! `ratatoskr settings get|set`: the user's door to the settings files from a terminal. A user client of the running
//! hub, `ensure`d first: `get` is `settings/get` (a setting's value in effect, where it comes from, and every level
//! that sets it) and `set` is `settings/set` (one value in one level's file), so the checks are the hub's: an unknown
//! key, a value the setting's decoder refuses, and a key a repository may not set at the `project` level.
//!
//! Output is text, or the method's answer as one JSON line with `--json`. Exit 0 when the command did what was asked,
//! 1 when the hub refused it, 2 for arguments that do not parse.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use runstav::paths::Env;
use serde_json::{Value, json};

use crate::client::Client;
use crate::supervise::ENSURE_TIMEOUT;

/// How long one call to the hub may take (a project's first call runs git once).
const CALL: Duration = Duration::from_secs(30);

pub const USAGE: &str = "usage: ratatoskr settings get KEY [--project DIR] [--json]\n\
    \x20      ratatoskr settings set KEY VALUE --level user|machine|project|project-local [--project DIR] [--json]";

#[derive(Debug, PartialEq, Eq)]
pub struct SettingsCommand {
    pub sub: Sub,
    pub json: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Sub {
    Get {
        key: String,
        project: Option<PathBuf>,
    },
    Set {
        key: String,
        /// As typed: JSON when it is, else the string.
        value: String,
        level: String,
        project: Option<PathBuf>,
    },
}

/// The arguments after `settings`. A VALUE that is JSON is that value (`80`, `true`, `["a"]`, `"text"`); any other text
/// is the string.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> villa::Result<SettingsCommand> {
    use lexopt::Arg::{Long, Value as Word};
    use lexopt::ValueExt;
    let mut p = lexopt::Parser::from_args(args);
    let e = |e: lexopt::Error| villa::Error::invalid(e.to_string());
    let sub = match p.next().map_err(e)? {
        Some(Word(v)) => v.string().map_err(e)?,
        Some(other) => return Err(villa::Error::invalid(other.unexpected().to_string())),
        None => {
            return Err(villa::Error::invalid(format!(
                "settings needs a subcommand\n{USAGE}"
            )));
        }
    };
    if sub != "get" && sub != "set" {
        return Err(villa::Error::invalid(format!(
            "unknown settings subcommand {sub:?}\n{USAGE}"
        )));
    }
    let (mut words, mut level, mut project, mut json) = (Vec::new(), None, None, false);
    while let Some(arg) = p.next().map_err(e)? {
        match arg {
            Long("json") => json = true,
            Long("project") => project = Some(PathBuf::from(p.value().map_err(e)?)),
            Long("level") if sub == "set" => {
                level = Some(p.value().map_err(e)?.string().map_err(e)?);
            }
            Word(v) => words.push(v.string().map_err(e)?),
            other => return Err(villa::Error::invalid(other.unexpected().to_string())),
        }
    }
    let sub = if sub == "get" {
        let [key] = words.as_slice() else {
            return Err(villa::Error::invalid(format!(
                "settings get takes one KEY\n{USAGE}"
            )));
        };
        Sub::Get {
            key: key.clone(),
            project,
        }
    } else {
        let [key, text] = words.as_slice() else {
            return Err(villa::Error::invalid(format!(
                "settings set takes a KEY and a VALUE\n{USAGE}"
            )));
        };
        let level = level.ok_or_else(|| {
            villa::Error::invalid("settings set needs --level user|machine|project|project-local")
        })?;
        if !matches!(
            level.as_str(),
            "user" | "machine" | "project" | "project-local"
        ) {
            return Err(villa::Error::invalid(format!(
                "--level is user, machine, project or project-local, not {level:?}"
            )));
        }
        if matches!(level.as_str(), "project" | "project-local") && project.is_none() {
            return Err(villa::Error::invalid(format!(
                "--level {level} needs --project DIR"
            )));
        }
        Sub::Set {
            key: key.clone(),
            value: text.clone(),
            level,
            project,
        }
    };
    Ok(SettingsCommand { sub, json })
}

impl SettingsCommand {
    /// The method and its params; a relative `--project` is taken from CWD.
    pub fn call(&self, cwd: &std::path::Path) -> (&'static str, Value) {
        let folder = |p: &Option<PathBuf>| p.as_ref().map(|p| cwd.join(p));
        match &self.sub {
            Sub::Get { key, project } => {
                let mut v = json!({"key": key});
                if let Some(f) = folder(project) {
                    v["project"] = json!(f);
                }
                ("settings/get", v)
            }
            Sub::Set {
                key,
                value,
                level,
                project,
            } => {
                let value: Value = serde_json::from_str(value).unwrap_or_else(|_| json!(value));
                let mut v = json!({"key": key, "value": value, "level": level});
                if let Some(f) = folder(project) {
                    v["project"] = json!(f);
                }
                ("settings/set", v)
            }
        }
    }
}

/// The answer A of a call as text: for `get`, the value, where it comes from, then each level that sets it.
fn text(sub: &Sub, a: &Value) -> String {
    match sub {
        Sub::Get { .. } => {
            let mut out = format!(
                "{} = {}\nfrom {}\n",
                a["key"].as_str().unwrap_or(""),
                a["value"],
                a["from"].as_str().unwrap_or("")
            );
            for l in a["layers"].as_array().into_iter().flatten() {
                out.push_str(&format!(
                    "  {:<13} {}  ({})\n",
                    l["level"].as_str().unwrap_or(""),
                    l["value"],
                    l["file"].as_str().unwrap_or("shipped default")
                ));
            }
            out.trim_end().to_owned()
        }
        Sub::Set { .. } => format!(
            "{} set at {} in {}",
            a["key"].as_str().unwrap_or(""),
            a["level"].as_str().unwrap_or(""),
            a["file"].as_str().unwrap_or("")
        ),
    }
}

/// `settings …`: the exit code.
pub fn run(b: &saman::Blocking, env: &Env, cmd: SettingsCommand) -> i32 {
    let cwd = std::env::current_dir().unwrap_or_default();
    let (method, params) = cmd.call(&cwd);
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
                annall::out_line(&text(&cmd.sub, &a));
            }
            0
        }
        Err(e) => {
            annall::err_line(&format!("ratatoskr settings: {e}"));
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn p(args: &[&str]) -> villa::Result<SettingsCommand> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn get_and_set_parse_to_their_methods() {
        let g = p(&["get", "search.battery-gpu", "--project", "org", "--json"]).unwrap();
        assert!(g.json);
        assert_eq!(
            g.call(Path::new("/w")),
            (
                "settings/get",
                json!({"key": "search.battery-gpu", "project": "/w/org"})
            )
        );
        let s = p(&[
            "set",
            "search.battery-gpu",
            "dgpu",
            "--level",
            "project-local",
            "--project",
            "/x/y",
        ])
        .unwrap();
        assert_eq!(
            s.call(Path::new("/w")),
            (
                "settings/set",
                json!({"key": "search.battery-gpu", "value": "dgpu", "level": "project-local", "project": "/x/y"})
            )
        );
        // a JSON value is that value
        let n = p(&["set", "agents.history-days", "30", "--level", "user"]).unwrap();
        assert_eq!(
            n.call(Path::new("/w")).1,
            json!({"key": "agents.history-days", "value": 30, "level": "user"})
        );
    }

    #[test]
    fn bad_arguments_are_refused() {
        for bad in [
            &[][..],
            &["nonsense"],
            &["get"],
            &["get", "a", "b"],
            &["set", "k", "v"],
            &["set", "k", "v", "--level", "everywhere"],
            &["set", "k", "v", "--level", "project"],
            &["set", "k", "--level", "user"],
            &["get", "k", "--level", "user"],
        ] {
            assert!(p(bad).is_err(), "{bad:?} should not parse");
        }
    }

    #[test]
    fn get_prints_the_winner_and_each_level() {
        let sub = Sub::Get {
            key: "agents.history-days".into(),
            project: None,
        };
        let t = text(
            &sub,
            &json!({"key": "agents.history-days", "value": 30, "from": "user /c/settings.toml:2",
                "layers": [{"level": "user", "value": 30, "file": "/c/settings.toml"},
                           {"level": "default", "value": 90}]}),
        );
        assert_eq!(
            t,
            "agents.history-days = 30\nfrom user /c/settings.toml:2\n  user          30  (/c/settings.toml)\n  default       90  (shipped default)"
        );
    }
}
