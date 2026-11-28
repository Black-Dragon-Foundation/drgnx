//! `ratatoskr agents hook pre-bash|stats` and `ratatoskr agents setup` (docs/guide/agents.md): the agent kit from a
//! terminal and from an agent CLI's hook.
//!
//! - `hook pre-bash` reads the agent's hook JSON on stdin and prints the refusal, or nothing. It asks the running hub
//!   for the roots it serves and the exempt paths and never starts one; any error allows the command (fail open) and is
//!   logged.
//! - `hook stats` counts the log's refusals.
//! - `setup` is the user's command: it shows what it will write and asks first (`--yes` skips the question).

use std::ffi::OsString;
use std::io::{IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use runstav::paths::Env;
use serde_json::{Value, json};

use crate::agents_kit::hook::{self, Context, Exempt, Served};
use crate::agents_kit::log::{self, Entry};
use crate::agents_kit::setup::{self, Kind, Scope, Setup};
use crate::client::Client;

pub const USAGE: &str = "usage: ratatoskr agents hook pre-bash [--kind claude|opencode] [--project DIR]\n\
    \x20      ratatoskr agents hook stats [--since DAY|Nh|Nd] [--json]\n\
    \x20      ratatoskr agents setup [--kind claude|opencode|zed] [--project DIR | --user] [--check] [--remove] [--yes]";

/// How long the hook waits to reach the hub: an agent's every shell command waits on it.
const HOOK_WAIT: Duration = Duration::from_secs(1);
/// How long one of its calls may take (a project's settings may read git, up to 3 s).
const HOOK_CALL: Duration = Duration::from_secs(4);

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

fn usage(what: impl std::fmt::Display) -> villa::Error {
    villa::Error::invalid(format!("{what}\n{USAGE}"))
}

/// The arguments after `agents`.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> villa::Result<AgentsCommand> {
    use lexopt::Arg::{Long, Value as Word};
    use lexopt::ValueExt;
    let mut p = lexopt::Parser::from_args(args);
    let e = |e: lexopt::Error| usage(e);
    let word = |p: &mut lexopt::Parser| -> villa::Result<Option<String>> {
        match p.next().map_err(e)? {
            Some(Word(v)) => Ok(Some(v.string().map_err(e)?)),
            Some(other) => Err(usage(other.unexpected())),
            None => Ok(None),
        }
    };
    let value = |p: &mut lexopt::Parser| -> villa::Result<String> {
        p.value().map_err(e)?.string().map_err(e)
    };
    match word(&mut p)?.as_deref() {
        Some("hook") => match word(&mut p)?.as_deref() {
            Some("pre-bash") => {
                let (mut kind, mut project) = ("claude".to_owned(), None);
                while let Some(arg) = p.next().map_err(e)? {
                    match arg {
                        Long("kind") => {
                            kind = value(&mut p)?;
                            if kind != "claude" && kind != "opencode" {
                                return Err(usage(format!(
                                    "the hook's --kind is claude or opencode, not {kind:?}"
                                )));
                            }
                        }
                        Long("project") => project = Some(PathBuf::from(value(&mut p)?)),
                        other => return Err(usage(other.unexpected())),
                    }
                }
                Ok(AgentsCommand::PreBash { kind, project })
            }
            Some("stats") => {
                let (mut since, mut json) = (None, false);
                while let Some(arg) = p.next().map_err(e)? {
                    match arg {
                        Long("since") => since = Some(value(&mut p)?),
                        Long("json") => json = true,
                        other => return Err(usage(other.unexpected())),
                    }
                }
                Ok(AgentsCommand::Stats { since, json })
            }
            Some(other) => Err(usage(format!("unknown hook subcommand {other:?}"))),
            None => Err(usage("agents hook needs pre-bash or stats")),
        },
        Some("setup") => {
            let (mut kind, mut project, mut user) = (Kind::Claude, None, false);
            let (mut check, mut remove, mut yes) = (false, false, false);
            while let Some(arg) = p.next().map_err(e)? {
                match arg {
                    Long("kind") => kind = Kind::parse(&value(&mut p)?)?,
                    Long("project") => project = Some(PathBuf::from(value(&mut p)?)),
                    Long("user") => user = true,
                    Long("check") => check = true,
                    Long("remove") => remove = true,
                    Long("yes") => yes = true,
                    other => return Err(usage(other.unexpected())),
                }
            }
            if user && project.is_some() {
                return Err(usage("--user and --project name two places: pick one"));
            }
            if check && remove {
                return Err(usage(
                    "--check looks at a setup and --remove takes it out: pick one",
                ));
            }
            Ok(AgentsCommand::Setup {
                kind,
                project: if user {
                    None
                } else {
                    Some(project.unwrap_or_else(|| PathBuf::from(".")))
                },
                check,
                remove,
                yes,
            })
        }
        Some(other) => Err(usage(format!("unknown agents subcommand {other:?}"))),
        None => Err(usage("agents needs a subcommand (hook, setup)")),
    }
}

/// `agents …`: the exit code.
pub fn run(env: &Env, cmd: AgentsCommand) -> i32 {
    match cmd {
        AgentsCommand::PreBash { kind, project } => pre_bash(env, &kind, project.as_deref()),
        AgentsCommand::Stats { since, json } => stats(env, since.as_deref(), json),
        AgentsCommand::Setup {
            kind,
            project,
            check,
            remove,
            yes,
        } => run_setup(env, kind, project.as_deref(), check, remove, yes),
    }
}

fn now_ms() -> i64 {
    stund::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

/// The folder a relative path names, from this process's folder.
fn absolute(p: &Path) -> PathBuf {
    let p = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(p)
    };
    std::fs::canonicalize(&p).unwrap_or(p)
}

/// `hook pre-bash`: always exit 0 (a hook that fails must not block the agent); a refusal is printed.
fn pre_bash(env: &Env, kind: &str, project: Option<&Path>) -> i32 {
    let mut text = String::new();
    let input: Value = match std::io::stdin().read_to_string(&mut text) {
        Ok(_) => serde_json::from_str(&text).unwrap_or(Value::Null),
        Err(_) => Value::Null,
    };
    let cmd = input["tool_input"]["command"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let cwd = input["cwd"].as_str().unwrap_or_default().to_owned();
    let mut entry = Entry {
        ts_ms: now_ms(),
        kind: kind.to_owned(),
        agent_type: input["agent_type"].as_str().map(str::to_owned),
        session: input["session_id"].as_str().map(str::to_owned),
        cwd: cwd.clone(),
        cmd: cmd.clone(),
        ..Entry::default()
    };
    if cmd.is_empty() {
        return 0;
    }
    let project = project
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(&cwd));
    match context(env, kind, &project) {
        Ok(cx) => {
            let (v, out) = hook::decide(&input, &cx);
            entry.rule = v.rule;
            if let Some(out) = out {
                crate::soft::out_line(&out);
            }
        }
        Err(e) => {
            entry.rule = "allow-error".into();
            entry.error = Some(e.to_string());
        }
    }
    crate::soft::done(
        log::append(&log::path(&runstav::paths::state_dir(env)), &entry),
        "the hook's log line",
    );
    0
}

/// What the hook knows, from the running hub: the roots it serves (with their worktrees) and the exempt paths.
fn context(env: &Env, kind: &str, project: &Path) -> villa::Result<Context> {
    let mut c = Client::user(env, HOOK_WAIT)?;
    let roots = roots_of(&mut c)?;
    let exempt = c.call(
        "settings/get",
        json!({"key": "agents.hook-exempt", "project": project}),
        HOOK_CALL,
    )?;
    let globs: Vec<String> = serde_json::from_value(exempt["value"].clone())
        .map_err(|e| villa::Error::invalid("agents.hook-exempt is not a list").with_source(e))?;
    let mut served = hook::served(project, &roots);
    let worktrees: Vec<Served> = served
        .iter()
        .flat_map(|s| {
            hook::worktrees_of(&s.root)
                .into_iter()
                .filter(|w| w != &s.root)
                .map(|w| Served {
                    root: w,
                    server: s.server.clone(),
                    worktree: true,
                })
        })
        .collect();
    served.extend(worktrees);
    Ok(Context {
        home: env.home().map(PathBuf::from).unwrap_or_default(),
        served,
        exempt: Exempt::new(&globs)?,
        kind: kind.to_owned(),
    })
}

/// The roots the hub serves (`search/list`).
fn roots_of(c: &mut Client) -> villa::Result<Vec<PathBuf>> {
    let list = c.call("search/list", json!({}), HOOK_CALL)?;
    Ok(list["roots"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|r| r["root"].as_str())
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default())
}

/// `hook stats`.
fn stats(env: &Env, since: Option<&str>, as_json: bool) -> i32 {
    let since_ms = match since.map(|s| log::since(s, now_ms())).transpose() {
        Ok(t) => t,
        Err(e) => {
            crate::soft::err_line(&format!("ratatoskr agents: {e}"));
            return 2;
        }
    };
    let path = log::path(&runstav::paths::state_dir(env));
    let text = match crate::fsio::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            crate::soft::err_line(&format!("ratatoskr agents: {}: {e}", path.display()));
            return 1;
        }
    };
    let s = log::stats(&text, since_ms);
    if as_json {
        crate::soft::out_line(&json!(s).to_string());
    } else {
        crate::soft::out_text(&log::render(&s));
    }
    0
}

/// `setup`: the plan shown, asked, then written; `--check` only says whether it is current (exit 1 when not).
fn run_setup(
    env: &Env,
    kind: Kind,
    project: Option<&Path>,
    check: bool,
    remove: bool,
    yes: bool,
) -> i32 {
    let fail = |e: &dyn std::fmt::Display| {
        crate::soft::err_line(&format!("ratatoskr agents setup: {e}"));
        1
    };
    let Some(home) = env.home().filter(|h| h.starts_with('/')) else {
        return fail(&"HOME is not set to an absolute folder");
    };
    let bin = match std::env::current_exe() {
        Ok(b) => b,
        Err(e) => return fail(&e),
    };
    let (scope, code) = match project {
        None => (Scope::User, Vec::new()),
        Some(p) => {
            let p = absolute(p);
            let code = if remove {
                Vec::new()
            } else {
                code_roots(env, &p)
            };
            (Scope::Project(p), code)
        }
    };
    let s = Setup {
        kind,
        scope,
        home: PathBuf::from(home),
        bin,
        code,
    };
    let planned = if remove {
        setup::plan_remove(&s)
    } else {
        setup::plan(&s)
    };
    let changes = match planned {
        Ok(c) => c,
        Err(e) => return fail(&e),
    };
    if changes.is_empty() {
        crate::soft::out_line(&format!(
            "the {} kit is {}",
            kind.name(),
            if remove { "not set up here" } else { "current" }
        ));
        return 0;
    }
    crate::soft::out_text(&setup::render(&changes));
    if check {
        crate::soft::out_line("out of date: run `ratatoskr agents setup` to write it");
        return 1;
    }
    let stdin = std::io::stdin();
    match crate::graph_cli::confirm(yes, stdin.is_terminal()) {
        crate::graph_cli::Confirm::Go => {}
        crate::graph_cli::Confirm::Refuse => {
            crate::soft::err_line(
                "ratatoskr agents setup: run it in a terminal to confirm, or pass --yes",
            );
            return 2;
        }
        crate::graph_cli::Confirm::Ask => {
            if !crate::graph_cli::ask(
                "Write these changes?",
                &mut stdin.lock(),
                &mut annall::raw_err(),
            ) {
                crate::soft::err_line("nothing changed");
                return 1;
            }
        }
    }
    match setup::apply(&changes) {
        Ok(()) => {
            crate::soft::out_line("done");
            0
        }
        Err(e) => fail(&e),
    }
}

/// The repositories inside PROJECT the hub serves, each with its server; none, with a note, when the hub does not
/// answer.
fn code_roots(env: &Env, project: &Path) -> Vec<Served> {
    let roots = match crate::supervise::ensure_quiet(env, crate::cli::ENSURE_TIMEOUT) {
        0 => Client::user(env, Duration::from_secs(5)).and_then(|mut c| roots_of(&mut c)),
        _ => Err(villa::Error::unavailable("the hub did not start")),
    };
    match roots {
        Ok(roots) => hook::served(project, &roots)
            .into_iter()
            .filter(|s| s.server != "drgnx-search")
            .collect(),
        Err(e) => {
            crate::soft::err_line(&format!(
                "ratatoskr agents setup: no code servers: the hub's roots are not known ({e})"
            ));
            Vec::new()
        }
    }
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
