//! The control socket's clients: the commands (`status`, `restart`, `stop`, `debug stacks`) ask it first, and the
//! outside bridge asks it for its two local tools. A client checks the socket's folder as every client path does
//! (`client::trusted`), sends one line and reads one.

use runstav::control::{answer_error, note_line, request_line};
use serde_json::Value;
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The control socket beside the main socket SOCKET.
pub fn ctl_of(socket: &Path) -> PathBuf {
    runstav::paths::ctl_path(socket)
}

/// METHOD asked on the control socket CTL, answered within WITHIN (sync: for the commands). An `Err` is a socket that is
/// missing or refuses, no answer in time, or the hub's refusal of the method.
pub fn ask(
    b: &saman::Blocking,
    ctl: &Path,
    method: &str,
    within: Duration,
) -> villa::Result<Value> {
    send(b, ctl, &request_line(1, method), within)
}

/// The request LINE sent on CTL, and its answer: see [`ask`].
fn send(b: &saman::Blocking, ctl: &Path, line: &str, within: Duration) -> villa::Result<Value> {
    let mut s = crate::client::connect(b, ctl, within)?;
    s.write_all(format!("{line}\n").as_bytes())
        .map_err(|e| villa::Error::io(format!("{}: {e}", ctl.display())))?;
    let mut r = BufReader::new(s);
    // the window is the time this thread ran: a host that froze the process does not make the hub late
    let line = crate::client::read_line_within(&mut r, within)?;
    let v: Value = serde_json::from_str(&line)
        .map_err(|e| villa::Error::invalid(format!("the control socket's answer: {e}")))?;
    if let Some(msg) = answer_error(&v) {
        return Err(villa::Error::invalid(msg));
    }
    Ok(v["result"].clone())
}

/// LINES given to the log of the hub at SOCKET: whether it took them.
pub fn note(b: &saman::Blocking, socket: &Path, lines: &[String], within: Duration) -> bool {
    match send(b, &ctl_of(socket), &note_line(1, lines), within) {
        Ok(_) => true,
        Err(e) => {
            tracing::debug!("the hub took no note: {e}");
            false
        }
    }
}

/// [`ask`] from a task: the call runs on a blocking thread, so the runtime that awaits it is never held.
pub async fn ask_async(ctl: &Path, method: &str, within: Duration) -> villa::Result<Value> {
    let (ctl, method) = (ctl.to_path_buf(), method.to_owned());
    eykt::clock::blocking(move |b| ask(b, &ctl, &method, within)).await?
}

/// [`ask`] for a command that has a fallback: none when there is no control socket to ask (no hub, an older hub, a socket
/// that refuses) or it does not answer in time.
pub fn try_ask(
    b: &saman::Blocking,
    socket: &Path,
    method: &str,
    within: Duration,
) -> Option<Value> {
    let ctl = ctl_of(socket);
    match ask(b, &ctl, method, within) {
        Ok(v) => Some(v),
        Err(e) => {
            tracing::debug!("the control socket {}: {e}", ctl.display());
            None
        }
    }
}
