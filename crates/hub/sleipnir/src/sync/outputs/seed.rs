//! A new pool folder that starts as a copy of a free one: its register entry, its clone and its family.
//!
//! The register knows the new folder before its clone starts (`Making`, pinned: no pass takes it), so a reconcile in the
//! window between the clone and the entry finds no `unknown` folder, and a crash in the middle leaves an item the
//! restart trashes whole. When the clone is done the entry is `Kept`, and the folder and its seed are one family (they
//! share extents: what a removal frees is counted by the family, [`forseti::disk::freed`]).

use super::{BorrowError, Picked, Pool, io_err};

impl Pool {
    /// New folder P starts as a copy of its seed's `data` (files cloned, file times kept), and takes its record of the
    /// source it was built from: then the borrow touches only the files that differ. The folder it was copied from
    /// (`o3`); none when nothing was copied (no seed, or the file system cannot clone) and the folder is left empty. The
    /// seed's lock is let go.
    pub(super) fn seed_from(
        &self,
        b: &saman::Blocking,
        p: &mut Picked,
    ) -> Result<Option<String>, BorrowError> {
        let Some(from) = p.seed.take() else {
            return Ok(None);
        };
        let (src, dst) = (from.dir.join("data"), p.dir.join("data"));
        #[cfg(test)]
        if let Some(probe) = &self.on_copy {
            probe(b, &p.dir)?;
        }
        if crate::sync::slot::clone_tree(b, &src, &dst, self.reflink_only()).is_err() {
            // what was made is removed: an empty folder, as before
            eitri::fs::remove_dir_all(b, &dst).map_err(|e| io_err("a failed copy", e))?;
            eitri::fs::create_dir_all(b, &dst).map_err(|e| io_err("a new folder", e))?;
            return Ok(None);
        }
        p.meta.manifest = from.meta.manifest.clone();
        p.meta.times = from.meta.times.clone();
        p.meta.trim = from.meta.trim.clone();
        p.meta.share = from.meta.share.clone();
        p.meta.worktree = from.meta.worktree.clone();
        Ok(Some(format!("o{}", from.n)))
    }
}
