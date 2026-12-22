//! The artifact store: `<root>/artifacts/<project>@<role>@<kind>@<key>/`, one folder per committed artifact.
//!
//! - **Parts.** A build writes `<maker>/part` ([`Store::begin_at`]: its maker is an attempt's job folder or an import's
//!   folder) and [`PartDir::commit`] renames it into place, so a half-made artifact is never at a name [`Store::path`]
//!   answers. A part belongs to its maker, never to its key: two makers of one key have two parts, and none removes
//!   another's. A part that is dropped without a commit (a failed build) is removed; one left by a crash goes with its
//!   maker's folder (the guard's removal of the job folder sweeps its blobs).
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

/// The name of a part inside its maker's folder (`<maker>/part`).
pub const PART: &str = "part";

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
    /// A test's crash: the commit stops there and leaves what it made, as a killed process does.
    #[cfg(test)]
    crash: Option<CrashPoint>,
}

/// Where a test's commit stops ([`PartDir::crash_at`]).
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrashPoint {
    /// After `blobs::share` and the sync, before the commit's intent is recorded.
    AfterShare,
    /// After the intent is recorded, before the rename.
    BeforeRename,
    /// After the rename, before the item is `Made`.
    AfterRename,
    /// Not a stop: `blobs::share` fails (a disk error) and the commit goes on with the files unshared.
    ShareFails,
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

    /// The runner folder this store is under.
    pub fn root(&self) -> &Path {
        &self.root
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

    /// [`Store::begin_at`] with the one maker a test with one build has: the folder `<root>/test-makers/<name>`.
    #[cfg(test)]
    pub fn begin(
        &self,
        b: &saman::Blocking,
        project: &str,
        variant: Variant,
        kind: &str,
        key: &ArtifactKey,
    ) -> villa::Result<Begun> {
        let at = self.test_maker(project, variant, kind, key);
        self.begin_at(b, &at, project, variant, kind, key)
    }

    /// [`Store::resume_at`] for the maker of [`Store::begin`].
    #[cfg(test)]
    pub fn resume(
        &self,
        b: &saman::Blocking,
        project: &str,
        variant: Variant,
        kind: &str,
        key: &ArtifactKey,
    ) -> villa::Result<Begun> {
        let at = self.test_maker(project, variant, kind, key);
        self.resume_at(b, &at, project, variant, kind, key)
    }

    #[cfg(test)]
    fn test_maker(
        &self,
        project: &str,
        variant: Variant,
        kind: &str,
        key: &ArtifactKey,
    ) -> PathBuf {
        self.root
            .join("test-makers")
            .join(Self::name(project, variant, kind, key))
    }

    /// Starts the artifact KEY of PROJECT in ROLE as the maker whose folder is AT: an empty `<AT>/part` folder. A part
    /// belongs to its maker (an attempt's job folder, an import's folder), so two makers of one key never share one and no
    /// maker removes another's. A key that is committed already answers [`Begun::Present`] with its folder.
    pub fn begin_at(
        &self,
        b: &saman::Blocking,
        at: &Path,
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
        let part = at.join(PART);
        eitri::fs::create_dir_all(b, &dir).map_err(|e| io_err("making", &dir, e))?;
        // a part that is there is this maker's own (a second `begin` of one attempt): no part of another maker is ever
        // named by this path, so none is removed
        if eitri::fs::present(b, &part) {
            eitri::fs::remove_dir_all(b, &part).map_err(|e| io_err("clearing", &part, e))?;
        }
        eitri::fs::create_dir_all(b, &part).map_err(|e| io_err("making", &part, e))?;
        Ok(Begun::Part(PartDir {
            part,
            done,
            project: project.to_string(),
            variant,
            key: key.clone(),
            committed: false,
            cost_s: None,
            expect: None,
            #[cfg(test)]
            crash: None,
        }))
    }

    /// The part [`PartDir::release`] left for KEY of PROJECT in ROLE, taken up again to commit or drop: the build ran in
    /// another process, so the part outlives the `begin` that made it. A key with no part that is committed answers
    /// [`Begun::Present`]: its `begin` found it there.
    pub fn resume_at(
        &self,
        b: &saman::Blocking,
        at: &Path,
        project: &str,
        variant: Variant,
        kind: &str,
        key: &ArtifactKey,
    ) -> villa::Result<Begun> {
        Self::check(kind, key)?;
        let done = self.dir().join(Self::name(project, variant, kind, key));
        let part = at.join(PART);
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
            #[cfg(test)]
            crash: None,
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

    /// A test's commit stops at POINT and leaves what it made (the part, the blob links, the entry), as a killed process
    /// does.
    #[cfg(test)]
    pub fn crash_at(&mut self, point: CrashPoint) {
        self.crash = Some(point);
    }

    #[cfg(test)]
    fn crash_if(&mut self, point: CrashPoint) -> villa::Result<()> {
        if self.crash == Some(point) {
            // the part (or the folder) stays: no drop of this value removes it
            self.committed = true;
            return Err(villa::Error::internal(format!(
                "a test's crash at {point:?}"
            )));
        }
        Ok(())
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
        // a share that died (a serve stopped between a link and its rename) left side names in this part: they go before
        // the read, so neither the artifact nor its digest holds one (the desktop, 2026-12-22)
        let dead = blobs::clear_dead_sides(b, &self.part)?;
        if dead > 0 {
            tracing::info!(key = %self.key.0, dead, "the artifact store: side names of a share that died removed");
        }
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
        // each file is a link of its blob from here on, and the data of each new blob is on disk (its own pages only): a
        // failure leaves the artifact as it is (whole, not shared), and then every file's data is flushed here
        let lap = stund::Lap::start();
        #[cfg(test)]
        let shared = if self.crash == Some(CrashPoint::ShareFails) {
            Err(villa::Error::internal("a test's share failure"))
        } else {
            blobs::share(b, reg.root(), &self.part, &hashed)
        };
        #[cfg(not(test))]
        let shared = blobs::share(b, reg.root(), &self.part, &hashed);
        let share_s = lap.secs();
        if let Err(e) = &shared {
            tracing::warn!(error = %e, "the artifact store: the files were not all shared with the blob store");
            for (_, path, e) in entries(b, &self.part)? {
                if matches!(e, Entry::File { .. }) {
                    blobs::flush(b, &path)?;
                }
            }
        }
        // the renames (the blobs', the links', the folders') are made durable in one commit of their directories, not by
        // two directory syncs a file (a fetch of 40,934 files took ten minutes: proof ipf9) and never by a `syncfs`, whose
        // time follows every other job's dirty pages (c53: 44 to 201 s for one commit under a build's writes); the rename
        // of the folder then makes the artifact appear whole
        // the store's folder only when it is there: a share that failed before it made it renamed nothing in it
        let store_dir = reg.root().join(blobs::DIR);
        let mut dirs = Vec::new();
        if eitri::fs::present(b, &store_dir) {
            dirs.push(store_dir);
        }
        dirs.push(self.part.clone());
        dirs.extend(
            entries(b, &self.part)?
                .into_iter()
                .filter(|(_, _, e)| matches!(e, Entry::Dir))
                .map(|(_, p, _)| p),
        );
        let lap = stund::Lap::start();
        let way = eitri::commit_metadata(b, &dirs)
            .map_err(|e| io_err("committing", &self.part, e.into()))?;
        // the commit's two waits, for the time under another job's writes (the manager's measure, 2026-12-22)
        annall::eline!(
            "the artifact store: {}: {} new blob(s) flushed and {} linked in {share_s:.3} s, {} directories committed \
             ({way:?}) in {:.3} s",
            self.key.0,
            shared.as_ref().map_or(0, |s| s.stored),
            shared.as_ref().map_or(0, |s| s.linked),
            dirs.len(),
            lap.secs()
        );
        #[cfg(test)]
        self.crash_if(CrashPoint::AfterShare)?;
        // R1 and R3: the claim on the part (its inode moves with the rename, so it then holds the committed folder: a
        // restart of another serve finds a live committer), then the intent in the register, and only then the rename
        let _claim = eitri::claim::take(b, &self.part)
            .map_err(|e| villa::Error::unavailable(format!("the part of {}: {e}", self.key.0)))?;
        let rel = self
            .done
            .strip_prefix(reg.root())
            .map_err(|_| villa::Error::refused("an artifact outside the runner folder"))?
            .to_path_buf();
        let id = item_id(self.variant, &self.project, &self.key);
        // the maker's lock (shared: two commits of one key may meet) is held from before the entry to the end of the
        // commit, so the entry is never `Making` with no live claim: the part's claim moves with the rename
        let _lock = crate::sync::guard::take_lock(b, reg.root(), &id, false)?;
        // an entry that is there already keeps its state: a winner's `Kept` entry is not touched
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
                    trust: JobTrust::PrivateKeys,
                },
                rel,
                making: true,
            },
            now,
        )?;
        #[cfg(test)]
        self.crash_if(CrashPoint::BeforeRename)?;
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
            Err(e) => {
                // the rename did not happen: the entry that said it would is withdrawn (one a winner made stays)
                if reg.state(&id) == Some(forseti::disk::state::ItemState::Making)
                    && let Err(f) = reg.transition(b, &id, Change::Forget, now)
                {
                    tracing::warn!(error = %f, "the artifact store: the entry of a failed commit stays");
                }
                return Err(io_err("committing", &self.done, e.into()));
            }
        };
        self.committed = true;
        #[cfg(test)]
        self.crash_if(CrashPoint::AfterRename)?;
        // the commit is made: the item is `Kept` (a winner's entry already is)
        if reg.state(&id) == Some(forseti::disk::state::ItemState::Making) {
            reg.transition(
                b,
                &id,
                Change::State(forseti::disk::state::Event::Made),
                now,
            )?;
        }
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
        // the key has the winner's folder: its own hash is of other files, and the winner's digest stays (the audit, C17).
        // A share that failed may have stopped between a link and its rename: the folder may then hold a side name the hash
        // did not read, so no digest is recorded and the artifact is one with no digest (as one made before digests)
        if won && shared.is_ok() {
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

    // [D] tmpfs root (c53, 2026-12-22: a commit took 44 to 201 s under another job's writes, in one `syncfs` that wrote
    // that job's dirty pages too): a commit flushes the data of each file that became a new blob and commits its
    // renames, and never syncs the whole file system; a part whose files all have blobs already flushes no data
    #[test]
    fn a_commit_flushes_its_own_new_files_and_syncs_no_file_system() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let store = Store::at(t.path());
            let mut reg = crate::sync::register::Register::open(b, t.path()).unwrap();
            let mut commit = |k: char| {
                let part = store
                    .begin(b, "p", Variant::Gate, "fetch", &key(k))
                    .unwrap()
                    .part()
                    .unwrap();
                eitri::fs::create_dir_all(b, part.path().join("d")).unwrap();
                for i in 0..3 {
                    eitri::fs::write(b, part.path().join(format!("d/f{i}")), format!("f{i}"))
                        .unwrap();
                }
                let before = (
                    eitri::fs_syncs(),
                    eitri::data_syncs(),
                    eitri::metadata_commits(),
                );
                part.commit(b, &mut reg, 5).unwrap();
                (
                    eitri::fs_syncs() - before.0,
                    eitri::data_syncs() - before.1,
                    eitri::metadata_commits() - before.2,
                )
            };
            let (fs, data, commits) = commit('a');
            assert_eq!((fs, data), (0, 3), "no syncfs; the data of the 3 new blobs");
            assert!(commits >= 1, "the renames are committed");
            let (fs, data, _) = commit('b');
            assert_eq!(
                (fs, data),
                (0, 0),
                "files that are links of blobs flush nothing"
            );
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

    // [D] tmpfs root (the manager, 2026-12-22: a fetch committed after a share that failed was recorded with the digest
    // of a file it did not hold) A commit whose share failed records no digest: the register never names a digest that
    // only that pass saw, so no use trusts it (`held` finds none and the artifact is made again; a copy hashes its files).
    #[test]
    fn a_commit_whose_share_failed_records_no_digest() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let store = Store::at(t.path());
            let mut reg = Register::open(b, t.path()).unwrap();
            let mut part = store
                .begin(b, "p", Variant::Gate, "fetch", &key('f'))
                .unwrap()
                .part()
                .unwrap();
            eitri::fs::write(b, part.path().join("f"), "one").unwrap();
            part.crash_at(CrashPoint::ShareFails);
            let id = part.item_id();
            let done = part.commit(b, &mut reg, 5).expect("the commit goes on");
            assert!(
                eitri::fs::present(b, done.join("f")),
                "the files are committed"
            );
            assert_eq!(reg.digest_of(&id), None, "no digest of a share that failed");
        })
        .unwrap();
    }

    /// The maker folder of build N of a test (an attempt's job folder: `jobs/<job>.<n>`).
    fn maker(root: &Path, n: u32) -> PathBuf {
        root.join("jobs").join(format!("x{n}.1"))
    }

    // [D] tmpfs root (runner disk owners design, test 1; C17a) Two builds of one key each have their own part: the second
    // `begin` leaves the first one's files whole, both commit, and the folder is the first one's.
    #[test]
    fn two_builds_of_one_key_keep_their_own_parts() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let store = Store::at(t.path());
            let mut reg = Register::open(b, t.path()).unwrap();
            let k = key('1');
            let a = store
                .begin_at(b, &maker(t.path(), 1), "p", Variant::Gate, "command", &k)
                .unwrap()
                .part()
                .unwrap();
            eitri::fs::write(b, a.path().join("f"), "from a").unwrap();
            let c = store
                .begin_at(b, &maker(t.path(), 2), "p", Variant::Gate, "command", &k)
                .unwrap()
                .part()
                .unwrap();
            assert_ne!(a.path(), c.path(), "one part for two makers");
            assert_eq!(
                eitri::fs::read_to_string(b, a.path().join("f")).unwrap(),
                "from a",
                "the second begin left the first one's part whole"
            );
            eitri::fs::write(b, c.path().join("f"), "from c").unwrap();
            let done = a.commit(b, &mut reg, 5).unwrap();
            let again = c.commit(b, &mut reg, 6).unwrap();
            assert_eq!(done, again, "one folder");
            assert_eq!(
                eitri::fs::read_to_string(b, done.join("f")).unwrap(),
                "from a",
                "the first commit's files"
            );
        })
        .unwrap();
    }

    // [D] tmpfs root (test 2; C17a across release and resume) A build's part is found again by its own maker after another
    // maker began the same key.
    #[test]
    fn a_resume_finds_its_own_part_after_another_begin() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let store = Store::at(t.path());
            let k = key('2');
            let a = store
                .begin_at(b, &maker(t.path(), 1), "p", Variant::Gate, "command", &k)
                .unwrap()
                .part()
                .unwrap();
            eitri::fs::write(b, a.path().join("f"), "from a").unwrap();
            drop(a.release());
            let other = store
                .begin_at(b, &maker(t.path(), 2), "p", Variant::Gate, "command", &k)
                .unwrap()
                .part()
                .unwrap();
            drop(other.release());
            let back = store
                .resume_at(b, &maker(t.path(), 1), "p", Variant::Gate, "command", &k)
                .unwrap()
                .part()
                .unwrap();
            assert_eq!(
                eitri::fs::read_to_string(b, back.path().join("f")).unwrap(),
                "from a",
                "the resume found another maker's part"
            );
            back.abandon(b);
        })
        .unwrap();
    }

    // [D] tmpfs root (test 3; B3) A build that runs makes no item that nothing owns: the register's pass over the folders
    // finds nothing under `artifacts/` (the part is a piece of its maker's folder).
    #[test]
    fn a_running_build_makes_no_unknown_item() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let store = Store::at(t.path());
            let mut reg = Register::open(b, t.path()).unwrap();
            let k = key('3');
            let part = store
                .begin_at(b, &maker(t.path(), 1), "p", Variant::Gate, "command", &k)
                .unwrap()
                .part()
                .unwrap();
            let unknown = reg.reconcile(b);
            assert!(
                unknown.iter().all(|p| !p.starts_with("artifacts")),
                "an unknown item under artifacts: {unknown:?}"
            );
            part.abandon(b);
        })
        .unwrap();
    }

    /// A build of key K in maker 1 whose commit crashed at POINT, leaving its entry and folders as they were.
    fn crashed(
        b: &saman::Blocking,
        root: &Path,
        reg: &mut Register,
        k: &ArtifactKey,
        point: CrashPoint,
    ) -> String {
        let store = Store::at(root);
        let mut part = store
            .begin_at(b, &maker(root, 1), "p", Variant::Gate, "command", k)
            .unwrap()
            .part()
            .unwrap();
        eitri::fs::write(b, part.path().join("f"), "x").unwrap();
        let id = part.item_id();
        part.crash_at(point);
        assert!(
            part.commit(b, reg, 5).is_err(),
            "the commit stops at {point:?}"
        );
        id
    }

    // [D] tmpfs root (test 4; B3) A build that crashed after `share` leaves its part, linked to blobs, in its job folder.
    // The guard's removal of that job folder sweeps the blobs: they are not left for a pass that never comes.
    #[test]
    fn a_crashed_part_goes_with_its_job_folder_and_its_blobs() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let mut reg = Register::open(b, t.path()).unwrap();
            crashed(b, t.path(), &mut reg, &key('4'), CrashPoint::AfterShare);
            assert!(
                blobs::stats(b, t.path()).unwrap().count > 0,
                "the part's files are linked to blobs"
            );
            let jf = "job:x1.1";
            let item = DiskItem {
                id: jf.into(),
                kind: ItemKind::JobFolder,
                owner: "p".into(),
                machine: String::new(),
                bytes: 0,
                last_used: 1,
                created: 1,
                name: None,
                budget_bytes: None,
                shared: 0,
                family: None,
                sizing: Default::default(),
                trust: JobTrust::PrivateKeys,
            };
            reg.add(b, item, Path::new("jobs/x1.1")).unwrap();
            let evict = forseti::disk::plan::Evict {
                id: jf.into(),
                step: 3,
                why: forseti::disk::plan::Why::Step(3),
                score: None,
                rule: "disk.clean-below".into(),
            };
            crate::sync::guard::remove_one(b, &mut reg, jf, &evict, &|_| Ok(())).unwrap();
            assert_eq!(
                blobs::stats(b, t.path()).unwrap().count,
                0,
                "the blobs of a removed part stay"
            );
        })
        .unwrap();
    }

    // [D] tmpfs root (test 5; B8) A commit that stopped after it wrote its intent and before the rename left a `Making`
    // entry and no folder: the next start finds no live maker, and nothing is left of the entry.
    #[test]
    fn a_commit_crash_before_the_rename_leaves_nothing() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let mut reg = Register::open(b, t.path()).unwrap();
            let id = crashed(b, t.path(), &mut reg, &key('5'), CrashPoint::BeforeRename);
            assert_eq!(
                reg.state(&id),
                Some(forseti::disk::state::ItemState::Making),
                "the commit's intent is in the register before the rename"
            );
            crate::sync::guard::restart(b, &mut reg);
            assert_eq!(reg.state(&id), None, "nothing is left of the entry");
            assert!(
                reg.reconcile(b).iter().all(|p| !p.starts_with("artifacts")),
                "an unknown item under artifacts"
            );
        })
        .unwrap();
    }

    // [D] tmpfs root (test 6; B8) A commit that stopped after the rename and before `Made` left a `Making` entry and the
    // committed folder: the next start (no live committer) removes the folder, and no `unknown` item is made of it.
    #[test]
    fn a_commit_crash_after_the_rename_leaves_no_unknown_folder() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let mut reg = Register::open(b, t.path()).unwrap();
            let k = key('6');
            let id = crashed(b, t.path(), &mut reg, &k, CrashPoint::AfterRename);
            assert_eq!(
                reg.state(&id),
                Some(forseti::disk::state::ItemState::Making),
                "the entry is there before the rename"
            );
            let done =
                Store::at(t.path())
                    .dir()
                    .join(Store::name("p", Variant::Gate, "command", &k));
            assert!(eitri::fs::present(b, &done), "the folder was renamed in");
            crate::sync::guard::restart(b, &mut reg);
            assert!(!eitri::fs::present(b, &done), "the folder is removed");
            assert_eq!(reg.state(&id), None);
            assert!(
                reg.reconcile(b).iter().all(|p| !p.starts_with("artifacts")),
                "an unknown item under artifacts"
            );
        })
        .unwrap();
    }

    // [D] tmpfs root with a real `flock` (test 7; R3 for B8) A committer that lives (another serve's) holds the claim on
    // the folder: this serve's restart leaves its `Making` entry and its folder.
    #[test]
    fn a_live_committer_survives_another_serves_restart() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let mut reg = Register::open(b, t.path()).unwrap();
            let k = key('7');
            let id = crashed(b, t.path(), &mut reg, &k, CrashPoint::AfterRename);
            let done =
                Store::at(t.path())
                    .dir()
                    .join(Store::name("p", Variant::Gate, "command", &k));
            let _claim = eitri::claim::take(b, &done).unwrap();
            crate::sync::guard::restart(b, &mut reg);
            assert_eq!(
                reg.state(&id),
                Some(forseti::disk::state::ItemState::Making),
                "a live committer's item was trashed by another serve's restart"
            );
            assert!(eitri::fs::present(b, &done), "its folder was removed");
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
                forseti::MachineRole::Dedicated,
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
