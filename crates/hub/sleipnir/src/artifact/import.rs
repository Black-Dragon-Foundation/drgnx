//! An artifact received from another machine (artifact placement spec §6.2): the target runner's half of a copy.
//!
//! - The bytes go into `artifacts/<name>.import`, a file that outlives a lost link: its length is the offset the copy
//!   resumes from ([`Import::have`]), and a chunk at any other offset is refused.
//! - At the end the stream becomes the artifact: a folder kind is unpacked into a part of the store ([`super::store`]),
//!   an image is loaded by podman. The content digest must be the source's; else nothing is committed, and the file
//!   and the part are removed.

use std::path::{Path, PathBuf};

use forseti::ArtifactKey;
use forseti::artifact::Variant;

use super::store::Store;
use crate::sync::register::Register;

/// A copy coming in: where its bytes go, and what the artifact must be at the end.
#[derive(Debug)]
pub struct Import {
    file: PathBuf,
    store: Store,
    project: String,
    variant: Variant,
    kind: String,
    key: ArtifactKey,
    total: u64,
    digest: String,
}

impl Import {
    /// Starts (or takes up again) the copy of artifact KEY of PROJECT, VARIANT and KIND into STORE: TOTAL bytes whose
    /// artifact has DIGEST. The bytes a lost link left are kept.
    pub fn begin(
        store: &Store,
        project: &str,
        variant: Variant,
        kind: &str,
        key: &ArtifactKey,
        total: u64,
        digest: &str,
    ) -> villa::Result<Import> {
        let file = store.dir().join(format!(
            "{}.import",
            Store::name(project, variant, kind, key)
        ));
        Ok(Import {
            file,
            store: store.clone(),
            project: project.into(),
            variant,
            kind: kind.into(),
            key: key.clone(),
            total,
            digest: digest.into(),
        })
    }

    /// The bytes here: the offset the next chunk must have.
    pub fn have(&self) -> u64 {
        // stub (red run): none
        0
    }

    /// Adds BYTES at OFFSET (refused unless OFFSET is [`Import::have`]). Returns the bytes here after.
    pub fn write(&mut self, offset: u64, bytes: &[u8]) -> villa::Result<u64> {
        // stub (red run): nothing written
        let _stub = (offset, bytes, &self.file, self.total);
        Ok(0)
    }

    /// Makes the stream the artifact of a folder kind: unpacked into a part, its digest checked, committed into REG at
    /// NOW. Returns its folder. A wrong digest commits nothing and removes the stream.
    pub fn finish(self, reg: &mut Register, now: u64) -> villa::Result<PathBuf> {
        // stub (red run): the store's folder, nothing committed
        let _stub = (
            reg,
            now,
            &self.project,
            self.variant,
            &self.kind,
            &self.key,
            &self.digest,
        );
        Ok(self.store.dir())
    }

    /// Makes the stream an image artifact: LOAD loads the archive at the path it is given and answers the image id,
    /// which must be the digest; the item is committed into REG at NOW. Returns the image id.
    pub fn finish_image(
        self,
        reg: &mut Register,
        load: &dyn Fn(&Path) -> villa::Result<String>,
        now: u64,
    ) -> villa::Result<String> {
        // stub (red run): nothing loaded
        let _stub = (reg, load, now);
        Ok(String::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifact::export::write_tar;
    use crate::artifact::store::content_digest;
    use forseti::artifact::item_id;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn key(c: char) -> ArtifactKey {
        ArtifactKey(c.to_string().repeat(64))
    }

    /// A committed `command` artifact of key C in a new runner folder: the folder, its digest, and the tar stream.
    fn source(t: &Path, c: char) -> (PathBuf, String, Vec<u8>) {
        let store = Store::at(t);
        let mut reg = Register::open(t).unwrap();
        let part = store
            .begin("p", Variant::Gate, "command", &key(c))
            .unwrap()
            .part()
            .unwrap();
        for (path, text, mode) in [
            ("bin/tool", "#!/bin/sh\necho hi\n", 0o755),
            ("share/a.txt", "a", 0o644),
            ("z", "zz", 0o600),
        ] {
            let p = part.path().join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            eitri::replace_file(&p, text.as_bytes()).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(mode)).unwrap();
        }
        let done = part.commit(&mut reg, 10).unwrap();
        let digest = content_digest(&done).unwrap();
        let mut tar = vec![];
        let n = write_tar(&done, &mut tar).unwrap();
        assert_eq!(n, tar.len() as u64);
        (done, digest, tar)
    }

    // [D] tmpfs roots (spec §6.2): a folder sent as its tar stream in two chunks is the same artifact on the target:
    // the same digest, the same files and modes, committed and registered under the same item id
    #[test]
    fn a_folder_round_trips_with_its_digest() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (done, digest, tar) = source(a.path(), 'c');
        assert!(!tar.is_empty(), "an empty stream");
        let again = {
            let mut t = vec![];
            write_tar(&done, &mut t).unwrap();
            t
        };
        assert_eq!(again, tar, "one folder, one stream");
        let store = Store::at(b.path());
        let mut reg = Register::open(b.path()).unwrap();
        let k = key('c');
        let total = tar.len() as u64;
        let mut i =
            Import::begin(&store, "p", Variant::Gate, "command", &k, total, &digest).unwrap();
        let half = tar.len() / 2;
        assert_eq!(i.write(0, &tar[..half]).unwrap(), half as u64);
        assert_eq!(i.write(half as u64, &tar[half..]).unwrap(), total);
        let there = i.finish(&mut reg, 20).unwrap();
        assert_eq!(
            store.path("p", Variant::Gate, "command", &k),
            Some(there.clone())
        );
        assert_eq!(content_digest(&there).unwrap(), digest);
        let mode = fs::metadata(there.join("bin/tool"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0o111, "{mode:o}");
        assert_eq!(fs::read(there.join("share/a.txt")).unwrap(), b"a");
        assert!(reg.get(&item_id(Variant::Gate, "p", &k)).is_some());
    }

    // [D] tmpfs roots (spec §6.2): a stream whose artifact has another digest than the source's commits nothing: no
    // artifact, no item, no part and no stream file are left
    #[test]
    fn an_import_with_a_wrong_digest_leaves_no_artifact() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (_, _, tar) = source(a.path(), 'c');
        let store = Store::at(b.path());
        let mut reg = Register::open(b.path()).unwrap();
        let k = key('c');
        let mut i = Import::begin(
            &store,
            "p",
            Variant::Gate,
            "command",
            &k,
            tar.len() as u64,
            "sha256:0000",
        )
        .unwrap();
        i.write(0, &tar).unwrap();
        assert!(
            i.finish(&mut reg, 20).is_err(),
            "a wrong digest is committed"
        );
        assert_eq!(store.path("p", Variant::Gate, "command", &k), None);
        assert!(reg.get(&item_id(Variant::Gate, "p", &k)).is_none());
        let left: Vec<_> = fs::read_dir(store.dir())
            .map(|d| d.flatten().map(|e| e.file_name()).collect())
            .unwrap_or_default();
        assert!(left.is_empty(), "{left:?}");
    }

    // [D] tmpfs roots (spec §6.2, review finding 5): a link lost mid-copy leaves the bytes here; the copy taken up
    // again starts at their end, a chunk at another offset is refused, and the artifact is whole at the end
    #[test]
    fn an_import_resumes_from_its_part() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (_, digest, tar) = source(a.path(), 'c');
        let store = Store::at(b.path());
        let mut reg = Register::open(b.path()).unwrap();
        let k = key('c');
        let total = tar.len() as u64;
        let third = tar.len() / 3;
        {
            let mut i =
                Import::begin(&store, "p", Variant::Gate, "command", &k, total, &digest).unwrap();
            i.write(0, &tar[..third]).unwrap();
        }
        let mut i =
            Import::begin(&store, "p", Variant::Gate, "command", &k, total, &digest).unwrap();
        assert_eq!(i.have(), third as u64);
        assert!(
            i.write(0, &tar[..third]).is_err(),
            "a chunk at an old offset"
        );
        assert_eq!(i.write(third as u64, &tar[third..]).unwrap(), total);
        let there = i.finish(&mut reg, 30).unwrap();
        assert_eq!(content_digest(&there).unwrap(), digest);
    }
}
