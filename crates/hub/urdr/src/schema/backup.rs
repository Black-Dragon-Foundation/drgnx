//! Backup before change (design §4.4): `VACUUM INTO` a temporary name, `integrity_check`, `fsync`, rename; and restore.

use super::{Install, Schema};
use crate::{Connection, Error, Result, open_readonly};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

/// A snapshot of a store file made before it was changed.
#[derive(Clone, Debug, PartialEq)]
pub struct Backup {
    pub path: PathBuf,
    pub bytes: u64,
    /// The schema number the file had.
    pub from: u32,
}

/// The snapshot's path for the file at PATH: `<backup_root>/pre-<commit>/<PATH under the backup root's parent>`, else the
/// last three components of PATH.
pub(super) fn dest_of(path: &Path, install: &Install) -> PathBuf {
    snapshot_path(path, &install.backup_root, install.commit)
}

/// [`dest_of`] for a commit that is not this binary's: `ratatoskr update` backs up for the build it installs.
pub fn snapshot_path(path: &Path, backup_root: &Path, commit: &str) -> PathBuf {
    place_in(path, backup_root, &format!("pre-{commit}"))
}

/// The place of the file at PATH in the folder SET of BACKUP_ROOT ([`dest_of`]).
fn place_in(path: &Path, backup_root: &Path, set: &str) -> PathBuf {
    let base = backup_root.parent();
    let rel: PathBuf = match base.and_then(|b| path.strip_prefix(b).ok()) {
        Some(r) if !r.as_os_str().is_empty() => r.to_path_buf(),
        _ => {
            let parts: Vec<_> = path.components().collect();
            let start = parts.len().saturating_sub(3);
            parts[start..].iter().collect()
        }
    };
    backup_root.join(set).join(rel)
}

/// What [`keep`] kept.
#[derive(Clone, Debug, PartialEq)]
pub struct Kept {
    pub backup: Backup,
    /// Why the kept file does not pass its check; none: it does.
    pub unchecked: Option<String>,
}

/// Keep the file at PATH before the user's own command replaces it (`store reset`, `store restore`): its bytes, with its
/// `-wal` and `-shm`, under the first free number at `<backup_root>/replaced/<path under the data or state root>.<N>`. No
/// earlier copy is replaced or taken for this one, and the rotation of the `pre-<commit>` sets does not see it. It is no
/// snapshot, because a file that cannot be read is kept too, and a `-wal` of another file beside it would be read into the
/// snapshot. The caller holds the hub's lock, so nothing writes the file.
pub fn keep(b: &saman::Blocking, path: &Path, install: &Install) -> Result<Kept> {
    let place = place_in(path, &install.backup_root, "replaced");
    let dir = place
        .parent()
        .ok_or_else(|| Error::Io(std::io::Error::other("a backup path has a folder")))?;
    private_dir(b, dir)?;
    let mut n = 1;
    let dest = loop {
        let dest = sibling(&place, &format!(".{n}"));
        if !SIDES
            .iter()
            .any(|s| eitri::fs::present(b, sibling(&dest, s)))
        {
            break dest;
        }
        n += 1;
    };
    let copied = SIDES.iter().try_for_each(|s| -> Result<()> {
        let from = sibling(path, s);
        if eitri::fs::present(b, &from) {
            eitri::fs::copy(b, &from, sibling(&dest, s))?;
            flush_path(b, &sibling(&dest, s))?;
        }
        Ok(())
    });
    if let Err(e) = copied.and_then(|()| flush_path(b, dir)) {
        for s in SIDES {
            remove_if_there(b, &sibling(&dest, s))?;
        }
        return Err(e);
    }
    let checked = open_readonly(&dest).and_then(|c| {
        let ok: String = c.query_row("pragma integrity_check", [], |r| r.get(0))?;
        Ok((super::policy::number_in(&c), (ok != "ok").then_some(ok)))
    });
    let (from, unchecked) = checked.unwrap_or_else(|e| (0, Some(e.to_string())));
    Ok(Kept {
        backup: Backup {
            bytes: eitri::fs::metadata(b, &dest)?.len(),
            path: dest,
            from,
        },
        unchecked,
    })
}

/// The files of one store file: itself and the two beside it.
const SIDES: [&str; 3] = ["", "-wal", "-shm"];

fn tmp_of(dest: &Path) -> PathBuf {
    let mut name = dest.as_os_str().to_owned();
    name.push(".tmp");
    PathBuf::from(name)
}

fn private_dir(b: &saman::Blocking, dir: &Path) -> Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    if !eitri::fs::is_dir(b, dir) {
        return Err(Error::Io(std::io::Error::other(format!(
            "{} is not a folder",
            dir.display()
        ))));
    }
    Ok(())
}

fn flush_path(b: &saman::Blocking, path: &Path) -> Result<()> {
    Ok(eitri::sync::file(b, &eitri::fs::open(b, path)?)?)
}

/// Snapshot the file at PATH, read through CONN, into `<backup_root>/pre-<commit>/<path under the data or state root>`.
/// A snapshot already there for this commit is kept: one per install.
pub fn backup(
    b: &saman::Blocking,
    conn: &Connection,
    path: &Path,
    install: &Install,
) -> Result<Backup> {
    backup_at(b, conn, path, &install.backup_root, install.commit)
}

/// [`backup`] into `<backup_root>/pre-<commit>/…` for any COMMIT (the build an update installs).
pub fn backup_at(
    b: &saman::Blocking,
    conn: &Connection,
    path: &Path,
    backup_root: &Path,
    commit: &str,
) -> Result<Backup> {
    let dest = snapshot_path(path, backup_root, commit);
    let from = super::policy::number_in(conn);
    if let Ok(m) = eitri::fs::metadata(b, &dest) {
        return Ok(Backup {
            path: dest,
            bytes: m.len(),
            from,
        });
    }
    let dir = dest
        .parent()
        .ok_or_else(|| Error::Io(std::io::Error::other("a backup path has a folder")))?;
    private_dir(b, dir)?;
    let tmp = tmp_of(&dest);
    remove_if_there(b, &tmp)?;
    let made = (|| -> Result<()> {
        conn.execute("vacuum into ?1", [tmp.to_string_lossy().as_ref()])?;
        let copy = open_readonly(&tmp)?;
        let ok: String = copy.query_row("pragma integrity_check", [], |r| r.get(0))?;
        if ok != "ok" {
            return Err(Error::Refused(format!("the backup failed its check: {ok}")));
        }
        drop(copy);
        flush_path(b, &tmp)?;
        eitri::fs::rename(b, &tmp, &dest)?;
        flush_path(b, dir)?;
        Ok(())
    })();
    if let Err(e) = made {
        remove_if_there(b, &tmp)?;
        return Err(e);
    }
    Ok(Backup {
        bytes: eitri::fs::metadata(b, &dest)?.len(),
        path: dest,
        from,
    })
}

/// Move the unreadable file at PATH into the backup folder (a snapshot cannot be taken of it), with no `-wal` or `-shm`
/// left behind to be taken for the next file's.
pub(super) fn move_aside(
    b: &saman::Blocking,
    path: &Path,
    install: &Install,
    from: u32,
) -> Result<Backup> {
    let dest = dest_of(path, install);
    if let Some(dir) = dest.parent() {
        private_dir(b, dir)?;
    }
    let dest = if eitri::fs::present(b, &dest) {
        // an earlier snapshot of this install is kept; the unreadable file gets a name beside it
        let mut name = dest.as_os_str().to_owned();
        name.push(".unreadable");
        PathBuf::from(name)
    } else {
        dest
    };
    eitri::fs::rename(b, path, &dest)?;
    drop_wal(b, path)?;
    Ok(Backup {
        bytes: eitri::fs::metadata(b, &dest)?.len(),
        path: dest,
        from,
    })
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn remove_if_there(b: &saman::Blocking, path: &Path) -> Result<()> {
    match eitri::fs::remove_file(b, path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Delete PATH's `-wal` and `-shm`: they belong to the file that was there.
pub(super) fn drop_wal(b: &saman::Blocking, path: &Path) -> Result<()> {
    remove_if_there(b, &sibling(path, "-wal"))?;
    remove_if_there(b, &sibling(path, "-shm"))
}

/// Put the snapshot BACKUP in place of the live file LIVE. The caller holds the hub's lock (no hub runs). The live file's
/// `-wal` and `-shm` go first: an old WAL on a restored file corrupts it.
pub fn restore(b: &saman::Blocking, backup: &Path, live: &Path) -> Result<()> {
    let source = open_readonly(backup)?;
    let ok: String = source.query_row("pragma integrity_check", [], |r| r.get(0))?;
    if ok != "ok" {
        return Err(Error::Refused(format!(
            "the copy {} failed its check: {ok}",
            backup.display()
        )));
    }
    let tmp = tmp_of(live);
    remove_if_there(b, &tmp)?;
    let copied = (|| -> Result<()> {
        source.execute("vacuum into ?1", [tmp.to_string_lossy().as_ref()])?;
        flush_path(b, &tmp)?;
        drop_wal(b, live)?;
        eitri::fs::rename(b, &tmp, live)?;
        Ok(())
    })();
    if let Err(e) = copied {
        remove_if_there(b, &tmp)?;
        return Err(e);
    }
    Ok(())
}

/// Delete the store file at PATH with its `-journal`, `-wal` and `-shm`: the one way a store file goes (the user turned
/// the feature that fills it off). Only a [`Class::Derived`](super::Class) store goes: it is read again from its source
/// when the feature is on again; a source or live store holds what nothing else can make again, and is refused. The
/// caller holds the file's one writer (no connection to it stays open).
pub fn remove_derived(b: &saman::Blocking, s: &Schema, path: &Path) -> Result<()> {
    if !matches!(s.class, super::Class::Derived) {
        return Err(Error::Refused(format!(
            "{} is not a derived store: it is never deleted",
            s.file
        )));
    }
    remove_if_there(b, path)?;
    remove_if_there(b, &sibling(path, "-journal"))?;
    drop_wal(b, path)
}

/// Delete the temporary files that an earlier run left under BACKUP_ROOT; how many.
pub fn sweep(b: &saman::Blocking, backup_root: &Path) -> Result<u32> {
    let mut n = 0;
    let mut stack = vec![backup_root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match eitri::fs::read_dir(b, &dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        for e in entries.flatten() {
            let p = e.path();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "tmp") {
                eitri::fs::remove_file(b, &p)?;
                n += 1;
            }
        }
    }
    Ok(n)
}
