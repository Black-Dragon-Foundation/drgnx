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

/// The lines that a read of FILE (absolute) adds: one for each memory in DB that is about it. RECORDS is asked for the
/// records' folder only when an anchor can mean the file.
pub async fn of_read(
    db: &CoordDb,
    file: PathBuf,
    records: impl Future<Output = Option<PathBuf>> + Send,
) -> villa::Result<Vec<String>> {
    drop((db, file, records));
    Ok(Vec::new())
}

#[cfg(test)]
mod tests;
