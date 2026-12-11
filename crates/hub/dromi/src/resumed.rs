//! The jail's grant for a resumed session: what a resumed past session's jail gets of its CLI session file.

use minni::Provider;
use runstav::methods::past::PastRoute;
use std::path::{Path, PathBuf};

/// What a resumed session's jail gets of its CLI session file ([`grant`]): that file, its CLI's root, and the route.
#[derive(Clone, Debug, PartialEq)]
pub struct Grant {
    pub provider: Provider,
    pub root: PathBuf,
    pub file: PathBuf,
    pub route: PastRoute,
}

/// FILE checked for a grant: a regular file (not a link), still under ROOT once its true name is read. Below ROOT the
/// path must be its true name (no link, no `..`); above it links are the machine's (macOS's `/var` is
/// `/private/var`, an atomic Fedora's `/home` is `/var/home`) and ROOT and FILE may name it either way.
pub fn checked_file(b: &saman::Blocking, root: &Path, file: &Path) -> villa::Result<PathBuf> {
    let meta = eitri::fs::symlink_metadata(b, file)
        .map_err(|e| villa::Error::invalid(format!("{}: {e}", file.display())))?;
    if !meta.file_type().is_file() {
        return Err(villa::Error::invalid(format!(
            "{} is not a regular file",
            file.display()
        )));
    }
    let real = eitri::fs::canonicalize(b, file)
        .map_err(|e| villa::Error::invalid(format!("{}: {e}", file.display())))?;
    let root = eitri::fs::canonicalize(b, root)
        .map_err(|e| villa::Error::invalid(format!("{}: {e}", root.display())))?;
    // the part below the root as the true name has it, and as FILE spells it: the same, under a folder that is ROOT
    let true_name = real.strip_prefix(&root).ok().filter(|rel| {
        file.ends_with(rel)
            && file
                .ancestors()
                .nth(rel.components().count())
                .and_then(|above| eitri::fs::canonicalize(b, above).ok())
                .is_some_and(|above| above == root)
    });
    if true_name.is_none() {
        return Err(villa::Error::invalid(format!(
            "{} is not under {}",
            file.display(),
            root.display()
        )));
    }
    eitri::open_read(b, &real)
        .map_err(std::io::Error::from)
        .map_err(|e| villa::Error::invalid(format!("{}: {e}", real.display())))?;
    Ok(real)
}
