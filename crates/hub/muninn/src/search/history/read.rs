//! The commit reader (§11B, MP-27/28): the refs, the commits a ref move added, and each commit's message, files and
//! hunks, read with the trusted git (`draugr::git`, read only; [`super::super::scope::git`]). All of it blocks: callers
//! run it on a blocking thread.
//!
//! - **Refs held:** local branches and tags (a tag at the commit it names).
//! - **New commits:** `rev-list --ignore-missing NEW --not INDEXED_TIPS`, newest first.
//! - **A commit:** `log --no-walk=unsorted --cc -p --root --find-renames`, many at once. `--cc` gives a merge its
//!   conflict resolution only (the combined diff against both parents), and every other commit its plain diff. A merge's
//!   file list is its diff against the first parent (`diff-tree --name-status`).
//! - **Renames:** found for this read with the rename limit raised ([`RENAME_LIMIT`]).

use super::super::scope::{git, unquote};
use std::collections::HashSet;
use std::path::Path;

/// The rename limit of a commit read (`-l`): git's default (1000) leaves a wide move's renames as adds and deletes.
const RENAME_LIMIT: u32 = 20_000;
/// The most changed lines one hunk row keeps; a longer hunk is cut into rows of this many.
pub(super) const HUNK_LINES: usize = 40;
/// The longest file text read for its symbols (a larger file's symbols are not compared).
const SYMBOL_FILE_MAX: usize = 1 << 20;

/// One file a commit changed.
#[derive(Clone, Debug, Default)]
pub(super) struct RawFile {
    pub path: String,
    pub old_path: Option<String>,
    /// `A`, `M`, `D` or `R`.
    pub status: String,
    pub binary: bool,
    pub hunks: Vec<RawHunk>,
    /// The new side's numbers of the added lines, the old side's of the removed ones (plain diffs only).
    pub added: Vec<u32>,
    pub removed: Vec<u32>,
}

/// One hunk: its changed lines, prefixes kept, and the new side's lines they are at.
#[derive(Clone, Debug, Default)]
pub(super) struct RawHunk {
    pub line_start: u32,
    pub line_end: u32,
    pub lines: Vec<String>,
    /// It has an added line (its lines are the added ones'); else they are where it removed.
    pub added: bool,
}

/// One commit as git gives it.
#[derive(Clone, Debug, Default)]
pub(super) struct RawCommit {
    pub sha: String,
    pub parents: Vec<String>,
    pub time: i64,
    pub author: String,
    pub subject: String,
    pub body: String,
    pub files: Vec<RawFile>,
}

fn fail(e: impl std::fmt::Display) -> villa::Error {
    villa::Error::unavailable(format!("history: git: {e}"))
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// The refs the history holds: `(name, commit)` of every local branch and tag.
pub(super) fn refs(b2: &saman::Blocking, repo: &Path) -> villa::Result<Vec<(String, String)>> {
    let out = git(
        b2,
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)%00%(objectname)%00%(*objectname)",
            "refs/heads",
            "refs/tags",
        ],
    )
    .map_err(fail)?;
    let mut refs = Vec::new();
    for line in out.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
        let parts: Vec<&[u8]> = line.split(|b| *b == 0).collect();
        let (Some(name), Some(obj)) = (parts.first(), parts.get(1)) else {
            continue;
        };
        // an annotated tag: the commit it names
        let sha = parts.get(2).filter(|d| !d.is_empty()).unwrap_or(obj);
        refs.push((text(name), text(sha)));
    }
    Ok(refs)
}

/// The commits reachable from NEW and from none of OLD, newest first (a sha of OLD the repository lost is passed over).
pub(super) fn rev_list(
    b: &saman::Blocking,
    repo: &Path,
    new: &[String],
    old: &[String],
) -> villa::Result<Vec<String>> {
    if new.is_empty() {
        return Ok(Vec::new());
    }
    let mut args: Vec<&str> = vec!["rev-list", "--ignore-missing"];
    args.extend(new.iter().map(String::as_str));
    if !old.is_empty() {
        args.push("--not");
        args.extend(old.iter().map(String::as_str));
    }
    let out = git(b, repo, &args).map_err(fail)?;
    Ok(text(&out)
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect())
}

/// Every commit TIPS reach.
pub(super) fn reachable(
    b: &saman::Blocking,
    repo: &Path,
    tips: &[String],
) -> villa::Result<HashSet<String>> {
    Ok(rev_list(b, repo, tips, &[])?.into_iter().collect())
}

/// A file's name from a header (`--- a/x`, `rename to x`): the prefix taken off, git's quoting undone.
fn name(raw: &[u8], prefix: &[u8]) -> Option<String> {
    let n = unquote(raw)?;
    Some(text(n.strip_prefix(prefix).unwrap_or(&n)))
}

/// `diff --git a/X b/Y`'s new name (for a file with no `---`/`+++` lines: a pure rename, a mode change, a binary).
fn git_header_name(rest: &[u8]) -> Option<String> {
    if rest.starts_with(b"\"") {
        // `"a/x" "b/y"`: the second quoted name
        let end = rest[1..].iter().position(|b| *b == b'"')? + 2;
        return name(rest[end..].strip_prefix(b" ")?, b"b/");
    }
    let at = rest.windows(3).rposition(|w| w == b" b/")?;
    name(&rest[at + 1..], b"b/")
}

/// The numbers of a hunk header: the old side's start (the first `-a`) and the new side's (`+c`).
fn hunk_starts(line: &str) -> (u32, u32) {
    let mut old = 1;
    let mut new = 1;
    let mut seen_old = false;
    for part in line.split_whitespace().skip(1) {
        let n = |s: &str| s.split(',').next().and_then(|v| v.parse::<u32>().ok());
        if let Some(r) = part.strip_prefix('-')
            && !seen_old
        {
            old = n(r).unwrap_or(1);
            seen_old = true;
        } else if let Some(r) = part.strip_prefix('+') {
            new = n(r).unwrap_or(1);
            break;
        }
    }
    (old, new)
}

/// A commit's patch, as `log --cc -p` prints it, as files. COMBINED: a merge's combined diff (two prefix columns).
fn parse_patch(patch: &[u8], combined: bool) -> Vec<RawFile> {
    let mut files: Vec<RawFile> = Vec::new();
    let mut in_hunk = false;
    let (mut old_no, mut new_no) = (0u32, 0u32);
    let width = if combined { 2 } else { 1 };
    for raw in patch.split(|b| *b == b'\n') {
        if let Some(rest) = raw.strip_prefix(b"diff --git ") {
            in_hunk = false;
            files.push(RawFile {
                path: git_header_name(rest).unwrap_or_default(),
                status: "M".into(),
                ..RawFile::default()
            });
            continue;
        }
        if let Some(rest) = raw
            .strip_prefix(b"diff --cc ")
            .or_else(|| raw.strip_prefix(b"diff --combined "))
        {
            in_hunk = false;
            files.push(RawFile {
                path: name(rest, b"").unwrap_or_default(),
                status: "M".into(),
                ..RawFile::default()
            });
            continue;
        }
        let Some(f) = files.last_mut() else {
            continue;
        };
        if raw.starts_with(b"@@") {
            in_hunk = true;
            let (o, n) = hunk_starts(&text(raw));
            (old_no, new_no) = (o, n);
            f.hunks.push(RawHunk {
                line_start: n.max(1),
                line_end: n.max(1),
                lines: Vec::new(),
                added: false,
            });
            continue;
        }
        if in_hunk {
            if raw.is_empty() || raw.starts_with(b"\\") {
                continue;
            }
            let prefix = &raw[..width.min(raw.len())];
            let h = f.hunks.last_mut().expect("a hunk is open");
            if prefix.contains(&b'-') {
                // (combined: a parent's line the result does not have)
                h.lines.push(text(raw));
                if !combined {
                    f.removed.push(old_no);
                    old_no += 1;
                }
            } else if prefix.contains(&b'+') {
                if !h.added {
                    (h.line_start, h.line_end, h.added) = (new_no, new_no, true);
                }
                h.line_end = new_no;
                h.lines.push(text(raw));
                f.added.push(new_no);
                new_no += 1;
            } else {
                old_no += 1;
                new_no += 1;
            }
            continue;
        }
        if raw.starts_with(b"new file mode") {
            f.status = "A".into();
        } else if raw.starts_with(b"deleted file mode") {
            f.status = "D".into();
        } else if let Some(r) = raw.strip_prefix(b"rename from ") {
            f.old_path = name(r, b"");
            f.status = "R".into();
        } else if let Some(r) = raw.strip_prefix(b"rename to ") {
            if let Some(n) = name(r, b"") {
                f.path = n;
            }
        } else if let Some(r) = raw.strip_prefix(b"+++ ") {
            if let Some(n) = name(r, b"b/") {
                f.path = n;
            }
        } else if let Some(r) = raw.strip_prefix(b"--- ") {
            // a deleted file's name is on the old side
            if f.status == "D"
                && let Some(n) = name(r, b"a/")
            {
                f.path = n;
            }
        } else if raw.starts_with(b"Binary files ") || raw.starts_with(b"GIT binary patch") {
            f.binary = true;
        }
    }
    files.retain(|f| !f.path.is_empty());
    files
}

/// A merge's file list: its diff against its first parent, renames found.
fn first_parent_files(b2: &saman::Blocking, repo: &Path, sha: &str) -> villa::Result<Vec<RawFile>> {
    let parent = format!("{sha}^1");
    let limit = format!("-l{RENAME_LIMIT}");
    let out = git(
        b2,
        repo,
        &[
            "diff-tree",
            "-r",
            "-z",
            "--name-status",
            "--find-renames",
            limit.as_str(),
            parent.as_str(),
            sha,
        ],
    )
    .map_err(fail)?;
    let fields: Vec<&[u8]> = out.split(|b| *b == 0).collect();
    let mut files = Vec::new();
    let mut i = 0;
    while i < fields.len() {
        let st = text(fields[i]);
        if st.is_empty() {
            i += 1;
            continue;
        }
        let kind = st.chars().next().unwrap_or('M');
        if matches!(kind, 'R' | 'C') && i + 2 < fields.len() {
            files.push(RawFile {
                path: text(fields[i + 2]),
                old_path: (kind == 'R').then(|| text(fields[i + 1])),
                status: if kind == 'R' { "R" } else { "A" }.into(),
                ..RawFile::default()
            });
            i += 3;
        } else if i + 1 < fields.len() {
            files.push(RawFile {
                path: text(fields[i + 1]),
                status: match kind {
                    'A' | 'D' => kind.to_string(),
                    _ => "M".into(),
                },
                ..RawFile::default()
            });
            i += 2;
        } else {
            break;
        }
    }
    Ok(files)
}

/// The commits SHAS (full shas), in that order, each with its files and hunks.
pub(super) fn commits(
    b2: &saman::Blocking,
    repo: &Path,
    shas: &[String],
) -> villa::Result<Vec<RawCommit>> {
    if shas.is_empty() {
        return Ok(Vec::new());
    }
    let limit = format!("-l{RENAME_LIMIT}");
    let mut args: Vec<&str> = vec![
        "log",
        "--no-walk=unsorted",
        "--cc",
        "-p",
        "--root",
        "--find-renames",
        limit.as_str(),
        "--no-color",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "--format=%x00%x01%H%x00%P%x00%at%x00%an%x00%s%x00%b%x00",
    ];
    args.extend(shas.iter().map(String::as_str));
    let out = git(b2, repo, &args).map_err(fail)?;
    let mut commits = Vec::new();
    for rec in split_on(&out, b"\x00\x01")
        .into_iter()
        .filter(|r| !r.is_empty())
    {
        let mut parts = rec.splitn(7, |b| *b == 0);
        let mut field = || parts.next().map(text).unwrap_or_default();
        let (sha, parents, time, author, subject, body) =
            (field(), field(), field(), field(), field(), field());
        let patch = parts.next().unwrap_or(&[]);
        let parents: Vec<String> = parents.split_whitespace().map(str::to_owned).collect();
        let merge = parents.len() > 1;
        let mut files = parse_patch(patch, merge);
        if merge {
            // the file list against the first parent; the hunks are the resolution's
            let mut list = first_parent_files(b2, repo, &sha)?;
            for f in &mut list {
                if let Some(h) = files.iter_mut().find(|x| x.path == f.path) {
                    f.hunks = std::mem::take(&mut h.hunks);
                }
            }
            files = list;
        }
        commits.push(RawCommit {
            sha,
            parents,
            time: time.trim().parse().unwrap_or(0),
            author,
            subject,
            body: body.trim().to_string(),
            files,
        });
    }
    Ok(commits)
}

/// The text of PATH at REV, or none (no such file, a file too large, a read that failed).
pub(super) fn show(b: &saman::Blocking, repo: &Path, rev: &str, path: &str) -> Option<String> {
    let spec = format!("{rev}:{path}");
    let out = git(b, repo, &["cat-file", "blob", spec.as_str()]).ok()?;
    (out.len() <= SYMBOL_FILE_MAX).then(|| text(&out))
}

/// `git log -L :NAME:FILE`: the commits that changed NAME's lines, newest first, at most CAP.
pub(super) fn line_log(
    b: &saman::Blocking,
    repo: &Path,
    name: &str,
    file: &str,
    cap: usize,
) -> villa::Result<Vec<String>> {
    let range = format!(":{name}:{file}");
    let max = format!("--max-count={cap}");
    let out = git(
        b,
        repo,
        &[
            "log",
            "-L",
            range.as_str(),
            "-s",
            "--format=%x00%H",
            max.as_str(),
        ],
    )
    .map_err(fail)?;
    Ok(text(&out)
        .lines()
        .filter_map(|l| l.strip_prefix('\0'))
        .map(str::to_owned)
        .take(cap)
        .collect())
}

/// BYTES split at every SEP.
fn split_on<'a>(bytes: &'a [u8], sep: &[u8]) -> Vec<&'a [u8]> {
    let mut out = Vec::new();
    let (mut start, mut i) = (0, 0);
    while i + sep.len() <= bytes.len() {
        if &bytes[i..i + sep.len()] == sep {
            out.push(&bytes[start..i]);
            i += sep.len();
            start = i;
        } else {
            i += 1;
        }
    }
    out.push(&bytes[start..]);
    out
}
