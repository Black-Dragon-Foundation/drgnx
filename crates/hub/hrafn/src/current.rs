//! The content ids that the index holds for files that are still as it read them. A caller that keeps a content id (a
//! memory's anchor) takes it from here, so a row that lags behind its file gives no answer instead of an old one.

use std::collections::HashMap;
use std::os::fd::AsFd;
use std::path::Path;

use crate::Snapshot;
use crate::exact::blob_id;

/// For each of PATHS (below ROOT) that SNAP holds as the file is now: its content id. A path with no row, a file that
/// is not there or cannot be read, and a row whose file has another content are left out.
///
/// The row is current when the file has the status that the row was written with (git's racy-clean rule), or when its
/// bytes hash to the row's blob: the rule of the exact scan.
pub fn current_blobs(
    b: &saman::Blocking,
    snap: &Snapshot,
    root: &Path,
    paths: &[String],
) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Ok(dir) = eitri::open_path(b, root, eitri::Kind::Dir) else {
        return out;
    };
    for path in paths {
        let Some(entry) = snap.get(path) else {
            continue;
        };
        let Ok((bytes, before, after)) =
            eitri::read_regular_meta(b, dir.fd.as_fd(), Path::new(path), u64::MAX)
        else {
            continue;
        };
        let trusted = entry.stat.is_some_and(|s| s.is(&before) && s.is(&after));
        if trusted || blob_id(&bytes) == entry.blob {
            out.insert(path.clone(), entry.blob.clone());
        }
    }
    out
}
