//! The artifact store: `<root>/artifacts/<project>@<role>@<kind>@<key>/`, one folder per committed artifact.
//!
//! - **Parts.** A build writes `<name>.part` ([`Store::begin`]) and [`PartDir::commit`] renames it into place, so a
//!   half-made artifact is never at a name [`Store::path`] answers. A part that is dropped without a commit (a failed
//!   build) is removed; one left by a crash is replaced by the next `begin` of that key.
//! - **Presence.** The store is the one owner of whether a key is here: `begin` (and `resume`) of a committed key
//!   answers [`Begun::Present`], and the build is the same artifact (a key names its content), used as it is and never
//!   committed again. The hub's view of where an artifact is derives from what its builds answered.
//! - **Read-only.** A committed artifact's files lose their write bits; a job mounts the folder read-only on top.
//! - **Register.** Commit adds the artifact to the disk register as an `Artifact` item, id
//!   [`forseti::artifact::item_id`], owned by the project. The guard keeps it while the hub's pins name it active, and
//!   evicts it by age or budget otherwise.
//! - **Blobs.** Commit links each regular file of the artifact to the runner's content store ([`super::blobs`]), so a
//!   file that two artifacts hold costs its bytes once; the store is one `Blobs` item of the register.
//! - **Paths.** The project and role are in the folder's name, so two projects' (or a gate's and an author's) builds of
//!   one key are two folders and two register items. Every word is one path component ([`component`]).

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use forseti::artifact::{Variant, item_id};
use forseti::disk::{DiskItem, ItemKind};
use forseti::{ArtifactKey, JobTrust};

use super::{blobs, key_ok};
use crate::sync::cache::component;
use crate::sync::register::{Change, Register};

/// The folder of the store under the runner folder.
pub const DIR: &str = "artifacts";

/// The kinds a store keeps.
pub const KINDS: [&str; 3] = ["image", "command", "fetch"];

/// The artifacts of the runner folder ROOT.
#[derive(Clone, Debug)]
pub struct Store {
    root: PathBuf,
}

/// An artifact being built: its folder is `<name>.part` until [`PartDir::commit`].
#[derive(Debug)]
pub struct PartDir {
    part: PathBuf,
    done: PathBuf,
    project: String,
    variant: Variant,
    key: ArtifactKey,
    committed: bool,
    /// What the build cost, seconds (`max(cpu_s, wall_s)` of its job): the commit records it (runner disk spec §5.1).
    cost_s: Option<f64>,
    /// The content digest the commit must find (a copy's: the source's), else the commit fails and nothing is kept.
    expect: Option<String>,
}

/// What [`Store::begin`] answers: a part to build into, or the folder of the key's committed artifact. A key names the
/// artifact's content, so a second build of a committed key is the same artifact: it is used as it is, never built or
/// committed again. The store is the one owner of whether a key is present here.
#[derive(Debug)]
pub enum Begun {
    Part(PartDir),
    Present(PathBuf),
}

impl Begun {
    /// The part, for a caller that must build: a present key says where it is.
    pub fn part(self) -> villa::Result<PartDir> {
        match self {
            Begun::Part(p) => Ok(p),
            Begun::Present(at) => Err(villa::Error::conflict(format!(
                "the artifact at {} is committed already",
                at.display()
            ))),
        }
    }
}

fn io_err(what: &str, p: &Path, e: std::io::Error) -> villa::Error {
    villa::Error::io(format!("the artifact store: {what} {}: {e}", p.display())).with_source(e)
}

impl Store {
    /// The store of runner folder ROOT.
    pub fn at(root: &Path) -> Store {
        Store {
            root: root.to_path_buf(),
        }
    }

    /// `<root>/artifacts`.
    pub fn dir(&self) -> PathBuf {
        self.root.join(DIR)
    }

    /// The folder name of artifact KEY of PROJECT, VARIANT and KIND under [`Store::dir`].
    pub(crate) fn name(project: &str, variant: Variant, kind: &str, key: &ArtifactKey) -> String {
        format!("{}@{}@{kind}@{}", component(project), variant.name(), key.0)
    }

    fn check(kind: &str, key: &ArtifactKey) -> villa::Result<()> {
        if !KINDS.contains(&kind) {
            return Err(villa::Error::invalid(format!(
                "an artifact is an image or a command, not {kind:?}"
            )));
        }
        if !key_ok(&key.0) {
            return Err(villa::Error::invalid(format!(
                "an artifact's key is 64 hex digits, not {:?}",
                key.0
            )));
        }
        Ok(())
    }

    /// Starts the artifact KEY of PROJECT in ROLE: an empty `<name>.part` folder (one a crash left is replaced). A key
    /// that is committed already answers [`Begun::Present`] with its folder.
    pub fn begin(
        &self,
        b: &saman::Blocking,
        project: &str,
        variant: Variant,
        kind: &str,
        key: &ArtifactKey,
    ) -> villa::Result<Begun> {
        Self::check(kind, key)?;
        let dir = self.dir();
        let done = dir.join(Self::name(project, variant, kind, key));
        if eitri::fs::present(b, &done) {
            return Ok(Begun::Present(done));
        }
        let part = done.with_file_name(format!(
            "{}.part",
            done.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
        ));
        eitri::fs::create_dir_all(b, &dir).map_err(|e| io_err("making", &dir, e))?;
        if eitri::fs::present(b, &part) {
            eitri::fs::remove_dir_all(b, &part).map_err(|e| io_err("clearing", &part, e))?;
        }
        eitri::fs::create_dir(b, &part).map_err(|e| io_err("making", &part, e))?;
        Ok(Begun::Part(PartDir {
            part,
            done,
            project: project.to_string(),
            variant,
            key: key.clone(),
            committed: false,
            cost_s: None,
            expect: None,
        }))
    }

    /// The part [`PartDir::release`] left for KEY of PROJECT in ROLE, taken up again to commit or drop: the build ran in
    /// another process, so the part outlives the `begin` that made it. A key with no part that is committed answers
    /// [`Begun::Present`]: its `begin` found it there.
    pub fn resume(
        &self,
        b: &saman::Blocking,
        project: &str,
        variant: Variant,
        kind: &str,
        key: &ArtifactKey,
    ) -> villa::Result<Begun> {
        Self::check(kind, key)?;
        let done = self.dir().join(Self::name(project, variant, kind, key));
        let part = done.with_file_name(format!(
            "{}.part",
            done.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
        ));
        if !eitri::fs::is_dir(b, &part) {
            if eitri::fs::present(b, &done) {
                return Ok(Begun::Present(done));
            }
            return Err(villa::Error::not_found(format!(
                "no part of the artifact {} is being built",
                key.0
            )));
        }
        Ok(Begun::Part(PartDir {
            part,
            done,
            project: project.to_string(),
            variant,
            key: key.clone(),
            committed: false,
            cost_s: None,
            expect: None,
        }))
    }

    /// The folder of the committed artifact KEY of PROJECT in ROLE; none while it is only a part, or absent.
    pub fn path(
        &self,
        b: &saman::Blocking,
        project: &str,
        variant: Variant,
        kind: &str,
        key: &ArtifactKey,
    ) -> Option<PathBuf> {
        Self::check(kind, key).ok()?;
        let p = self.dir().join(Self::name(project, variant, kind, key));
        eitri::fs::symlink_metadata(b, &p)
            .ok()
            .filter(|m| m.is_dir())
            .map(|_| p)
    }
}

impl PartDir {
    /// The folder the build writes into.
    pub fn path(&self) -> &Path {
        &self.part
    }

    /// Leaves the part in place for a build that runs in another process ([`Store::resume`] takes it up again): the
    /// folder to mount. Until then nothing removes it but the next `begin` of the key.
    pub fn release(mut self) -> PathBuf {
        self.committed = true;
        self.part.clone()
    }

    /// The build did not commit: the part is removed.
    pub fn abandon(mut self, b: &saman::Blocking) {
        self.remove_part(b);
        self.committed = true;
    }

    fn remove_part(&self, b: &saman::Blocking) {
        if let Err(e) = eitri::fs::remove_dir_all(b, &self.part) {
            tracing::debug!(error = %e, "the artifact store: the part was already gone");
        }
    }

    /// What the build cost, seconds: the commit records it with the artifact (none: not measured).
    pub fn set_cost(&mut self, cost_s: Option<f64>) {
        self.cost_s = cost_s;
    }

    /// The commit must find content digest DIGEST (a copy's: the source's): its one pass over the files checks it before
    /// the folder moves, and a part with another digest is removed with nothing committed.
    pub fn expect_digest(&mut self, digest: &str) {
        self.expect = Some(digest.to_string());
    }

    /// The register id the commit adds the artifact under ([`forseti::artifact::item_id`]).
    pub fn item_id(&self) -> String {
        item_id(self.variant, &self.project, &self.key)
    }

    /// The artifact's committed place (it is not there before [`PartDir::commit`]).
    pub fn done(&self) -> &Path {
        &self.done
    }

    /// Makes the part the artifact: every file read-only, the folder renamed into place, the artifact in REG at NOW.
    /// Returns its folder. When another build committed the key first, this part is dropped and that one is returned.
    pub fn commit(
        mut self,
        b: &saman::Blocking,
        reg: &mut Register,
        now: u64,
    ) -> villa::Result<PathBuf> {
        let placed = self.place(b, reg, now);
        // a commit that failed before the folder moved leaves no part behind
        if !self.committed {
            self.remove_part(b);
            self.committed = true;
        }
        placed
    }

    fn place(
        &mut self,
        b: &saman::Blocking,
        reg: &mut Register,
        now: u64,
    ) -> villa::Result<PathBuf> {
        readonly(b, &self.part)?;
        // the one read of every file: the digest (checked, and kept in the register) and the blob store's names
        let hashed = hash_tree(b, &self.part)?;
        if let Some(want) = &self.expect
            && *want != hashed.digest
        {
            return Err(villa::Error::invalid(format!(
                "the copy of {} has digest {}, not the source's {want}",
                self.key.0, hashed.digest
            )));
        }
        // each file is a link of its blob from here on: a failure leaves the artifact as it is (whole, not shared)
        if let Err(e) = blobs::share(b, reg.root(), &self.part, &hashed) {
            tracing::warn!(error = %e, "the artifact store: the files were not all shared with the blob store");
        }
        // the files and the blobs are made durable in this one step, not by two directory syncs a file (a fetch of 40,934
        // files took ten minutes: proof ipf9); the rename of the folder then makes the artifact appear whole
        eitri::sync_fs(b, &self.part).map_err(|e| io_err("syncing", &self.part, e.into()))?;
        let won = match eitri::rename_dir(
            b,
            std::path::Path::new(&self.part),
            std::path::Path::new(&self.done),
        ) {
            Ok(()) => true,
            // a folder that is not empty: the key was committed meanwhile
            Err(e) if eitri::fs::present(b, &self.done) => {
                tracing::debug!(error = %e, "the artifact store: the key was committed first");
                eitri::fs::remove_dir_all(b, &self.part)
                    .map_err(|e| io_err("removing", &self.part, e))?;
                false
            }
            Err(e) => return Err(io_err("committing", &self.done, e.into())),
        };
        self.committed = true;
        let rel = self
            .done
            .strip_prefix(reg.root())
            .map_err(|_| villa::Error::refused("an artifact outside the runner folder"))?
            .to_path_buf();
        let id = item_id(self.variant, &self.project, &self.key);
        reg.add(
            b,
            DiskItem {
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
                trust: JobTrust::PrivateKeys,
            },
            &rel,
        )?;
        // the blob store is one item for all of its files: sized by its walk, never removed by age or budget
        reg.add(
            b,
            DiskItem {
                id: blobs::ITEM_ID.to_string(),
                kind: ItemKind::Blobs,
                owner: String::new(),
                machine: String::new(),
                bytes: 0,
                last_used: now,
                created: now,
                name: None,
                budget_bytes: None,
                shared: 0,
                family: None,
                sizing: Default::default(),
                trust: JobTrust::PrivateKeys,
            },
            Path::new(blobs::DIR),
        )?;
        if let Some(c) = self.cost_s {
            reg.transition(b, &id, Change::Cost(c), now)?;
        }
        // its content digest, once: the inventory and the `committed` frame read it from the register. A commit that lost
        // the key has the winner's folder: its own hash is of other files, and the winner's digest stays (the audit, C17)
        if won {
            reg.transition(b, &id, Change::Digest(hashed.digest), now)?;
        }
        Ok(self.done.clone())
    }
}

impl Drop for PartDir {
    /// A part that was neither committed, released nor [`PartDir::abandon`]ed reports; the thread that unwinds from a
    /// panic removes it (a drop in the normal course never waits on the disk), else the next `begin` of the key does.
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        tracing::error!("the artifact store: a part was dropped without its end");
        saman::unwinding(|b| self.remove_part(b));
    }
}

/// The content digest of a `command` or `fetch` artifact's folder DIR (artifact placement spec §4): `sha256:<hex>` of
/// its manifest, one line per entry in path order (the path, its mode, its size and the file's `sha256`), so two
/// folders with the same files have one digest however they were written.
pub fn content_digest(b: &saman::Blocking, dir: &Path) -> villa::Result<String> {
    hash_tree(b, dir).map(|h| h.digest)
}

/// What one pass over a tree learned: its content digest, and the `sha256` of each regular file (by its path), so the
/// blob store and the register take their hashes from the one read.
pub(crate) struct Hashed {
    pub(crate) digest: String,
    files: std::collections::HashMap<PathBuf, String>,
}

impl Hashed {
    /// The `sha256` of the regular file at PATH of the tree that was hashed.
    pub(crate) fn sha(&self, path: &Path) -> Option<&str> {
        self.files.get(path).map(String::as_str)
    }
}

/// The one pass over folder DIR: every regular file is read once ([`content_digest`] is its digest).
pub(crate) fn hash_tree(b: &saman::Blocking, dir: &Path) -> villa::Result<Hashed> {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    let mut files = std::collections::HashMap::new();
    for (rel, path, e) in entries(b, dir)? {
        let line = match e {
            Entry::Dir => format!("d\t{rel}\n"),
            Entry::Link(target) => format!("l {}\t{rel}\n", target.to_string_lossy()),
            Entry::File { mode, size } => {
                let sha = sha_of_file(b, &path)?;
                let line = format!("f {mode:o} {size} {sha}\t{rel}\n");
                files.insert(path, sha);
                line
            }
        };
        h.update(line.as_bytes());
    }
    Ok(Hashed {
        digest: format!("sha256:{}", hex(&h.finalize())),
        files,
    })
}

/// The `sha256` of the file at PATH, as 64 hex digits.
pub(crate) fn sha_of_file(b: &saman::Blocking, path: &Path) -> villa::Result<String> {
    use sha2::{Digest, Sha256};
    let mut f = eitri::fs::open(b, path).map_err(|e| io_err("reading", path, e))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = std::io::Read::read(&mut f, &mut buf).map_err(|e| io_err("reading", path, e))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        #[cfg(test)]
        HASHED.set(HASHED.get() + n as u64);
    }
    Ok(hex(&h.finalize()))
}

#[cfg(test)]
thread_local! {
    /// The bytes this thread hashed with [`sha_of_file`] (a test's count of file reads for hashing).
    static HASHED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The bytes this thread hashed so far (tests count the difference around a step).
#[cfg(test)]
pub(crate) fn hashed_bytes() -> u64 {
    HASHED.get()
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// One entry of an artifact's folder: what [`content_digest`] and the export's tar stream name.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Entry {
    Dir,
    /// A regular file: its permission bits and its size.
    File {
        mode: u32,
        size: u64,
    },
    /// A link, by its target's text (never followed).
    Link(PathBuf),
}

/// Every entry under DIR in path order: its relative `/`-separated path, its path, and what it is. Other file types
/// (a socket, a device) are no part of an artifact and are left out.
pub(crate) fn entries(
    b2: &saman::Blocking,
    dir: &Path,
) -> villa::Result<Vec<(String, PathBuf, Entry)>> {
    fn walk(
        b: &saman::Blocking,
        dir: &Path,
        rel: &str,
        out: &mut std::collections::BTreeMap<String, (PathBuf, Entry)>,
    ) -> villa::Result<()> {
        for e in eitri::fs::read_dir(b, dir).map_err(|e| io_err("reading", dir, e))? {
            let e = e.map_err(|e| io_err("reading", dir, e))?;
            let name = e.file_name().to_string_lossy().into_owned();
            let at = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            let p = e.path();
            let m = eitri::fs::symlink_metadata(b, &p).map_err(|e| io_err("reading", &p, e))?;
            if m.is_dir() {
                out.insert(at.clone(), (p.clone(), Entry::Dir));
                walk(b, &p, &at, out)?;
            } else if m.is_symlink() {
                let target = eitri::fs::read_link(b, &p).map_err(|e| io_err("reading", &p, e))?;
                out.insert(at, (p, Entry::Link(target)));
            } else if m.is_file() {
                let mode = m.permissions().mode() & 0o7777;
                out.insert(
                    at,
                    (
                        p,
                        Entry::File {
                            mode,
                            size: m.len(),
                        },
                    ),
                );
            }
        }
        Ok(())
    }
    let mut out = std::collections::BTreeMap::new();
    walk(b2, dir, "", &mut out)?;
    Ok(out.into_iter().map(|(rel, (p, e))| (rel, p, e)).collect())
}

/// Every file under DIR loses its write bits (a link is left as it is); folders stay as they are, so the guard can
/// remove the artifact later.
fn readonly(b: &saman::Blocking, dir: &Path) -> villa::Result<()> {
    for e in eitri::fs::read_dir(b, dir).map_err(|e| io_err("reading", dir, e))? {
        let e = e.map_err(|e| io_err("reading", dir, e))?;
        let p = e.path();
        let t = e.file_type().map_err(|e| io_err("reading", &p, e))?;
        if t.is_dir() {
            readonly(b, &p)?;
        } else if t.is_file() {
            let m = eitri::fs::symlink_metadata(b, &p).map_err(|e| io_err("reading", &p, e))?;
            let mode = m.permissions().mode() & !0o222;
            eitri::fs::set_permissions(b, &p, fs::Permissions::from_mode(mode))
                .map_err(|e| io_err("protecting", &p, e))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn key(c: char) -> ArtifactKey {
        ArtifactKey(c.to_string().repeat(64))
    }

    // [D] tmpfs root (proof ipf9: a fetch's commit made two directory syncs a file): a commit of a part costs the same few
    // syncs for 5 files or 60 (the rename of the folder, once), the second part's files all being links of blobs the first made
    #[test]
    fn a_commit_syncs_a_few_directories_whatever_the_number_of_files() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let store = Store::at(t.path());
            let mut reg = crate::sync::register::Register::open(b, t.path()).unwrap();
            let mut syncs = |k: char, n: usize| {
                let part = store
                    .begin(b, "p", Variant::Gate, "fetch", &key(k))
                    .unwrap()
                    .part()
                    .unwrap();
                for i in 0..n {
                    eitri::fs::create_dir_all(b, part.path().join("d")).unwrap();
                    eitri::fs::write(b, part.path().join(format!("d/f{i}")), format!("f{i}"))
                        .unwrap();
                }
                let before = eitri::dir_syncs();
                part.commit(b, &mut reg, 5).unwrap();
                eitri::dir_syncs() - before
            };
            let small = syncs('a', 5);
            let big = syncs('b', 60);
            // the register's own writes and the folder's rename sync a few directories, whatever the files
            assert!(big <= small + 1, "5 files: {small} syncs, 60 files: {big}");
            assert!(big < 10, "{big} directory syncs for one commit");
        })
        .unwrap();
    }

    // [D] tmpfs root
    #[test]
    fn a_part_is_never_visible() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let store = Store::at(t.path());
            let k = key('a');
            let part = store
                .begin(b, "p", Variant::Gate, "command", &k)
                .unwrap()
                .part()
                .unwrap();
            eitri::replace_file(
                b,
                std::path::Path::new(&part.path().join("out.txt")),
                "x".as_bytes(),
            )
            .unwrap();
            // while it is a part the store answers none, and the part is not at the committed name
            assert_eq!(store.path(b, "p", Variant::Gate, "command", &k), None);
            assert!(!eitri::fs::present(b, part.done()));
            // a build that never commits leaves nothing
            let gone = part.path().to_path_buf();
            part.abandon(b);
            assert!(!eitri::fs::present(b, &gone));
            assert_eq!(store.path(b, "p", Variant::Gate, "command", &k), None);
            // a part a crash left is replaced by the next begin
            let crashed = store
                .begin(b, "p", Variant::Gate, "command", &k)
                .unwrap()
                .part()
                .unwrap();
            std::mem::forget(crashed);
            let again = store
                .begin(b, "p", Variant::Gate, "command", &k)
                .unwrap()
                .part()
                .unwrap();
            assert!(
                eitri::fs::read_dir(b, again.path())
                    .unwrap()
                    .next()
                    .is_none(),
                "a fresh part is empty"
            );
            // only a committed folder is answered
            let mut reg = Register::open(b, t.path()).unwrap();
            let done = again.commit(b, &mut reg, 5).unwrap();
            assert_eq!(store.path(b, "p", Variant::Gate, "command", &k), Some(done));
            // the role and the project partition the store
            assert_eq!(store.path(b, "p", Variant::Author, "command", &k), None);
            assert_eq!(store.path(b, "q", Variant::Gate, "command", &k), None);
            // the names are checked
            assert!(
                store
                    .begin(b, "p", Variant::Gate, "frobnicate", &k)
                    .is_err()
            );
            assert!(
                store
                    .begin(b, "p", Variant::Gate, "image", &ArtifactKey("../x".into()))
                    .is_err()
            );
        })
        .unwrap();
    }

    // [D] tmpfs root (C17 of the concurrency audit) Two builds of one key on one runner (after a hub restart, while an old
    // container still ran): the commit that lost the rename of the folder is the key's other build. It leaves the
    // winner's folder and the winner's digest in the register as they are, and writes no digest of its own part.
    #[test]
    fn a_commit_that_lost_the_key_leaves_the_winners_digest() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let store = Store::at(t.path());
            let mut reg = crate::sync::register::Register::open(b, t.path()).unwrap();
            let k = key('d');
            let winner = store
                .begin(b, "p", Variant::Gate, "command", &k)
                .unwrap()
                .part()
                .unwrap();
            let loser = store
                .resume(b, "p", Variant::Gate, "command", &k)
                .unwrap()
                .part()
                .unwrap();
            let part = winner.path().to_path_buf();
            eitri::fs::write(b, part.join("f"), "one").unwrap();
            let id = winner.item_id();
            let done = winner.commit(b, &mut reg, 5).unwrap();
            let first = reg.digest_of(&id).expect("the winner's digest");
            // the other build's part: another container wrote it at the same name
            eitri::fs::create_dir(b, &part).unwrap();
            eitri::fs::write(b, part.join("f"), "two").unwrap();
            loser.commit(b, &mut reg, 6).unwrap();
            assert_eq!(reg.digest_of(&id), Some(first), "the winner's digest stays");
            assert_eq!(
                eitri::fs::read_to_string(b, done.join("f")).unwrap(),
                "one",
                "the winner's folder stays"
            );
        })
        .unwrap();
    }

    // [D] tmpfs root: a fetch is a kind of its own; a committed fetch is not found as a command (or an image) of its key
    #[test]
    fn a_fetch_is_a_store_kind_a_command_lookup_does_not_find() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let store = Store::at(t.path());
            let k = key('f');
            let part = store
                .begin(b, "p", Variant::Gate, "fetch", &k)
                .unwrap()
                .part()
                .unwrap();
            let mut reg = Register::open(b, t.path()).unwrap();
            let at = part.commit(b, &mut reg, 5).unwrap();
            assert_eq!(store.path(b, "p", Variant::Gate, "fetch", &k), Some(at));
            assert_eq!(store.path(b, "p", Variant::Gate, "command", &k), None);
            assert_eq!(store.path(b, "p", Variant::Gate, "image", &k), None);
        })
        .unwrap();
    }

    // [D] tmpfs root
    #[test]
    fn a_released_part_is_resumed_and_committed_by_another_process() {
        saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let store = Store::at(t.path());
        let k = key('9');
        let at = store
            .begin(b, "p", Variant::Gate, "command", &k)
            .unwrap()
            .part()
            .unwrap()
            .release();
        assert!(eitri::fs::is_dir(b, &at), "a released part stays");
        eitri::replace_file(b, std::path::Path::new(&at.join("f")), "x".as_bytes()).unwrap();
        // the same store, as another process would open it
        let again = Store::at(t.path());
        let mut reg = Register::open(b, t.path()).unwrap();
        let done = again
            .resume(b, "p", Variant::Gate, "command", &k)
            .unwrap()
            .part()
            .unwrap()
            .commit(b, &mut reg, 3)
            .unwrap();
        assert!(eitri::fs::present(b, done.join("f")));
        // once committed, its part is gone: resume answers where the artifact is
        assert!(
            matches!(again.resume(b, "p", Variant::Gate, "command", &k), Ok(Begun::Present(at)) if at == done)
        );
        assert!(
            again
                .resume(b, "p", Variant::Gate, "command", &key('8'))
                .is_err()
        );
    }).unwrap();
    }

    // [D] tmpfs root (runner disk spec §5.1): the commit records what the build cost, so the artifact's value is
    // measured, not the kind's prior
    #[test]
    fn a_commit_records_its_cost() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let store = Store::at(t.path());
            let mut reg = Register::open(b, t.path()).unwrap();
            let k = key('c');
            let mut part = store
                .begin(b, "proj", Variant::Gate, "command", &k)
                .unwrap()
                .part()
                .unwrap();
            part.set_cost(Some(321.5));
            part.commit(b, &mut reg, 7).unwrap();
            let id = item_id(Variant::Gate, "proj", &k);
            let again = Register::open(b, t.path()).unwrap();
            let e = again
                .entries()
                .into_iter()
                .find(|e| e.item.id == id)
                .expect("registered");
            assert_eq!(e.cost_s, Some(321.5));
        })
        .unwrap();
    }

    // [D] tmpfs root
    #[test]
    fn a_committed_artifact_is_registered_and_read_only() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let store = Store::at(t.path());
            let mut reg = Register::open(b, t.path()).unwrap();
            let k = key('b');
            let part = store
                .begin(b, "proj", Variant::Author, "command", &k)
                .unwrap()
                .part()
                .unwrap();
            eitri::fs::create_dir(b, part.path().join("bin")).unwrap();
            eitri::replace_file(
                b,
                std::path::Path::new(&part.path().join("bin/tool")),
                "#!/bin/sh\n".as_bytes(),
            )
            .unwrap();
            eitri::fs::set_permissions(
                b,
                part.path().join("bin/tool"),
                fs::Permissions::from_mode(0o755),
            )
            .unwrap();
            let done = part.commit(b, &mut reg, 42).unwrap();
            let mode = eitri::fs::metadata(b, done.join("bin/tool"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o222, 0, "no write bit: {mode:o}");
            assert_eq!(mode & 0o111, 0o111, "its executable bits stay: {mode:o}");
            // an Artifact item under the id the hub's pins use
            let id = item_id(Variant::Author, "proj", &k);
            let (item, rel) = reg.get(&id).expect("registered");
            assert_eq!(
                (item.kind, item.owner.as_str(), item.last_used),
                (ItemKind::Artifact, "proj", 42)
            );
            assert_eq!(done, t.path().join(&rel));
            // the register is the one on disk: another process reads it
            assert!(Register::open(b, t.path()).unwrap().get(&id).is_some());
            // a second build of the key is the same artifact: begin answers where it is, and the store is unchanged
            // (w5f step 9: a refusal here turned a runner's passing rebuild into infra)
            let tool = eitri::fs::read(b, done.join("bin/tool")).unwrap();
            match store.begin(b, "proj", Variant::Author, "command", &k) {
                Ok(Begun::Present(at)) => assert_eq!(at, done),
                other => panic!("a committed key answers Present: {other:?}"),
            }
            assert_eq!(eitri::fs::read(b, done.join("bin/tool")).unwrap(), tool);
            assert!(!eitri::fs::present(
                b,
                done.with_file_name(format!(
                    "{}.part",
                    done.file_name().unwrap().to_string_lossy()
                ))
            ));
        })
        .unwrap();
    }

    // [D] tmpfs root (artifact placement spec §4): the digest is the manifest's, in path order: the order the files were
    // written in changes nothing, and a path, a mode or a byte changes it
    #[test]
    fn the_manifest_digest_is_stable_and_path_ordered() {
        saman::entry(|b2| {
            let t = tempfile::tempdir().unwrap();
            let write = |dir: &Path, files: &[(&str, &str, u32)]| {
                for (path, text, mode) in files {
                    let p = dir.join(path);
                    eitri::fs::create_dir_all(b2, p.parent().unwrap()).unwrap();
                    eitri::replace_file(b2, &p, text.as_bytes()).unwrap();
                    eitri::fs::set_permissions(b2, &p, fs::Permissions::from_mode(*mode)).unwrap();
                }
            };
            let files = [
                ("bin/tool", "#!/bin/sh\n", 0o755),
                ("a.txt", "a", 0o644),
                ("lib/z/y", "y", 0o644),
            ];
            let (a, b) = (t.path().join("a"), t.path().join("b"));
            write(&a, &files);
            let mut reversed = files;
            reversed.reverse();
            write(&b, &reversed);
            let da = content_digest(b2, &a).unwrap();
            assert!(
                da.strip_prefix("sha256:")
                    .is_some_and(|h| h.len() == 64 && h.bytes().all(|c| c.is_ascii_hexdigit())),
                "{da:?}"
            );
            assert_eq!(
                content_digest(b2, &b).unwrap(),
                da,
                "the write order is not in it"
            );
            assert_eq!(content_digest(b2, &a).unwrap(), da, "stable");
            // a mode, a byte or a path changes it
            eitri::fs::set_permissions(b2, a.join("a.txt"), fs::Permissions::from_mode(0o600))
                .unwrap();
            let mode = content_digest(b2, &a).unwrap();
            assert_ne!(mode, da);
            eitri::replace_file(b2, &b.join("a.txt"), "b".as_bytes()).unwrap();
            let byte = content_digest(b2, &b).unwrap();
            assert_ne!(byte, da);
            let c = t.path().join("c");
            write(
                &c,
                &[
                    ("bin/tool2", "#!/bin/sh\n", 0o755),
                    ("a.txt", "a", 0o644),
                    ("lib/z/y", "y", 0o644),
                ],
            );
            assert_ne!(content_digest(b2, &c).unwrap(), da);
        })
        .unwrap();
    }

    // [D] tmpfs root
    #[test]
    fn a_needed_key_is_active_for_the_guard() {
        saman::entry(|b| {
            use crate::sync::guard::{Df, GB, plan_pass};
            use forseti::disk::plan::{Pass, PlanPins};
            let t = tempfile::tempdir().unwrap();
            let store = Store::at(t.path());
            let mut reg = Register::open(b, t.path()).unwrap();
            let (needed, idle) = (key('c'), key('d'));
            for k in [&needed, &idle] {
                store
                    .begin(b, "p", Variant::Gate, "command", k)
                    .unwrap()
                    .part()
                    .unwrap()
                    .commit(b, &mut reg, 0)
                    .unwrap();
            }
            let policy = forseti::disk::policy::resolve(
                500 * GB,
                forseti::Profile::Dedicated,
                &Default::default(),
                Default::default(),
            )
            .0;
            reg.measure(b, std::time::Duration::from_secs(60));
            // idle for a week, below the stop floor: both go
            let pass = Pass {
                df: Df {
                    total: 500 * GB,
                    avail: GB,
                },
                trash_pending: 0,
                idle: false,
                now: 7 * 24 * 3600,
            };
            let all = plan_pass(&reg, &policy, &pass, &PlanPins::default());
            assert_eq!(all.len(), 2, "{all:?}");
            // the hub names one needed (active): only the other goes
            let pins = PlanPins {
                active: BTreeSet::from([item_id(Variant::Gate, "p", &needed)]),
                ..PlanPins::default()
            };
            let some = plan_pass(&reg, &policy, &pass, &pins);
            assert_eq!(
                some.iter().map(|e| e.id.clone()).collect::<Vec<_>>(),
                [item_id(Variant::Gate, "p", &idle)]
            );
        })
        .unwrap();
    }
}
