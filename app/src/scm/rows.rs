//! The rows of the Source Control view, from what the hub answered. No state and no drawing: the same data gives the
//! same rows, and the work is one pass over the data.

use runstav::methods::scm::{ChangeRow, LogRow};
use std::collections::BTreeSet;
use std::hash::{DefaultHasher, Hash, Hasher};

tafl::model! {
    /// One row of the view. KIND: `section`, `file`, `commit`, `branch`, `more`, `none`.
    pub struct ScmRow {
        pub id: u64,
        pub kind: String,
        /// Of a section and of a `more` row: `merge`, `staged`, `changes`, `graph`, `branches`. Of a file: its section.
        pub side: String,
        /// A file's path in the repository, a commit's id, a branch's name.
        pub path: String,
        pub name: String,
        /// The folder of a file, the refs of a commit.
        pub dir: String,
        /// Git's letter of a file.
        pub letter: String,
        /// The number of a section, the age of a commit.
        pub end: String,
        pub open: bool,
        /// The row waits for the user's word on a discard.
        pub asking: bool,
        /// The question that the row asks before text with git's conflict marks is staged; empty: none.
        pub marks: String,
        /// The branch that is checked out.
        pub current: bool,
    }
}

/// What the rows are made of.
#[derive(Default)]
pub struct Data {
    pub changes: Vec<ChangeRow>,
    /// How many files changed, also the ones not loaded.
    pub total: u64,
    /// How many of them have a staged side, as the hub counted over all of them.
    pub staged: u64,
    /// There is a page of changes that is not loaded.
    pub more_changes: bool,
    pub log: Vec<LogRow>,
    pub more_log: bool,
    /// The branches, when the user opened the list: name, current.
    pub branches: Option<Vec<(String, bool)>>,
    pub more_branches: bool,
    /// The sections that are folded.
    pub folded: BTreeSet<String>,
    /// The file (or the whole section) whose discard waits for the user's word: (side, path; path empty: all).
    pub asking: Option<(String, String)>,
    /// The file (or all) whose stage waits for the user's word: (side, path as `asking` has them, the question).
    pub marks: Option<(String, String, String)>,
}

fn row(kind: &str, side: &str, path: &str) -> ScmRow {
    let mut hash = DefaultHasher::new();
    (kind, side, path).hash(&mut hash);
    ScmRow {
        id: hash.finish(),
        kind: kind.to_owned(),
        side: side.to_owned(),
        path: path.to_owned(),
        name: String::new(),
        dir: String::new(),
        letter: String::new(),
        end: String::new(),
        open: true,
        asking: false,
        marks: String::new(),
        current: false,
    }
}

fn file(data: &Data, side: &str, change: &ChangeRow, letter: &str) -> ScmRow {
    let mut r = row("file", side, &change.path);
    let (dir, name) = change.path.rsplit_once('/').unwrap_or(("", &change.path));
    r.name = name.to_owned();
    r.dir = match &change.from {
        Some(from) => format!("{dir} \u{2190} {from}"),
        None => dir.to_owned(),
    };
    // a file git does not hold is `U`, as the Explorer marks it
    r.letter = if letter == "?" { "U" } else { letter }.to_owned();
    r.asking = data
        .asking
        .as_ref()
        .is_some_and(|(s, p)| s == side && *p == change.path);
    r.marks = question(data, side, &change.path);
    r
}

/// The question of the row at PATH of SIDE (empty PATH: its section); empty: none.
fn question(data: &Data, side: &str, path: &str) -> String {
    data.marks
        .as_ref()
        .filter(|(s, p, _)| s == side && p == path)
        .map(|(_, _, words)| words.clone())
        .unwrap_or_default()
}

/// A section's head, and its rows when it is open.
fn section(data: &Data, out: &mut Vec<ScmRow>, side: &str, title: &str, files: Vec<ScmRow>) {
    if files.is_empty() {
        return;
    }
    let mut head = row("section", side, "");
    head.name = title.to_owned();
    head.end = files.len().to_string();
    head.open = !data.folded.contains(side);
    head.asking = data
        .asking
        .as_ref()
        .is_some_and(|(s, p)| s == side && p.is_empty());
    head.marks = question(data, side, "");
    let open = head.open;
    out.push(head);
    if open {
        out.extend(files);
    }
}

/// How long ago THEN was at NOW (both in seconds), in the short form of a row's end.
pub fn age(now: i64, then: i64) -> String {
    let s = (now - then).max(0);
    match s {
        0..60 => "now".to_owned(),
        60..3600 => format!("{} m", s / 60),
        3600..86_400 => format!("{} h", s / 3600),
        86_400..31_536_000 => format!("{} d", s / 86_400),
        _ => format!("{} y", s / 31_536_000),
    }
}

/// The rows of DATA at NOW (seconds since the epoch).
pub fn plan(data: &Data, now: i64) -> Vec<ScmRow> {
    let mut out = Vec::new();
    if let Some(branches) = &data.branches {
        let mut head = row("section", "branches", "");
        head.name = "Branches".to_owned();
        out.push(head);
        out.extend(branches.iter().map(|(name, current)| {
            let mut r = row("branch", "branches", name);
            r.name = name.clone();
            r.current = *current;
            r
        }));
        if data.more_branches {
            let mut r = row("more", "branches", "");
            r.name = "Show more branches".to_owned();
            out.push(r);
        }
    }
    let (mut merge, mut staged, mut changes) = (Vec::new(), Vec::new(), Vec::new());
    for change in &data.changes {
        if change.conflict {
            merge.push(file(data, "merge", change, "C"));
            continue;
        }
        if let Some(letter) = &change.staged {
            staged.push(file(data, "staged", change, letter));
        }
        if let Some(letter) = &change.unstaged {
            changes.push(file(data, "changes", change, letter));
        }
    }
    section(data, &mut out, "merge", "Merge Changes", merge);
    section(data, &mut out, "staged", "Staged Changes", staged);
    section(data, &mut out, "changes", "Changes", changes);
    if data.more_changes {
        let mut r = row("more", "changes", "");
        let left = data.total.saturating_sub(data.changes.len() as u64);
        r.name = format!("Show more of the {left} other files");
        out.push(r);
    } else if data.total > data.changes.len() as u64 {
        let mut r = row("none", "changes", "");
        let left = data.total - data.changes.len() as u64;
        r.name = format!("{left} more files are not listed");
        out.push(r);
    }
    if data.total == 0 {
        let mut r = row("none", "changes", "");
        r.name = "No changes".to_owned();
        out.push(r);
    }
    if !data.log.is_empty() {
        let mut head = row("section", "graph", "");
        head.name = "Commits".to_owned();
        head.open = !data.folded.contains("graph");
        let open = head.open;
        out.push(head);
        if open {
            out.extend(data.log.iter().map(|c| {
                let mut r = row("commit", "graph", &c.sha);
                r.name = c.subject.clone();
                r.dir = c.refs.clone();
                r.end = age(now, c.time);
                r
            }));
            if data.more_log {
                let mut r = row("more", "graph", "");
                r.name = "Show more commits".to_owned();
                out.push(r);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(path: &str, staged: Option<&str>, unstaged: Option<&str>) -> ChangeRow {
        ChangeRow {
            path: path.to_owned(),
            staged: staged.map(str::to_owned),
            unstaged: unstaged.map(str::to_owned),
            ..ChangeRow::default()
        }
    }

    /// Proves: a file changed on both sides has a row in each section, a folded section keeps its count and no row, and
    /// only the asked row waits.
    #[test]
    fn the_sections_of_a_repository() {
        let mut data = Data {
            changes: vec![
                change("a/b.rs", Some("M"), Some("M")),
                change("new", None, Some("?")),
            ],
            total: 2,
            asking: Some(("changes".to_owned(), "a/b.rs".to_owned())),
            ..Data::default()
        };
        let words = |data: &Data| -> Vec<String> {
            let rows = plan(data, 0);
            rows.iter()
                .map(|r| {
                    format!(
                        "{} {} {}{}{}",
                        r.kind,
                        r.name,
                        r.letter,
                        r.end,
                        if r.asking { "?" } else { "" }
                    )
                })
                .collect()
        };
        assert_eq!(
            words(&data),
            [
                "section Staged Changes 1",
                "file b.rs M",
                "section Changes 2",
                "file b.rs M?",
                "file new U",
            ]
        );
        data.folded.insert("changes".to_owned());
        data.asking = None;
        assert_eq!(words(&data)[2..], ["section Changes 2".to_owned()]);
        let ids: BTreeSet<u64> = plan(&data, 0).iter().map(|r| r.id).collect();
        assert_eq!(ids.len(), 3, "each row has its own id");
    }

    /// Proves (large case): the rows of the largest page are one per file side and nothing more, and the rest of the
    /// files is one row.
    #[test]
    fn a_very_large_change_has_one_row_for_each_loaded_file() {
        let data = Data {
            changes: (0..5000)
                .map(|i| change(&format!("d/f{i}"), None, Some("M")))
                .collect(),
            total: 100_000,
            more_changes: true,
            ..Data::default()
        };
        let rows = plan(&data, 0);
        assert_eq!(rows.len(), 5000 + 2);
        assert_eq!(rows[5001].name, "Show more of the 95000 other files");
    }

    #[test]
    fn ages_are_short() {
        for (then, want) in [(100, "now"), (0, "2 m"), (-7200, "2 h"), (-200_000, "2 d")] {
            assert_eq!(age(120, then), want, "{then}");
        }
    }
}
