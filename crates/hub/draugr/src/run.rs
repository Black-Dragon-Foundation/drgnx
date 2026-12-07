//! A child run to its end by a caller that has no runtime of its own (a build script, a command line, a test): the
//! blocking form of [`crate::spawn`] that keeps stdout.

use std::io;
use std::process::ExitStatus;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::spawn::{Spec, spawn};

/// What a child printed and how it ended.
#[derive(Debug)]
pub struct Output {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    /// The tail of its stderr ([`crate::spawn::STDERR_TAIL_CHARS`] characters), as bytes.
    pub stderr: Vec<u8>,
}

impl Output {
    /// The stderr tail as text (invalid UTF-8 replaced).
    pub fn stderr_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

/// Start SPEC and wait for it on this thread: its stdout is read to the end, and once DEADLINE has passed on the
/// installed clock its whole process group is killed. From a thread of a runtime too: the run goes to a thread of its
/// own (a runtime cannot start another on its own thread), and this one waits for it, so a caller that is async keeps
/// the wait off its workers with [`spawn`] or a blocking task. [`io::ErrorKind::TimedOut`] when the deadline passed
/// before the child closed its stdout.
pub fn run(spec: Spec, deadline: Duration) -> io::Result<Output> {
    run_with_input(spec, Vec::new(), deadline)
}

/// [`run`] with INPUT written to the child's stdin (closed after it; SPEC must not have `stdin_null`, or INPUT is
/// dropped). A child that stops reading early (git failing on its arguments) is not an error here: its status says so.
pub fn run_with_input(spec: Spec, input: Vec<u8>, deadline: Duration) -> io::Result<Output> {
    if tokio::runtime::Handle::try_current().is_err() {
        return run_here(spec, input, deadline);
    }
    saman::spawn_thread("draugr-run", move || run_here(spec, input, deadline))
        .map_err(io::Error::other)?
        .join()
        .map_err(|_| io::Error::other("the thread running the child panicked"))?
}

/// [`run_with_input`] on a thread that is no runtime's: it makes the runtime the run needs.
fn run_here(spec: Spec, input: Vec<u8>, deadline: Duration) -> io::Result<Output> {
    let exec = saman::Executor::new(1).map_err(io::Error::other)?;
    exec.block_on(async {
        let mut child = spawn(spec).await?;
        let mut stdout = child.take_stdout();
        let mut stdin = child.take_stdin();
        let write = async {
            if let Some(mut pipe) = stdin.take() {
                match pipe.write_all(&input).await {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::BrokenPipe => {}
                    Err(e) => return Err(e),
                }
            }
            Ok::<_, io::Error>(())
        };
        let read = async {
            let mut bytes = Vec::new();
            if let Some(out) = stdout.as_mut() {
                out.read_to_end(&mut bytes).await?;
            }
            Ok::<_, io::Error>(bytes)
        };
        let Ok((written, bytes)) =
            stund::timeout(deadline, async { tokio::join!(write, read) }).await
        else {
            // the child's group is ended and reaped; its stdout never closed in time
            child.wait_deadline(Duration::ZERO).await?;
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the child did not finish in time",
            ));
        };
        written?;
        let status = child
            .wait_deadline(deadline)
            .await?
            .ok_or_else(|| io::Error::other("the child was already waited for"))?;
        Ok(Output {
            status,
            stdout: bytes?,
            stderr: child.stderr_tail().into_bytes(),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(script: &str) -> Spec {
        Spec {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            env: crate::env::build(&["PATH"], &[], &[]),
            cwd: None,
            stdin_null: true,
            pass_fds: vec![],
            new_session: false,
        }
    }

    #[test]
    fn a_run_keeps_stdout_the_stderr_tail_and_the_status() {
        let out = run(
            sh("echo out; echo err >&2; exit 3"),
            Duration::from_secs(30),
        )
        .unwrap();
        assert_eq!(out.stdout, b"out\n");
        assert_eq!(out.stderr_text().trim(), "err");
        assert_eq!(out.status.code(), Some(3));
    }

    #[test]
    fn the_input_reaches_the_childs_stdin_and_a_child_that_ignores_it_is_no_error() {
        let mut cat = sh("cat");
        cat.stdin_null = false;
        let out = run_with_input(cat, b"hello".to_vec(), Duration::from_secs(30)).unwrap();
        assert_eq!(out.stdout, b"hello");
        let mut quiet = sh("exit 0");
        quiet.stdin_null = false;
        let big = vec![b'x'; 4 << 20];
        let out = run_with_input(quiet, big, Duration::from_secs(30)).unwrap();
        assert_eq!(out.status.code(), Some(0));
    }

    /// A caller on a runtime's thread (a test inside `block_on_current`, a sync path the hub's queue runs) gets its run:
    /// stdout, input and the deadline all as on a plain thread. It used to panic "Cannot start a runtime from within a
    /// runtime".
    #[test]
    fn a_run_from_inside_a_runtime_gives_the_same_answer() {
        saman::block_on_current(async {
            let out = run(sh("echo in"), Duration::from_secs(30)).unwrap();
            assert_eq!(
                (out.stdout.as_slice(), out.status.code()),
                (&b"in\n"[..], Some(0))
            );
            let mut cat = sh("cat");
            cat.stdin_null = false;
            let out = run_with_input(cat, b"hello".to_vec(), Duration::from_secs(30)).unwrap();
            assert_eq!(out.stdout, b"hello");
            let e = run(sh("sleep 600"), Duration::from_millis(200)).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        });
    }

    #[test]
    fn a_child_that_never_finishes_is_killed_at_the_deadline() {
        let e = run(sh("sleep 600"), Duration::from_millis(200)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
    }
}
