//! The runner's content store of files: `<runner root>/blobs/<sha256>-<mode octal>`, one file per content and mode.
//!
//! - **One writer.** [`share`], [`sweep`] and nothing else write the store. [`share`] runs at the artifact commit
//!   ([`super::store::PartDir::commit`]), [`sweep`] at the removal of an artifact copy and at the runner's start.
//! - **Sharing is per file.** Each regular file of a committed artifact is a hard link of its blob, so two artifacts that
//!   hold one file hold its bytes once. The commit hashes every file already, so no pack names a package.
//! - **The mode is in the name.** A hard link shares its mode, so two files that differ only in the execute bit are two
//!   blobs.
//! - **Removal is an event.** A blob lives as long as one artifact copy holds it: [`sweep`] removes each entry that has
//!   no other name (link count 1). No age and no byte limit.
//! - **Atomic.** A blob appears by a rename from `<name>.part`, which is itself a link of the artifact's file, so a
//!   reader never sees half a file and a `.part` in progress is never alone (link count 2).

use std::path::Path;

/// The folder of the store under the runner folder.
pub const DIR: &str = "blobs";

/// The id of the one register item that stands for the whole store.
pub const ITEM_ID: &str = "blobs";

/// What [`share`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Shared {
    /// Files that became a new blob.
    pub stored: u64,
    /// Files replaced by a link of a blob that was there already.
    pub linked: u64,
}

/// What [`sweep`] removed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Swept {
    /// Blobs with no other name.
    pub blobs: u64,
    /// Parts that no artifact file held.
    pub parts: u64,
}

/// What the store holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Blobs.
    pub count: u64,
    /// The bytes of every blob (their lengths).
    pub bytes: u64,
    /// The bytes of the blobs that an artifact holds as well (link count above 1).
    pub shared_bytes: u64,
}

/// The blob name of content SHA (64 hex digits) with permission bits MODE.
pub fn name(sha: &str, mode: u32) -> String {
    format!("{sha}-{:o}", mode & 0o7777)
}

/// Every regular file under TREE linked to its blob under ROOT.
pub fn share(_b: &saman::Blocking, _root: &Path, _tree: &Path) -> villa::Result<Shared> {
    Ok(Shared::default())
}

/// Removes each part and each blob under ROOT that no artifact file holds.
pub fn sweep(_b: &saman::Blocking, _root: &Path) -> villa::Result<Swept> {
    Ok(Swept::default())
}

/// What the store under ROOT holds.
pub fn stats(_b: &saman::Blocking, _root: &Path) -> villa::Result<Stats> {
    Ok(Stats::default())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use forseti::ArtifactKey;
    use forseti::artifact::{Variant, item_id};
    use forseti::disk::ItemKind;
    use forseti::disk::plan as fplan;

    use super::*;
    use crate::artifact::store::Store;
    use crate::sync::guard;
    use crate::sync::register::Register;

    fn id_of(k: char) -> String {
        item_id(Variant::Gate, "p", &key(k))
    }

    fn key(c: char) -> ArtifactKey {
        ArtifactKey(c.to_string().repeat(64))
    }

    /// A file at P with BYTES and permission bits MODE.
    fn file(b: &saman::Blocking, p: &Path, bytes: &[u8], mode: u32) {
        eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
        eitri::replace_file(b, p, bytes).unwrap();
        eitri::fs::set_permissions(b, p, std::os::unix::fs::PermissionsExt::from_mode(mode))
            .unwrap();
    }

    fn meta(b: &saman::Blocking, p: &Path) -> std::fs::Metadata {
        eitri::fs::symlink_metadata(b, p).unwrap()
    }

    fn links(b: &saman::Blocking, p: &Path) -> u64 {
        meta(b, p).nlink()
    }

    /// The names in the store folder, sorted.
    fn held(b: &saman::Blocking, root: &Path) -> Vec<String> {
        let mut v: Vec<String> = eitri::fs::read_dir(b, root.join(DIR))
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    }

    fn sha_of(bytes: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// An artifact of PROJECT's key K with FILES (path, bytes, mode), committed into REG at the runner folder ROOT.
    fn commit(
        b: &saman::Blocking,
        root: &Path,
        reg: &mut Register,
        k: char,
        files: &[(&str, &[u8], u32)],
    ) -> PathBuf {
        let part = Store::at(root)
            .begin(b, "p", Variant::Gate, "fetch", &key(k))
            .unwrap()
            .part()
            .unwrap();
        for (rel, bytes, mode) in files {
            file(b, &part.path().join(rel), bytes, *mode);
        }
        part.commit(b, reg, 5).unwrap()
    }

    fn evict(id: &str) -> fplan::Evict {
        fplan::Evict {
            id: id.into(),
            step: 0,
            why: fplan::Why::Ordered("a test".into()),
            score: None,
            rule: "test".into(),
        }
    }

    /// Removes artifact item ID the way the guard does: into the trash, then emptied.
    fn remove(b: &saman::Blocking, reg: &mut Register, id: &str) {
        guard::trash(b, reg, id, &evict(id)).unwrap();
        guard::empty(b, reg, id).unwrap();
    }

    // [D] tmpfs root: the same content with the same mode in two artifacts is one inode; another mode is another blob;
    // the artifact's file keeps its bytes and its mode; the store counts what it holds.
    #[test]
    fn a_file_of_two_artifacts_is_one_inode_and_a_mode_is_a_blob_of_its_own() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            let (one, two) = (root.join("one"), root.join("two"));
            file(b, &one.join("crates/a.crate"), b"alpha", 0o444);
            file(b, &one.join("bin/run"), b"alpha", 0o555);
            file(b, &two.join("a.crate"), b"alpha", 0o444);
            let first = share(b, root, &one).unwrap();
            assert_eq!(
                first,
                Shared {
                    stored: 2,
                    linked: 0
                }
            );
            let second = share(b, root, &two).unwrap();
            assert_eq!(
                second,
                Shared {
                    stored: 0,
                    linked: 1
                }
            );
            let sha = sha_of(b"alpha");
            assert_eq!(held(b, root), [name(&sha, 0o444), name(&sha, 0o555)]);
            let (a1, a2) = (one.join("crates/a.crate"), two.join("a.crate"));
            assert_eq!(meta(b, &a1).ino(), meta(b, &a2).ino(), "one inode");
            assert_eq!(links(b, &a1), 3, "the blob and two artifacts");
            assert_ne!(
                meta(b, &a1).ino(),
                meta(b, &one.join("bin/run")).ino(),
                "the exec bit is a blob of its own"
            );
            assert_eq!(meta(b, &one.join("bin/run")).mode() & 0o7777, 0o555);
            assert_eq!(meta(b, &a2).mode() & 0o7777, 0o444);
            assert_eq!(eitri::read_string(b, &a2, 64).unwrap(), "alpha");
            // a second share of the same tree changes nothing
            assert_eq!(share(b, root, &one).unwrap(), Shared::default());
            let s = stats(b, root).unwrap();
            assert_eq!((s.count, s.bytes, s.shared_bytes), (2, 10, 10));
        })
        .unwrap();
    }

    // [D] tmpfs root: the sweep removes a blob that no artifact holds and a part that nothing holds; a blob that an
    // artifact holds stays; a second sweep changes nothing (the restart is idempotent).
    #[test]
    fn the_sweep_removes_what_no_artifact_holds_and_is_idempotent() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            let tree = root.join("tree");
            file(b, &tree.join("kept"), b"kept", 0o444);
            share(b, root, &tree).unwrap();
            file(b, &root.join(DIR).join("orphan-444"), b"orphan", 0o444);
            file(b, &root.join(DIR).join("half-444.part"), b"half", 0o444);
            let first = sweep(b, root).unwrap();
            assert_eq!(first, Swept { blobs: 1, parts: 1 });
            assert_eq!(held(b, root), [name(&sha_of(b"kept"), 0o444)]);
            assert_eq!(sweep(b, root).unwrap(), Swept::default());
            assert_eq!(held(b, root).len(), 1);
            // the artifact goes: its blob has one name and goes with the next sweep
            eitri::fs::remove_dir_all(b, &tree).unwrap();
            assert_eq!(sweep(b, root).unwrap(), Swept { blobs: 1, parts: 0 });
            assert!(held(b, root).is_empty());
            // no store: nothing to sweep
            let none = tempfile::tempdir().unwrap();
            assert_eq!(sweep(b, none.path()).unwrap(), Swept::default());
        })
        .unwrap();
    }

    // [D] tmpfs root: a runner's restart drops what no artifact holds, and a second restart does nothing more.
    #[test]
    fn a_restart_sweeps_the_store_once() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            let mut reg = Register::open(b, root).unwrap();
            file(b, &root.join(DIR).join("orphan-444"), b"orphan", 0o444);
            file(b, &root.join(DIR).join("half-444.part"), b"half", 0o444);
            for round in 0..2 {
                guard::restart(b, &mut reg);
                assert!(
                    held(b, root).is_empty(),
                    "round {round}: {:?}",
                    held(b, root)
                );
            }
        })
        .unwrap();
    }

    // [D] tmpfs root: the commit shares the artifact's files and registers the store as one `blobs` item; the removal of
    // a copy sweeps the blobs that only it held and keeps the ones another copy holds.
    #[test]
    fn a_commit_shares_and_the_removal_of_a_copy_sweeps() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            let mut reg = Register::open(b, root).unwrap();
            let one = commit(
                b,
                root,
                &mut reg,
                '1',
                &[
                    ("crates/a.crate", b"alpha", 0o644),
                    ("crates/b.crate", b"beta", 0o644),
                ],
            );
            let two = commit(
                b,
                root,
                &mut reg,
                '2',
                &[("crates/a.crate", b"alpha", 0o644)],
            );
            let (alpha, beta) = (sha_of(b"alpha"), sha_of(b"beta"));
            assert_eq!(held(b, root), [name(&alpha, 0o444), name(&beta, 0o444)]);
            assert_eq!(
                meta(b, &one.join("crates/a.crate")).ino(),
                meta(b, &two.join("crates/a.crate")).ino()
            );
            let (item, rel) = reg.get(ITEM_ID).expect("the store is one item");
            assert_eq!((item.kind, rel), (ItemKind::Blobs, PathBuf::from(DIR)));
            // copy one goes: beta had one holder, alpha has another
            remove(b, &mut reg, &id_of('1'));
            assert_eq!(held(b, root), [name(&alpha, 0o444)]);
            // copy two goes: the store is empty, and the item stays
            remove(b, &mut reg, &id_of('2'));
            assert!(held(b, root).is_empty());
            assert!(reg.get(ITEM_ID).is_some());
        })
        .unwrap();
    }

    // [D] tmpfs root (the disk report counts a shared file once): an artifact's size leaves out the files that the store
    // holds too, so two artifacts that share one file and the store together hold its bytes once.
    #[test]
    fn a_shared_file_is_counted_under_the_store_once() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            let mut reg = Register::open(b, root).unwrap();
            let big = vec![7u8; 1 << 20];
            commit(b, root, &mut reg, '1', &[("crates/big.crate", &big, 0o644)]);
            commit(b, root, &mut reg, '2', &[("crates/big.crate", &big, 0o644)]);
            assert_eq!(reg.measure(b, Duration::MAX), 3);
            let bytes = |id: &str| {
                reg.items()
                    .into_iter()
                    .find(|i| i.id == id)
                    .unwrap_or_else(|| panic!("no item {id}"))
                    .bytes
            };
            let (one, two) = (bytes(&id_of('1')), bytes(&id_of('2')));
            let store = bytes(ITEM_ID);
            assert!(store >= 1 << 20, "the store holds the file: {store}");
            assert!(one < 1 << 16 && two < 1 << 16, "folders only: {one}, {two}");
            assert!(store + one + two < (1 << 20) + (1 << 17), "counted once");
        })
        .unwrap();
    }
}
