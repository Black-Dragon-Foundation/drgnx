//! The shim of the runner's recorder (`drgnx-njosn record -- CMD`, docs/develop/njosn.md, "The shim"): it runs in the
//! job's container as the first process of the stage's command. It installs the filter on itself, tells the helper
//! outside which fd is the listener, waits for `ready` and becomes CMD, so every task of the stage is under the filter.
//!
//! After the install the shim makes no call that the filter notifies: it only `read`s and `write`s the connection that it
//! opened before (`std`'s socket write is a `send`, which the filter notifies, so the lines go through `rustix::io`). The
//! helper serves the `execve` at the end.

use std::ffi::OsString;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::probe::Features;
use crate::program::{CallSet, InstallOptions};

/// What the shim sends first, and the only thing the helper needs: the attempt's nonce and the fd number of the listener
/// (none: the shim could not install one, so it runs CMD untraced).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub nonce: u64,
    pub fd: Option<i32>,
}

/// The helper's one-line answer that lets the shim run CMD.
pub const READY: &str = "ready";
/// The exit status of a shim that has a filter but no helper that serves it: CMD must not run.
pub const NOT_TAKEN: i32 = 125;
/// The exit status of a shim that cannot run CMD.
pub const NOT_RUN: i32 = 127;

/// The line that starts the shim's report of a connect that failed.
pub const NO_RECORDER: &str = "drgnx-njosn: no recorder: errno=";

/// The one line the shim writes to stderr when it cannot connect to the helper: the errno first (the helper reads it back
/// from the stage's log), then the error in words.
pub fn no_recorder_line(e: &io::Error) -> String {
    let words = e.to_string().replace('\n', " ");
    format!("{NO_RECORDER}{}: {words}", e.raw_os_error().unwrap_or(0))
}

/// The errno in the shim's report in LOG (the stage's log), if it holds one.
pub fn no_recorder_errno(log: &str) -> Option<i32> {
    log.lines().find_map(|l| {
        let rest = l.strip_prefix(NO_RECORDER)?;
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    })
}

/// Writes all of BYTES to the stream with `write(2)` only.
fn put(s: &UnixStream, mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        let n = rustix::io::write(s, bytes).map_err(io::Error::from)?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        bytes = &bytes[n..];
    }
    Ok(())
}

/// One line from the stream with `read(2)` only; none at the end of the stream before a newline.
fn line(s: &UnixStream) -> io::Result<Option<String>> {
    let mut out = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match rustix::io::read(s, &mut byte) {
            Ok(0) => return Ok(None),
            Ok(_) if byte[0] == b'\n' => break,
            Ok(_) => out.push(byte[0]),
            Err(rustix::io::Errno::INTR) => {}
            Err(e) => return Err(e.into()),
        }
        if out.len() > 4096 {
            return Ok(None);
        }
    }
    Ok(String::from_utf8(out).ok())
}

/// CMD becomes this process, with the environment it has. Returns only when the exec failed: its exit status.
fn become_cmd(cmd: &[OsString]) -> i32 {
    let Some((program, args)) = cmd.split_first() else {
        return NOT_RUN;
    };
    let e = draugr::exec(&draugr::Spec {
        program: program.into(),
        args: args.to_vec(),
        env: stig::vars(),
        cwd: None,
        stdin_null: false,
        pass_fds: vec![],
        new_session: false,
    });
    say(&format!(
        "drgnx-njosn: {}: {e}\n",
        program.to_string_lossy()
    ));
    NOT_RUN
}

fn say(text: &str) {
    annall::eline!("{}", text.trim_end());
}

/// The shim: connect to the helper's socket SOCK, install the filter, hand its fd over and become CMD. Without a helper
/// (no socket, or the install refused) CMD runs untraced and the helper's recording ends `Untraced`; a filter that the
/// helper did not take ends the shim with [`NOT_TAKEN`], because every notified call would block for ever.
///
/// The filter is installed on a worker thread, never on the main thread: `exit_group` is a notified call, so a process
/// whose filter nobody serves cannot even end (the call would fail, and the C library goes on to crash). The main thread
/// stays free of the filter and ends the process with the worker's answer; when the worker execs, the new program
/// replaces the whole process, and the filter stays with it.
pub fn record_main(
    b: &saman::Blocking,
    sock: &Path,
    nonce: u64,
    features: &Features,
    cmd: &[OsString],
) -> i32 {
    let (tx, rx) = std::sync::mpsc::channel();
    // the worker waits here after its answer, until the process ends: a thread that ended would run the notified `exit`.
    // It must also hold until its handle is dropped (at the end of the match below): a drop of the handle of a thread that
    // is already in its end is a `pthread_detach` that waits for that end (glibc 2.34 and later), and no one would answer
    // its `exit`.
    let (hold_tx, hold_rx) = std::sync::mpsc::channel::<()>();
    let (sock, features, cmd) = (sock.to_path_buf(), *features, cmd.to_vec());
    let worker = saman::spawn_thread("njosn-shim", move |b| {
        let code = run_shim(b, &sock, nonce, &features, &cmd);
        // the main thread drops the sender when the process is ending
        if tx.send(code).is_ok() && saman::recv(b, &hold_rx).is_err() {
            tracing::debug!("the shim's main thread ended");
        }
    });
    let code = match worker {
        Ok(_handle) => saman::recv(b, &rx).unwrap_or(NOT_RUN),
        Err(e) => {
            say(&format!("drgnx-njosn: no thread for the filter: {e}\n"));
            NOT_RUN
        }
    };
    drop(hold_tx);
    code
}

fn run_shim(
    b: &saman::Blocking,
    sock: &Path,
    nonce: u64,
    features: &Features,
    cmd: &[OsString],
) -> i32 {
    let stream = match eitri::socket::connect_unix(b, sock) {
        Ok(s) => s,
        Err(e) => {
            // CMD runs untraced: the stage's log says why, and the helper reads the errno from it
            say(&no_recorder_line(&e));
            return become_cmd(cmd);
        }
    };
    let opts = InstallOptions::recorder(CallSet::Reads, features);
    let installed = crate::install(&opts);
    let hello = Hello {
        nonce,
        fd: installed.as_ref().ok().map(|fd| fd.as_raw_fd()),
    };
    // the hello is plain data: serialising it cannot fail
    let mut text = serde_json::to_string(&hello).unwrap_or_default();
    text.push('\n');
    let taken = put(&stream, text.as_bytes())
        .and_then(|()| line(&stream))
        .is_ok_and(|l| l.as_deref() == Some(READY));
    match (installed, taken) {
        // no filter: nothing to serve, run CMD whatever the answer was
        (Err(_), _) => become_cmd(cmd),
        (Ok(fd), true) => {
            // the helper holds its own copy; ours must not reach CMD (it is close-on-exec already), and closing it here
            // keeps the listener's last reference with the helper
            drop(fd);
            become_cmd(cmd)
        }
        (Ok(_), false) => {
            say("drgnx-njosn: the recorder did not take the listener\n");
            NOT_TAKEN
        }
    }
}

#[cfg(test)]
mod tests {
    mod rk;
}
