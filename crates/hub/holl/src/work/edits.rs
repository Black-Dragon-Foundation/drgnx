//! An agent's edited files, with counts and hunks, from the streams.
//!
//! `work/files`, `work/hunks` and `work/file-at` read the streams of the session's worktree branch (`streams::work`): the
//! session's own takes against the text now, and the base commit's files. The agent's folder is never asked. Text files
//! only: whole-file versions (binary, large, generated, locks) are not in the streams, so they are not listed.
//! The buffer view's gutter and the three-way projection still read the step snapshots ([`changed_lines`],
//! [`base_of`]).

use crate::dispatch::Caller;
use crate::front::Front;
use laekr::snapshot::{self, FileCount};
use laekr::streams::{Service, work as sw};
use norn::read::steps as table;
use runstav::methods::work::{
    EditedFile, EditedFiles, EditedFilesList, FileAt, FileAtParams, Hunks, HunksParams,
};
use runstav::wire::Error;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// PATH's bytes in TREE.
pub fn file_blob(
    b: &saman::Blocking,
    root: &Path,
    worktree: &Path,
    tree: &str,
    path: &str,
) -> villa::Result<Vec<u8>> {
    check_path(path).map_err(|e| villa::Error::invalid(e.to_string()))?;
    snapshot::blob(b, root, worktree, tree, path)
}

/// A path inside the worktree: relative, no `..`, no NUL.
fn check_path(path: &str) -> Result<(), String> {
    let bad = path.is_empty()
        || path.contains('\0')
        || path.starts_with('/')
        || path.split('/').any(|c| c == ".." || c == ".");
    if bad {
        return Err(format!("{path:?} is not a path inside the worktree"));
    }
    Ok(())
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64, padded.
fn base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= c.len() {
                out.push(B64[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn fail(message: impl ToString) -> Error {
    crate::runner::invalid(message)
}

/// Where a session's snapshots are: the shadow repositories' root, its worktree, its base tree and its snapshots
/// (step `seq`, tree), oldest first.
struct Ground {
    root: PathBuf,
    worktree: PathBuf,
    base: String,
    snaps: Vec<(u64, String)>,
    /// The hub's time of the latest snapshot's step (its end, else its start).
    last_at: Option<f64>,
}

async fn ground(f: &Front, session: &str) -> Result<Ground, Error> {
    let worktree = f
        .core
        .agents
        .worktree(session)
        .ok_or_else(|| fail(format!("no session {session}")))?;
    let root = f
        .dirs
        .get()
        .ok_or_else(|| fail("the hub keeps no snapshots here"))?
        .hub
        .join("checkpoints");
    let (wt, sid) = (
        worktree.to_string_lossy().into_owned(),
        format!("session:{session}"),
    );
    let (base, steps) = f
        .writer
        .db
        .read(move |c| {
            Ok((
                norn::read::work::base(c, &wt)?.and_then(|b| b.base_tree),
                table::for_session(c, &sid, 0)?,
            ))
        })
        .await
        .map_err(|e| fail(e.to_string()))?;
    let base = base.ok_or_else(|| fail(format!("session {session} has no base snapshot")))?;
    let last_at = steps
        .iter()
        .rev()
        .find(|s| s.snapshot.is_some())
        .map(|s| s.end.unwrap_or(s.start));
    let snaps = steps
        .into_iter()
        .filter_map(|s| Some((s.seq as u64, s.snapshot?)))
        .collect();
    Ok(Ground {
        root,
        worktree,
        base,
        snaps,
        last_at,
    })
}

/// What the streams say the session's agent changed against its branch's base: the base commit and the files.
pub struct Changed {
    pub base: String,
    pub files: Vec<FileCount>,
}

/// Where a session's edits are: the streams, its worktree's branch (none: the folder follows no branch) and its base commit.
struct Where {
    svc: Arc<Service>,
    branch: Option<spor::RepoBranch>,
    root: PathBuf,
    base: Option<String>,
}

async fn where_of(f: &Front, session: &str) -> Result<Where, Error> {
    let root = f
        .core
        .agents
        .worktree(session)
        .ok_or_else(|| fail(format!("no session {session}")))?;
    let svc = laekr::streams::service_of(f).ok_or_else(|| fail("the streams are not started"))?;
    let branch = svc.repo_branch_at(&root).await;
    let wt = root.to_string_lossy().into_owned();
    let row = f
        .writer
        .db
        .read(move |c| norn::read::work::base(c, &wt))
        .await
        .map_err(|e| fail(e.to_string()))?;
    let base = match row.and_then(|b| b.base_commit) {
        Some(b) => Some(b),
        None => {
            let r = root.clone();
            crate::clock::blocking(move |b| snapshot::head_of(b, &r))
                .await
                .ok()
                .flatten()
        }
    };
    Ok(Where {
        svc,
        branch,
        root,
        base,
    })
}

/// The git folder of the checkout at ROOT: its `.git`, or the folder a linked worktree's `.git` file names.
fn git_dir_of(b: &saman::Blocking, root: &Path) -> PathBuf {
    let dot = root.join(".git");
    match eitri::fs::read_to_string(b, &dot) {
        Ok(text) => text
            .trim()
            .strip_prefix("gitdir: ")
            .map_or(dot, |p| root.join(p)),
        Err(_) => dot,
    }
}

/// The base commit's text of each of PATHS (none where the base lacks the file or holds no text).
async fn base_texts(w: &Where, paths: Vec<String>) -> BTreeMap<String, Option<String>> {
    let (root, base) = (w.root.clone(), w.base.clone());
    crate::clock::blocking(move |b| {
        let gd = git_dir_of(b, &root);
        paths
            .into_iter()
            .map(|p| {
                let text = base
                    .as_deref()
                    .and_then(|rev| laekr::git_actions::blob::text_at(b, &gd, &root, rev, &p))
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
                (p, text)
            })
            .collect()
    })
    .await
    .unwrap_or_default()
}

fn counted(edits: Vec<sw::Edit>) -> Vec<FileCount> {
    edits
        .into_iter()
        .map(|c| FileCount {
            path: c.path,
            plus: c.plus,
            minus: c.minus,
            untracked: c.untracked,
        })
        .collect()
}

/// The session's changed files now, for the map's `Changed` fact: what its tree holds against the base (the clash and
/// merge rules read the tree, whoever wrote it).
pub async fn changed(f: &Front, session: &str) -> Result<Option<Changed>, Error> {
    let w = where_of(f, session).await?;
    let Some(branch) = w.branch.clone() else {
        return Ok(None);
    };
    let b2 = branch.clone();
    let paths = w
        .svc
        .call(move |b, st| sw::paths_of(b, st, &b2))
        .await
        .map_err(|e| fail(e.to_string()))?
        .map_err(fail)?;
    let texts = base_texts(&w, paths).await;
    let files = w
        .svc
        .call(move |b, st| sw::branch_edits(b, st, &branch, &|p| texts.get(p).cloned().flatten()))
        .await
        .map_err(|e| fail(e.to_string()))?
        .map_err(fail)?;
    Ok(Some(Changed {
        base: w.base.unwrap_or_default(),
        files: counted(files),
    }))
}

/// The files the session's agent edited, for the lists you act on (`work/files`: the panel's ledger, the review): its own
/// takes against the text now, so your uncommitted and untracked files and your typing are never listed.
pub async fn edited(f: &Front, session: &str) -> Result<Option<Changed>, Error> {
    let w = where_of(f, session).await?;
    let Some(branch) = w.branch.clone() else {
        return Ok(None);
    };
    let sid = session.to_owned();
    let mut files = w
        .svc
        .call(move |b, st| sw::own_edits(b, st, &branch, &sid, &|_| true))
        .await
        .map_err(|e| fail(e.to_string()))?
        .map_err(fail)?;
    let texts = base_texts(&w, files.iter().map(|e| e.path.clone()).collect()).await;
    for e in &mut files {
        e.untracked = texts.get(&e.path).is_none_or(Option::is_none);
    }
    Ok(Some(Changed {
        base: w.base.unwrap_or_default(),
        files: counted(files),
    }))
}

/// Whether SESSION works in a tree it shares with you (its branch's streams hold text that is not its own).
pub async fn shared(f: &Front, session: &str) -> Result<bool, Error> {
    let w = where_of(f, session).await?;
    let Some(branch) = w.branch else {
        return Ok(false);
    };
    let sid = session.to_owned();
    w.svc
        .call(move |b, st| sw::shared(b, st, &branch, &sid))
        .await
        .map_err(|e| fail(e.to_string()))?
        .map_err(fail)
}

/// `work/files`.
pub async fn files(f: &Front, _: &Caller, p: EditedFiles) -> Result<EditedFilesList, Error> {
    let scope = format!("work/files|{}", p.session.as_str());
    let page = runstav::page::Page::resolve(
        p.limit,
        p.cursor.as_ref(),
        runstav::methods::work::WORK_DEFAULT_LIMIT,
        runstav::methods::work::WORK_MAX_LIMIT,
        &scope,
    )?;
    let files: Vec<EditedFile> = edited(f, p.session.as_str())
        .await?
        .map(|c| c.files)
        .unwrap_or_default()
        .into_iter()
        .map(|c| EditedFile {
            path: c.path,
            plus: c.plus,
            minus: c.minus,
            untracked: c.untracked,
            read_at: None,
        })
        .collect();
    // the files are in path order: a file is named by its place in it, and a path may be longer than a cursor key allows
    let (files, info) = runstav::page::page_offset(files, &page, &scope)?;
    Ok(EditedFilesList {
        files,
        next: info.next,
        remaining: info.remaining,
    })
}

/// One hunk of one of a session's edit records, with the cause the record carries (hunk provenance).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordHunk {
    pub op: i64,
    pub path: String,
    pub index: usize,
    pub start_line: u32,
    pub end_line: u32,
    /// Some of it is still in the file.
    pub live: bool,
    pub decision: Option<String>,
}

/// SESSION's edit records' hunks on its branch, each with its record's cause.
pub async fn record_hunks(f: &Front, session: &str) -> Result<Vec<RecordHunk>, Error> {
    let w = where_of(f, session).await?;
    let Some(branch) = w.branch else {
        return Ok(Vec::new());
    };
    let sid = session.to_owned();
    let listed = w
        .svc
        .call(move |b, st| laekr::streams::views::hunks_of(b, st, &branch, None, Some(&sid)))
        .await
        .map_err(|e| fail(e.to_string()))?
        .map_err(|e| fail(e.to_string()))?;
    let cut = |v: i64| u32::try_from(v).unwrap_or(u32::MAX);
    Ok(listed
        .into_iter()
        .map(|h| RecordHunk {
            op: h.op,
            live: h.state != runstav::methods::history::HunkState::Undone,
            decision: h.cause.decision,
            path: h.path,
            index: usize::try_from(h.index).unwrap_or(0),
            start_line: cut(h.start_line),
            end_line: cut(h.end_line),
        })
        .collect())
}

/// `work/hunks`.
pub async fn hunks(f: &Front, _: &Caller, p: HunksParams) -> Result<Hunks, Error> {
    let diff = diff_of(f, p.session.as_str(), &p.path.into_inner()).await?;
    Ok(Hunks { diff })
}

/// The unified diff of PATH (relative to SESSION's worktree): the session's own hunks, your lines around them as context.
pub async fn diff_of(f: &Front, session: &str, path: &str) -> Result<String, Error> {
    let path = path.to_owned();
    check_path(&path).map_err(fail)?;
    let w = where_of(f, session).await?;
    let Some(branch) = w.branch else {
        return Ok(String::new());
    };
    let sid = session.to_owned();
    w.svc
        .call(move |b, st| sw::own_diff(b, st, &branch, &sid, &path))
        .await
        .map_err(|e| fail(e.to_string()))?
        .map_err(|e| fail(e.to_string()))
}

/// Where session SESSION's base is: the shadow repositories' root, its worktree and its base tree (read a file of it
/// with [`file_blob`]).
pub async fn base_of(f: &Front, session: &str) -> Result<(PathBuf, PathBuf, String), Error> {
    let g = ground(f, session).await?;
    Ok((g.root, g.worktree, g.base))
}

/// The lines of one file its latest step snapshot changed against the base, on the snapshot's text.
pub struct ChangedLines {
    /// The snapshot's step.
    pub seq: u64,
    /// The hub's time of that step.
    pub at: Option<f64>,
    /// (first, last), 1-based.
    pub ranges: Vec<(u32, u32)>,
}

/// The lines PATH (relative to session SESSION's worktree) changed in its latest step snapshot against the base (the
/// buffer view's gutter, the interim before the edit history); none before the first snapshot, or when it changed
/// nothing there.
pub async fn changed_lines(
    f: &Front,
    session: &str,
    path: &str,
) -> Result<Option<ChangedLines>, Error> {
    check_path(path).map_err(fail)?;
    let g = ground(f, session).await?;
    let Some((seq, tree)) = g.snaps.last().cloned() else {
        return Ok(None);
    };
    let (at, path) = (g.last_at, path.to_string());
    let diff = crate::clock::blocking(move |b| {
        snapshot::patch(b, &g.root, &g.worktree, &g.base, &tree, &path)
    })
    .await
    .map_err(|e| fail(e.to_string()))?
    .map_err(fail)?;
    let ranges = crate::editor::buffer_view::changed_ranges(&diff);
    Ok((!ranges.is_empty()).then_some(ChangedLines { seq, at, ranges }))
}

/// `work/file-at`.
pub async fn file_at(f: &Front, _: &Caller, p: FileAtParams) -> Result<FileAt, Error> {
    let path = p.path.into_inner();
    check_path(&path).map_err(fail)?;
    let w = where_of(f, p.session.as_str()).await?;
    let base = base_texts(&w, vec![path.clone()])
        .await
        .remove(&path)
        .flatten()
        .map(String::into_bytes);
    let (session, seq) = (p.session.as_str().to_owned(), p.seq);
    let found = match w.branch.clone() {
        Some(branch) => w
            .svc
            .call(move |b, st| sw::file_at(b, st, &branch, &session, &path, seq, &|| base.clone()))
            .await
            .map_err(|e| fail(e.to_string()))?
            .map_err(|e| fail(e.to_string()))?,
        None => base.map(|b| (b, 0)),
    };
    let (bytes, seq) = found.ok_or_else(|| fail("no such file at that step"))?;
    Ok(FileAt {
        bytes: base64(&bytes),
        seq,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use laekr::snapshot::{take, take_base};

    fn dirs(
        b: &saman::Blocking,
    ) -> (
        tempfile::TempDir,
        laekr::snapshot::Checkpoints,
        std::path::PathBuf,
    ) {
        let d = tempfile::tempdir().unwrap();
        let (root, wt) = (
            laekr::snapshot::Checkpoints::unguarded(d.path().join("cp")),
            d.path().join("wt"),
        );
        eitri::fs::create_dir_all(b, &wt).unwrap();
        (d, root, wt)
    }

    /// Pattern D: the diff of one file is its hunk against the base, and the worktree is not asked.
    #[test]
    fn hunks_of_one_file_against_the_base() {
        saman::entry(|b| {
            let (_d, root, wt) = dirs(b);
            eitri::fs::write(b, wt.join("a.txt"), "one\ntwo\n").unwrap();
            eitri::fs::write(b, wt.join("b.txt"), "x\n").unwrap();
            let base = take_base(b, &root, &wt, "k").unwrap();
            eitri::fs::write(b, wt.join("a.txt"), "one\n2\n").unwrap();
            eitri::fs::write(b, wt.join("b.txt"), "y\n").unwrap();
            let t = take(b, &root, &wt, "s1", 1, &[]).unwrap();
            eitri::fs::remove_dir_all(b, &wt).unwrap();
            let d = snapshot::patch(b, &root, &wt, &base, &t, "a.txt").unwrap();
            assert!(d.contains("-two\n+2\n"), "{d}");
            assert!(!d.contains("b.txt"), "{d}");
        })
        .unwrap();
    }

    /// Pattern D: the encoder pads as the standard does, and the path check refuses what leaves the worktree.
    #[test]
    fn base64_and_paths() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(&[0, 159, 146, 150, 10]), "AJ+Slgo=");
        for bad in ["", "/etc/passwd", "../x", "a/../b", "a/./b"] {
            assert!(check_path(bad).is_err(), "{bad}");
        }
        assert!(check_path("sub/new.txt").is_ok());
    }

    /// Pattern D: a file at a step is the bytes of that step's snapshot, not the worktree's now; a path the tree lacks
    /// is an error.
    #[test]
    fn file_at_a_step_is_the_snapshot_blob() {
        saman::entry(|b| {
            let (_d, root, wt) = dirs(b);
            eitri::fs::write(b, wt.join("a.bin"), [0u8, 159, 146, 150, 10]).unwrap();
            let t1 = take(b, &root, &wt, "s1", 1, &[]).unwrap();
            eitri::fs::write(b, wt.join("a.bin"), "later\n").unwrap();
            let t2 = take(b, &root, &wt, "s1", 2, &[]).unwrap();
            assert_eq!(
                file_blob(b, &root, &wt, &t1, "a.bin").unwrap(),
                [0u8, 159, 146, 150, 10]
            );
            assert_eq!(file_blob(b, &root, &wt, &t2, "a.bin").unwrap(), b"later\n");
            assert!(file_blob(b, &root, &wt, &t1, "missing.txt").is_err());
        })
        .unwrap();
    }
}
