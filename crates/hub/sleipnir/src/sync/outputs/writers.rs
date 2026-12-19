//! The removals in a pool folder, as the writers' rule says (docs/specs/drgnx/2026-12-19-pool-folder-writers.md): a trim or
//! a prune is all or nothing. One that cannot finish marks the folder cold ([`Pool::mark_cold`]): its release records no
//! source and its next borrow is cold. Never a folder left half and warm.

use super::{
    Lease, Pool, TrimDecl, blocks_bytes, folders, io, io_err, read_meta, remove_beneath, subdirs,
    write_meta,
};
use std::collections::BTreeSet;
use std::path::Path;

/// Whether the job built in DATA (a folder's `data/`): the evidence that lets a release record the folder as built from a
/// tree (docs/specs/drgnx/2026-12-19-output-folder-life-review.md, 6.4). It needs one entry besides the used list the
/// preset's prune rule names (`used`), which the tool's shim writes at the start of a job, so a job that wrote its output
/// somewhere else leaves a folder with no evidence. Names no tool.
pub(super) fn built_here(
    b: &saman::Blocking,
    data: &Path,
    rule: Option<&forseti::PruneDecl>,
) -> bool {
    if data.as_os_str().len() < usize::MAX {
        return true;
    }
    let list = rule.and_then(|r| Path::new(&r.used).components().next());
    let Ok(rd) = eitri::fs::read_dir(b, data) else {
        return false;
    };
    rd.flatten()
        .any(|e| list.is_none_or(|l| Path::new(&e.file_name()).components().next() != Some(l)))
}

/// Adds to LEND (the attempt's fact as JSON) `built: false` on the entry of each output in UNBUILT: the job ended and its
/// folder holds nothing it wrote, so the next job of the stage builds cold, and `jobs why` has the reason.
pub fn note_unbuilt(lend: &mut serde_json::Value, unbuilt: &[String]) {
    let Some(folders) = lend.get_mut("folders").and_then(|f| f.as_array_mut()) else {
        return;
    };
    for f in folders {
        let hit = unbuilt.iter().any(|o| f["output"].as_str() == Some(o));
        if let (true, Some(o)) = (hit, f.as_object_mut()) {
            o.insert("built".into(), false.into());
        }
    }
}

impl Pool {
    /// Folder DIR lost part of what it held: it records no source (`manifest` none, `cold`), and stays so until a job ends
    /// well in it. A failed write of the record is told, never hidden.
    pub(super) fn mark_cold(&self, b: &saman::Blocking, dir: &Path) {
        let mut meta = read_meta(b, dir);
        meta.manifest = None;
        meta.times.clear();
        meta.cold = true;
        if let Err(e) = write_meta(b, dir, &meta) {
            annall::eline!(
                "the output pool: {}: it could not be marked cold: {e}",
                dir.display()
            );
        }
    }

    /// Over CAP, the entries of the drop order of T go in order (everything, when the output has no rule) from the folder
    /// DIR, which the caller holds exclusively. B2 reads sizes, B removes. A removal that fails marks the folder cold.
    pub(super) fn drop_entries(
        &self,
        b2: &saman::Blocking,
        (b, t, cap): (&saman::Blocking, &TrimDecl, u64),
        dir: &Path,
    ) -> villa::Result<()> {
        let data = dir.join("data");
        let mut size = blocks_bytes(b2, &data);
        if size <= cap {
            return Ok(());
        }
        let mut drop_all = || -> villa::Result<()> {
            if *t == TrimDecl::default() {
                for c in subdirs(b2, &data) {
                    if let Ok(rel) = c.strip_prefix(&self.root) {
                        remove_beneath(b, &self.root, rel)
                            .map_err(|e| io_err("a folder to empty", e))?;
                    }
                }
            }
            for entry in &t.drop_order {
                if size <= cap {
                    break;
                }
                let rel = data.join(entry);
                let Ok(rel) = rel.strip_prefix(&self.root) else {
                    continue;
                };
                match remove_beneath(b, &self.root, rel) {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => {
                        return Err(io_err("an entry to drop", e));
                    }
                    _ => {}
                }
                size = blocks_bytes(b2, &data);
            }
            Ok(())
        };
        let r = drop_all();
        if r.is_err() {
            self.mark_cold(b2, dir);
        }
        r
    }

    /// The units of the lease L's folder that the prune rule names in DIRS and USED does not: removed, with the bytes they
    /// took returned. SEEN counts the entries that carried a unit key. A removal that fails marks the folder cold.
    pub(super) fn remove_units(
        &self,
        b: &saman::Blocking,
        l: &Lease,
        (dirs, key, used): (&[String], &regex::Regex, &BTreeSet<&str>),
        seen: &mut usize,
    ) -> villa::Result<u64> {
        let mut freed = 0;
        for d in dirs {
            for path in folders::unused_units(b, &l.path.join(d), (key, used), 2, seen) {
                freed += blocks_bytes(b, &path);
                if let Err(e) = self.remove_rel(b, &path) {
                    self.mark_cold(b, &l.dir);
                    return Err(e);
                }
            }
        }
        Ok(freed)
    }
}
