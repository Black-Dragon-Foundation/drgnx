//! Recorded keys, phase 1: the hub's listing of a frozen tree equals what a runner's slot holds after it syncs the same
//! inputs, modes included, and a stored listing of the old format decodes without panic.

use super::*;
use sleipnir::sync::capture::Entry;
use sleipnir::sync::slot::{Blobs, Overlay, SlotFamily, paths, tree_files, update};
use std::os::unix::fs::PermissionsExt;

/// The frozen blob store, as a runner's `sync` finds the bytes.
struct Store(Frozen);

impl Blobs for Store {
    fn path(&self, sha256: &[u8; 32]) -> PathBuf {
        sync::blob_path(&self.0, sha256)
    }
}

/// A manifest entry as the slot takes it.
fn entry(e: &ManifestEntry) -> Entry {
    match e {
        ManifestEntry::File {
            path,
            mode,
            sha256,
            size,
        } => Entry::File {
            path: path.clone(),
            mode: *mode,
            sha256: sha256.0,
            size: *size,
        },
        ManifestEntry::Deleted { path } => Entry::Deleted { path: path.clone() },
    }
}

// [D] pure (temp repo, real git): a commit, an overlay with one changed, one deleted and one new file, one executable
// file, one symlink and one declared gitignored extra: the hub's listing equals the slot's, modes included, and so do
// their digests
#[test]
fn the_listing_equals_the_slot_with_extras_and_overlay() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let work = t.path().join("work");
        eitri::fs::create_dir_all(b, work.join("bin")).unwrap();
        git(b, t.path(), &["init", "-q", work.to_str().unwrap()]);
        eitri::fs::write(b, work.join(".gitignore"), ".cache/\n").unwrap();
        eitri::fs::write(b, work.join("a"), "one\n").unwrap();
        eitri::fs::write(b, work.join("del"), "gone\n").unwrap();
        eitri::fs::write(b, work.join("bin/run"), "#!/bin/sh\n").unwrap();
        eitri::fs::set_permissions(
            b,
            work.join("bin/run"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        eitri::fs::symlink(b, "a", work.join("link")).unwrap();
        git(b, &work, &["add", "-A"]);
        git(b, &work, &["commit", "-qm", "first"]);
        // the overlay: one changed, one deleted, one new, one new executable, one new link; and one declared extra
        eitri::fs::write(b, work.join("a"), "two\n").unwrap();
        eitri::fs::remove_file(b, work.join("del")).unwrap();
        eitri::fs::write(b, work.join("new"), "n\n").unwrap();
        eitri::fs::write(b, work.join("tool.sh"), "#!/bin/sh\n").unwrap();
        eitri::fs::set_permissions(
            b,
            work.join("tool.sh"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        eitri::fs::symlink(b, "new", work.join("ln2")).unwrap();
        eitri::fs::create_dir_all(b, work.join(".cache")).unwrap();
        eitri::fs::write(b, work.join(".cache/x"), "cached\n").unwrap();
        let frozen = sync::freeze(
            b,
            &work,
            &[PathBuf::from(".cache/x")],
            sync::Visibility::Private,
            false,
            &t.path().join("blobs"),
        )
        .unwrap();
        let files = FrozenFiles::new(b, &frozen).unwrap();
        let hub: BTreeMap<&str, (Option<u32>, &str)> = files
            .files()
            .iter()
            .map(|f| (f.path.as_str(), (f.mode, f.blob.as_str())))
            .collect();
        assert_eq!(hub["bin/run"].0, Some(0o100755));
        assert_eq!(hub["tool.sh"].0, Some(0o100755));
        assert_eq!(hub["link"].0, Some(0o120000));
        assert_eq!(hub["ln2"].0, Some(0o120000));
        assert_eq!(hub["a"].0, Some(0o100644));
        assert!(hub.contains_key(".cache/x"), "the extra is in the listing");
        assert!(!hub.contains_key("del"), "a deleted file is not");

        // the runner: the same commit, the overlay and the extras, laid in a slot
        let p = paths(
            &t.path().join("runner"),
            &SlotFamily {
                project: "w".into(),
                trust: forseti::JobTrust::Private,
                toolchain: "t".into(),
                cone: String::new(),
                role: forseti::Role::Author,
            },
            0,
        );
        let overlay: Vec<Entry> = frozen.manifest.iter().map(entry).collect();
        let extras: Vec<Entry> = frozen.extras.iter().map(entry).collect();
        let blobs = Store(frozen.clone());
        update(
            b,
            &p,
            &work.join(".git"),
            &frozen.commit,
            &Overlay {
                entries: &overlay,
                extras: &extras,
                blobs: &blobs,
            },
        )
        .unwrap();
        let slot = tree_files(b, &p).unwrap();
        assert_eq!(files.files(), slot.as_slice());
        assert_eq!(
            forseti::passkey::listing_digest(files.files()),
            forseti::passkey::listing_digest(&slot)
        );
    })
    .unwrap();
}

// [D] pure: a stored listing of the old format (`[path, blob]` rows) decodes with no mode and no panic; a listing of
// the new format keeps its modes (Review Focus 4)
#[test]
fn an_old_listing_decodes_and_gives_old_listing() {
    let old: Vec<TreeFile> = serde_json::from_str(r#"[["a","b1"],["d/b","b2"]]"#).unwrap();
    assert!(old.iter().all(|f| f.mode.is_none()), "{old:?}");
    let new: Vec<TreeFile> = serde_json::from_str(
        &serde_json::to_string(&[TreeFile::new("a", 0o100755, "b1")]).unwrap(),
    )
    .unwrap();
    assert_eq!(new[0].mode, Some(0o100755));
}
