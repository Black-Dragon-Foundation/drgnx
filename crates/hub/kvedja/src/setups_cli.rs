//! `ratatoskr setups apply drgnx-process --outside [--project P | --user] [--kind K]… [--yes]`: the process setup for
//! the agent CLIs outside drgnx (docs/guide/agents.md, "The work loop's skills"). It is a front over the kit's
//! `agents setup` (`crate::agents_kit::setup::plan` and `apply`): for each kind set up in the scope (or each `--kind`
//! given) it prints the plan and, once confirmed, writes the eight process skills, the skill listing block and the hook
//! entries. A second run plans nothing.

use std::ffi::OsString;
use std::path::PathBuf;

use runstav::paths::Env;

use crate::agents_cli::SetupOpts;
use crate::agents_kit::setup::{self, Kind, Scope};

pub const USAGE: &str = "usage: ratatoskr setups apply drgnx-process --outside [--project DIR | --user] [--kind claude|opencode|zed]… [--yes]";

#[derive(Debug, PartialEq, Eq)]
pub struct SetupsCommand {
    /// The project's folder; none: the user's files.
    pub project: Option<PathBuf>,
    /// The kinds named; none: every kind set up in the scope.
    pub kinds: Vec<&'static str>,
    pub yes: bool,
}

/// The arguments after `setups`.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> villa::Result<SetupsCommand> {
    use lexopt::Arg::{Long, Value as Word};
    use lexopt::ValueExt;
    let mut p = lexopt::Parser::from_args(args);
    let e = |e: lexopt::Error| villa::Error::invalid(e.to_string());
    let (mut apply, mut name, mut outside, mut yes) = (false, None, false, false);
    let (mut project, mut user, mut kinds) = (None, false, Vec::new());
    while let Some(arg) = p.next().map_err(e)? {
        match arg {
            Word(v) if !apply => {
                let v = v.string().map_err(e)?;
                if v != "apply" {
                    return Err(villa::Error::invalid(format!(
                        "unknown setups subcommand {v:?}\n{USAGE}"
                    )));
                }
                apply = true;
            }
            Word(v) if name.is_none() => name = Some(v.string().map_err(e)?),
            Long("outside") => outside = true,
            Long("user") => user = true,
            Long("yes") => yes = true,
            Long("project") => project = Some(PathBuf::from(p.value().map_err(e)?)),
            Long("kind") => {
                let k = p.value().map_err(e)?.string().map_err(e)?;
                kinds.push(Kind::parse(&k)?.name());
            }
            other => return Err(villa::Error::invalid(other.unexpected().to_string())),
        }
    }
    if !apply || name.as_deref() != Some("drgnx-process") {
        return Err(villa::Error::invalid(format!(
            "setups apply takes drgnx-process\n{USAGE}"
        )));
    }
    if !outside {
        return Err(villa::Error::invalid(format!(
            "setups apply drgnx-process takes --outside\n{USAGE}"
        )));
    }
    if user && project.is_some() {
        return Err(villa::Error::invalid(
            "--project and --user are two scopes: take one",
        ));
    }
    Ok(SetupsCommand {
        project,
        kinds,
        yes,
    })
}

/// Runs the command: the exit status (the worst of the kinds').
pub fn run(b: &saman::Blocking, env: &Env, c: SetupsCommand) -> i32 {
    let fail = |why: &str| {
        annall::err_line(&format!("ratatoskr setups: {why}"));
        1
    };
    let Some(home) = env.home().filter(|h| h.starts_with('/')) else {
        return fail("HOME is not set to an absolute folder");
    };
    let bin = crate::update::links::layout_of(env).stable();
    let scope = match &c.project {
        Some(p) => Scope::Project(crate::agents_cli::absolute(b, p)),
        None => Scope::User,
    };
    let kinds: Vec<Kind> = if c.kinds.is_empty() {
        match setup::kinds_set_up(b, &PathBuf::from(home), &scope, &bin) {
            Ok(k) => k,
            Err(e) => return fail(&e.to_string()),
        }
    } else {
        c.kinds.iter().filter_map(|k| Kind::parse(k).ok()).collect()
    };
    if kinds.is_empty() {
        return fail(
            "no agent CLI is set up here: run `ratatoskr agents setup` first, or name one with --kind",
        );
    }
    kinds
        .into_iter()
        .map(|k| {
            let opts = SetupOpts {
                yes: c.yes,
                ..SetupOpts::default()
            };
            crate::agents_cli::run_setup(b, env, k, c.project.as_deref(), opts)
        })
        .max()
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str]) -> villa::Result<SetupsCommand> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn parses_the_process_setup_and_refuses_the_rest() {
        assert_eq!(
            p(&[
                "apply",
                "drgnx-process",
                "--outside",
                "--user",
                "--kind",
                "zed",
                "--kind",
                "claude"
            ]),
            Ok(SetupsCommand {
                project: None,
                kinds: vec!["zed", "claude"],
                yes: false
            })
        );
        assert_eq!(
            p(&[
                "apply",
                "drgnx-process",
                "--outside",
                "--project",
                "/w/x",
                "--yes"
            ]),
            Ok(SetupsCommand {
                project: Some("/w/x".into()),
                kinds: vec![],
                yes: true
            })
        );
        for bad in [
            &["apply", "drgnx-process"][..],
            &["apply", "other", "--outside"],
            &["list"],
            &[
                "apply",
                "drgnx-process",
                "--outside",
                "--user",
                "--project",
                "/x",
            ],
            &["apply", "drgnx-process", "--outside", "--kind", "emacs"],
        ] {
            assert!(p(bad).is_err(), "{bad:?}");
        }
    }
}
