//! An artifact received from another machine (artifact placement spec §6.2): the target runner's half of a copy.
//!
//! - A copy is an item of the register (`import:<variant>:<project>:<key>`) before its first byte (rule R1), with its
//!   folder `imports/<name>/{claim,stream,part/}`: the copy holds `claim` shared while it lives (rule R3), so a second
//!   import of the key finds a live maker, and a restart finds a dead one.
//! - The bytes go into `imports/<name>/stream`, a file that outlives a lost link: its length is the offset the copy
//!   resumes from ([`Import::have`]), and a chunk at any other offset is refused.
//! - At the end the stream becomes the artifact: a folder kind is unpacked into the copy's part ([`super::store`]),
//!   an image is loaded by podman after its id (read from the archive) is on the copy's item. The content digest must
//!   be the source's; else nothing is committed. The folder and the item go when the copy ends.

use std::path::{Path, PathBuf};

use forseti::ArtifactKey;
use forseti::artifact::Variant;
use forseti::disk::state::{Event, ItemState};
use forseti::disk::{DiskItem, ItemKind};

use super::image;
use super::store::{Begun, Store};
use crate::sync::register::{Change, Register};

/// The folder of the copies under the runner folder.
pub const DIR: &str = "imports";
/// The stream's file in a copy's folder.
const STREAM: &str = "stream";
/// The claim of a copy's folder.
pub const CLAIM: &str = "claim";
/// What holds a copy's item while the copy lives (the register's holder name).
const HOLDER: &str = "copy import";

/// The register id of the import of artifact KEY of PROJECT and VARIANT.
pub fn import_id(variant: Variant, project: &str, key: &ArtifactKey) -> String {
    format!("import:{}:{project}:{}", variant.name(), key.0)
}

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
    /// The copy's claim on `imports/<name>/claim`, held from [`Import::open`] to the copy's end (or its drop).
    claim: Option<eitri::claim::Claim>,
    /// The copy's maker lock ([`crate::sync::guard::take_lock`]), alone, from before its entry to its end.
    lock: Option<eitri::claim::Claim>,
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
        let mut i = Import {
            file: PathBuf::new(),
            store: store.clone(),
            project: project.into(),
            variant,
            kind: kind.into(),
            key: key.clone(),
            total,
            digest: digest.into(),
            claim: None,
            lock: None,
        };
        i.file = i.maker().join(STREAM);
        Ok(i)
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
        let dir = self.maker();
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

    /// The copy ended, well or not: its folder goes, and its item with it (the folder first: an entry with no folder is
    /// harmless, a folder with no entry is `unknown`).
    fn end(&self, b: &saman::Blocking, reg: &mut Register) {
        let folder = self.maker();
        if let Err(e) = eitri::fs::remove_dir_all(b, &folder)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(folder = %folder.display(), error = %e, "an import's folder stays");
            return;
        }
        if reg.get(&self.import_id()).is_some()
            && let Err(e) = reg.remove(b, &self.import_id())
        {
            tracing::warn!(error = %e, "an import's item stays");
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
        self.end(b, reg);
        out
    }

    fn unpack_and_commit(
        &self,
        b: &saman::Blocking,
        reg: &mut Register,
        now: u64,
    ) -> villa::Result<PathBuf> {
        let mut part = match self.store.begin_at(
            b,
            &self.maker(),
            &self.project,
            self.variant,
            &self.kind,
            &self.key,
        )? {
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

    /// The stream's archive unpacked into PART, each entry with the time the source sent (its own there): a build that
    /// reads the copy sees no change where none was. tar sets a file's time; a folder's time is set last, when every
    /// entry in it is written.
    fn unpack_into(&self, b: &saman::Blocking, part: &Path) -> villa::Result<()> {
        let f = eitri::fs::open(b, &self.file).map_err(|e| io_err(&self.file, e))?;
        let mut a = tar::Archive::new(f);
        a.set_preserve_permissions(true);
        a.set_preserve_mtime(true);
        a.set_unpack_xattrs(false);
        let mut dirs = vec![];
        for entry in a.entries().map_err(|e| io_err(part, e))? {
            let mut entry = entry.map_err(|e| io_err(part, e))?;
            if entry.header().entry_type().is_dir()
                && let Ok(t) = entry.header().mtime()
            {
                let rel = entry.path().map_err(|e| io_err(part, e))?.into_owned();
                dirs.push((rel, t));
            }
            entry.unpack_in(part).map_err(|e| io_err(part, e))?;
        }
        for (rel, t) in dirs {
            let at = part.join(&rel);
            let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(t);
            eitri::fs::open(b, &at)
                .and_then(|d| d.set_times(std::fs::FileTimes::new().set_modified(when)))
                .map_err(|e| io_err(&at, e))?;
        }
        Ok(())
    }

    /// The folder of this copy as a maker of the artifact: `imports/<name>` (its part is `imports/<name>/part`).
    fn maker(&self) -> PathBuf {
        self.store.root().join("imports").join(Store::name(
            &self.project,
            self.variant,
            &self.kind,
            &self.key,
        ))
    }

    /// The register id of this copy's own item (`import:<variant>:<project>:<key>`): its folder, its stream and, for an
    /// image, the podman image it names before podman has it.
    pub fn import_id(&self) -> String {
        import_id(self.variant, &self.project, &self.key)
    }

    /// Makes the copy an item before its first byte (rule R1): the register entry, the folder, the claim, and the hold
    /// of the copy. A copy of the key whose claim another process holds is told to try again (`unavailable`) and
    /// changes nothing.
    pub fn open(&mut self, b: &saman::Blocking, reg: &mut Register, now: u64) -> villa::Result<()> {
        let folder = self.maker();
        let claim = folder.join(CLAIM);
        let id = self.import_id();
        // the one decision of who makes this copy: the maker's lock, alone (a second process is told `unavailable`),
        // before the entry and the folder, and held for the copy's life
        self.lock = Some(crate::sync::guard::take_lock(b, reg.root(), &id, true)?);
        reg.transition(
            b,
            &id,
            Change::Add {
                item: DiskItem {
                    id: id.clone(),
                    kind: ItemKind::Artifact,
                    owner: self.project.clone(),
                    machine: String::new(),
                    bytes: 0,
                    last_used: now,
                    created: now,
                    name: None,
                    budget_bytes: None,
                    shared: 0,
                    family: None,
                    sizing: Default::default(),
                    trust: forseti::JobTrust::PrivateKeys,
                },
                rel: Path::new(DIR).join(Store::name(
                    &self.project,
                    self.variant,
                    &self.kind,
                    &self.key,
                )),
                making: false,
            },
            now,
        )?;
        eitri::fs::create_dir_all(b, &folder).map_err(|e| io_err(&folder, e))?;
        self.claim = Some(
            eitri::claim::take(b, &claim)
                .map_err(|e| villa::Error::unavailable(format!("the copy's claim: {e}")))?,
        );
        if !matches!(reg.state(&id), Some(ItemState::Held { .. })) {
            reg.transition(b, &id, Change::State(Event::Hold(HOLDER.into())), now)?;
        }
        Ok(())
    }

    /// The copy ended without making the artifact: its item is at rest, so the guard may remove it (and its image).
    fn release(&self, b: &saman::Blocking, reg: &mut Register) {
        if let Err(e) = crate::artifact::export::release(
            b,
            reg,
            &self.import_id(),
            crate::sync::register::epoch_s(),
        ) {
            tracing::warn!(error = %e, "an import's item stays held");
        }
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
        rm_image: &dyn Fn(&str) -> std::io::Result<()>,
        now: u64,
    ) -> villa::Result<String> {
        self.whole(b)?;
        // the id the archive holds, read before podman sees it: a stream of another image loads nothing
        let expected = match image::archive_id(b, &self.file) {
            Ok(id) if image::digest_of(&id) == self.digest => id,
            other => {
                let why = other.map_or_else(
                    |e| e.to_string(),
                    |id| format!("the archive holds {id}, not the source's {}", self.digest),
                );
                self.end(b, reg);
                return Err(villa::Error::invalid(format!(
                    "the image archive of {}: {why}",
                    self.key.0
                )));
            }
        };
        // rule R4 and R1: the copy's item names the image before podman has it, so a crash after the load leaves an owner
        let id = self.import_id();
        if reg.get(&id).is_some() {
            reg.transition(b, &id, Change::Image(expected.clone()), now)?;
        }
        let loaded = match load(&self.file) {
            Ok(l) => l,
            Err(e) => {
                // the item stays, naming the image: the guard drops it when it removes the item
                self.release(b, reg);
                return Err(e);
            }
        };
        let out = self.commit_loaded(b, reg, &loaded, &expected, rm_image, now);
        self.end(b, reg);
        out
    }

    fn commit_loaded(
        &self,
        b: &saman::Blocking,
        reg: &mut Register,
        loaded: &str,
        expected: &str,
        rm_image: &dyn Fn(&str) -> std::io::Result<()>,
        now: u64,
    ) -> villa::Result<String> {
        if image::digest_of(loaded) != self.digest {
            // podman made an image the archive did not name: it is nobody's
            if loaded != expected
                && let Err(e) = rm_image(loaded)
            {
                tracing::warn!(image = %loaded, error = %e, "a loaded image of another id stays");
            }
            return Err(villa::Error::invalid(format!(
                "the image loaded for {} is {loaded}, not the source's {}",
                self.key.0, self.digest
            )));
        }
        let part = match self.store.begin_at(
            b,
            &self.maker(),
            &self.project,
            self.variant,
            "image",
            &self.key,
        )? {
            Begun::Present(_) => {
                // the key is committed (another copy or build): the loaded image has no owner but this copy, which ends
                if let Err(e) = rm_image(loaded) {
                    tracing::warn!(image = %loaded, error = %e, "a loaded image of a present key stays");
                }
                return Ok(loaded.to_string());
            }
            Begun::Part(p) => p,
        };
        let rec = image::Recorded {
            id: loaded.to_string(),
            source: "copied".into(),
            reference: None,
        };
        image::commit(b, part, &rec, reg, now)?;
        Ok(loaded.to_string())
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

    // [D] tmpfs root (runner disk owners design, test 8; B4) A copy is an item before its first byte: `open` adds
    // `import:<..>` (held by its copy), makes the folder with its claim and a live claim shows the maker.
    #[test]
    fn an_import_is_an_item_before_its_first_byte() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let store = Store::at(t.path());
            let mut reg = Register::open(b, t.path()).unwrap();
            let k = key('8');
            let mut i =
                Import::begin(&store, "p", Variant::Gate, "command", &k, 10, "sha256:x").unwrap();
            i.open(b, &mut reg, 5).unwrap();
            let id = i.import_id();
            assert!(matches!(
                reg.state(&id),
                Some(forseti::disk::state::ItemState::Held { .. })
            ));
            let (_, rel) = reg.get(&id).expect("the import is an item");
            assert!(rel.starts_with("imports"), "{rel:?}");
            assert_eq!(
                eitri::claim::probe(b, &t.path().join(&rel).join("claim")).unwrap(),
                eitri::claim::Probe::Live,
                "its copy holds the claim"
            );
        })
        .unwrap();
    }

    /// An OCI archive whose first manifest names config digest CONFIG.
    fn oci_archive(config: &str) -> Vec<u8> {
        let mut out = vec![];
        {
            let mut tar = tar::Builder::new(&mut out);
            let manifest = format!("{{\"config\":{{\"digest\":\"sha256:{config}\"}}}}");
            let index = "{\"manifests\":[{\"digest\":\"sha256:aa11\"}]}";
            for (name, text) in [
                ("index.json", index.to_string()),
                ("blobs/sha256/aa11", manifest),
            ] {
                let mut h = tar::Header::new_gnu();
                h.set_size(text.len() as u64);
                h.set_mode(0o644);
                h.set_cksum();
                tar.append_data(&mut h, name, text.as_bytes()).unwrap();
            }
            tar.finish().unwrap();
        }
        out
    }

    /// An image import of KEY whose stream is the archive of config CONFIG and whose digest is `sha256:<WANT>`, all bytes
    /// written, opened in REG.
    fn image_import(
        b: &saman::Blocking,
        store: &Store,
        reg: &mut Register,
        k: &ArtifactKey,
        (config, want): (&str, &str),
    ) -> Import {
        let tar = oci_archive(config);
        let mut i = Import::begin(
            store,
            "p",
            Variant::Gate,
            "image",
            k,
            tar.len() as u64,
            &format!("sha256:{want}"),
        )
        .unwrap();
        i.open(b, reg, 5).unwrap();
        i.write(b, 0, &tar).unwrap();
        i
    }

    // [D] tmpfs root (test 12; B5) An archive whose image is not the one the hub named is refused before podman sees it:
    // `load` is never called.
    #[test]
    fn an_image_archive_with_another_id_loads_nothing() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let store = Store::at(t.path());
            let mut reg = Register::open(b, t.path()).unwrap();
            let k = key('9');
            let i = image_import(b, &store, &mut reg, &k, (&"c".repeat(64), &"d".repeat(64)));
            let loads = std::cell::Cell::new(0);
            let load = |_: &Path| {
                loads.set(loads.get() + 1);
                Ok("c".repeat(64))
            };
            let r = i.finish_image(b, &mut reg, &load, &|_| Ok(()), 9);
            assert!(r.is_err(), "another image was taken");
            assert_eq!(loads.get(), 0, "podman loaded an archive of another id");
        })
        .unwrap();
    }

    // [D] tmpfs root (test 13; B5) An image import of a key that is committed already: the import item names the loaded
    // image, and its removal drops the image (no other entry names it).
    #[test]
    fn an_image_import_of_a_present_key_drops_the_loaded_image() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let store = Store::at(t.path());
            let mut reg = Register::open(b, t.path()).unwrap();
            let k = key('a');
            let hex = "e".repeat(64);
            // the key is here already
            let part = store
                .begin(b, "p", Variant::Gate, "image", &k)
                .unwrap()
                .part()
                .unwrap();
            part.commit(b, &mut reg, 3).unwrap();
            let i = image_import(b, &store, &mut reg, &k, (&hex, &hex));
            let asked = std::cell::RefCell::new(vec![]);
            let rm = |id: &str| {
                asked.borrow_mut().push(id.to_string());
                Ok(())
            };
            let id = i
                .finish_image(b, &mut reg, &|_| Ok(hex.clone()), &rm, 9)
                .unwrap();
            assert_eq!(id, hex);
            assert_eq!(
                *asked.borrow(),
                vec![hex.clone()],
                "the loaded image of a present key stays"
            );
        })
        .unwrap();
    }

    // [D] tmpfs root (test 14; B5) A crash after the load: the import item named the expected id before podman had it, so
    // the guard's removal of that item drops the image once.
    #[test]
    fn an_image_import_crash_after_the_load_is_owned_by_its_import() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let store = Store::at(t.path());
            let mut reg = Register::open(b, t.path()).unwrap();
            let k = key('b');
            let hex = "f".repeat(64);
            let i = image_import(b, &store, &mut reg, &k, (&hex, &hex));
            let id = i.import_id();
            // the load fails (the process stops there): the item stays, naming the image
            let r = i.finish_image(
                b,
                &mut reg,
                &|_| Err(villa::Error::io("a crash")),
                &|_| Ok(()),
                9,
            );
            assert!(r.is_err());
            assert_eq!(reg.image_of(&id).as_deref(), Some(hex.as_str()));
            crate::sync::guard::restart(b, &mut reg);
            let asked = std::cell::RefCell::new(vec![]);
            let rm = |i: &str| {
                asked.borrow_mut().push(i.to_string());
                Ok(())
            };
            let evict = forseti::disk::plan::Evict {
                id: id.clone(),
                step: 3,
                why: forseti::disk::plan::Why::Step(3),
                score: None,
                rule: "disk.clean-below".into(),
            };
            crate::sync::guard::remove_one(b, &mut reg, &id, &evict, &rm).unwrap();
            assert_eq!(*asked.borrow(), vec![hex], "the image goes with its import");
        })
        .unwrap();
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

    /// Sets the access and modification times of P to SECS.
    fn set_times(p: &Path, secs: i64) {
        use rustix::fs::{AtFlags, CWD, Timespec, Timestamps, utimensat};
        let t = Timespec {
            tv_sec: secs,
            tv_nsec: 0,
        };
        let ts = Timestamps {
            last_access: t,
            last_modification: t,
        };
        utimensat(CWD, p, &ts, AtFlags::empty()).unwrap();
    }

    // [D] tmpfs roots (the held-inputs findings of 2026-12-20, P4): a copy from another machine keeps the times its
    // files and folders have at the source, for every folder kind; the stream of one folder is still one stream. A
    // build that reads the copy (cargo's `rerun-if-changed` on a vendored folder) then sees no change where none was.
    #[test]
    fn a_copy_keeps_the_times_its_files_and_folders_have_at_the_source() {
        use std::os::unix::fs::MetadataExt;
        saman::entry(|b2| {
            let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let store = Store::at(a.path());
            let mut reg = Register::open(b2, a.path()).unwrap();
            let k = key('e');
            let part = store
                .begin(b2, "p", Variant::Gate, "fetch", &k)
                .unwrap()
                .part()
                .unwrap();
            let file = part.path().join("vendor/c-1.0/src/lib.rs");
            eitri::fs::create_dir_all(b2, file.parent().unwrap()).unwrap();
            eitri::replace_file(b2, &file, b"fn f() {}").unwrap();
            set_times(&file, 1000);
            set_times(&part.path().join("vendor/c-1.0/src"), 2000);
            let done = part.commit(b2, &mut reg, 10).unwrap();
            let digest = content_digest(b2, &done).unwrap();
            let (mut tar, mut again) = (vec![], vec![]);
            write_tar(b2, &done, &mut tar).unwrap();
            write_tar(b2, &done, &mut again).unwrap();
            assert_eq!(again, tar, "one folder, one stream");
            let there_store = Store::at(b.path());
            let mut there_reg = Register::open(b2, b.path()).unwrap();
            let mut i = Import::begin(
                &there_store,
                "p",
                Variant::Gate,
                "fetch",
                &k,
                tar.len() as u64,
                &digest,
            )
            .unwrap();
            i.write(b2, 0, &tar).unwrap();
            let there = i.finish(b2, &mut there_reg, 20).unwrap();
            let mtime = |p: &str| {
                eitri::fs::symlink_metadata(b2, there.join(p))
                    .unwrap()
                    .mtime()
            };
            assert_eq!(mtime("vendor/c-1.0/src/lib.rs"), 1000, "the file's time");
            assert_eq!(mtime("vendor/c-1.0/src"), 2000, "the folder's time");
            // a copy whose files the store holds already (another key's artifact) becomes links, with the same times
            let mut again = Import::begin(
                &there_store,
                "p",
                Variant::Gate,
                "fetch",
                &key('f'),
                tar.len() as u64,
                &digest,
            )
            .unwrap();
            again.write(b2, 0, &tar).unwrap();
            let linked = again.finish(b2, &mut there_reg, 30).unwrap();
            let src = eitri::fs::symlink_metadata(b2, linked.join("vendor/c-1.0/src")).unwrap();
            assert_eq!(src.mtime(), 2000, "the folder's time in a copy of links");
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
