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

use super::image;
use super::store::{Begun, Store};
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

    /// The source's stream is TOTAL bytes (each chunk says so): the import ends there.
    pub fn expect(&mut self, total: u64) {
        self.total = total;
    }

    /// Whether every byte of the stream is here.
    pub fn complete(&self, b: &saman::Blocking) -> bool {
        self.total > 0 && self.have(b) == self.total
    }

    /// The artifact's kind.
    pub fn kind(&self) -> &str {
        &self.kind
    }

    /// The bytes here: the offset the next chunk must have.
    pub fn have(&self, b: &saman::Blocking) -> u64 {
        eitri::fs::metadata(b, &self.file).map_or(0, |m| m.len())
    }

    /// Adds BYTES at OFFSET (refused unless OFFSET is [`Import::have`]). Returns the bytes here after.
    pub fn write(&mut self, b: &saman::Blocking, offset: u64, bytes: &[u8]) -> villa::Result<u64> {
        let have = self.have(b);
        if offset != have {
            return Err(villa::Error::refused(format!(
                "a chunk at {offset}: the copy has {have} bytes"
            )));
        }
        if have + bytes.len() as u64 > self.total {
            return Err(villa::Error::invalid(format!(
                "a chunk past the end: {} of {} bytes",
                have + bytes.len() as u64,
                self.total
            )));
        }
        let dir = self.store.dir();
        eitri::fs::create_dir_all(b, &dir).map_err(|e| io_err(&dir, e))?;
        let mut f = eitri::open_append(b, &self.file, Some(0o600))
            .map_err(|e| villa::Error::io(format!("{}: {e}", self.file.display())))?;
        std::io::Write::write_all(&mut f, bytes).map_err(|e| io_err(&self.file, e))?;
        eitri::sync::data(b, &f).map_err(|e| io_err(&self.file, e))?;
        Ok(self.have(b))
    }

    /// The whole stream is here, or an error that says how much is.
    fn whole(&self, b: &saman::Blocking) -> villa::Result<()> {
        let have = self.have(b);
        if have == self.total {
            Ok(())
        } else {
            Err(villa::Error::invalid(format!(
                "the copy has {have} of {} bytes",
                self.total
            )))
        }
    }

    /// The stream file is removed (the copy ended, well or not).
    fn drop_stream(&self, b: &saman::Blocking) {
        if let Err(e) = eitri::fs::remove_file(b, &self.file)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(file = %self.file.display(), error = %e, "an import's stream stays");
        }
    }

    /// Makes the stream the artifact of a folder kind: unpacked into a part, its digest checked, committed into REG at
    /// NOW. Returns its folder. A wrong digest commits nothing and removes the stream.
    pub fn finish(
        self,
        b: &saman::Blocking,
        reg: &mut Register,
        now: u64,
    ) -> villa::Result<PathBuf> {
        self.whole(b)?;
        let out = self.unpack_and_commit(b, reg, now);
        self.drop_stream(b);
        out
    }

    fn unpack_and_commit(
        &self,
        b: &saman::Blocking,
        reg: &mut Register,
        now: u64,
    ) -> villa::Result<PathBuf> {
        let mut part =
            match self
                .store
                .begin(b, &self.project, self.variant, &self.kind, &self.key)?
            {
                Begun::Present(at) => return Ok(at),
                Begun::Part(p) => p,
            };
        if let Err(e) = self.unpack_into(b, part.path()) {
            // the part is removed with nothing committed
            part.abandon(b);
            return Err(e);
        }
        // the commit's one pass over the files checks the digest before the folder moves (a wrong one removes the part)
        part.expect_digest(&self.digest);
        part.commit(b, reg, now)
    }

    /// The stream's archive unpacked into PART.
    fn unpack_into(&self, b: &saman::Blocking, part: &Path) -> villa::Result<()> {
        let f = eitri::fs::open(b, &self.file).map_err(|e| io_err(&self.file, e))?;
        let mut a = tar::Archive::new(f);
        a.set_preserve_permissions(true);
        a.set_preserve_mtime(false);
        a.set_unpack_xattrs(false);
        a.unpack(part).map_err(|e| io_err(part, e))
    }

    /// The register id of the artifact this copy makes.
    pub fn item_id(&self) -> String {
        forseti::artifact::item_id(self.variant, &self.project, &self.key)
    }

    /// Makes the stream an image artifact: LOAD loads the archive at the path it is given and answers the image id,
    /// which must be the digest; the item is committed into REG at NOW. Returns the image id.
    pub fn finish_image(
        self,
        b: &saman::Blocking,
        reg: &mut Register,
        load: &dyn Fn(&Path) -> villa::Result<String>,
        now: u64,
    ) -> villa::Result<String> {
        self.whole(b)?;
        let out = self.load_and_commit(b, reg, load, now);
        self.drop_stream(b);
        out
    }

    fn load_and_commit(
        &self,
        b: &saman::Blocking,
        reg: &mut Register,
        load: &dyn Fn(&Path) -> villa::Result<String>,
        now: u64,
    ) -> villa::Result<String> {
        let id = load(&self.file)?;
        if image::digest_of(&id) != self.digest {
            return Err(villa::Error::invalid(format!(
                "the image loaded for {} is {id}, not the source's {}",
                self.key.0, self.digest
            )));
        }
        let part = match self
            .store
            .begin(b, &self.project, self.variant, "image", &self.key)?
        {
            Begun::Present(_) => return Ok(id),
            Begun::Part(p) => p,
        };
        let rec = image::Recorded {
            id: id.clone(),
            source: "copied".into(),
            reference: None,
        };
        image::commit(b, part, &rec, reg, now)?;
        Ok(id)
    }
}

fn io_err(p: &Path, e: std::io::Error) -> villa::Error {
    villa::Error::io(format!("the import: {}: {e}", p.display())).with_source(e)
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
    fn source(b: &saman::Blocking, t: &Path, c: char) -> (PathBuf, String, Vec<u8>) {
        let store = Store::at(t);
        let mut reg = Register::open(b, t).unwrap();
        let part = store
            .begin(b, "p", Variant::Gate, "command", &key(c))
            .unwrap()
            .part()
            .unwrap();
        for (path, text, mode) in [
            ("bin/tool", "#!/bin/sh\necho hi\n", 0o755),
            ("share/a.txt", "a", 0o644),
            ("z", "zz", 0o600),
        ] {
            let p = part.path().join(path);
            eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
            eitri::replace_file(b, &p, text.as_bytes()).unwrap();
            eitri::fs::set_permissions(b, &p, fs::Permissions::from_mode(mode)).unwrap();
        }
        let done = part.commit(b, &mut reg, 10).unwrap();
        let digest = content_digest(b, &done).unwrap();
        let mut tar = vec![];
        let n = write_tar(b, &done, &mut tar).unwrap();
        assert_eq!(n, tar.len() as u64);
        (done, digest, tar)
    }

    // [D] tmpfs roots (spec §6.2): a folder sent as its tar stream in two chunks is the same artifact on the target:
    // the same digest, the same files and modes, committed and registered under the same item id
    #[test]
    fn a_folder_round_trips_with_its_digest() {
        saman::entry(|b2| {
            let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let (done, digest, tar) = source(b2, a.path(), 'c');
            assert!(!tar.is_empty(), "an empty stream");
            let again = {
                let mut t = vec![];
                write_tar(b2, &done, &mut t).unwrap();
                t
            };
            assert_eq!(again, tar, "one folder, one stream");
            let store = Store::at(b.path());
            let mut reg = Register::open(b2, b.path()).unwrap();
            let k = key('c');
            let total = tar.len() as u64;
            let mut i =
                Import::begin(&store, "p", Variant::Gate, "command", &k, total, &digest).unwrap();
            let half = tar.len() / 2;
            assert_eq!(i.write(b2, 0, &tar[..half]).unwrap(), half as u64);
            assert_eq!(i.write(b2, half as u64, &tar[half..]).unwrap(), total);
            let there = i.finish(b2, &mut reg, 20).unwrap();
            assert_eq!(
                store.path(b2, "p", Variant::Gate, "command", &k),
                Some(there.clone())
            );
            assert_eq!(content_digest(b2, &there).unwrap(), digest);
            let mode = eitri::fs::metadata(b2, there.join("bin/tool"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o111, 0o111, "{mode:o}");
            assert_eq!(
                eitri::fs::read(b2, there.join("share/a.txt")).unwrap(),
                b"a"
            );
            assert!(reg.get(&item_id(Variant::Gate, "p", &k)).is_some());
        })
        .unwrap();
    }

    // [D] tmpfs roots (runners repair batch 11: a 40 934-file import ran 65 s in its last chunk, four reads of every
    // file): the end of an import reads each file once, for the digest, the blob store and the register together; the
    // register holds the digest, so the `imported` frame needs no read; a wrong digest still commits nothing
    #[test]
    fn an_import_reads_each_file_once() {
        saman::entry(|b2| {
            let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let (done, digest, tar) = source(b2, a.path(), 'c');
            let files: u64 = crate::artifact::store::entries(b2, &done)
                .unwrap()
                .into_iter()
                .map(|(_, _, e)| match e {
                    crate::artifact::store::Entry::File { size, .. } => size,
                    _ => 0,
                })
                .sum();
            let store = Store::at(b.path());
            let mut reg = Register::open(b2, b.path()).unwrap();
            let k = key('c');
            let mut i = Import::begin(
                &store,
                "p",
                Variant::Gate,
                "command",
                &k,
                tar.len() as u64,
                &digest,
            )
            .unwrap();
            i.write(b2, 0, &tar).unwrap();
            let before = crate::artifact::store::hashed_bytes();
            i.finish(b2, &mut reg, 20).unwrap();
            let read = crate::artifact::store::hashed_bytes() - before;
            assert_eq!(
                read, files,
                "bytes read for hashing, of {files} in the files"
            );
            assert_eq!(
                reg.digest_of(&item_id(Variant::Gate, "p", &k)),
                Some(digest.clone()),
                "the register holds the digest"
            );
            // a wrong digest: caught by that one read, nothing committed
            let c = key('d');
            let mut bad = Import::begin(
                &store,
                "p",
                Variant::Gate,
                "command",
                &c,
                tar.len() as u64,
                "sha256:0000",
            )
            .unwrap();
            bad.write(b2, 0, &tar).unwrap();
            assert!(bad.finish(b2, &mut reg, 21).is_err());
            assert_eq!(store.path(b2, "p", Variant::Gate, "command", &c), None);
            assert!(reg.get(&item_id(Variant::Gate, "p", &c)).is_none());
        })
        .unwrap();
    }

    // [D] tmpfs roots (spec §6.2): a stream whose artifact has another digest than the source's commits nothing: no
    // artifact, no item, no part and no stream file are left
    #[test]
    fn an_import_with_a_wrong_digest_leaves_no_artifact() {
        saman::entry(|b2| {
            let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let (_, _, tar) = source(b2, a.path(), 'c');
            let store = Store::at(b.path());
            let mut reg = Register::open(b2, b.path()).unwrap();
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
            i.write(b2, 0, &tar).unwrap();
            assert!(
                i.finish(b2, &mut reg, 20).is_err(),
                "a wrong digest is committed"
            );
            assert_eq!(store.path(b2, "p", Variant::Gate, "command", &k), None);
            assert!(reg.get(&item_id(Variant::Gate, "p", &k)).is_none());
            let left: Vec<_> = eitri::fs::read_dir(b2, store.dir())
                .map(|d| d.flatten().map(|e| e.file_name()).collect())
                .unwrap_or_default();
            assert!(left.is_empty(), "{left:?}");
        })
        .unwrap();
    }

    // [D] tmpfs roots (spec §6.2, review finding 5): a link lost mid-copy leaves the bytes here; the copy taken up
    // again starts at their end, a chunk at another offset is refused, and the artifact is whole at the end
    #[test]
    fn an_import_resumes_from_its_part() {
        saman::entry(|b2| {
            let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let (_, digest, tar) = source(b2, a.path(), 'c');
            let store = Store::at(b.path());
            let mut reg = Register::open(b2, b.path()).unwrap();
            let k = key('c');
            let total = tar.len() as u64;
            let third = tar.len() / 3;
            {
                let mut i =
                    Import::begin(&store, "p", Variant::Gate, "command", &k, total, &digest)
                        .unwrap();
                i.write(b2, 0, &tar[..third]).unwrap();
            }
            let mut i =
                Import::begin(&store, "p", Variant::Gate, "command", &k, total, &digest).unwrap();
            assert_eq!(i.have(b2), third as u64);
            assert!(
                i.write(b2, 0, &tar[..third]).is_err(),
                "a chunk at an old offset"
            );
            assert_eq!(i.write(b2, third as u64, &tar[third..]).unwrap(), total);
            let there = i.finish(b2, &mut reg, 30).unwrap();
            assert_eq!(content_digest(b2, &there).unwrap(), digest);
        })
        .unwrap();
    }
}
