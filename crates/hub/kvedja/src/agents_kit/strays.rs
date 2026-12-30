//! The md files that a shell command left in a folder that holds only records (`agents.record-folders`). The hook looks
//! before the command and after it, so it sees what any program wrote, and it deletes nothing. The files and their
//! times of one session are kept in the hook's state folder. [`crate::agents_cli`] asks the hub about each file found.
//!
//! What is told: a file that is new for the session, or changed while the command ran. What the user's editor saves
//! between two commands is not told. After a command that ran in the background a new file is told whenever it is found,
//! also at the stop, since the command may write it at any time.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use super::events::git;

/// The folders where projects keep records as files, for the note of an empty setting.
const USUAL: &[&str] = &["docs/plans", "docs/specs", "docs/decisions"];

/// The record folders of one repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folders {
    /// The git top.
    pub top: PathBuf,
    /// `agents.record-folders`, each relative to the top.
    pub folders: Vec<String>,
}

/// Each md file with its time (nanoseconds) and length.
pub type Seen = BTreeMap<PathBuf, (u128, u64)>;

/// What one session has seen.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    /// The files that are not news.
    known: BTreeSet<PathBuf>,
    /// The files as the last look found them.
    at: Seen,
    /// When the last command began, in seconds.
    since: u64,
    /// A command of this session ran in the background.
    background: bool,
    /// The files that were told after a command: the stop tells them once more when they are still there.
    open: BTreeSet<PathBuf>,
}

/// The git top of each of DIRS, each once.
pub fn tops(b: &saman::Blocking, dirs: &[&Path]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for dir in dirs {
        let top = dir
            .ancestors()
            .find(|a| eitri::fs::symlink_metadata(b, a.join(".git")).is_ok());
        if let Some(top) = top
            && !out.iter().any(|t| t == top)
        {
            out.push(top.to_path_buf());
        }
    }
    out
}

/// The md files in the record folders of ALL. A link to a folder is not followed.
pub fn look(b: &saman::Blocking, all: &[Folders]) -> Seen {
    let mut seen = Seen::new();
    let mut left: Vec<PathBuf> = all
        .iter()
        .flat_map(|f| f.folders.iter().map(|d| f.top.join(d)))
        .collect();
    while let Some(dir) = left.pop() {
        let Ok(entries) = eitri::fs::read_dir(b, &dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                left.push(path);
            } else if is_md(&path)
                && let Ok(meta) = eitri::fs::metadata(b, &path)
            {
                let time = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_nanos());
                seen.insert(path, (time, meta.len()));
            }
        }
    }
    seen
}

fn is_md(p: &Path) -> bool {
    p.extension().is_some_and(|x| x.eq_ignore_ascii_case("md"))
}

impl State {
    /// The state at P; none for a session that has not looked yet.
    pub fn load(b: &saman::Blocking, p: &Path) -> Option<State> {
        serde_json::from_str(&eitri::fs::read_to_string(b, p).ok()?).ok()
    }

    pub fn save(&self, b: &saman::Blocking, p: &Path) -> villa::Result<()> {
        if let Some(dir) = p.parent() {
            eitri::fs::create_dir_all(b, dir)?;
        }
        let text = serde_json::to_string(self)
            .map_err(|e| villa::Error::invalid("the hook's list of files").with_source(e))?;
        eitri::fs::write(b, p, text)?;
        Ok(())
    }

    /// A command begins at SINCE, with the files SEEN. With no command in the background, what is there now is the
    /// work of someone else.
    pub fn before(was: Option<State>, seen: Seen, since: u64, background: bool) -> State {
        let first = was.is_none();
        let mut s = was.unwrap_or_default();
        if first || !s.background {
            s.known.extend(seen.keys().cloned());
        }
        s.background |= background;
        s.at = seen;
        s.since = since;
        s
    }

    pub fn since(&self) -> u64 {
        self.since
    }

    /// The files to tell after a command that left SEEN.
    pub fn after(&self, seen: &Seen) -> Vec<PathBuf> {
        seen.iter()
            .filter(|(p, now)| {
                !self.known.contains(*p) || self.at.get(*p).is_some_and(|was| was != *now)
            })
            .map(|(p, _)| p.clone())
            .collect()
    }

    /// The files to tell at the stop, with the files SEEN then.
    pub fn at_stop(&self, seen: &Seen) -> Vec<PathBuf> {
        seen.keys()
            .filter(|p| self.open.contains(*p) || (self.background && !self.known.contains(*p)))
            .cloned()
            .collect()
    }

    /// The files SEEN were looked at and TOLD were told; STOP: at the stop, which tells a file once.
    pub fn took(&mut self, seen: Seen, told: &[PathBuf], stop: bool) {
        self.known.extend(seen.keys().cloned());
        if stop {
            self.open.clear();
        } else {
            self.open.extend(told.iter().cloned());
            self.open.retain(|p| seen.contains_key(p));
        }
        self.at = seen;
    }
}

/// FILES without those that git brought: a file that git tracks, that is not changed, and that no commit made since
/// SINCE holds (a checkout, a merge or a pull wrote it).
pub fn without_git_writes(
    b: &saman::Blocking,
    all: &[Folders],
    since: u64,
    files: Vec<PathBuf>,
) -> Vec<PathBuf> {
    if files.is_empty() {
        return files;
    }
    let mut brought = BTreeSet::new();
    let after = format!("--since=@{since}");
    for f in all {
        let ask = |first: &[&str]| -> String {
            let mut args = vec!["-c", "core.quotePath=false"];
            args.extend_from_slice(first);
            args.push("--");
            args.extend(f.folders.iter().map(String::as_str));
            git(b, &f.top, &args).unwrap_or_default()
        };
        let tracked = ask(&["ls-files"]);
        let changed = ask(&["status", "--porcelain", "--untracked-files=no"]);
        let made = ask(&[
            "log",
            "--no-merges",
            &after,
            "--name-only",
            "--pretty=format:",
        ]);
        let ours: BTreeSet<&str> = changed
            .lines()
            .filter_map(|l| l.get(3..))
            .map(|l| l.rsplit(" -> ").next().unwrap_or(l))
            .chain(made.lines())
            .collect();
        brought.extend(
            tracked
                .lines()
                .filter(|p| !ours.contains(p))
                .map(|p| f.top.join(p)),
        );
    }
    files.into_iter().filter(|p| !brought.contains(p)).collect()
}

/// What the agent is told of FOUND, each file with the hub's reason.
pub fn words(found: &[(PathBuf, String)]) -> String {
    let lines: Vec<&str> = found.iter().map(|(_, why)| why.as_str()).collect();
    format!(
        "A command left a file in a folder that holds only records. {} Make the record now, then take the file away \
         yourself (drgnx deletes nothing). If the user wrote the file, leave it and say so.",
        lines.join(" ")
    )
}

/// Whether TEXT reads as a plan: numbered task headings, or three steps with check boxes.
pub fn reads_as_plan(text: &str) -> bool {
    let mut boxes = 0;
    for line in text.lines() {
        let line = line.trim_start();
        if line.starts_with("- [ ]") || line.starts_with("- [x]") {
            boxes += 1;
        }
        let head = line.trim_start_matches('#');
        if head.len() < line.len()
            && head
                .trim_start()
                .strip_prefix("Task ")
                .is_some_and(|n| n.starts_with(|c: char| c.is_ascii_digit()))
        {
            return true;
        }
    }
    boxes >= 3
}

/// The note for PROJECT when it keeps records as files and `agents.record-folders` names no folder.
pub fn unguarded(b: &saman::Blocking, project: &Path) -> Option<String> {
    let held: Vec<&str> = USUAL
        .iter()
        .copied()
        .filter(|d| {
            let all = [Folders {
                top: project.to_path_buf(),
                folders: vec![(*d).to_owned()],
            }];
            !look(b, &all).is_empty()
        })
        .collect();
    if held.is_empty() {
        return None;
    }
    let value: Vec<String> = held.iter().map(|d| format!("\"{d}\"")).collect();
    Some(format!(
        "records: {} has md files in {} and `agents.record-folders` is empty, so agents may write plans there: \
         `drgnx settings set agents.record-folders '[{}]' --level project-local --project {}`",
        project.display(),
        held.join(", "),
        value.join(", "),
        project.display()
    ))
}
