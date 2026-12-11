//! The stamp of a checkout's git state, read at query time (the cache rule: an answer is keyed by a version read when it
//! is asked, never by a reading of the last seconds).
//!
//! A tree's rows were made at one stamp: the commit its HEAD named and the status of its index file (`mtime`, size,
//! inode). A query reads the stamp again, which costs two small reads and one `stat`. When it differs from the stored one
//! the tree's rows are brought up to it before the query answers (`overlay::rediff`); no event is needed to see a
//! commit, a reset, a checkout or a stage. What the stamp cannot see is an edit of a file that git does not stage: those
//! come from the watcher's proof (`Watch::cookie`) or from the stat scan of the re-diff.

use std::path::{Path, PathBuf};

/// A checkout's git state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stamp {
    /// The commit HEAD resolves to; none when it names no commit (a new repository).
    pub head: Option<String>,
    /// The index file's `mtime` (ns), size and inode, as `mtime:size:ino`; none when there is no index file.
    pub index: Option<String>,
}

/// The gitdir of the checkout at ROOT, and the common gitdir (the same for the main checkout). A `.git` file names its
/// gitdir (`gitdir: PATH`); a linked tree's gitdir holds a `commondir` file.
pub fn gitdirs(b: &saman::Blocking, root: &Path) -> Option<(PathBuf, PathBuf)> {
    let dot = root.join(".git");
    let gitdir = if eitri::fs::is_dir(b, &dot) {
        dot
    } else {
        let s = eitri::read_string(b, &dot, crate::proc::TEXT_CAP).ok()?;
        let p = PathBuf::from(s.trim().strip_prefix("gitdir:")?.trim());
        if p.is_absolute() { p } else { root.join(p) }
    };
    let common = match eitri::read_string(b, &gitdir.join("commondir"), crate::proc::TEXT_CAP) {
        Ok(c) => {
            let p = PathBuf::from(c.trim());
            if p.is_absolute() { p } else { gitdir.join(p) }
        }
        Err(_) => gitdir.clone(),
    };
    Some((gitdir, eitri::fs::canonicalize(b, common).ok()?))
}

/// The stamp of GITDIR (its COMMON gitdir holds the refs).
pub fn read(b: &saman::Blocking, common: &Path, gitdir: &Path) -> Stamp {
    use std::os::unix::fs::MetadataExt;
    Stamp {
        head: crate::watch::head_commit(b, common, gitdir),
        index: eitri::fs::metadata(b, gitdir.join("index")).ok().map(|m| {
            format!(
                "{}:{}:{}",
                m.mtime() * 1_000_000_000 + m.mtime_nsec(),
                m.size(),
                m.ino()
            )
        }),
    }
}

/// The stamp of the checkout at ROOT; the empty stamp when ROOT is no checkout.
pub fn of_root(b: &saman::Blocking, root: &Path) -> Stamp {
    match gitdirs(b, root) {
        Some((gitdir, common)) => read(b, &common, &gitdir),
        None => Stamp::default(),
    }
}
