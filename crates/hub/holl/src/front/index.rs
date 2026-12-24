//! The hub and its search: the texts that are not on disk, which the streams service holds, for the search and for the
//! parts of the hub that read them themselves.

use super::Front;
use muninn::host::EditorTexts;
use std::path::Path;

/// The texts of the overlay that the session KEY has in the worktree ROOT (none when it has none).
pub(crate) async fn overlay_texts(
    f: &Front,
    key: &str,
    root: &Path,
) -> villa::Result<hrafn::aside::Overlaid> {
    match laekr::streams::service_of(f) {
        Some(svc) => svc.overlay_texts(key, root).await,
        None => Ok(Vec::new()),
    }
}

/// The texts under ROOT that the user's editor holds and has not saved: of the editors' journals, which the streams service
/// reads. The one source, for searches and for `tx`.
pub(crate) async fn unsaved_texts(f: &Front, root: &Path) -> villa::Result<EditorTexts> {
    match laekr::streams::service_of(f) {
        Some(svc) => svc.unsaved_texts(root).await,
        None => Err(villa::Error::conflict("the hub is starting")),
    }
}
