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

use std::os::unix::fs::MetadataExt;
use std::path::Path;

use super::store::{Entry, Hashed, entries, sha_of_file};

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

fn io_err(what: &str, p: &Path, e: std::io::Error) -> villa::Error {
    villa::Error::io(format!("the blob store: {what} {}: {e}", p.display())).with_source(e)
}

/// Every regular file under TREE linked to its blob under ROOT: a file whose content and mode have a blob becomes a
/// link of it (a new name beside the file, renamed over it, so the file is never missing); one that has none becomes
/// the blob (a link of it named `<blob>.part`, renamed into place). The tree's bytes and modes do not change. The data of
/// each file that becomes a new blob (or keeps its own bytes beside a damaged blob) is flushed, its own pages only
/// ([`flush`]); a file that becomes a link of a blob holds that blob's bytes, which are on disk already. No rename syncs a
/// directory (two `fsync`s a file made a fetch's commit take ten minutes): the caller commits the renames once
/// ([`eitri::commit_metadata`]) before the tree appears, never with a `syncfs`, whose time follows every other job's
/// dirty pages (c53: 44 to 201 s for one commit under a build's writes).
pub(crate) fn share(
    b: &saman::Blocking,
    root: &Path,
    tree: &Path,
    hashed: &Hashed,
) -> villa::Result<Shared> {
    let dir = root.join(DIR);
    eitri::fs::create_dir_all(b, &dir).map_err(|e| io_err("making", &dir, e))?;
    let mut done = Shared::default();
    // the files whose own bytes must reach the disk, flushed together after the walk ([`flush_all`])
    let mut owed = Vec::new();
    for (_, path, e) in entries(b, tree)? {
        let Entry::File { mode, size } = e else {
            continue;
        };
        let sha = hashed.sha(&path).ok_or_else(|| {
            villa::Error::internal(format!("the blob store: {} was not hashed", path.display()))
        })?;
        let blob = dir.join(name(sha, mode));
        let own = eitri::fs::symlink_metadata(b, &path).map_err(|e| io_err("reading", &path, e))?;
        match eitri::fs::symlink_metadata(b, &blob) {
            Ok(held) if held.dev() == own.dev() && held.ino() == own.ino() => {}
            // the name holds the sha, so a blob of another length is damaged: it is not used
            Ok(held) if held.len() != size => {
                tracing::warn!(blob = %blob.display(), "the blob store: a blob of the wrong length is not used");
                owed.push(path);
            }
            Ok(_) => {
                let side = with_suffix(&path, SIDE);
                keeping_time(b, path.parent().unwrap_or(tree), || {
                    remove_if_there(b, &side)?;
                    eitri::fs::hard_link(b, &blob, &side)
                        .map_err(|e| io_err("linking", &side, e))?;
                    eitri::rename_file_unsynced(b, &side, &path)
                        .map_err(|e| io_err("renaming", &side, e.into()))
                })?;
                done.linked += 1;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let part = with_suffix(&blob, ".part");
                remove_if_there(b, &part)?;
                eitri::fs::hard_link(b, &path, &part).map_err(|e| io_err("linking", &part, e))?;
                eitri::rename_file_unsynced(b, &part, &blob)
                    .map_err(|e| io_err("renaming", &part, e.into()))?;
                owed.push(blob);
                done.stored += 1;
            }
            Err(e) => return Err(io_err("reading", &blob, e)),
        }
    }
    flush_all(b, owed)?;
    Ok(done)
}

/// How many flushes [`flush_all`] keeps in flight: one `fdatasync` after another left the device's queue at depth one
/// (the desktop, 2026-12-22: a cold deps artifact of 35,120 new blobs flushed for 167.7 s).
const FLUSHERS: usize = 8;

/// The data of each file of PATHS on disk (its own pages only, as [`flush`]), with up to [`FLUSHERS`] flushes in flight
/// at once, so the device works on many at a time: the same durability as one after another, when this returns. The
/// first error is the answer, after every flusher has ended.
pub(crate) fn flush_all(b: &saman::Blocking, paths: Vec<std::path::PathBuf>) -> villa::Result<()> {
    if paths.len() <= 1 {
        return paths.iter().try_for_each(|p| flush(b, p));
    }
    let queue = std::sync::Arc::new(std::sync::Mutex::new(paths));
    let mut workers = Vec::new();
    for _ in 0..FLUSHERS {
        let queue = queue.clone();
        workers.push(saman::spawn_thread("blob-flush", move |b| {
            let mut done = 0u32;
            loop {
                let Some(p) = saman::lock(&queue).pop() else {
                    return (done, Ok(()));
                };
                if let Err(e) = flush(b, &p) {
                    return (done, Err(e));
                }
                done += 1;
            }
        })?);
    }
    let mut first = Ok(());
    let mut flushed = 0u32;
    for w in workers {
        let (done, ended) = saman::join(b, w).unwrap_or_else(|_| {
            (
                0,
                Err(villa::Error::internal("the blob store: a flusher panicked")),
            )
        });
        flushed += done;
        if first.is_ok() {
            first = ended;
        }
    }
    tracing::debug!(flushed, "the blob store: new blobs flushed");
    // a test counts the flushes of its step on its own thread
    #[cfg(test)]
    eitri::count_data_syncs(flushed);
    first
}

/// The side name [`share`] links a file through: `<file>.drgnx-link`, beside it, renamed over it.
const SIDE: &str = ".drgnx-link";

/// The side names under TREE that a share which died left (a serve stopped between a link and its rename: the desktop,
/// 2026-12-22), removed before the commit reads the tree, so neither the artifact nor its digest holds one: a name
/// `<file>.drgnx-link` with `<file>` beside it. A file of that suffix with no file beside it is the job's own and stays.
/// Returns how many went.
pub(crate) fn clear_dead_sides(b: &saman::Blocking, tree: &Path) -> villa::Result<u64> {
    let mut gone = 0;
    for (_, path, e) in entries(b, tree)? {
        let Entry::File { .. } = e else { continue };
        let Some(base) = path.to_str().and_then(|p| p.strip_suffix(SIDE)) else {
            continue;
        };
        if eitri::fs::is_file(b, base) {
            keeping_time(b, path.parent().unwrap_or(tree), || {
                remove_if_there(b, &path)
            })?;
            gone += 1;
        }
    }
    Ok(gone)
}

/// CHANGE made to the names in the folder DIR, whose modified time is then as it was, also after an error: the runner's
/// own names in a job's tree leave no trace that a tool reads as a change of the tree (cargo's `rerun-if-changed` of a
/// folder). The time is set back at once, not at the end of the walk, so a death leaves at most one folder changed.
pub(super) fn keeping_time(
    b: &saman::Blocking,
    dir: &Path,
    change: impl FnOnce() -> villa::Result<()>,
) -> villa::Result<()> {
    let when = eitri::fs::symlink_metadata(b, dir)
        .and_then(|m| m.modified())
        .map_err(|e| io_err("reading the time of", dir, e))?;
    let done = change();
    let back = eitri::fs::open(b, dir)
        .and_then(|d| d.set_times(std::fs::FileTimes::new().set_modified(when)))
        .map_err(|e| io_err("setting the time of", dir, e));
    done.and(back)
}

/// The data of the file at P is on disk: its own pages only (`fdatasync`), never the file system's.
pub(crate) fn flush(b: &saman::Blocking, p: &Path) -> villa::Result<()> {
    let f = eitri::fs::open(b, p).map_err(|e| io_err("opening", p, e))?;
    eitri::sync::data(b, &f).map_err(|e| io_err("flushing", p, e))
}

/// P with SUFFIX added to its file name.
fn with_suffix(p: &Path, suffix: &str) -> std::path::PathBuf {
    let mut n = p.as_os_str().to_owned();
    n.push(suffix);
    n.into()
}

/// The file at P removed; one that is not there is as good.
fn remove_if_there(b: &saman::Blocking, p: &Path) -> villa::Result<()> {
    match eitri::fs::remove_file(b, p) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(io_err("removing", p, e)),
        _ => Ok(()),
    }
}

/// The store's own files under ROOT with their status: every regular file of the store folder (none: no store).
fn store_files(
    b: &saman::Blocking,
    root: &Path,
) -> villa::Result<Vec<(std::path::PathBuf, std::fs::Metadata)>> {
    let dir = root.join(DIR);
    let rd = match eitri::fs::read_dir(b, &dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(io_err("reading", &dir, e)),
    };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        if let Ok(m) = eitri::fs::symlink_metadata(b, &p)
            && m.is_file()
        {
            out.push((p, m));
        }
    }
    Ok(out)
}

/// Removes each entry of the store under ROOT that no artifact file holds (link count 1): a blob of an artifact copy
/// that is gone, and a part that a crash left. A part that an artifact file still holds (link count 2, a commit in
/// progress) stays, so a sweep never breaks a commit.
pub fn sweep(b: &saman::Blocking, root: &Path) -> villa::Result<Swept> {
    let mut out = Swept::default();
    for (p, m) in store_files(b, root)? {
        if m.nlink() > 1 {
            continue;
        }
        remove_if_there(b, &p)?;
        if p.extension().is_some_and(|x| x == "part") {
            out.parts += 1;
        } else {
            out.blobs += 1;
        }
    }
    Ok(out)
}

/// The blob of content SHA under ROOT, whatever its mode: its path, when a blob of that name holds bytes whose
/// `sha256` is SHA (a use is verified by hash, so a damaged or planted file is never returned). None: the store has no
/// such content. A reader only: [`share`] and [`sweep`] stay the store's writers.
pub fn find(
    b: &saman::Blocking,
    root: &Path,
    sha: &str,
) -> villa::Result<Option<std::path::PathBuf>> {
    let prefix = format!("{sha}-");
    for (path, _) in store_files(b, root)? {
        let named = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with(&prefix) && !n.ends_with(".part"));
        if named && sha_of_file(b, &path)? == sha {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

/// What the store under ROOT holds.
pub fn stats(b: &saman::Blocking, root: &Path) -> villa::Result<Stats> {
    let mut out = Stats::default();
    for (p, m) in store_files(b, root)? {
        if p.extension().is_some_and(|x| x == "part") {
            continue;
        }
        out.count += 1;
        out.bytes += m.len();
        if m.nlink() > 1 {
            out.shared_bytes += m.len();
        }
    }
    Ok(out)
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

    /// [`super::share`] of TREE after the one pass that hashes it, as the commit does.
    fn share(b: &saman::Blocking, root: &Path, tree: &Path) -> villa::Result<Shared> {
        super::share(b, root, tree, &crate::artifact::store::hash_tree(b, tree)?)
    }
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

    // [D] tmpfs root (proof ipf9: the commit of a fetch of 40,934 files took 10 minutes, two directory syncs a file): the
    // share of a tree makes no directory sync for its files, whether each file is a new blob or a link of one the store holds
    #[test]
    fn the_share_of_a_tree_syncs_no_directory_per_file() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            let (one, two) = (root.join("one"), root.join("two"));
            for i in 0..20 {
                let text = format!("file {i}");
                file(b, &one.join(format!("d/f{i}")), text.as_bytes(), 0o444);
                file(b, &two.join(format!("d/f{i}")), text.as_bytes(), 0o444);
            }
            let before = eitri::dir_syncs();
            let first = share(b, root, &one).unwrap();
            assert_eq!((first.stored, first.linked), (20, 0));
            let second = share(b, root, &two).unwrap();
            assert_eq!((second.stored, second.linked), (0, 20));
            assert_eq!(
                eitri::dir_syncs(),
                before,
                "a directory was synced for a file of the tree"
            );
        })
        .unwrap();
    }

    /// Sets the modified time of folder P to the epoch, as a pack that writes a tree with no times of its own does.
    fn age(b: &saman::Blocking, p: &Path) {
        eitri::fs::open(b, p)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(std::time::UNIX_EPOCH))
            .unwrap();
    }

    /// Two parts that hold the same file `src/a.c`, the first committed; the second (key `b`) with its folder `src` aged.
    fn second_part(
        b: &saman::Blocking,
        root: &Path,
        reg: &mut Register,
    ) -> crate::artifact::store::PartDir {
        commit(b, root, reg, 'a', &[("src/a.c", b"int a;", 0o444)]);
        let part = Store::at(root)
            .begin(b, "p", Variant::Gate, "fetch", &key('b'))
            .unwrap()
            .part()
            .unwrap();
        file(b, &part.path().join("src/a.c"), b"int a;", 0o444);
        age(b, &part.path().join("src"));
        part
    }

    // [D] tmpfs root (the desktop, 2026-12-24: each new deps artifact had its folders at the time of its commit, so the
    // crates that name a folder in cargo's `rerun-if-changed` were built again): a commit that replaces a file with a link
    // of its blob leaves the file's folder with the time the job gave it.
    #[test]
    fn a_commit_keeps_the_time_of_a_folder_whose_files_the_store_holds() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let mut reg = Register::open(b, t.path()).unwrap();
            let part = second_part(b, t.path(), &mut reg);
            let done = part.commit(b, &mut reg, 6).unwrap();
            assert_eq!(links(b, &done.join("src/a.c")), 3, "the file is shared");
            assert_eq!(meta(b, &done.join("src")).mtime(), 0, "the folder's time");
        })
        .unwrap();
    }

    // [D] tmpfs root: the side name of a share that died goes with no change of its folder's time.
    #[test]
    fn the_removal_of_a_dead_side_name_keeps_its_folders_time() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let tree = t.path().join("tree");
            file(b, &tree.join("src/a.c"), b"int a;", 0o444);
            file(b, &tree.join("src/a.c.drgnx-link"), b"int a;", 0o444);
            age(b, &tree.join("src"));
            clear_dead_sides(b, &tree).unwrap();
            assert!(!eitri::fs::present(b, tree.join("src/a.c.drgnx-link")));
            assert_eq!(meta(b, &tree.join("src")).mtime(), 0, "the folder's time");
        })
        .unwrap();
    }

    // [D] tmpfs root (the desktop, 2026-12-22 07:56: a serve restart stopped a deps commit inside its share; the resumed
    // commit of the same part hashed the side name the dead share left, then lost it, and the fetch was recorded with a
    // digest of a file it did not hold, not shared): a part that holds the side name of a share that died is committed as
    // the tree without it, each file a link of its blob. A file of that suffix with no file beside it is the job's own.
    #[test]
    fn a_commit_after_a_share_that_died_drops_the_side_name_it_left() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            let mut reg = Register::open(b, root).unwrap();
            let first = commit(b, root, &mut reg, 'a', &[("src/mod.rs", b"tokio", 0o444)]);
            let part = Store::at(root)
                .begin(b, "p", Variant::Gate, "fetch", &key('b'))
                .unwrap()
                .part()
                .unwrap();
            file(b, &part.path().join("src/mod.rs"), b"tokio", 0o444);
            // what a share stopped between its link and its rename leaves beside the file
            let blob = root.join(DIR).join(name(&sha_of(b"tokio"), 0o444));
            eitri::fs::hard_link(b, &blob, part.path().join("src/mod.rs.drgnx-link")).unwrap();
            file(b, &part.path().join("own.drgnx-link"), b"mine", 0o444);
            let id = part.item_id();
            let done = part.commit(b, &mut reg, 6).unwrap();
            assert!(
                !eitri::fs::present(b, done.join("src/mod.rs.drgnx-link")),
                "no side name in the artifact"
            );
            assert_eq!(
                meta(b, &done.join("src/mod.rs")).ino(),
                meta(b, &first.join("src/mod.rs")).ino(),
                "the file is a link of its blob"
            );
            assert!(
                eitri::fs::present(b, done.join("own.drgnx-link")),
                "a file of the suffix with nothing beside it stays"
            );
            // the digest is of the tree the artifact holds: the file and the job's own one, no side name
            let tree = root.join("expect");
            file(b, &tree.join("src/mod.rs"), b"tokio", 0o444);
            file(b, &tree.join("own.drgnx-link"), b"mine", 0o444);
            let want = crate::artifact::store::content_digest(b, &tree).unwrap();
            assert_eq!(
                reg.digest_of(&id),
                Some(want),
                "the digest holds no side name"
            );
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

    /// [D] tmpfs root (disk budget, option B, 2026-12-14): each byte is counted once, at the holder that its eviction frees.
    /// A file that a copy and the blob alone hold (link count 2) is the copy's; a file that two copies hold (link count 3)
    /// is the store's; a blob that no copy holds is the store's. So an artifact's size is what its removal frees, and the
    /// sizes add up to the disk's bytes.
    #[test]
    fn a_file_is_counted_at_the_one_holder_that_its_removal_frees() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            let mut reg = Register::open(b, root).unwrap();
            let (shared, own) = (vec![1u8; 1 << 20], vec![2u8; 1 << 20]);
            commit(
                b,
                root,
                &mut reg,
                '1',
                &[
                    ("crates/shared.crate", &shared, 0o644),
                    ("crates/own.crate", &own, 0o644),
                ],
            );
            commit(
                b,
                root,
                &mut reg,
                '2',
                &[("crates/shared.crate", &shared, 0o644)],
            );
            reg.measure(b, Duration::MAX);
            let bytes = |reg: &Register, id: &str| {
                reg.items()
                    .into_iter()
                    .find(|i| i.id == id)
                    .unwrap_or_else(|| panic!("no item {id}"))
                    .bytes
            };
            let (one, two, store) = (
                bytes(&reg, &id_of('1')),
                bytes(&reg, &id_of('2')),
                bytes(&reg, ITEM_ID),
            );
            assert!(
                ((1 << 20)..(1 << 20) + (1 << 16)).contains(&one),
                "copy 1 holds its own file alone: {one}"
            );
            assert!(two < 1 << 16, "copy 2 holds only the shared file: {two}");
            assert!(
                ((1 << 20)..(1 << 20) + (1 << 16)).contains(&store),
                "the store holds the shared file: {store}"
            );
            // copy 2 goes: the shared file is held by copy 1 and the blob only, so it is copy 1's now
            remove(b, &mut reg, &id_of('2'));
            reg.measure(b, Duration::MAX);
            let (one, store) = (bytes(&reg, &id_of('1')), bytes(&reg, ITEM_ID));
            assert!(
                ((2 << 20)..(2 << 20) + (1 << 16)).contains(&one),
                "copy 1 holds both files now: {one}"
            );
            assert!(
                store < 1 << 16,
                "the store holds nothing that is shared: {store}"
            );
        })
        .unwrap();
    }

    /// [D] tmpfs root (disk budget, option B): a pass below the stop floor frees the blob bytes by evicting the copies
    /// that hold them: the plan names the copies and never the store, and when the guard has removed them the store is
    /// empty and its item has no bytes.
    #[test]
    fn a_pass_below_the_floor_frees_the_blob_bytes_by_evicting_the_copies() {
        saman::entry(|b| {
            use crate::sync::guard::{Df, GB, plan_pass};
            use forseti::disk::plan::{Pass, PlanPins};
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            let mut reg = Register::open(b, root).unwrap();
            let (shared, own) = (vec![1u8; 1 << 20], vec![2u8; 1 << 20]);
            commit(
                b,
                root,
                &mut reg,
                '1',
                &[
                    ("crates/shared.crate", &shared, 0o644),
                    ("crates/own.crate", &own, 0o644),
                ],
            );
            commit(
                b,
                root,
                &mut reg,
                '2',
                &[("crates/shared.crate", &shared, 0o644)],
            );
            reg.measure(b, Duration::MAX);
            let policy = forseti::disk::policy::resolve(
                500 * GB,
                forseti::MachineRole::Dedicated,
                &Default::default(),
                Default::default(),
            )
            .0;
            let pass = Pass {
                df: Df {
                    total: 500 * GB,
                    avail: GB,
                },
                trash_pending: 0,
                idle: false,
                now: 7 * 24 * 3600,
            };
            let plan = plan_pass(&reg, &policy, &pass, &PlanPins::default());
            let named: Vec<&str> = plan.iter().map(|e| e.id.as_str()).collect();
            assert!(
                !named.contains(&ITEM_ID),
                "the store is never planned: {named:?}"
            );
            assert!(
                named.contains(&id_of('1').as_str()) && named.contains(&id_of('2').as_str()),
                "{named:?}"
            );
            for e in &plan {
                remove(b, &mut reg, &e.id);
            }
            reg.measure(b, Duration::MAX);
            assert!(held(b, root).is_empty(), "{:?}", held(b, root));
            let store = reg
                .items()
                .into_iter()
                .find(|i| i.id == ITEM_ID)
                .map_or(0, |i| i.bytes);
            assert!(store < 1 << 16, "{store}");
        })
        .unwrap();
    }

    /// [D] tmpfs root (runner content store, the download asks it first): `find` answers the blob of a content in any
    /// mode, and nothing for a content the store lacks, for a blob whose bytes are not its name's sha (damaged or
    /// planted), and for a store that does not exist.
    #[test]
    fn find_answers_a_verified_blob_in_any_mode_and_nothing_else() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            assert_eq!(find(b, root, &sha_of(b"x")).unwrap(), None, "no store");
            let (good, bad) = (b"crate bytes".as_slice(), b"other bytes".as_slice());
            file(
                b,
                &root.join(DIR).join(name(&sha_of(good), 0o444)),
                good,
                0o444,
            );
            file(
                b,
                &root.join(DIR).join(name(&sha_of(bad), 0o755)),
                good,
                0o755,
            );
            file(
                b,
                &root
                    .join(DIR)
                    .join(format!("{}.part", name(&sha_of(b"p"), 0o444))),
                b"p",
                0o444,
            );
            assert_eq!(
                find(b, root, &sha_of(good)).unwrap(),
                Some(root.join(DIR).join(name(&sha_of(good), 0o444)))
            );
            assert_eq!(
                find(b, root, &sha_of(bad)).unwrap(),
                None,
                "the bytes are not the sha"
            );
            assert_eq!(
                find(b, root, &sha_of(b"p")).unwrap(),
                None,
                "a part is no blob"
            );
            assert_eq!(find(b, root, &sha_of(b"none")).unwrap(), None);
        })
        .unwrap();
    }
}
