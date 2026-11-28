//! Adoption (`docs/develop/records.md`, "Records and their views"): a plan, spec or decision record file becomes the
//! graph's records once, and from then on the file is a view of them.  Its text is read, parsed into fields
//! (`saga::record`), its status words mapped (`review` is `in-review`), and a file with any word that maps to no
//! status is refused whole, every problem named.  An adopted file's pieces carry `data.records.view`: the walker
//! imports it no more, the tracker's ready query takes its tasks, the view is rendered from the records
//! ([`super::render`]) and a hand edit reaches them through the watcher ([`super::watch`]).

use norn::store::CoordDb;
use saga::record::ParseProblem;
use std::path::{Path, PathBuf};

/// One file adopted: its head entity and how many pieces it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Adopted {
    pub path: PathBuf,
    pub entity: Option<String>,
    pub pieces: u64,
}

/// What an adoption did: the files adopted, and the problems of those it refused (a file with a problem is not
/// adopted).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AdoptReport {
    pub adopted: Vec<Adopted>,
    pub problems: Vec<ParseProblem>,
}

/// A view file: its path, the entity it shows (the head) and the digest of its last render.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewEntry {
    pub path: PathBuf,
    pub entity: String,
    pub last_render: Option<String>,
}

/// PATHS (plans, specs and decision records under ROOT, the org folder) adopted; DRY_RUN reads and reports, writes
/// nothing.
pub async fn adopt(
    _db: &CoordDb,
    _root: &Path,
    _paths: &[PathBuf],
    _dry_run: bool,
) -> villa::Result<AdoptReport> {
    Ok(AdoptReport::default())
}

/// Every view file the graph holds, by path.
pub async fn views(_db: &CoordDb) -> villa::Result<Vec<ViewEntry>> {
    Ok(Vec::new())
}

/// Whether the file at PATH is an adopted view.
pub async fn is_view(_db: &CoordDb, _path: &Path) -> villa::Result<bool> {
    Ok(false)
}

#[cfg(test)]
pub(crate) mod tests;
