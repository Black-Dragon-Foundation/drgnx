//! The records' folder, and which files a relative path of a record of the whole org can mean: the one rule, for the
//! judgement of the deny list ([`crate::kept`]) and for the memories about code (`muninn::anchored`).
//!
//! The records' folder is the folder whose `kb/` and `docs/` hold the mirrors. A relative path means a file below it:
//! the folder's own file of that path, else that of a repository directly below it.

use std::path::{Component, Path, PathBuf};

use crate::store::{CoordError, Tx};

/// The records' folders that the mirror files MIRRORS stand in: the folder above the `kb/` or `docs/` of each, in the
/// order of the files, each once.
pub fn of_mirrors(mirrors: &[PathBuf]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for mirror in mirrors {
        let folder = mirror
            .ancestors()
            .find(|a| a.file_name().is_some_and(|n| n == "kb" || n == "docs"))
            .and_then(Path::parent);
        if let Some(folder) = folder
            && !out.iter().any(|known| known == folder)
        {
            out.push(folder.to_path_buf());
        }
    }
    out
}

/// [`of_mirrors`] of the mirrors that are not detached, from the store.
pub fn live(c: &Tx) -> Result<Vec<PathBuf>, CoordError> {
    let mut st = c.prepare("select path from mirror where state != 'detached' order by path")?;
    let paths = st
        .query_map([], |r| r.get::<_, String>(0).map(PathBuf::from))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(of_mirrors(&paths))
}

/// The repositories directly below RECORDS, in name order; none when the folder cannot be read.
pub fn repos(b: &saman::Blocking, records: &Path) -> Option<Vec<PathBuf>> {
    let mut out: Vec<PathBuf> = eitri::fs::read_dir(b, records)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| eitri::fs::present(b, p.join(".git")))
        .collect();
    out.sort();
    Some(out)
}

/// Every file that the path REL below RECORDS can mean, each with the folder it is taken below: RECORDS' own first,
/// then that of each of REPOS. None for a path that is not made of plain names: it has no place.
pub fn meanings<'a>(
    records: &'a Path,
    repos: &'a [PathBuf],
    rel: &'a Path,
) -> Option<impl Iterator<Item = (&'a Path, PathBuf)>> {
    rel.components()
        .all(|c| matches!(c, Component::Normal(_)))
        .then(|| {
            std::iter::once(records)
                .chain(repos.iter().map(PathBuf::as_path))
                .map(move |base| (base, base.join(rel)))
        })
}
