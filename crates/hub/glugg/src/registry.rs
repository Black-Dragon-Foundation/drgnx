//! `<state>/term/<id>.json`: what a hub needs to adopt a worker a hub before it started (docs/develop/terminal.md,
//! "Lifetime"). Written through a rename, so a half-written record is never read.

use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

/// The most a record file is read for (a record is a few hundred bytes plus its command line).
const RECORD_CAP: u64 = 1 << 20;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    /// The worker's scope (`drgnx-term-<id>`), when it has one.
    #[serde(default)]
    pub unit: Option<String>,
    /// The worker's pid and its start time (clock ticks since boot): a reused pid is not the worker.
    pub pid: i32,
    pub start_time: u64,
    /// The program's pid on the PTY (from the worker's hello).
    #[serde(default)]
    pub shell_pid: Option<u32>,
    pub socket: PathBuf,
    /// The editor's view (`term:<id>`) and display class.
    pub view: String,
    pub class: String,
    pub cwd: String,
    /// The editor session it draws for (none: kept at that session's quit). A session gone past the hub's grace
    /// leaves it detached, not ended.
    #[serde(default)]
    pub session: Option<String>,
    /// When it was detached, in ms since the epoch (none: a session has it, or had it a moment ago).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detached_at: Option<u64>,
    /// The program and its arguments, as started.
    #[serde(default)]
    pub command: Vec<String>,
    /// Where the editor showed it (`panel`, `editor`), so a reattach opens it there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<String>,
    /// A terminal in a remote folder: TRAMP's prefix of it (`/ssh:host:`), so a reattach knows its host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    /// The first settings (`[name, value]`), until the worker has them: the hub that finishes its start sends them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub config: Vec<(String, serde_json::Value)>,
    /// Set at the start when a program of an agent asked for the terminal: the agent's kind, empty when it is not
    /// known. None: the editor or the user asked, or the record is from before this was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked_by_agent: Option<String>,
}

impl Record {
    pub fn path(dir: &Path, id: &str) -> PathBuf {
        dir.join(format!("{id}.json"))
    }

    pub fn write(&self, b: &saman::Blocking, dir: &Path) -> io::Result<()> {
        eitri::fs::create_dir_all(b, dir)?;
        let bytes = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        eitri::replace_file(b, &Record::path(dir, &self.id), &bytes).map_err(io::Error::other)
    }

    pub fn remove(b: &saman::Blocking, dir: &Path, id: &str) {
        crate::removed(
            eitri::fs::remove_file(b, Record::path(dir, id)),
            "a worker record",
        );
        if typed_by(b, dir, id).is_some() {
            crate::removed(
                eitri::fs::remove_file(b, typed_path(dir, id)),
                "a terminal's mark",
            );
        }
    }
}

/// The mark that a program of an agent wrote into terminal ID. A file of its own with one writer: a write of the
/// record from an older copy cannot take it away.
fn typed_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.typed"))
}

/// Keep that a program of AGENT (its kind, empty when it is not known) wrote into terminal ID.
pub fn keep_typed_by(b: &saman::Blocking, dir: &Path, id: &str, agent: &str) -> io::Result<()> {
    eitri::fs::create_dir_all(b, dir)?;
    eitri::replace_file(b, &typed_path(dir, id), agent.as_bytes()).map_err(io::Error::other)
}

/// What [`keep_typed_by`] kept for terminal ID; none: no program of an agent wrote into it.
pub fn typed_by(b: &saman::Blocking, dir: &Path, id: &str) -> Option<String> {
    let kept = eitri::read_file(b, &typed_path(dir, id), RECORD_CAP).ok()?;
    Some(String::from_utf8_lossy(&kept).into_owned())
}

/// Every record in DIR (unreadable ones skipped), by id.
pub fn read_all(b2: &saman::Blocking, dir: &Path) -> Vec<Record> {
    let Ok(rd) = eitri::fs::read_dir(b2, dir) else {
        return Vec::new();
    };
    let mut out: Vec<Record> = rd
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.ends_with(".json") && !n.starts_with('.'))
        })
        .filter_map(|e| {
            serde_json::from_slice(&eitri::read_file(b2, &e.path(), RECORD_CAP).ok()?).ok()
        })
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_round_trip() {
        saman::entry(|b| {
            let dir = std::env::temp_dir().join(format!("drgnx-term-reg-{}", std::process::id()));
            let r = Record {
                id: "a1".into(),
                pid: 7,
                start_time: 9,
                socket: dir.join("a1.sock"),
                view: "term:a1".into(),
                class: "gui".into(),
                cwd: "/".into(),
                ..Record::default()
            };
            r.write(b, &dir).unwrap();
            eitri::replace_file(b, &dir.join("junk.json"), b"{").unwrap();
            assert_eq!(read_all(b, &dir), vec![r.clone()]);
            Record::remove(b, &dir, "a1");
            eitri::fs::remove_dir_all(b, &dir).unwrap();
        })
        .unwrap();
    }
}
