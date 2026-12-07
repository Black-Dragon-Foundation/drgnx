//! An artifact sent to another machine (artifact placement spec §6.2): the source runner's half of a copy.
//!
//! - **`command` and `fetch`:** a tar stream of the committed folder, entries in path order with their modes, and no
//!   times or owners, so one folder always gives the same bytes: a lost link resumes at an offset of the same stream.
//! - **`image`:** `podman save --format oci-archive` of the image into a staging file under `exports/`. The staging file
//!   is its own register item, `export:<variant>:<project>:<key>`: it counts on the disk, and the guard may remove it
//!   alone, never the artifact with it.

use std::io::Write;
use std::path::{Path, PathBuf};

use forseti::ArtifactKey;
use forseti::artifact::Variant;

use crate::sync::register::Register;

/// The folder of the staging files under the runner folder.
pub const DIR: &str = "exports";

/// The register id of the staging file of artifact KEY of PROJECT and VARIANT.
pub fn staging_id(variant: Variant, project: &str, key: &ArtifactKey) -> String {
    format!("export:{}:{project}:{}", variant.name(), key.0)
}

/// A staging file made: where it is, its register id and its size.
#[derive(Clone, Debug, PartialEq)]
pub struct Staged {
    pub path: PathBuf,
    pub id: String,
    pub total: u64,
}

/// Writes the tar stream of folder DIR into OUT (entries in path order, with modes; no times, no owners). Returns the
/// bytes written.
pub fn write_tar(dir: &Path, out: &mut dyn Write) -> villa::Result<u64> {
    // stub (red run): nothing
    let _stub = (dir, out);
    Ok(0)
}

/// Makes the staging file of image artifact KEY of PROJECT and VARIANT: SAVE writes the archive at the path it is
/// given, and the file is added to REG as its own item at NOW.
pub fn stage_image(
    reg: &mut Register,
    project: &str,
    variant: Variant,
    key: &ArtifactKey,
    save: &dyn Fn(&Path) -> villa::Result<()>,
    now: u64,
) -> villa::Result<Staged> {
    // stub (red run): nothing staged
    let _stub = (reg, project, variant, key, save, now);
    Ok(Staged {
        path: PathBuf::new(),
        id: String::new(),
        total: 0,
    })
}

/// Copy COPY reads item ID (an artifact, or its staging file) from NOW: the item is held (`active`), so the guard never
/// plans it and refuses an order for it, until [`release`].
pub fn hold(reg: &mut Register, id: &str, copy: &str, now: u64) -> villa::Result<()> {
    // stub (red run): nothing held
    let _stub = (reg, id, copy, now);
    Ok(())
}

/// The copy that read item ID ended at NOW: the item is at rest again.
pub fn release(reg: &mut Register, id: &str, now: u64) -> villa::Result<()> {
    // stub (red run): nothing
    let _stub = (reg, id, now);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use forseti::JobTrust;
    use forseti::artifact::item_id;
    use forseti::disk::{DiskItem, ItemKind};

    // [D] tmpfs root (spec §6.2, §7.3, review finding 4): an image's staging archive is its own register item under the
    // runner folder, its size counted; it goes alone: the image artifact's item stays when the archive's goes
    #[test]
    fn the_staging_archive_is_its_own_item_and_goes_alone() {
        let t = tempfile::tempdir().unwrap();
        let mut reg = Register::open(t.path()).unwrap();
        let k = ArtifactKey("e".repeat(64));
        let art = item_id(Variant::Gate, "p", &k);
        reg.add(
            DiskItem {
                id: art.clone(),
                kind: ItemKind::Artifact,
                owner: "p".into(),
                machine: String::new(),
                bytes: 0,
                last_used: 5,
                created: 5,
                name: None,
                budget_bytes: None,
                trust: JobTrust::PrivateKeys,
            },
            Path::new("artifacts/the-image"),
        )
        .unwrap();
        let save = |at: &Path| {
            eitri::replace_file(at, vec![7u8; 1000].as_slice())
                .map_err(|e| villa::Error::io(format!("{e}")))
        };
        let s = stage_image(&mut reg, "p", Variant::Gate, &k, &save, 9).unwrap();
        assert_eq!(s.id, staging_id(Variant::Gate, "p", &k));
        assert_ne!(s.id, art);
        assert_eq!(s.total, 1000);
        assert!(s.path.starts_with(t.path().join(DIR)), "{:?}", s.path);
        let (item, rel) = reg.get(&s.id).expect("the archive is an item");
        assert_eq!(t.path().join(rel), s.path);
        assert_eq!((item.kind, item.owner.as_str()), (ItemKind::Artifact, "p"));
        reg.remove(&s.id).unwrap();
        assert!(reg.get(&s.id).is_none());
        assert!(
            reg.get(&art).is_some(),
            "the artifact went with its archive"
        );
    }
}
