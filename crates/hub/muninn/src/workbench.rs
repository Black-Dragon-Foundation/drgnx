//! The text of a file and the hash of its lines, for the reads of code by handle and for the edit tools
//! (docs/guide/workbench.md). The reads themselves, the workbench's sessions and its claims are in the hub.

use hrafn::aside::Body;
use std::collections::BTreeMap;
use std::path::Path;

/// The largest file a read opens.
const READ_MAX: u64 = 2_000_000;

/// The proof of the lines of each of RANGES under ROOT ([`hefill::handle::Handle::in_file`]): a file that OVERLAY holds
/// is read there (deleted: none), any other from the disk, once for all its ranges. A file that cannot be read has no hash, so its range has no handle.
pub async fn hashes_of(
    root: &Path,
    overlay: &[(String, Body)],
    ranges: Vec<(String, u32, u32)>,
) -> BTreeMap<(String, u32, u32), String> {
    let mut out = BTreeMap::new();
    let mut files: BTreeMap<String, String> = BTreeMap::new();
    for (path, start, end) in ranges {
        if !files.contains_key(&path) {
            let text = match overlay.iter().find(|(p, _)| *p == path) {
                Some((_, Body::Text(t))) => Some(String::from_utf8_lossy(t).into_owned()),
                Some((_, Body::Gone)) => None,
                None => file_text(root, &path).await.ok(),
            };
            let Some(text) = text else { continue };
            files.insert(path.clone(), text);
        }
        let Some(text) = files.get(&path) else {
            continue;
        };
        let handle = hefill::handle::Handle::in_file(&path, None, text, start, end);
        out.insert((path, start, end), handle.hash);
    }
    out
}

/// The text of the file REL under ROOT: no link in the path is followed, and a file that is large, not text or outside
/// ROOT is not read.
pub async fn file_text(root: &Path, rel: &str) -> villa::Result<String> {
    let r = Path::new(rel);
    if rel.is_empty()
        || r.is_absolute()
        || r.components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Err(villa::Error::invalid(
            "a path relative to the root, inside it",
        ));
    }
    eitri::read_string_async(&root.join(r), READ_MAX)
        .await
        .map_err(|e| villa::Error::invalid(format!("{rel}: {e}")))
}
