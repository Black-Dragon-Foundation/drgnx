//! The start of a worker: its limits, and what becomes of one that fails (docs/develop/terminal.md, "Lifetime"). A start
//! that gives up ends its worker, so no terminal lives on that no hub knows.

use super::adopt::{Failed, Hello};
use glugg::proto::In;
use glugg::registry::Record;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::unix::OwnedWriteHalf;

/// How long a worker may take from its start until it has said its hello. The connection that asked reads no other call
/// until then, so this is also the longest time that a worker that hangs holds up its editor.
pub const START_WITHIN: Duration = Duration::from_secs(20);

/// A start that takes this long is told in the hub's log, with its time.
const SLOW_START: Duration = Duration::from_secs(5);

/// The most of a worker's last line that an answer carries, in characters.
const LINE_CAP: usize = 300;

/// The shortest text of the environment or of the command that is taken out of a worker's line: a shorter one is no key,
/// and is in most lines by chance.
const SECRET_MIN: usize = 4;

/// How a worker starts: its program and its limits.
#[derive(Clone, Debug)]
pub struct Start {
    pub bin: PathBuf,
    /// See [`START_WITHIN`].
    pub limit: Duration,
    /// A start that takes this long is told in the log.
    pub slow: Duration,
}

impl Default for Start {
    fn default() -> Start {
        Start {
            bin: super::worker_bin(),
            limit: START_WITHIN,
            slow: SLOW_START,
        }
    }
}

/// What the user reads of a start that FAILED, LIMIT being its limit and LAST the worker's last line.
pub fn told(failed: &Failed, limit: Duration, last: Option<&str>) -> String {
    let text = match failed {
        Failed::Ended(status) => format!(
            "the terminal's worker ended at its start ({})",
            status.map_or_else(|| "its status is not known".to_owned(), how_it_ended)
        ),
        Failed::TooLong(_) => format!("the terminal did not start in {} s", limit.as_secs()),
        Failed::Io(e) => format!("the terminal did not start: {e}"),
    };
    match last {
        Some(l) => format!("{text}: {l}"),
        None => text,
    }
}

fn how_it_ended(s: ExitStatus) -> String {
    match (s.code(), s.signal()) {
        (Some(c), _) => format!("exit {c}"),
        (None, Some(n)) => format!("signal {n}"),
        (None, None) => s.to_string(),
    }
}

/// The last line in the worker's log LOG, without the texts of SECRETS (the values of its environment, the words of its
/// command): they can hold keys.
pub async fn last_line(log: &Path, secrets: &[String]) -> Option<String> {
    let text = eitri::read_string_async(log, eitri::SMALL_FILE)
        .await
        .ok()?;
    let line = text.lines().rev().find(|l| !l.trim().is_empty())?;
    Some(
        without(line.trim(), secrets)
            .chars()
            .take(LINE_CAP)
            .collect(),
    )
}

/// LINE without the texts of SECRETS, also as they are written in a JSON string (the worker's log lines are JSON).
fn without(line: &str, secrets: &[String]) -> String {
    let mut all: Vec<String> = secrets
        .iter()
        .flat_map(|s| {
            let quoted = serde_json::Value::from(s.as_str()).to_string();
            [s.clone(), quoted.trim_matches('"').to_owned()]
        })
        .filter(|s| s.chars().count() >= SECRET_MIN)
        .collect();
    // the longest first: a short one can be a part of it
    all.sort_by_key(|s| std::cmp::Reverse(s.len()));
    all.iter()
        .fold(line.to_owned(), |l, s| l.replace(s.as_str(), "[hidden]"))
}

/// Give the worker of REC, which said HELLO on W, its first settings, and take them out of REC. It comes before the record
/// says that the start is finished: a hub that ends in between leaves them there, and the next one gives them again, which
/// changes nothing for the worker.
pub async fn first_settings(w: &mut OwnedWriteHalf, rec: &mut Record, hello: &Hello) {
    if rec.config.is_empty() || hello.old() {
        return;
    }
    let config = rec.config.clone();
    let sent = match serde_json::to_string(&In::Config { config }) {
        Ok(line) => w.write_all(format!("{line}\n").as_bytes()).await,
        Err(e) => Err(e.into()),
    };
    match sent {
        Ok(()) => rec.config.clear(),
        Err(e) => tracing::warn!(id = %rec.id, error = %e, "a terminal has not its first settings"),
    }
}

/// End the worker REC of a start that failed, and its record and socket in DIR. The worker leads a group of its own; its
/// shell leads another, on the terminal that the worker holds, and hears SIGHUP when that closes, as at a close. A worker
/// that did not end keeps its record: a later hub finds it.
pub async fn end(dir: PathBuf, rec: Record) {
    let boot_id = saman::blocking::FS
        .run("boot-id", draugr::boot_id)
        .await
        .ok()
        .and_then(Result::ok);
    let worker = draugr::Record {
        pid: Some(rec.pid),
        start_time: Some(rec.start_time),
        pgid: Some(rec.pid),
        boot_id,
    };
    let outcome = draugr::reap(&[worker], &draugr::RealSignaller).await;
    match outcome.first() {
        Some(
            draugr::ReapOutcome::Killed | draugr::ReapOutcome::Gone | draugr::ReapOutcome::Reused,
        ) => {
            let gone = crate::clock::blocking(move |b| {
                glugg::removed(
                    eitri::fs::remove_file(b, &rec.socket),
                    "the socket of a worker that did not start",
                );
                Record::remove(b, &dir, &rec.id);
            });
            annall::done(gone.await, "the record of a worker that did not start");
        }
        left => tracing::warn!(
            id = %rec.id,
            outcome = ?left,
            "a terminal's worker that did not start still runs"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_loses_the_keys_in_each_form_and_keeps_its_reason() {
        let secrets = ["sk-long-key-more", "sk-long-key", "a\"b\\c", "7"].map(str::to_owned);
        assert_eq!(
            without(
                r#"exit 7: sk-long-key-more, sk-long-key and a\"b\\c"#,
                &secrets
            ),
            "exit 7: [hidden], [hidden] and [hidden]"
        );
    }
}
