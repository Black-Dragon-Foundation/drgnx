//! `ratatoskr agents hook pre-bash|stats` and `ratatoskr agents setup` (docs/guide/agents.md): the agent kit from a
//! terminal and from an agent CLI's hook.
//!
//! - `hook pre-bash` reads the agent's hook JSON on stdin and prints the refusal, or nothing. It asks the running hub
//!   for the roots it serves and the exempt paths and never starts one; any error allows the command (fail open) and is
//!   logged.
//! - `hook stats` counts the log's refusals.
//! - `setup` is the user's command: it shows what it will write and asks first (`--yes` skips the question).

use std::ffi::OsString;
use std::path::PathBuf;

use runstav::paths::Env;

pub const USAGE: &str = "usage: ratatoskr agents hook pre-bash [--kind claude|opencode] [--project DIR]\n\
    \x20      ratatoskr agents hook stats [--since DAY|Nh|Nd] [--json]\n\
    \x20      ratatoskr agents setup [--kind claude|opencode|zed] [--project DIR | --user] [--check] [--remove] [--yes]";

#[derive(Debug, PartialEq, Eq)]
pub enum AgentsCommand {
    PreBash {
        kind: String,
        project: Option<PathBuf>,
    },
    Stats {
        since: Option<String>,
        json: bool,
    },
    Setup {
        kind: crate::agents_kit::setup::Kind,
        /// None: the user scope.
        project: Option<PathBuf>,
        check: bool,
        remove: bool,
        yes: bool,
    },
}

/// The arguments after `agents`.
pub fn parse(_args: impl IntoIterator<Item = OsString>) -> villa::Result<AgentsCommand> {
    Err(villa::Error::invalid(USAGE))
}

/// `agents …`: the exit code.
pub fn run(_env: &Env, _cmd: AgentsCommand) -> i32 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents_kit::setup::Kind;

    fn p(args: &[&str]) -> villa::Result<AgentsCommand> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn agents_cli_parses_the_hook_and_setup() {
        assert_eq!(
            p(&["hook", "pre-bash"]).unwrap(),
            AgentsCommand::PreBash {
                kind: "claude".into(),
                project: None
            }
        );
        assert_eq!(
            p(&[
                "hook",
                "pre-bash",
                "--kind",
                "opencode",
                "--project",
                "/w/p"
            ])
            .unwrap(),
            AgentsCommand::PreBash {
                kind: "opencode".into(),
                project: Some("/w/p".into())
            }
        );
        assert_eq!(
            p(&["hook", "stats", "--since", "2d", "--json"]).unwrap(),
            AgentsCommand::Stats {
                since: Some("2d".into()),
                json: true
            }
        );
        assert_eq!(
            p(&["setup"]).unwrap(),
            AgentsCommand::Setup {
                kind: Kind::Claude,
                project: Some(".".into()),
                check: false,
                remove: false,
                yes: false
            }
        );
        assert_eq!(
            p(&["setup", "--kind", "zed", "--user", "--remove", "--yes"]).unwrap(),
            AgentsCommand::Setup {
                kind: Kind::Zed,
                project: None,
                check: false,
                remove: true,
                yes: true
            }
        );
        assert_eq!(
            p(&["setup", "--project", "/w/p", "--check"]).unwrap(),
            AgentsCommand::Setup {
                kind: Kind::Claude,
                project: Some("/w/p".into()),
                check: true,
                remove: false,
                yes: false
            }
        );
        for bad in [
            &[][..],
            &["hook"],
            &["hook", "post-bash"],
            &["hook", "pre-bash", "--kind", "zed"],
            &["hook", "stats", "--project", "/x"],
            &["setup", "--kind", "vim"],
            &["setup", "--user", "--project", "/x"],
            &["setup", "--check", "--remove"],
            &["frobnicate"],
        ] {
            assert!(p(bad).is_err(), "{bad:?} should not parse");
        }
    }
}
