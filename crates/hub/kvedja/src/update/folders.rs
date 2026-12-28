//! The folders of the stores in an update: how much one takes, its copy into a new folder, the number of that folder,
//! what a folder holds at one time, and the removal of the files at number 0. A store is copied with its side files
//! (`-wal`, the streams' segments and seal key); the streams' journals and worktrees stay, at every number. The paths
//! are the owner's ([`Stores`]).

use std::collections::BTreeSet;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use runstav::stores::{Kind, NUMBERED, Stores};

/// What stays at its place when the streams move: the editor finds its journals itself, and git holds the worktrees.
const STAYS: [&str; 2] = ["journals", "worktrees"];

/// The lease's file, which is the holder's and never copied.
const LEASE: &str = ".writer";

/// The store files that an update never copies: a `-shm` file is made again by the open.
const NOT_COPIED: [&str; 2] = [LEASE, "-shm"];

fn io(at: &Path, e: std::io::Error) -> villa::Error {
    villa::Error::io(format!("{}: {e}", at.display()))
}

fn copied_name(name: &str) -> bool {
    !NOT_COPIED.iter().any(|end| name.ends_with(end))
}

/// The files and folders of KIND's store under STORES, each as its path under the store's folder: the whole folder of the
/// streams but their journals and worktrees, and for another store its file and its `-wal`.
fn parts(b: &saman::Blocking, stores: &Stores, kind: Kind) -> villa::Result<Vec<PathBuf>> {
    let folder = stores.folder(kind);
    if kind != Kind::Streams {
        let name = format!("{}.db", kind.name());
        let mut found = Vec::new();
        for part in [name.clone(), format!("{name}-wal")] {
            let at = folder.join(&part);
            match eitri::fs::symlink_metadata(b, &at) {
                Ok(m) if m.is_file() => found.push(PathBuf::from(part)),
                Ok(_) => {
                    return Err(villa::Error::invalid(format!(
                        "{}: not a file",
                        at.display()
                    )));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(io(&at, e)),
            }
        }
        return Ok(found);
    }
    let mut found = Vec::new();
    let mut to_read = vec![PathBuf::new()];
    while let Some(under) = to_read.pop() {
        let dir = folder.join(&under);
        let entries = match eitri::fs::read_dir(b, &dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && under.as_os_str().is_empty() => {
                break;
            }
            Err(e) => return Err(io(&dir, e)),
        };
        for entry in entries {
            let entry = entry.map_err(|e| io(&dir, e))?;
            let name = entry.file_name();
            let text = name.to_string_lossy();
            if under.as_os_str().is_empty() && STAYS.contains(&&*text) {
                continue;
            }
            let rel = under.join(&name);
            let kind = entry.file_type().map_err(|e| io(&entry.path(), e))?;
            if kind.is_dir() {
                found.push(rel.clone());
                to_read.push(rel);
            } else if kind.is_file() {
                if copied_name(&text) {
                    found.push(rel);
                }
            } else {
                // a copy that leaves a part out is a loss that nobody sees
                return Err(villa::Error::invalid(format!(
                    "{}: not a file or a folder, so the streams cannot be copied",
                    entry.path().display()
                )));
            }
        }
    }
    found.sort();
    Ok(found)
}

/// What KIND's store takes, bytes.
pub fn bytes(b: &saman::Blocking, stores: &Stores, kind: Kind) -> villa::Result<u64> {
    let folder = stores.folder(kind);
    let mut all = 0u64;
    for part in parts(b, stores, kind)? {
        let at = folder.join(&part);
        let m = eitri::fs::symlink_metadata(b, &at).map_err(|e| io(&at, e))?;
        if m.is_file() {
            all = all.saturating_add(m.len());
        }
    }
    Ok(all)
}

/// The device of the file system that holds DIR, or the nearest folder above it that is there.
pub fn device(b: &saman::Blocking, dir: &Path) -> u64 {
    let mut at = dir;
    loop {
        if let Ok(m) = eitri::fs::metadata(b, at) {
            return m.dev();
        }
        match at.parent() {
            Some(p) => at = p,
            None => return 0,
        }
    }
}

/// The folder FOLDER made private, with its parents.
fn made(b: &saman::Blocking, folder: &Path) -> villa::Result<()> {
    eitri::fs::create_dir_all(b, folder).map_err(|e| io(folder, e))?;
    runstav::paths::private_dir(b, folder).map_err(|e| io(folder, e))
}

/// KIND's store copied from where FROM has it to where TO has it, a folder that is not there yet, and the copy flushed.
pub fn copy(b: &saman::Blocking, from: &Stores, to: &Stores, kind: Kind) -> villa::Result<()> {
    copy_into(b, from, &to.folder(kind), kind)
}

/// KIND's store under FROM copied into the folder DST, which is not there yet, and the copy flushed.
pub fn copy_into(b: &saman::Blocking, from: &Stores, dst: &Path, kind: Kind) -> villa::Result<()> {
    let src = from.folder(kind);
    if eitri::fs::present(b, dst) {
        return Err(villa::Error::invalid(format!(
            "{} is there already: a copy never goes over a folder",
            dst.display()
        )));
    }
    let parts = parts(b, from, kind)?;
    made(b, dst)?;
    let copied = copy_parts(b, &src, dst, &parts);
    if copied.is_err() {
        // a copy that stopped is no copy, and it can fill a disk that was full already; the error is the copy's
        let _gone = eitri::fs::remove_dir_all(b, dst);
    }
    copied
}

/// PARTS of the folder SRC copied into DST and flushed.
fn copy_parts(b: &saman::Blocking, src: &Path, dst: &Path, parts: &[PathBuf]) -> villa::Result<()> {
    for part in parts {
        let (source, target) = (src.join(part), dst.join(part));
        let m = eitri::fs::symlink_metadata(b, &source).map_err(|e| io(&source, e))?;
        if m.is_dir() {
            eitri::fs::create_dir(b, &target).map_err(|e| io(&target, e))?;
        } else {
            eitri::fs::copy(b, &source, &target).map_err(|e| io(&target, e))?;
        }
    }
    // the copy, its folders and their names are on the disk before anything names them
    flush(b, dst)
}

/// The bytes of the files of KIND's store under STORES, and the latest change of a file of it that is not empty, in
/// nanoseconds since 1970. A store that is not there holds nothing.
pub fn fingerprint(b: &saman::Blocking, stores: &Stores, kind: Kind) -> villa::Result<(u64, u64)> {
    let folder = stores.folder(kind);
    let (mut bytes, mut changed) = (0u64, 0u64);
    for part in parts(b, stores, kind)? {
        let at = folder.join(&part);
        let m = eitri::fs::symlink_metadata(b, &at).map_err(|e| io(&at, e))?;
        // an open for reading can make an empty `-wal`: it holds nothing, so it says nothing
        if m.is_file() && m.len() > 0 {
            bytes = bytes.saturating_add(m.len());
            let secs = u64::try_from(m.mtime()).unwrap_or(0);
            let nanos = u64::try_from(m.mtime_nsec()).unwrap_or(0);
            changed = changed.max(secs.saturating_mul(1_000_000_000).saturating_add(nanos));
        }
    }
    Ok((bytes, changed))
}

/// Each file and folder of ROOT on the disk, ROOT's name too: what the record of the install names next survives a
/// loss of power.
pub fn flush(b: &saman::Blocking, root: &Path) -> villa::Result<()> {
    let mut to_read = vec![root.to_path_buf()];
    while let Some(dir) = to_read.pop() {
        for entry in eitri::fs::read_dir(b, &dir).map_err(|e| io(&dir, e))? {
            let entry = entry.map_err(|e| io(&dir, e))?;
            let path = entry.path();
            let kind = entry.file_type().map_err(|e| io(&path, e))?;
            if kind.is_dir() {
                to_read.push(path);
            } else if kind.is_file() {
                eitri::fs::open(b, &path)
                    .and_then(|f| eitri::sync::file(b, &f))
                    .map_err(|e| io(&path, e))?;
            }
        }
        eitri::sync::dir(b, &dir).map_err(|e| io(&dir, e))?;
    }
    // the two folders above hold the new names: the folder of the numbered ones may be new itself
    for above in root.ancestors().skip(1).take(2) {
        eitri::sync::dir(b, above).map_err(|e| io(above, e))?;
    }
    Ok(())
}

/// The numbered folders under one side (`<data>` or `<state>/hub`), each with its store and number.
fn numbered(b: &saman::Blocking, side: &Path) -> villa::Result<Vec<(Kind, u32, PathBuf)>> {
    let dir = side.join(NUMBERED);
    let entries = match eitri::fs::read_dir(b, &dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(io(&dir, e)),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| io(&dir, e))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some((store, number)) = name.split_once('.') else {
            continue;
        };
        let kind = Kind::ALL.into_iter().find(|k| k.name() == store);
        let number = number.parse::<u32>().ok().filter(|n| *n > 0);
        if let (Some(kind), Some(number)) = (kind, number)
            && entry.file_type().is_ok_and(|t| t.is_dir())
        {
            found.push((kind, number, entry.path()));
        }
    }
    Ok(found)
}

/// Each numbered folder of an install: those of the data folder and of the hub's folder, each on its store's side.
pub fn all_numbered(
    b: &saman::Blocking,
    stores: &Stores,
) -> villa::Result<Vec<(Kind, u32, PathBuf)>> {
    let mut found = Vec::new();
    for (side, in_data) in [(stores.data(), true), (stores.hub(), false)] {
        found.extend(
            numbered(b, side)?
                .into_iter()
                .filter(|(kind, _, _)| kind.in_data() == in_data),
        );
    }
    Ok(found)
}

/// The folder number for a new copy of KIND's store: one above each number that a folder or NAMED has.
pub fn next_number(
    b: &saman::Blocking,
    stores: &Stores,
    kind: Kind,
    named: &BTreeSet<(Kind, u32)>,
) -> villa::Result<u32> {
    let on_disk = all_numbered(b, stores)?
        .into_iter()
        .filter(|(k, _, _)| *k == kind)
        .map(|(_, n, _)| n);
    let said = named.iter().filter(|(k, _)| *k == kind).map(|(_, n)| *n);
    on_disk
        .chain(said)
        .max()
        .unwrap_or(0)
        .checked_add(1)
        .ok_or_else(|| {
            villa::Error::invalid(format!(
                "the {} store has no folder number left",
                kind.name()
            ))
        })
}

/// The files of KIND's store at number 0 removed, the database first: what a stop leaves then is never taken for a
/// store, and the next clean-up removes it. Removed are the store and its side files, and for the streams their segments and
/// seal key; the journals and worktrees stay. The caller asks only for a folder that the state file lists as left.
pub fn remove_first(
    b: &saman::Blocking,
    stores: &Stores,
    kind: Kind,
) -> villa::Result<Vec<PathBuf>> {
    let first = stores.first();
    let folder = first.folder(kind);
    let mut names: Vec<PathBuf> = parts(b, &first, kind)?;
    for side in ["-shm", LEASE] {
        names.push(format!("{}.db{side}", kind.name()).into());
    }
    // the database, then deepest first: a folder goes after what it holds
    let database = PathBuf::from(format!("{}.db", kind.name()));
    names.sort_by_key(|p| (*p != database, std::cmp::Reverse(p.components().count())));
    let mut removed = Vec::new();
    for name in names {
        let at = folder.join(name);
        let done = match eitri::fs::symlink_metadata(b, &at) {
            Ok(m) if m.is_dir() => eitri::fs::remove_dir(b, &at),
            Ok(_) => eitri::fs::remove_file(b, &at),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => Err(e),
        };
        done.map_err(|e| io(&at, e))?;
        removed.push(at);
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use runstav::stores::Numbers;

    // a copy that stopped is no copy: nothing of it stays to be taken for one, or to fill a full disk
    #[test]
    fn a_copy_that_fails_leaves_nothing_behind() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let stores = Stores::at(
                d.path().join("data"),
                d.path().join("hub"),
                Numbers::WITHOUT_STATE_FILE,
            );
            let shut = stores.folder(Kind::Streams).join("00000000000000ab");
            eitri::fs::create_dir_all(b, &shut).unwrap();
            let segment = shut.join("events.0000.seg");
            eitri::fs::write(b, &segment, "the events").unwrap();
            let mode = |m: u32| std::os::unix::fs::PermissionsExt::from_mode(m);
            eitri::fs::set_permissions(b, &segment, mode(0o000)).unwrap();
            let kept = d.path().join("data/backup/replaced/streams.0");
            let copied = copy_into(b, &stores, &kept, Kind::Streams);
            assert!(copied.is_err(), "{copied:?}");
            assert!(!eitri::fs::present(b, &kept));
        })
        .unwrap();
    }
}
