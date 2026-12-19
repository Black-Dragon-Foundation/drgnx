//! What decides that a folder was built in, and the removal of unused units, as the folder's record says (docs/specs/
//! drgnx/2026-12-19-output-folder-life-review.md, 6.3, 6.4): a prune is an intent first (`PruneBegin`), and it is all or
//! nothing: one that cannot finish records the folder as interrupted (`PruneFailed`), whose next borrow is cold. Never a
//! folder left half and warm.

use super::{Lease, Pool, blocks_bytes, folders};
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
    /// The units of the lease L's folder that the prune rule names in DIRS and USED does not: removed, with the bytes they
    /// took returned. SEEN counts the entries that carried a unit key. A removal that fails ends the pass: the caller
    /// records the folder as interrupted.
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
                self.remove_rel(b, &path)?;
            }
        }
        Ok(freed)
    }
}
