//! The live arm of the token benchmark (`ratatoskr eval tokens claude --live`, agent workbench Task 31). No launcher of
//! its own: each task of each arm is a scripted session through the hub's agent path (the one `ratatoskr agents run`
//! uses: `kvedja::agents_run::play` on the user's connection), in a clone of the repository at the task's start commit.
//! The session, its record and its token counts are the hub's: `timeline/get` answers them, and
//! [`super::tokens::run_of`] reads them. The user starts this by hand; no test reaches it (a test replays a recorded
//! `timeline/get` answer through `run_of`).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use draugr::Spec;
use draugr::git::{GitCall, Place};
use hulda::Secret;
use kvedja::agents_run::{self, Wire};
use runstav::methods::timeline::Timeline;
use runstav::paths::Env;
use serde_json::json;

use super::tokens::{Arm, Task, TaskRun, run_of, solved};

/// What the live arm needs besides the tasks.
pub struct Live<'a> {
    /// The repository the tasks' commits are in.
    pub repo: &'a Path,
    /// A folder the clones and the turns files go in (made if missing).
    pub work: &'a Path,
    pub model: &'a str,
    /// The profile of each arm: the fallback's has no drgnx server and no drgnx hooks, the other's has them.
    pub profile_fallback: &'a str,
    pub profile_drgnx: &'a str,
    /// The provider keys, given by the caller's pipe as `agents run` takes them (never argv or the environment).
    pub keys: Option<&'a BTreeMap<String, Secret<String>>>,
}

/// How long one task may take, and one call to the hub.
const TASK_TURN_S: u64 = 1800;
const CALL: Duration = Duration::from_secs(30);
const GIT: Duration = Duration::from_secs(600);

/// Each of TASKS, once in each arm, in order. A task whose session did not start is an error that names it (no run of it
/// is made up).
pub fn run_all(
    b: &saman::Blocking,
    env: &Env,
    live: &Live<'_>,
    tasks: &[Task],
) -> villa::Result<Vec<TaskRun>> {
    let mut client = kvedja::client::Client::user(b, env, Duration::from_secs(5))?;
    let mut runs = Vec::new();
    for task in tasks {
        for (arm, profile) in [
            (Arm::Fallback, live.profile_fallback),
            (Arm::Drgnx, live.profile_drgnx),
        ] {
            runs.push(one(b, &mut client, live, task, arm, profile)?);
        }
    }
    Ok(runs)
}

fn one(
    b: &saman::Blocking,
    wire: &mut dyn Wire,
    live: &Live<'_>,
    task: &Task,
    arm: Arm,
    profile: &str,
) -> villa::Result<TaskRun> {
    let word = if arm == Arm::Fallback {
        "fallback"
    } else {
        "drgnx"
    };
    let dir = live.work.join(format!("{}-{word}", task.name));
    git(
        b,
        live.work,
        &[
            "clone",
            "--no-checkout",
            &path_text(live.repo),
            &path_text(&dir),
        ],
    )?;
    git(b, &dir, &["checkout", "--detach", &task.start])?;
    let script = agents_run::turns::parse(&script_text(task, profile, &dir), live.work)?;
    let outcome = agents_run::play(wire, &script, profile, live.keys);
    let session = outcome.session.clone().ok_or_else(|| {
        villa::Error::unavailable(format!("{}: the session did not start", task.name))
    })?;
    let answer = wire.call(
        "timeline/get",
        json!({"scope": "session", "id": session, "limit": 500}),
        CALL,
    )?;
    let timeline: Timeline = serde_json::from_value(answer)
        .map_err(|e| villa::Error::internal(format!("timeline/get answered oddly: {e}")))?;
    let check_passed = outcome.exit == 0 && check(b, &dir, &task.check)?;
    let changed = changed_paths(b, &dir)?;
    Ok(run_of(
        task,
        arm,
        live.model,
        solved(check_passed, &changed, &task.allowed),
        &timeline,
    ))
}

/// The turns file of one task: one turn that sends the brief, and the session closes after it.
fn script_text(task: &Task, profile: &str, dir: &Path) -> String {
    let text = |s: &str| toml_edit::Value::from(s).to_string();
    format!(
        "profile = {}\ncwd = {}\n[limits]\nturn_s = {TASK_TURN_S}\n[[turn]]\nname = {}\nsend = {}\n[end]\nclose = true\n",
        text(profile),
        text(&path_text(dir)),
        text(&task.name),
        text(&task.brief),
    )
}

fn path_text(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// The task's check, run by the shell in DIR: whether it passed.
fn check(b: &saman::Blocking, dir: &Path, command: &str) -> villa::Result<bool> {
    let spec = Spec {
        program: PathBuf::from("/bin/sh"),
        args: vec![OsString::from("-c"), OsString::from(command)],
        env: stig::vars()
            .into_iter()
            .map(|(k, v)| (OsString::from(k), OsString::from(v)))
            .collect(),
        cwd: Some(dir.to_path_buf()),
        stdin_null: true,
        pass_fds: vec![],
        new_session: false,
    };
    let out = draugr::run::run(b, spec, Duration::from_secs(3600))
        .map_err(|e| villa::Error::unavailable(format!("the check did not run: {e}")))?;
    Ok(out.status.success())
}

/// What the agent changed in DIR: tracked paths that differ from HEAD, and new ones not ignored.
fn changed_paths(b: &saman::Blocking, dir: &Path) -> villa::Result<Vec<String>> {
    let mut out = Vec::new();
    for args in [
        &["diff", "--name-only", "HEAD"][..],
        &["ls-files", "--others", "--exclude-standard"][..],
    ] {
        let text = git(b, dir, args)?;
        out.extend(text.lines().filter(|l| !l.is_empty()).map(str::to_owned));
    }
    Ok(out)
}

/// One git call in CWD through the trusted git (`draugr::git`): its output text.
fn git(b: &saman::Blocking, cwd: &Path, args: &[&str]) -> villa::Result<String> {
    let call = GitCall {
        place: Place::Trusted { read_only: false },
        allow_protocols: vec!["file"],
        args: args.iter().map(OsString::from).collect(),
    };
    let (argv, mut extra) =
        draugr::git::command(&call).map_err(|e| villa::Error::refused(e.to_string()))?;
    let program = draugr::git::git_program(b)
        .map_err(|e| villa::Error::unavailable(format!("no trusted git: {e}")))?;
    let mut env: Vec<(OsString, OsString)> = stig::vars()
        .into_iter()
        .map(|(k, v)| (OsString::from(k), OsString::from(v)))
        .collect();
    env.append(&mut extra);
    let spec = Spec {
        program: program.path,
        args: argv,
        env,
        cwd: Some(cwd.to_path_buf()),
        stdin_null: true,
        pass_fds: vec![],
        new_session: false,
    };
    let out = draugr::run::run(b, spec, GIT)
        .map_err(|e| villa::Error::unavailable(format!("git {} did not run: {e}", args[0])))?;
    if !out.status.success() {
        return Err(villa::Error::unavailable(format!(
            "git {} failed: {}",
            args[0],
            out.stderr_text().trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}
