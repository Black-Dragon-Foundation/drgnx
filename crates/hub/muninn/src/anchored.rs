//! Which file an anchor of a memory means, seen from the records' folder: the one rule, for the check that makes a memory
//! stale ([`crate::search`]) and for the lines that a read of a file adds ([`of_read`]). Plain: paths in, an answer out,
//! with no open project and no index.
//!
//! An anchor path is that of a file below the records' folder: the folder's own file, else that of the first repository
//! directly below it that has the path. So an anchor means one file, never each file of the same name.

use std::future::Future;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use norn::store::CoordDb;

/// Where an anchor's file is.
pub(crate) enum At {
    /// Below the checkout asked about, at this path.
    Here(String),
    /// Nowhere below the records' folder.
    Gone,
    /// In another checkout, or not to be told.
    Elsewhere,
}

/// The file of the anchor path REL below RECORDS, seen from the checkout at ROOT: RECORDS' own file, else that of the
/// first repository of REPOS that has it.
pub(crate) fn locate(
    b: &saman::Blocking,
    records: &Path,
    repos: &[PathBuf],
    root: &Path,
    rel: &str,
) -> At {
    if !Path::new(rel)
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
    {
        return At::Elsewhere;
    }
    for base in std::iter::once(records).chain(repos.iter().map(PathBuf::as_path)) {
        let at = base.join(rel);
        match eitri::fs::symlink_metadata(b, &at) {
            Ok(_) => {
                return at
                    .strip_prefix(root)
                    .ok()
                    .and_then(Path::to_str)
                    .map_or(At::Elsewhere, |p| At::Here(p.to_owned()));
            }
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            Err(_) => return At::Elsewhere,
        }
    }
    At::Gone
}

/// The repositories directly below RECORDS, in name order; none when the folder cannot be read.
pub(crate) fn repos(b: &saman::Blocking, records: &Path) -> Option<Vec<PathBuf>> {
    let mut out: Vec<PathBuf> = eitri::fs::read_dir(b, records)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| eitri::fs::present(b, p.join(".git")))
        .collect();
    out.sort();
    Some(out)
}

/// The main checkout of the repository that the checkout at DIR belongs to: DIR itself, or for a linked worktree the
/// folder of the repository's `.git`. None for a `.git` that tells neither.
fn main_checkout(b: &saman::Blocking, dir: &Path) -> Option<PathBuf> {
    let (git_dir, common) = stofn::gitdirs::git_dirs(b, dir)?;
    let git_dir = eitri::fs::canonicalize(b, &git_dir).ok()?;
    let main = if git_dir == common {
        dir
    } else if common.file_name().is_some_and(|n| n == ".git") {
        common.parent()?
    } else {
        return None;
    };
    eitri::fs::canonicalize(b, main).ok()
}

/// The checkout that PATH is in: PATH itself or the nearest folder above it with a `.git`.
fn checkout_of<'a>(b: &saman::Blocking, path: &'a Path) -> Option<&'a Path> {
    path.ancestors()
        .find(|a| eitri::fs::present(b, a.join(".git")))
}

/// The name of a repository's project: that of its main checkout's folder.
fn name_of(main: &Path) -> Option<String> {
    main.file_name().map(|n| n.to_string_lossy().into_owned())
}

/// The project that the folder DIR stands for: that of the repository around it, so a linked worktree stands for its
/// repository's project. None outside a repository.
pub fn project_of(b: &saman::Blocking, dir: &Path) -> Option<String> {
    name_of(&main_checkout(b, checkout_of(b, dir)?)?)
}

/// FILE as an anchor means it: its project, and the same file in the repository's main checkout (that of a file in no
/// repository is itself, with no project). None when the repository cannot be told.
fn place(b: &saman::Blocking, file: &Path) -> Option<(Option<String>, PathBuf)> {
    let Some(checkout) = checkout_of(b, file.parent()?) else {
        let dir = eitri::fs::canonicalize(b, file.parent()?).ok()?;
        return Some((None, dir.join(file.file_name()?)));
    };
    let main = main_checkout(b, checkout)?;
    let below = file.strip_prefix(checkout).ok()?;
    Some((name_of(&main), main.join(below)))
}

/// Of PATHS, those that mean FILE: the file of the path, seen from the records' folder RECORDS, is FILE itself.
fn meaning(
    b: &saman::Blocking,
    records: &Path,
    file: &Path,
    mut paths: Vec<String>,
) -> Vec<String> {
    let Ok(records) = eitri::fs::canonicalize(b, records) else {
        return Vec::new();
    };
    // a file outside the records' folder is meant by no anchor
    let Some(below) = file.strip_prefix(&records).ok().and_then(Path::to_str) else {
        return Vec::new();
    };
    let Some(repos) = repos(b, &records) else {
        return Vec::new();
    };
    paths.retain(
        |p| matches!(locate(b, &records, &repos, &records, p), At::Here(at) if at == below),
    );
    paths
}

/// The lines that a read of FILE (absolute) adds: one for each memory in DB that is about it. RECORDS is asked for the
/// records' folder only when an anchor can mean the file.
pub async fn of_read(
    db: &CoordDb,
    file: PathBuf,
    records: impl Future<Output = Option<PathBuf>> + Send,
) -> villa::Result<Vec<String>> {
    let placed = crate::clock::blocking(move |b| place(b, &file)).await?;
    let Some((project, file)) = placed else {
        return Ok(Vec::new());
    };
    let unread = |e: norn::store::CoordError| {
        villa::Error::unavailable(format!("the anchored memories are not read: {e}"))
    };
    let at = file.clone();
    let paths = db
        .read(move |c| Ok(norn::write::memory::anchors::ending(c, &at)?))
        .await
        .map_err(unread)?;
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let Some(records) = records.await else {
        return Ok(Vec::new());
    };
    let paths = crate::clock::blocking(move |b| meaning(b, &records, &file, paths)).await?;
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    db.read(move |c| {
        Ok(norn::write::memory::anchors::about(
            c,
            &paths,
            project.as_deref(),
        )?)
    })
    .await
    .map_err(unread)
}

#[cfg(test)]
mod tests;
