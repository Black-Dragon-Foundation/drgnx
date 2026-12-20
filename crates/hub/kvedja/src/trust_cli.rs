//! `ratatoskr trust add|remove|list`: the user's door to the trusted folders (`<state>/trusted-folders.toml`) from a
//! terminal, while the editor has no Trust This Folder command yet. A user client of the running hub, `ensure`d first:
//! each subcommand is `agents/trust-folder`, so the one writer (`fylgja::trust`) makes the change and the refusals are
//! the hub's (`/`, the home folder, a temp dir, a file it cannot read).
//!
//! Output is text, or the method's answer as one JSON line with `--json`. Exit 0 when the command did what was asked,
//! 1 when the hub refused it, 2 for arguments that do not parse.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use runstav::paths::Env;
use serde_json::Value;

use crate::client::Client;
use crate::supervise::ENSURE_TIMEOUT;

/// How long one call to the hub may take.
const CALL: Duration = Duration::from_secs(30);

pub const USAGE: &str = "usage: ratatoskr trust add PATH | remove PATH | list   [--json]";

#[derive(Debug, PartialEq, Eq)]
pub struct TrustCommand {
    pub sub: Sub,
    pub json: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Sub {
    Add(PathBuf),
    Remove(PathBuf),
    List,
}

/// The arguments after `trust`.
pub fn parse(_args: impl IntoIterator<Item = OsString>) -> villa::Result<TrustCommand> {
    Err(villa::Error::invalid(USAGE))
}

impl TrustCommand {
    /// The method and its params; a relative PATH is taken from CWD.
    pub fn call(&self, _cwd: &Path) -> (&'static str, Value) {
        ("agents/trust-folder", Value::Null)
    }
}

/// The answer A as text: the file, then each trusted folder and each folder marked untrusted.
fn text(_a: &Value) -> String {
    String::new()
}

/// `trust …`: the exit code.
pub fn run(b: &saman::Blocking, env: &Env, cmd: TrustCommand) -> i32 {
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
                annall::out_line(&text(&a));
            }
            0
        }
        Err(e) => {
            annall::err_line(&format!("ratatoskr trust: {e}"));
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn p(args: &[&str]) -> villa::Result<TrustCommand> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn trust_subcommands_parse_to_the_one_method() {
        let add = p(&["add", "proj"]).unwrap();
        assert_eq!(
            add.call(Path::new("/w")),
            (
                "agents/trust-folder",
                json!({"path": "/w/proj", "trusted": true})
            )
        );
        let remove = p(&["remove", "/x/y", "--json"]).unwrap();
        assert!(remove.json);
        assert_eq!(
            remove.call(Path::new("/w")),
            (
                "agents/trust-folder",
                json!({"path": "/x/y", "trusted": false})
            )
        );
        assert_eq!(
            p(&["list"]).unwrap().call(Path::new("/w")),
            ("agents/trust-folder", json!({}))
        );
    }

    #[test]
    fn bad_trust_arguments_are_refused() {
        for bad in [
            &[][..],
            &["nonsense"],
            &["add"],
            &["add", "a", "b"],
            &["remove"],
            &["list", "a"],
            &["add", "a", "--level", "user"],
        ] {
            assert!(p(bad).is_err(), "{bad:?} should not parse");
        }
    }

    #[test]
    fn list_prints_the_file_and_its_folders() {
        let t = text(
            &json!({"file": "/s/trusted-folders.toml", "folders": ["/p/"], "untrusted": ["/p/x/"]}),
        );
        assert_eq!(
            t,
            "/s/trusted-folders.toml\n  trusted    /p/\n  untrusted  /p/x/"
        );
        let none =
            text(&json!({"file": "/s/trusted-folders.toml", "folders": [], "untrusted": []}));
        assert_eq!(none, "/s/trusted-folders.toml\n  no folder is trusted");
    }
}
