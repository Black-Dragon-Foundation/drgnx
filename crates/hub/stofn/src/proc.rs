//! A child run to its end, `std::process::Command`-shaped, through `draugr` (docs/develop/standards/processes.md): the git and
//! tool calls the hub and its tests make and wait for. Its group is ended when [`DEADLINE`] passes. Long-lived children
//! (a hub, a job) are `draugr::spawn`'s, not this.
//!
//! The child gets this process's environment, less what [`Command::env_remove`] and [`Command::env_clear`] take away and
//! plus what [`Command::env`] adds (as `std`'s command does). Its stderr is the last of it, as draugr keeps it.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::Duration;

/// How long a child may run before its process group is ended: a build or a clone, never a service.
pub const DEADLINE: Duration = Duration::from_secs(30 * 60);

/// What a child printed and how it ended: draugr's, the one `Output`.
pub use draugr::Output;

/// A started child ([`Command::spawn`]): draugr's `StdChild`, which a caller that has no `draugr` of its own names here.
pub use draugr::StdChild as Child;

/// Where one of a started child's streams goes ([`Command::spawn`]); `std`'s `Stdio` cannot be looked into.
#[derive(Debug, Clone)]
pub enum Io {
    /// A pipe the caller holds the other end of.
    Pipe,
    /// `/dev/null`.
    Null,
    /// This process's own stream (for stdin: `/dev/null`).
    Inherit,
    /// The file behind this descriptor.
    File(std::sync::Arc<std::os::fd::OwnedFd>),
}

impl Io {
    /// A file as a stream.
    pub fn file(f: impl Into<std::os::fd::OwnedFd>) -> Io {
        Io::File(std::sync::Arc::new(f.into()))
    }

    fn redirect(&self) -> draugr::Redirect {
        match self {
            Io::Pipe => draugr::Redirect::Pipe,
            Io::Null => draugr::Redirect::Null,
            Io::Inherit => draugr::Redirect::Inherit,
            Io::File(fd) => draugr::Redirect::To(fd.clone()),
        }
    }
}

/// A command to run to its end.
#[derive(Debug, Clone)]
pub struct Command {
    program: OsString,
    args: Vec<OsString>,
    clear: bool,
    // None removes the variable
    env: BTreeMap<OsString, Option<OsString>>,
    cwd: Option<PathBuf>,
    deadline: Duration,
    new_session: bool,
    pass_fds: Vec<draugr::PassFd>,
}

impl Command {
    pub fn new(program: impl AsRef<OsStr>) -> Command {
        Command {
            program: program.as_ref().to_owned(),
            args: Vec::new(),
            clear: false,
            env: BTreeMap::new(),
            cwd: None,
            deadline: DEADLINE,
            new_session: false,
            pass_fds: Vec::new(),
        }
    }

    /// The child gets the open file behind FD as its descriptor TARGET (3 or more; each target once), and nothing else
    /// above 2 ([`Command::output`] and [`Command::status`]). The file stays open in this process: a `flock` on it is
    /// the same lock in the child.
    pub fn pass_fd(
        &mut self,
        fd: std::sync::Arc<std::os::fd::OwnedFd>,
        target: i32,
    ) -> &mut Command {
        self.pass_fds.push(draugr::PassFd { fd, target });
        self
    }

    /// The program this command starts.
    pub fn program(&self) -> &OsStr {
        &self.program
    }

    pub fn arg(&mut self, a: impl AsRef<OsStr>) -> &mut Command {
        self.args.push(a.as_ref().to_owned());
        self
    }

    pub fn args<I, S>(&mut self, args: I) -> &mut Command
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.args
            .extend(args.into_iter().map(|a| a.as_ref().to_owned()));
        self
    }

    pub fn env(&mut self, k: impl AsRef<OsStr>, v: impl AsRef<OsStr>) -> &mut Command {
        self.env
            .insert(k.as_ref().to_owned(), Some(v.as_ref().to_owned()));
        self
    }

    pub fn envs<I, K, V>(&mut self, vars: I) -> &mut Command
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        for (k, v) in vars {
            self.env(k, v);
        }
        self
    }

    pub fn env_remove(&mut self, k: impl AsRef<OsStr>) -> &mut Command {
        self.env.insert(k.as_ref().to_owned(), None);
        self
    }

    pub fn env_clear(&mut self) -> &mut Command {
        self.clear = true;
        self.env.clear();
        self
    }

    /// Accepted for the shape of `std`'s command and ignored: a child's stdin is always closed.
    pub fn stdin(&mut self, _: impl Into<std::process::Stdio>) -> &mut Command {
        self
    }

    /// Accepted for the shape of `std`'s command and ignored: a child's stdout is always kept.
    pub fn stdout(&mut self, _: impl Into<std::process::Stdio>) -> &mut Command {
        self
    }

    /// Accepted for the shape of `std`'s command and ignored: the tail of a child's stderr is always kept.
    pub fn stderr(&mut self, _: impl Into<std::process::Stdio>) -> &mut Command {
        self
    }

    /// How long the child may run before its process group is ended (default [`DEADLINE`]): for a call a caller gives
    /// up on at that time, so what it started does not outlive it.
    pub fn deadline(&mut self, d: Duration) -> &mut Command {
        self.deadline = d;
        self
    }

    /// The child leads a session of its own (`setsid`): it has no controlling terminal, so it cannot ask the user
    /// anything through `/dev/tty`.
    pub fn new_session(&mut self) -> &mut Command {
        self.new_session = true;
        self
    }

    pub fn current_dir(&mut self, dir: impl AsRef<Path>) -> &mut Command {
        self.cwd = Some(dir.as_ref().to_owned());
        self
    }

    /// The environment the child gets.
    fn environment(&self) -> Vec<(OsString, OsString)> {
        let mut vars: BTreeMap<OsString, OsString> = if self.clear {
            BTreeMap::new()
        } else {
            std::env::vars_os().collect()
        };
        for (k, v) in &self.env {
            match v {
                Some(v) => {
                    vars.insert(k.clone(), v.clone());
                }
                None => {
                    vars.remove(k);
                }
            }
        }
        vars.into_iter().collect()
    }

    /// What draugr starts: this command with its stdin closed.
    fn spec(&self) -> draugr::Spec {
        draugr::Spec {
            program: self.program.clone().into(),
            args: self.args.clone(),
            env: self.environment(),
            cwd: self.cwd.clone(),
            stdin_null: true,
            pass_fds: self.pass_fds.clone(),
            new_session: self.new_session,
        }
    }

    /// Run to the end, its stdout and the tail of its stderr kept; its stdin is closed. The thread waits, so the caller
    /// shows the [`saman::Blocking`] token; an async caller awaits [`Command::output_async`].
    pub fn output(&mut self, b: &saman::Blocking) -> io::Result<Output> {
        draugr::run(b, self.spec(), self.deadline)
    }

    /// Run to the end and give its status, as `std`'s `status` does: the child's stdout and stderr are this process's own
    /// streams (a job's log keeps them), its stdin is closed, and its group is ended when the deadline passes. The thread
    /// waits, so the caller shows the [`saman::Blocking`] token; an async caller awaits [`Command::status_async`]. The
    /// wait is on a thread and a runtime of its own (`saman::apart`), so under any caller.
    pub fn status(&mut self, b: &saman::Blocking) -> io::Result<ExitStatus> {
        saman::apart(b, "stofn-status", self.status_async()).map_err(io::Error::other)?
    }

    /// [`Command::output`] for an async caller: the child is awaited on the caller's runtime, and no thread waits.
    pub async fn output_async(&mut self) -> io::Result<Output> {
        draugr::run_async(self.spec(), self.deadline).await
    }

    /// Start the child and give it back (a `std` child: its pipes are the std ones), in a process group of its own, for
    /// a child the caller waits on, feeds or ends itself (`draugr::spawn_direct`: no fork of the hub). STDIN, STDOUT and STDERR say where its
    /// streams go. Nothing ends the child but the caller.
    pub fn spawn(
        &mut self,
        b: &saman::Blocking,
        stdin: Io,
        stdout: Io,
        stderr: Io,
    ) -> io::Result<draugr::StdChild> {
        let mut spec = draugr::Spec {
            program: self.program.clone().into(),
            args: self.args.clone(),
            env: self.environment(),
            cwd: self.cwd.clone(),
            stdin_null: matches!(stdin, Io::Null | Io::Inherit),
            pass_fds: Vec::new(),
            new_session: self.new_session,
        };
        let mut opts = draugr::Opts {
            stdout: stdout.redirect(),
            stderr: stderr.redirect(),
            ..draugr::Opts::default()
        };
        if let Io::File(fd) = stdin {
            spec.stdin_null = false;
            opts.stdin = Some(fd);
        }
        draugr::spawn_direct(b, &spec, &opts)
    }

    /// Start the child with its stdin and stdout as async pipes (its stderr is ours): for a child that is a control
    /// channel (an `ssh`), inside a runtime. It is killed when the [`Piped`] is dropped.
    pub fn spawn_piped(&mut self, b: &saman::Blocking) -> io::Result<Piped> {
        let mut child = self.spawn(b, Io::Pipe, Io::Pipe, Io::Inherit)?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(io::Error::other("the child has no pipes"));
        };
        Ok(Piped {
            stdin: Some(tokio::process::ChildStdin::from_std(stdin)?),
            stdout: Some(tokio::process::ChildStdout::from_std(stdout)?),
            child: Some(child),
        })
    }

    /// [`Command::status`] for an async caller: the child is awaited on the caller's runtime, and no thread waits.
    pub async fn status_async(&mut self) -> io::Result<ExitStatus> {
        let opts = draugr::Opts {
            stdout: draugr::Redirect::Inherit,
            stderr: draugr::Redirect::Inherit,
            ..draugr::Opts::default()
        };
        let mut child = draugr::spawn_with(self.spec(), &opts).await?;
        child
            .wait_deadline(self.deadline)
            .await?
            .ok_or_else(|| io::Error::other("the child was already waited for"))
    }
}

/// Wait for CHILD (a [`Command::spawn`] child) to end, at most WITHIN, on the real clock: the child is a process outside
/// the hub, which a virtual clock never ends. The end of the process is the event (`draugr::exit::ends`); WITHIN is the
/// caller's own bound. `Some` with its status, or none when the bound passed first.
pub fn wait_within(
    child: &mut draugr::StdChild,
    within: Duration,
) -> io::Result<Option<ExitStatus>> {
    let pid = i32::try_from(child.id()).map_err(io::Error::other)?;
    if draugr::exit::ends(pid, Some(within))? {
        return child.wait().map(Some);
    }
    Ok(None)
}

/// A child whose stdin and stdout are async pipes ([`Command::spawn_piped`]). Dropped, it is killed and reaped.
pub struct Piped {
    pub stdin: Option<tokio::process::ChildStdin>,
    pub stdout: Option<tokio::process::ChildStdout>,
    /// None once [`Piped::kill`] reaped it.
    child: Option<draugr::StdChild>,
}

impl Piped {
    /// End the child now (its whole group) and reap it.
    pub async fn kill(&mut self) -> io::Result<()> {
        let Some(mut child) = self.child.take() else {
            return Ok(());
        };
        // SAFETY: the child leads a group of its own (draugr), so its pid names only it and what it started.
        unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
        // the group is killed: the reap is immediate, on the blocking pool; the child is the pool's from here on
        saman::spawn_blocking("piped-reap", move |_| child.wait().map(|_| ()))
            .await
            .map_err(io::Error::other)?
    }
}

impl Drop for Piped {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            // SAFETY: as in `kill`.
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            annall::done(child.wait(), "a piped child");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_piped_child_answers_over_its_pipes_and_dies_with_its_handle() {
        saman::entry(|b| {
            saman::block_on_current(async {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut c = Command::new("cat").spawn_piped(b).unwrap();
                let (mut w, mut r) = (c.stdin.take().unwrap(), c.stdout.take().unwrap());
                w.write_all(b"ping").await.unwrap();
                let mut got = [0u8; 4];
                r.read_exact(&mut got).await.unwrap();
                assert_eq!(&got, b"ping");
                c.kill().await.unwrap();
                // killed: its output ends
                let mut rest = Vec::new();
                r.read_to_end(&mut rest).await.unwrap();
                assert!(rest.is_empty());
            });
        })
        .unwrap();
    }

    #[test]
    fn a_child_gives_its_output_and_status() {
        saman::entry(|b| {
            let out = Command::new("sh")
                .args(["-c", "printf out; printf err >&2; exit 3"])
                .output(b)
                .unwrap();
            assert_eq!(out.stdout, b"out");
            assert_eq!(out.stderr, b"err");
            assert_eq!(out.status.code(), Some(3));
            assert!(Command::new("true").status(b).unwrap().success());
        })
        .unwrap();
    }

    const STATUS_HELPER: &str = "STOFN_STATUS_HELPER";

    /// [D] the child of this test: it runs only when the next test starts it, and `status()` is all it calls.
    #[test]
    fn status_helper_runs_a_child_with_status() {
        saman::entry(|b| {
            if std::env::var_os(STATUS_HELPER).is_none() {
                return;
            }
            let st = Command::new("sh")
                .args(["-c", "echo to-out; echo to-err >&2; exit 3"])
                .status(b)
                .unwrap();
            assert_eq!(st.code(), Some(3));
        })
        .unwrap();
    }

    /// [D] `status()` lets the child's stdout and stderr go to this process's own streams, as `std`'s does: a job's log is
    /// those streams, and the switch proof of 2026-12-07 lost every line domr's re-run wrote because `status()` dropped them.
    #[test]
    fn status_lets_the_childs_output_reach_our_streams() {
        saman::entry(|b| {
            let me = std::env::current_exe().unwrap();
            let out = Command::new(me)
                .args([
                    "--exact",
                    "proc::tests::status_helper_runs_a_child_with_status",
                    "--nocapture",
                ])
                .env(STATUS_HELPER, "1")
                .output(b)
                .unwrap();
            assert!(out.status.success(), "{}", out.stderr_text());
            assert!(
                String::from_utf8_lossy(&out.stdout).contains("to-out"),
                "stdout: {}",
                String::from_utf8_lossy(&out.stdout)
            );
            assert!(
                out.stderr_text().contains("to-err"),
                "{}",
                out.stderr_text()
            );
        })
        .unwrap();
    }

    #[test]
    fn the_environment_is_ours_less_what_is_removed_and_plus_what_is_added() {
        saman::entry(|b| {
            let sh = |c: &mut Command| {
                let out = c
                    .args(["-c", "printf '%s|%s' \"$PATH\" \"$PROC_TEST\""])
                    .output(b)
                    .unwrap();
                String::from_utf8(out.stdout).unwrap()
            };
            let ours = std::env::var("PATH").unwrap();
            assert_eq!(
                sh(Command::new("sh").env("PROC_TEST", "yes")),
                format!("{ours}|yes")
            );
            assert_eq!(
                sh(Command::new("sh")
                    .env("PROC_TEST", "gone")
                    .env_remove("PROC_TEST")),
                format!("{ours}|")
            );
            // with the environment cleared the child has none of ours (a shell makes its own PATH, so look at HOME)
            let home = |c: &mut Command| {
                let out = c
                    .args(["-c", "printf '%s' \"${HOME-unset}\""])
                    .output(b)
                    .unwrap();
                String::from_utf8(out.stdout).unwrap()
            };
            if let Ok(ours) = std::env::var(stig::HOME_VAR) {
                assert_eq!(home(&mut Command::new("/bin/sh")), ours);
            }
            assert_eq!(home(Command::new("/bin/sh").env_clear()), "unset");
        })
        .unwrap();
    }

    #[test]
    fn a_child_runs_in_the_directory_it_is_given() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let out = Command::new("pwd")
                .current_dir(dir.path())
                .output(b)
                .unwrap();
            let got = String::from_utf8(out.stdout).unwrap();
            assert_eq!(
                eitri::fs::canonicalize(b, got.trim()).unwrap(),
                eitri::fs::canonicalize(b, dir.path()).unwrap()
            );
        })
        .unwrap();
    }

    #[test]
    fn a_passed_descriptor_reaches_the_child_at_its_number_and_no_other_does() {
        saman::entry(|b| {
            use std::io::Read;
            let (mut reader, writer) = std::io::pipe().unwrap();
            let (_unpassed_reader, unpassed) = std::io::pipe().unwrap();
            let mut cmd = Command::new("sh");
            cmd.args([
                "-c",
                "echo given >&3; if [ -e /proc/self/fd/4 ]; then echo leaked; fi",
            ])
            .pass_fd(std::sync::Arc::new(writer.into()), 3);
            let out = cmd.output(b).unwrap();
            assert!(out.status.success(), "{:?}", out.status);
            assert!(out.stdout.is_empty(), "{:?}", out.stdout);
            // the pipe's last writer is in the command: dropped, the read ends
            drop(cmd);
            let mut got = String::new();
            reader.read_to_string(&mut got).unwrap();
            assert_eq!(got, "given\n");
            drop(unpassed);
        })
        .unwrap();
    }

    #[test]
    fn a_missing_program_is_an_error_not_a_status() {
        saman::entry(|b| {
            assert!(Command::new("/nonexistent/program").output(b).is_err());
        })
        .unwrap();
    }

    /// The async forms never hold their worker: on a runtime of one thread, another task runs to its end while the
    /// child still runs.
    #[test]
    fn the_async_forms_leave_the_worker_free_while_the_child_runs() {
        let order = std::sync::Mutex::new(Vec::new());
        saman::block_on_current(async {
            let output = async {
                let out = Command::new("sh")
                    .args(["-c", "sleep 0.3; printf done"])
                    .output_async()
                    .await
                    .unwrap();
                assert_eq!(out.stdout, b"done");
                saman::lock(&order).push("output");
            };
            let status = async {
                let st = Command::new("sh")
                    .args(["-c", "sleep 0.3"])
                    .status_async()
                    .await
                    .unwrap();
                assert!(st.success());
                saman::lock(&order).push("status");
            };
            let other = async {
                saman::lock(&order).push("other");
            };
            tokio::join!(output, status, other);
        });
        assert_eq!(saman::lock(&order).first(), Some(&"other"));
    }

    #[test]
    fn it_runs_from_inside_a_runtime_too() {
        saman::block_on_current(async {
            assert!(Command::new("true").status_async().await.unwrap().success());
        });
    }
}
