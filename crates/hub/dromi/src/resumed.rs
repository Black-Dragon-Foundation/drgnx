//! The jail's grant for a resumed session: what a resumed past session's jail gets of its CLI session file.

use minni::Provider;
use runstav::methods::past::PastRoute;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// What a resumed session's jail gets of its CLI session file ([`grant`]): that file, its CLI's root, and the route.
#[derive(Clone, Debug, PartialEq)]
pub struct Grant {
    pub provider: Provider,
    pub root: PathBuf,
    pub file: PathBuf,
    pub route: PastRoute,
}

static GRANTS: Mutex<BTreeMap<String, Grant>> = Mutex::new(BTreeMap::new());

/// The grant of drgnx session SID, when it resumes a past session.
pub fn grant(sid: &str) -> Option<Grant> {
    saman::lock(&GRANTS).get(sid).cloned()
}

/// Session SID resumes with G.
pub fn put_grant(sid: &str, g: Grant) {
    saman::lock(&GRANTS).insert(sid.to_owned(), g);
}

/// Session SID's grant is no more (its resume did not start).
pub fn drop_grant(sid: &str) {
    saman::lock(&GRANTS).remove(sid);
}

/// FILE checked for a grant: a regular file (not a link), still under ROOT once its true name is read. Below ROOT the
/// path must be its true name (no link, no `..`); above it links are the machine's (macOS's `/var` is
/// `/private/var`, an atomic Fedora's `/home` is `/var/home`) and ROOT and FILE may name it either way.
pub fn checked_file(root: &Path, file: &Path) -> villa::Result<PathBuf> {
    let meta = file
        .symlink_metadata()
        .map_err(|e| villa::Error::invalid(format!("{}: {e}", file.display())))?;
    if !meta.file_type().is_file() {
        return Err(villa::Error::invalid(format!(
            "{} is not a regular file",
            file.display()
        )));
    }
    let real = file
        .canonicalize()
        .map_err(|e| villa::Error::invalid(format!("{}: {e}", file.display())))?;
    let root = root
        .canonicalize()
        .map_err(|e| villa::Error::invalid(format!("{}: {e}", root.display())))?;
    // the part below the root as the true name has it, and as FILE spells it: the same, under a folder that is ROOT
    let true_name = real.strip_prefix(&root).ok().filter(|rel| {
        file.ends_with(rel)
            && file
                .ancestors()
                .nth(rel.components().count())
                .and_then(|above| above.canonicalize().ok())
                .is_some_and(|above| above == root)
    });
    if true_name.is_none() {
        return Err(villa::Error::invalid(format!(
            "{} is not under {}",
            file.display(),
            root.display()
        )));
    }
    eitri::open_read(&real)
        .map_err(std::io::Error::from)
        .map_err(|e| villa::Error::invalid(format!("{}: {e}", real.display())))?;
    Ok(real)
}
