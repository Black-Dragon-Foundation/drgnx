//! Running git for the source-control actions, always on a thread of the caller's (never the hub's loop), each call with
//! a deadline or a way to stop it.
//!
//! - **Reads** (status, log, branches) are the trusted, read-only git of `draugr::git` (`Place::Trusted`), as the
//!   Explorer's letters are.
//! - **The user's commands** (stage, commit, push, …) run as typing them in a terminal would: the trusted git
//!   program, the user's config, credential helper, ssh agent and the repository's hooks (a commit runs
//!   `pre-commit`, a push `pre-push`). Only an editor, a pager and the `ext` protocol are refused, and a password
//!   prompt is never shown (`GIT_TERMINAL_PROMPT=0`, no terminal). `draugr::git`'s overrides would skip the hooks,
//!   which the user's commit must not.

use crate::user_env::UserEnv;
use draugr::git::{GitCall, Place, command, git_program};
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// A read's deadline. A command of the user's that writes has none: to stop it half way leaves a half-changed tree.
pub const LOCAL: Duration = Duration::from_secs(10);
/// A commit's deadline: its hooks may take a while (a lint, a test run).
pub const COMMIT: Duration = Duration::from_secs(300);

/// What git said when it failed, or why it did not run.
pub type GitError = villa::Error;

/// Overrides for the user's commands: no editor, no pager, no `ext` protocol.
const USER_OVERRIDES: [&str; 6] = [
    "-c",
    "core.editor=false",
    "-c",
    "core.pager=cat",
    "-c",
    "protocol.ext.allow=never",
];

/// Variables a git hook or a calling git sets, which would point this git at another repository.
pub(crate) const LEAKS: [&str; 6] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_PREFIX",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
];

/// The way to stop a call that runs ([`git`]): its one writer is [`Stop::stop`]. The call waits on it with the end of git,
/// so a stop is an event (a byte on a pipe that the wait polls), never a flag looked at on a clock.
pub struct Stop {
    stopped: AtomicBool,
    read: std::io::PipeReader,
    write: std::io::PipeWriter,
}

impl Stop {
    /// A way to stop, not used yet.
    pub fn new() -> std::io::Result<Stop> {
        let (read, write) = std::io::pipe()?;
        Ok(Stop {
            stopped: AtomicBool::new(false),
            read,
            write,
        })
    }

    /// Stop the call that waits on this (now or when it starts).
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        // a full pipe means a stop was told already; a closed one, that nobody waits
        annall::done(Write::write(&mut &self.write, &[1]), "stop");
    }

    /// Whether [`Stop::stop`] was called.
    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }
}

impl AsFd for Stop {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.read.as_fd()
    }
}

/// How a call runs.
pub enum As {
    /// The trusted read-only git.
    Reader,
    /// The user's own command, with the environment read for it ([`UserEnv`]).
    User(UserEnv),
}

/// GIT ARGS in ROOT, run AS, with STDIN, stopped at DEADLINE (none: until it ends) or once CANCEL is set (with its
/// group: a push's ssh goes with it). Its output, or git's complaint.
pub fn git(
    b: &saman::Blocking,
    root: &Path,
    how: As,
    args: &[&str],
    stdin: Option<&[u8]>,
    deadline: Option<Duration>,
    cancel: Option<&Stop>,
) -> Result<Vec<u8>, GitError> {
    let program = git_program(b).map_err(|e| villa::Error::refused(e.to_string()))?;
    let mut cmd = crate::proc::Command::new(&program.path);
    let mut unread = None;
    match how {
        As::Reader => reader(&mut cmd, args)?,
        As::User(env) => {
            cmd.env_clear()
                .envs(env.vars().iter().map(|(k, v)| (k, v)))
                .args(USER_OVERRIDES)
                .args(args)
                .env("GIT_TERMINAL_PROMPT", "0");
            for name in OVER_THE_OVERRIDES {
                cmd.env_remove(name);
            }
            unread = env.unread().map(str::to_owned);
        }
    }
    run(b, cmd, root, stdin, deadline, cancel).map_err(|e| match &unread {
        // never a silent change: git ran without the variables, and its failure may be for that
        Some(why) => {
            let said = format!(
                "{}\nThe login shell's variables were not read: {why}.",
                e.message()
            );
            villa::Error::new(e.kind(), said)
        }
        None => e,
    })
}

/// Variables that would win over [`USER_OVERRIDES`].
const OVER_THE_OVERRIDES: [&str; 4] = [
    "GIT_EDITOR",
    "GIT_SEQUENCE_EDITOR",
    "GIT_PAGER",
    "GIT_ALLOW_PROTOCOL",
];

/// Those of NAMES, paths from the top ROOT of a repository, that git ignores (one that is in the index is not ignored). An
/// error when git gives no answer: it says nothing of any name.
pub fn ignored(
    b: &saman::Blocking,
    root: &Path,
    names: &[&Path],
) -> Result<BTreeSet<PathBuf>, GitError> {
    let program = git_program(b).map_err(|e| villa::Error::refused(e.to_string()))?;
    let mut cmd = crate::proc::Command::new(&program.path);
    reader(&mut cmd, &["check-ignore", "-z", "--stdin"])?;
    // the leading `./` keeps a name that starts with `:` from being read as a pattern
    let asked: Vec<u8> = names
        .iter()
        .flat_map(|n| [b"./", n.as_os_str().as_bytes(), b"\0"].concat())
        .collect();
    let (status, out, err) = ended(b, cmd, root, Some(&asked), Some(LOCAL), None)?;
    // 0: some are ignored, 1: none is
    if !matches!(status.code(), Some(0 | 1)) {
        return Err(complaint(status, &err));
    }
    Ok(out
        .split(|c| *c == 0)
        .filter_map(|n| n.strip_prefix(b"./"))
        .map(|n| PathBuf::from(OsStr::from_bytes(n)))
        .collect())
}

/// Whether the index of the repository ROOT has a `.gitignore` in the folder DIR, a path from the top, or below it.
/// An error when git gives no answer.
pub fn gitignore_below(b: &saman::Blocking, root: &Path, dir: &Path) -> Result<bool, GitError> {
    let program = git_program(b).map_err(|e| villa::Error::refused(e.to_string()))?;
    let mut cmd = crate::proc::Command::new(&program.path);
    reader(&mut cmd, &["--literal-pathspecs", "ls-files", "-z", "--"])?;
    cmd.arg(dir);
    let (status, out, err) = ended(b, cmd, root, None, Some(LOCAL), None)?;
    if !status.success() {
        return Err(complaint(status, &err));
    }
    Ok(out.split(|c| *c == 0).any(|name| {
        Path::new(OsStr::from_bytes(name)).file_name() == Some(OsStr::new(".gitignore"))
    }))
}

/// CMD as the trusted read-only git with ARGS.
fn reader(cmd: &mut crate::proc::Command, args: &[&str]) -> Result<(), GitError> {
    let call = GitCall {
        place: Place::Trusted { read_only: true },
        allow_protocols: vec![],
        args: args.iter().map(OsString::from).collect(),
    };
    let (argv, env) = command(&call).map_err(|e| villa::Error::refused(format!("{e:?}")))?;
    cmd.args(argv).envs(env).env("GIT_OPTIONAL_LOCKS", "0");
    Ok(())
}

/// What git said when it ended with STATUS, no success.
fn complaint(status: ExitStatus, err: &[u8]) -> GitError {
    let text = String::from_utf8_lossy(err);
    let text = text.trim();
    villa::Error::io(if text.is_empty() {
        match status.code() {
            Some(c) => format!("git failed (exit {c})"),
            None => "git was stopped".to_owned(),
        }
    } else {
        text.to_owned()
    })
}

/// CMD in ROOT: see [`git`].
pub fn run(
    b: &saman::Blocking,
    cmd: crate::proc::Command,
    root: &Path,
    stdin: Option<&[u8]>,
    deadline: Option<Duration>,
    cancel: Option<&Stop>,
) -> Result<Vec<u8>, GitError> {
    let (status, out, err) = ended(b, cmd, root, stdin, deadline, cancel)?;
    if status.success() {
        return Ok(out);
    }
    Err(complaint(status, &err))
}

/// CMD in ROOT until it ends by itself: its status, its output and its errors. See [`git`].
fn ended(
    b: &saman::Blocking,
    mut cmd: crate::proc::Command,
    root: &Path,
    stdin: Option<&[u8]>,
    deadline: Option<Duration>,
    cancel: Option<&Stop>,
) -> Result<(ExitStatus, Vec<u8>, Vec<u8>), GitError> {
    use crate::proc::Io;
    for v in LEAKS {
        cmd.env_remove(v);
    }
    cmd.current_dir(root);
    let feed = if stdin.is_some() { Io::Pipe } else { Io::Null };
    let mut child = cmd
        .spawn(b, feed, Io::Pipe, Io::Pipe)
        .map_err(|e| villa::Error::io(format!("git: {e}")))?;
    let pid = child.id();
    if let (Some(text), Some(mut w)) = (stdin, child.stdin.take()) {
        let text = text.to_vec();
        annall::done(
            saman::spawn_thread("ratatoskr:run", move |_| {
                annall::done(w.write_all(&text), "run");
            }),
            "thread",
        );
    }
    let drain = |r: Option<Box<dyn Read + Send>>| {
        saman::spawn_thread("ratatoskr:run", move |_| {
            let mut buf = Vec::new();
            if let Some(mut r) = r {
                annall::done(r.read_to_end(&mut buf), "run");
            }
            buf
        })
        .map_err(|e| villa::Error::io(e.message().to_owned()))
    };
    let out = drain(
        child
            .stdout
            .take()
            .map(|r| Box::new(r) as Box<dyn Read + Send>),
    )?;
    let err = drain(
        child
            .stderr
            .take()
            .map(|r| Box::new(r) as Box<dyn Read + Send>),
    )?;
    // a thread of its own waits for git, on the real clock whatever clock the hub runs on: the end of git and the
    // stop are the events; the call's deadline is the one bound
    let ended = draugr::exit::Watch::of(i32::try_from(pid).unwrap_or(0))
        .map_err(|e| villa::Error::io(format!("git: {e}")))?;
    let mut fds = Vec::new();
    if let Some(w) = &ended {
        fds.push(w.as_fd());
    }
    if let Some(c) = cancel {
        fds.push(c.as_fd());
    }
    // timer: deadline — the call's own limit; the end of git or a stop wakes this sooner
    let heard =
        draugr::exit::ready(&fds, deadline).map_err(|e| villa::Error::io(format!("git: {e}")))?;
    let gone = ended.is_none() || heard.first() == Some(&true);
    let stopped = cancel.is_some_and(Stop::is_stopped);
    let status = if gone {
        child
            .wait()
            .map_err(|e| villa::Error::io(format!("git: {e}")))?
    } else if stopped {
        stop(pid, ended.as_ref());
        annall::done(child.wait(), "run");
        return Err(villa::Error::cancelled(STOPPED));
    } else {
        stop(pid, ended.as_ref());
        annall::done(child.wait(), "run");
        let secs = deadline.unwrap_or_default().as_secs();
        return Err(villa::Error::new(
            villa::Kind::Timeout,
            format!("git took longer than {secs} s and was stopped"),
        ));
    };
    let out = saman::join(b, out).unwrap_or_default();
    let err = saman::join(b, err).unwrap_or_default();
    Ok((status, out, err))
}

/// What a stopped command answers.
pub const STOPPED: &str = "stopped";

/// PATH as git takes it with its letters as they are, never as a pattern. `.` stays the whole tree. The magic is in
/// the name itself: the global `--literal-pathspecs` would reach the user's hooks in their environment.
pub fn literal(path: &str) -> String {
    if path == "." {
        path.to_owned()
    } else {
        format!(":(literal){path}")
    }
}

/// How long a stopped git has to take its locks away before it is killed.
const GRACE: Duration = Duration::from_secs(5);

/// Stop the git whose group PID leads, and everything it started (ssh, a hook). It is asked first (SIGTERM), so that
/// git takes `index.lock` away; what still runs when it ended, or after [`GRACE`], is killed.
fn stop(pid: u32, ended: Option<&draugr::exit::Watch>) {
    // SAFETY: called only before the child is reaped: PID leads the group we made (`process_group(0)`), so the id
    // names only it.
    unsafe { libc::kill(-(pid as i32), libc::SIGTERM) };
    if let Some(watch) = ended
        && let Err(e) = draugr::exit::ready(&[watch.as_fd()], Some(GRACE))
    {
        tracing::warn!("waiting for a stopped git: {e}");
    }
    // SAFETY: as above; the child is not reaped yet.
    unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
}
