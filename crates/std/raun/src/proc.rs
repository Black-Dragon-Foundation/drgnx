//! A child process of a test, started through draugr (the processes standard) with exactly the environment the test
//! gives, and ended with its whole process group when the test is done.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::time::Duration;

/// A child the test talks to through its stdout, killed (its group too) and reaped when dropped.
pub struct TestChild {
    // the child's reactor lives here: dropped after the child
    exec: saman::Executor,
    child: draugr::Child,
    out: Option<BufReader<File>>,
    waited: bool,
}

impl TestChild {
    /// Start PROGRAM with ARGS and `PATH`, `LANG` and the `RUST_*` variables of this process plus ENV (`name = value`
    /// pairs), stdin closed. Its stdout is read by [`TestChild::read_line`].
    pub fn start(
        program: &Path,
        args: &[&OsStr],
        env: &[(&str, &OsStr)],
    ) -> villa::Result<TestChild> {
        Self::start_with_env(
            program,
            args,
            draugr::env::build(&["PATH", "LANG"], &["RUST_"], env),
        )
    }

    /// [`TestChild::start`] with exactly the environment ENV (a lane that needs the whole environment of its harness
    /// passes this process's own, [`stig::vars`], with its changes).
    pub fn start_with_env(
        program: &Path,
        args: &[&OsStr],
        env: Vec<(OsString, OsString)>,
    ) -> villa::Result<TestChild> {
        let exec = saman::Executor::new(1)?;
        let spec = draugr::Spec {
            program: program.to_path_buf(),
            args: args.iter().map(|a| OsString::from(*a)).collect(),
            env,
            cwd: None,
            stdin_null: true,
            pass_fds: vec![],
            new_session: false,
        };
        let mut child = exec.block_on(draugr::spawn(spec)).map_err(|e| {
            villa::Error::from(e).with_detail(format!("starting {}", program.display()))
        })?;
        let out = child
            .take_stdout()
            .map(|s| s.into_owned_fd())
            .transpose()?
            .map(|fd| BufReader::new(File::from(fd)));
        Ok(TestChild {
            exec,
            child,
            out,
            waited: false,
        })
    }

    /// The child's process id (its group's too).
    pub fn pid(&self) -> i32 {
        self.child.id()
    }

    /// The next line the child writes to stdout, with its newline; blocks until it is written.
    pub fn read_line(&mut self) -> villa::Result<String> {
        let out = self
            .out
            .as_mut()
            .ok_or_else(|| villa::Error::invalid("the child's stdout was taken"))?;
        let mut line = String::new();
        out.read_line(&mut line)?;
        Ok(line)
    }

    /// The rest of the child's stdout, to read on a thread of the test's own (`read_line` gives an error from then on).
    pub fn take_stdout(&mut self) -> villa::Result<BufReader<File>> {
        self.out
            .take()
            .ok_or_else(|| villa::Error::invalid("the child's stdout was taken"))
    }

    /// The end of what the child wrote to stderr so far (it is read as it comes, whatever the test reads).
    pub fn stderr_tail(&self) -> String {
        self.child.stderr_tail()
    }

    /// Wait for the child to exit on its own and give its status; an error when it was already waited for.
    pub fn wait(&mut self) -> villa::Result<std::process::ExitStatus> {
        let child = &mut self.child;
        let status = self
            .exec
            .block_on(child.wait())?
            .ok_or_else(|| villa::Error::invalid("the child was already waited for"))?;
        self.waited = true;
        Ok(status)
    }

    /// End the child and its group, and wait until it is gone. Again, or after it exited, it does nothing.
    pub fn kill(&mut self) {
        if self.waited {
            return;
        }
        self.waited = true;
        let pid = self.child.id();
        let child = &mut self.child;
        self.exec.block_on(async {
            let outcome =
                draugr::kill_group(pid, Duration::from_millis(200), &draugr::RealSignaller).await;
            tracing::debug!(pid, ?outcome, "test child ended");
            if let Err(e) = child.wait().await {
                tracing::warn!(pid, "waiting for a test child: {e}");
            }
        });
    }
}

/// How a test that ran again in a child of its own binary ended ([`rerun_test`]).
#[derive(Debug)]
pub struct Rerun {
    pub status: std::process::ExitStatus,
    /// What the child wrote to stdout: the harness's report, with the panic text of a failed test.
    pub output: String,
}

/// Run the test TEST (its full name, as the harness lists it) of this test binary again, as a child whose environment
/// is the one [`TestChild::start`] gives plus ENV, and wait for it. A process never changes its own environment, so a
/// test that needs a variable (or the lack of one) for the code it calls runs its body in such a child and asserts on
/// [`Rerun::status`]. IGNORED adds `--ignored` for a test that has `#[ignore]`.
pub fn rerun_test(test: &str, ignored: bool, env: &[(&str, &OsStr)]) -> villa::Result<Rerun> {
    rerun_with(
        test,
        ignored,
        draugr::env::build(&["PATH", "LANG"], &["RUST_"], env),
    )
}

/// [`rerun_test`] for a lane whose harness sets the environment (a fleet's rows): the child has this process's whole
/// environment, with ENV set over it.
pub fn rerun_test_inheriting(
    test: &str,
    ignored: bool,
    env: &[(&str, &OsStr)],
) -> villa::Result<Rerun> {
    let mut vars = stig::vars();
    for (name, value) in env {
        vars.retain(|(k, _)| k != name);
        vars.push((OsString::from(name), OsString::from(value)));
    }
    rerun_with(test, ignored, vars)
}

fn rerun_with(test: &str, ignored: bool, env: Vec<(OsString, OsString)>) -> villa::Result<Rerun> {
    let exe = std::env::current_exe()?;
    let mut args: Vec<&OsStr> = vec![OsStr::new("--exact"), OsStr::new(test)];
    if ignored {
        args.push(OsStr::new("--ignored"));
    }
    let mut child = TestChild::start_with_env(&exe, &args, env)?;
    let mut output = String::new();
    child.take_stdout()?.read_to_string(&mut output)?;
    let status = child.wait()?;
    Ok(Rerun { status, output })
}

impl Drop for TestChild {
    fn drop(&mut self) {
        self.kill();
    }
}
