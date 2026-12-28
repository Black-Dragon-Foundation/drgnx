//! Which journals are of a checkout. The editor keeps the journals of all files in one folder, whichever project opened
//! them (`runstav::paths::file_journals_in`), and each journal names its file: that file says whose text it is. A journal
//! that names no file is of no project, so its text is given to nobody.

use std::path::{Path, PathBuf};

use skra::{DocId, Journal};

/// Each journal in the folder AT that names its file, with that file, in the order of the documents.
pub(super) fn files_in(b: &saman::Blocking, at: &Path) -> villa::Result<Vec<(DocId, PathBuf)>> {
    let docs = Journal::documents(b, at)?;
    let named = |doc| Some((doc, Journal::file_of(b, at, doc)?));
    Ok(docs.into_iter().filter_map(named).collect())
}

/// Whether FILE is of the checkout with the top folder TOP: below it, and not in another checkout below it.
pub(super) fn is_of(b: &saman::Blocking, file: &Path, top: &Path) -> bool {
    file != top
        && file.starts_with(top)
        && !file
            .ancestors()
            .skip(1)
            .take_while(|a| *a != top)
            .any(|a| eitri::fs::symlink_metadata(b, a.join(".git")).is_ok())
}
