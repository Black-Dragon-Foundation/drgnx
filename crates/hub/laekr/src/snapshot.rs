//! Step snapshots live in `eykt`; this module keeps the old paths.  `restore_into` stays here in its old shape: the
//! hub's own rule for what a restore may touch (`history::tree::restorable`) is passed to `eykt`'s.

use std::path::{Path, PathBuf};

pub use eykt::snapshot::*;

/// [`eykt::snapshot::restore_into`] with the hub's rule for the paths a restore never touches.
pub fn restore_into(
    b: &saman::Blocking,
    root: &Path,
    source: &Path,
    target: &Path,
    to: &str,
    only: Option<&[PathBuf]>,
    extra: &[String],
) -> villa::Result<Restored> {
    let what = Restore {
        to,
        only,
        extra,
        restorable: &|p| crate::undo::tree::restorable(p, extra),
    };
    eykt::snapshot::restore_into(b, root, source, target, &what)
}

/// The links of LINKS written as checkpoint TO has them, under CWD: a link is no text, so the safe write, which
/// compares texts, has nothing to compare for it.
pub fn restore_links(
    b: &saman::Blocking,
    root: &Path,
    cwd: &Path,
    to: &str,
    links: &[PathBuf],
) -> villa::Result<Restored> {
    restore_into(b, root, cwd, cwd, to, Some(links), &[])
}
