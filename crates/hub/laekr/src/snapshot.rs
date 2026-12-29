//! Step snapshots live in `eykt`; this module keeps the old paths.  `restore_into` stays here in its old shape: the
//! hub's own rule for what a restore may touch (`history::tree::restorable`) is passed to `eykt`'s.

use std::path::{Path, PathBuf};

pub use eykt::snapshot::*;

/// [`eykt::snapshot::restore_into`] with the hub's rule for the paths a restore never touches.
pub fn restore_into(
    b: &saman::Blocking,
    root: &Checkpoints,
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
/// compares texts, has nothing to compare for it. The tree of now is compared with PREVIEW just before: a path that
/// changed since, and does not have the checkpoint's content, is left and listed.
pub fn restore_links(
    b: &saman::Blocking,
    root: &Checkpoints,
    cwd: &Path,
    preview: &str,
    to: &str,
    links: &[PathBuf],
) -> villa::Result<Restored> {
    let now = tree_now(b, root, cwd, cwd, &[])?;
    let paths = |from: &str, into: &str| -> villa::Result<Vec<PathBuf>> {
        Ok(changed(b, root, cwd, from, into)?
            .into_iter()
            .map(|c| c.path)
            .collect())
    };
    let moved = paths(preview, &now)?;
    let differs = paths(&now, to)?;
    let (left, write): (Vec<_>, Vec<_>) = links
        .iter()
        .cloned()
        .partition(|p| moved.contains(p) && differs.contains(p));
    let mut r = restore_into(b, root, cwd, cwd, to, Some(&write), &[])?;
    r.skipped.extend(
        left.into_iter()
            .map(|p| (p, "changed after the preview; kept".into())),
    );
    Ok(r)
}
