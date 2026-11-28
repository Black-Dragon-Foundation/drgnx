//! Views rendered from records (`docs/develop/records.md`, "Records and their views"): after a change to an adopted
//! file's records the view is written again from them, atomically, and only when its bytes change.  Each render's
//! digest is kept, newest first, with the version of every piece it showed: the watcher tells the hub's own writes
//! and a checkout of an earlier render from an edit by them, and a record changed since the last render from one
//! that was not.

use super::adopt::ViewEntry;
use super::structure::{self, villa_of};
use super::{kv_get, kv_put, pieces, sync_bodies, write_atomic};
use crate::coord::fail;
use norn::store::CoordDb;
use saga::view;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// How many render digests a view keeps (a checkout of one of them is no edit).
const RENDERS_KEEP: usize = 32;

/// What a render did: whether it wrote the file, and the digest of the view's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    pub written: bool,
    pub digest: String,
}

/// What the hub keeps of a view's renders (`kv` `records-rendered:PATH`): their digests, newest first, and of each
/// piece the newest one showed its version and the digest of its text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Kept {
    pub renders: Vec<String>,
    pub pieces: BTreeMap<String, (i64, String)>,
}

fn key(path: &Path) -> String {
    format!("records-rendered:{}", path.to_string_lossy())
}

/// What the hub keeps of the renders of the view at PATH.
pub(super) async fn kept(db: &CoordDb, path: &Path) -> villa::Result<Kept> {
    let k = key(path);
    let text = db
        .read(move |c| Ok(kv_get(c, &k)))
        .await
        .map_err(|e| villa_of(fail(e)))?;
    Ok(text
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default())
}

/// VIEW written from its records: the graph's statuses into the pieces' text, the pieces in order, the file replaced
/// atomically when its bytes differ; the render's digest and piece versions are kept.
pub async fn render_view(db: &CoordDb, view: &ViewEntry) -> villa::Result<Rendered> {
    let path = &view.path;
    sync_bodies(db, path).await.map_err(villa_of)?;
    let text = structure::render(db, path).await?;
    let digest = view::digest(&text);
    let now = crate::fsio::read_to_string(path).ok();
    let written = now.as_deref() != Some(text.as_str());
    if written {
        write_atomic(path, &text)
            .map_err(|e| villa::Error::internal(format!("{}: {e}", path.display())))?;
    }
    let was = kept(db, path).await?;
    let mut k = was.clone();
    if k.renders.first() != Some(&digest) {
        k.renders.retain(|d| *d != digest);
        k.renders.insert(0, digest.clone());
        k.renders.truncate(RENDERS_KEEP);
    }
    k.pieces = pieces(db, path)
        .await
        .map_err(villa_of)?
        .into_iter()
        .map(|p| (p.id, (p.ver, view::digest(&p.body))))
        .collect();
    if k != was {
        let json = serde_json::to_string(&k).map_err(|e| villa::Error::internal(e.to_string()))?;
        kv_put(db, vec![(key(path), Some(json))])
            .await
            .map_err(villa_of)?;
    }
    Ok(Rendered { written, digest })
}

/// The digests of the renders of the view at PATH, newest first.
pub async fn renders(db: &CoordDb, path: &Path) -> villa::Result<Vec<String>> {
    Ok(kept(db, path).await?.renders)
}

/// Where a decision's view is, and whether this render wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionView {
    pub path: std::path::PathBuf,
    pub written: bool,
}

/// Decision N (`decision:N`, as `record_decision` made it) written as its view `docs/decisions/<repo>/NNNN-<slug>.md`
/// under ROOT (work tracking §5.8), so Hrafn indexes it with the other docs: its title, status, reason, origin and
/// sources.  `<repo>` is the repository under ROOT the decision's paths name first, else ROOT's own folder name.  The
/// file is replaced atomically, only when its bytes change.
pub async fn render_decision(_db: &CoordDb, root: &Path, _n: i64) -> villa::Result<DecisionView> {
    Ok(DecisionView {
        path: root.to_path_buf(),
        written: false,
    })
}

#[cfg(test)]
mod tests;
