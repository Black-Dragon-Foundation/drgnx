//! Git marks of a listing: a repository's status as its branch and a mark per changed path, and each entry's mark from
//! it.

use runstav::methods::explorer::{Head, ListEntry, Mark};
use runstav::methods::scm::ChangeRow;
use runstav::path_text;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::Duration;

/// More ignored paths than this are all left out (a `node_modules` tree is not a mark each).
const IGNORED_LIMIT: usize = 20_000;

/// How many changed files a status holds for Source Control; past it they are only counted.
const CHANGES_MAX: usize = 10_000;

/// A repository's status.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Status {
    /// The branch it is on, and how far that is from the one it follows. The commit only with no branch: on a branch, a
    /// commit that changes no mark and no count changes nothing that an editor shows.
    pub head: Head,
    /// Each changed path (relative to the repository, no trailing slash) with its mark.
    pub marks: BTreeMap<String, Mark>,
    /// The changed files as Source Control lists them, in git's order, at most [`CHANGES_MAX`] of TOTAL.
    pub changes: Vec<ChangeRow>,
    pub total: u64,
    /// The branch has an upstream.
    pub upstream: bool,
}

impl Status {
    /// One more changed file: PATH with git's letters XY.
    fn change(&mut self, path: &str, xy: &str, conflict: bool) {
        self.total += 1;
        if self.changes.len() >= CHANGES_MAX {
            return;
        }
        let side = |at: usize| {
            let letter = xy.get(at..=at).filter(|l| *l != "." && !conflict);
            letter.map(str::to_owned)
        };
        self.changes.push(ChangeRow {
            path: path.to_owned(),
            from: None,
            staged: side(0),
            unstaged: side(1),
            conflict,
        });
    }
}

fn xy(xy: &str) -> Mark {
    let (x, y) = (
        xy.as_bytes()[0],
        xy.as_bytes().get(1).copied().unwrap_or(b'.'),
    );
    if x == b'D' || y == b'D' {
        Mark::Deleted
    } else if x == b'A' {
        Mark::Added
    } else if x == b'R' {
        Mark::Renamed
    } else {
        Mark::Modified
    }
}

/// The path after N space-separated fields of ENTRY (a path may hold spaces).
fn after_fields(entry: &str, n: usize) -> Option<&str> {
    let mut rest = entry;
    for _ in 0..n {
        rest = &rest[rest.find(' ')? + 1..];
    }
    Some(rest)
}

/// How much of a commit's name is shown.
const SHA: usize = 7;

/// HEAD has what the RECORD `# branch.…` says; git says the commit before the branch. A checkout of a commit has no branch,
/// and a branch that follows none has no record of the counts.
fn branch(head: &mut Head, record: &str) {
    if let Some(commit) = record.strip_prefix("# branch.oid ") {
        head.commit = commit.get(..SHA).map(str::to_owned);
    } else if let Some(name) = record.strip_prefix("# branch.head ") {
        if name != "(detached)" {
            (head.branch, head.commit) = (Some(name.to_owned()), None);
        }
    } else if let Some(counts) = record.strip_prefix("# branch.ab +") {
        let counts = counts.split_once(" -");
        let read = |n: &str| n.parse().unwrap_or(0);
        (head.ahead, head.behind) = counts.map_or((0, 0), |(a, b)| (read(a), read(b)));
    }
}

/// Read `git status --porcelain=v2 --branch -z --ignored=matching` OUTPUT. A path keeps its bytes, as the listing's names do
/// ([`path_text`]).
pub(crate) fn parse(output: &[u8]) -> Status {
    let mut found = Status::default();
    let mut st = BTreeMap::new();
    let mut head = Head::default();
    let mut ignored: Vec<String> = Vec::new();
    let mut renamed = false;
    for record in output.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        // the fields before the path are ASCII, so they read as they did
        let e = path_text::encode(OsStr::from_bytes(record));
        if std::mem::take(&mut renamed) {
            // the original path of the rename before
            if found.total as usize == found.changes.len()
                && let Some(change) = found.changes.last_mut()
            {
                change.from = Some(e);
            }
            continue;
        }
        match e.bytes().next() {
            // "1 XY sub mH mI mW hH hI path"
            Some(b'1') => {
                if let Some(p) = after_fields(&e, 8) {
                    st.insert(p.to_owned(), xy(&e[2..]));
                    found.change(p, &e[2..4], false);
                }
            }
            // "2 XY sub mH mI mW hH hI Xscore path", then the origin as a record of its own
            Some(b'2') => {
                if let Some(p) = after_fields(&e, 9) {
                    st.insert(p.to_owned(), xy(&e[2..]));
                    found.change(p, &e[2..4], false);
                }
                renamed = true;
            }
            // "u XY sub m1 m2 m3 mW h1 h2 h3 path"
            Some(b'u') => {
                if let Some(p) = after_fields(&e, 10) {
                    st.insert(p.to_owned(), Mark::Conflict);
                    found.change(p, "", true);
                }
            }
            Some(b'?') => {
                let path = e[2..].trim_end_matches('/');
                st.insert(path.to_owned(), Mark::Untracked);
                found.change(path, ".?", false);
            }
            Some(b'#') => {
                found.upstream |= e.starts_with("# branch.upstream ");
                branch(&mut head, &String::from_utf8_lossy(record));
            }
            Some(b'!') => ignored.push(e[2..].trim_end_matches('/').to_owned()),
            _ => {}
        }
    }
    if ignored.len() <= IGNORED_LIMIT {
        st.extend(ignored.into_iter().map(|p| (p, Mark::Ignored)));
    }
    Status {
        head,
        marks: st,
        ..found
    }
}

/// ROOT's git status, read now on the caller's thread with the trusted, read-only git (it writes no index, runs no
/// hook and no fsmonitor program); git's complaint when it cannot.
pub(crate) fn read(b: &saman::Blocking, root: &Path) -> villa::Result<Status> {
    let out = stofn::git::git(
        b,
        root,
        stofn::git::As::Reader,
        &[
            "status",
            "--porcelain=v2",
            "--branch",
            "-z",
            "--ignored=matching",
            "--untracked-files=normal",
        ],
        None,
        Some(Duration::from_secs(10)),
        None,
    )?;
    Ok(parse(&out))
}

/// The mark that what the folder REL holds takes from REL or a folder above it that is ignored or untracked as a whole.
fn inherited(status: &Status, rel: &str) -> Option<Mark> {
    rel.match_indices('/')
        .map(|(i, _)| &rel[..i])
        .chain((!rel.is_empty()).then_some(rel))
        .find_map(|p| match status.marks.get(p) {
            Some(m @ (Mark::Ignored | Mark::Untracked)) => Some(*m),
            _ => None,
        })
}

/// What the mark MARK of a path gives the folder that holds it.
fn rolled(mark: Mark) -> Option<Mark> {
    match mark {
        Mark::Ignored => None,
        Mark::Untracked => Some(Mark::Added),
        m => Some(m),
    }
}

/// The strongest mark inside the folder DIR that is not ignored.
fn inside(status: &Status, dir: &str) -> Option<Mark> {
    let prefix = format!("{dir}/");
    status
        .marks
        .range(prefix.clone()..)
        .take_while(|(path, _)| path.starts_with(&prefix))
        .filter_map(|(_, m)| rolled(*m))
        .max()
}

/// The paths whose mark is not the same in BEFORE and AFTER.
pub(crate) fn changed<'a>(before: &'a Status, after: &'a Status) -> Vec<&'a str> {
    let other = |a: &'a Status, b: &'a Status| {
        a.marks
            .iter()
            .filter(|(path, m)| b.marks.get(*path) != Some(*m))
            .map(|(path, _)| path.as_str())
    };
    let mut paths: Vec<&str> = other(before, after).chain(other(after, before)).collect();
    paths.sort_unstable();
    paths.dedup();
    paths
}

/// Whether the marks of a listing of the folder REL (from the repository's top; the top itself: empty) are not the same
/// with AFTER as with BEFORE, whose marks differ at the paths CHANGED.
pub(crate) fn shows_other(before: &Status, after: &Status, changed: &[&str], rel: &str) -> bool {
    let above = inherited(after, rel);
    if inherited(before, rel) != above {
        return true;
    }
    // an ignored or untracked folder gives its mark to all it holds, whatever is inside
    if above.is_some() {
        return false;
    }
    let prefix = if rel.is_empty() {
        String::new()
    } else {
        format!("{rel}/")
    };
    let mut seen = BTreeSet::new();
    changed
        .iter()
        .filter_map(|path| path.strip_prefix(&prefix))
        .any(|below| match below.split_once('/') {
            None => true,
            Some((child, _)) => {
                seen.insert(child) && {
                    let dir = format!("{prefix}{child}");
                    inside(before, &dir) != inside(after, &dir)
                }
            }
        })
}

/// Each folder of SHOWN → the strongest mark inside it that is not ignored, `Added` for one holding untracked files.
fn rollup(status: &Status, shown: &BTreeSet<String>) -> BTreeMap<String, Mark> {
    let mut out: BTreeMap<String, Mark> = BTreeMap::new();
    for (path, mark) in &status.marks {
        let Some(mark) = rolled(*mark) else {
            continue;
        };
        let mut end = 0;
        while let Some(i) = path[end..].find('/') {
            end += i;
            let dir = &path[..end];
            if shown.contains(dir) {
                let slot = out.entry(dir.to_owned()).or_insert(mark);
                if mark > *slot {
                    *slot = mark;
                }
            }
            end += 1;
        }
    }
    out
}

/// ENTRIES, the entries of folder DIR, with their marks from STATUS, the status of the repository REPO. A file takes
/// its own mark; a folder its own when it is ignored or untracked, else the strongest mark inside it; what an ignored or
/// untracked folder above holds takes that folder's mark. A folder that is a repository of its own (it holds a `.git`)
/// is that repository's to mark, and a folder outside REPO has none.
pub(crate) fn mark(
    b: &saman::Blocking,
    entries: &mut [ListEntry],
    dir: &Path,
    repo: &Path,
    status: &Status,
) {
    let Ok(rel) = dir.strip_prefix(repo) else {
        return;
    };
    let rel = path_text::encode(rel);
    let at = |name: &str| {
        if rel.is_empty() {
            name.to_owned()
        } else {
            format!("{rel}/{name}")
        }
    };
    let shown: BTreeSet<String> = entries
        .iter()
        .filter(|e| e.folder)
        .map(|e| at(&e.name))
        .collect();
    let folders = rollup(status, &shown);
    let inherited = inherited(status, &rel);
    for e in entries.iter_mut() {
        let path = at(&e.name);
        if e.folder && eitri::fs::present(b, dir.join(path_text::decode(&e.name)).join(".git")) {
            continue;
        }
        let own = if e.folder {
            status
                .marks
                .get(&path)
                .filter(|m| matches!(m, Mark::Ignored | Mark::Untracked))
                .or_else(|| folders.get(&path))
        } else {
            status.marks.get(&path)
        };
        e.git = inherited.or(own.copied());
    }
}
