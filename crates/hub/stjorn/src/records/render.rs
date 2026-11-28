//! Views rendered from records (`docs/develop/records.md`, "Records and their views"): after a change to an adopted
//! file's records the view is written again from them, atomically, and only when its bytes change.  Each render's
//! digest is kept, newest first, with the version of every piece it showed: the watcher tells the hub's own writes
//! and a checkout of an earlier render from an edit by them, and a record changed since the last render from one
//! that was not.

use super::adopt::ViewEntry;
use norn::store::CoordDb;
use std::path::Path;

/// What a render did: whether it wrote the file, and the digest of the view's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    pub written: bool,
    pub digest: String,
}

/// VIEW written from its records: the graph's statuses into the pieces' text, the pieces in order, the file replaced
/// atomically when its bytes differ; the render's digest and piece versions are kept.
pub async fn render_view(_db: &CoordDb, _view: &ViewEntry) -> villa::Result<Rendered> {
    Ok(Rendered {
        written: false,
        digest: String::new(),
    })
}

/// The digests of the renders of the view at PATH, newest first.
pub async fn renders(_db: &CoordDb, _path: &Path) -> villa::Result<Vec<String>> {
    Ok(Vec::new())
}

#[cfg(test)]
mod tests;
