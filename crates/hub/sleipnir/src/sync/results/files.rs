//! What is in the folder of a part, and the stamp that a closed part keeps.

use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};

use forseti::PruneDecl;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{FILES, io_err};

const CLOSED: &str = "closed.json";

/// What the runner keeps beside the files of a part whose job ended.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Closed {
    /// The stamp of the files ([`Look::stamp`]). None: the runner cannot read all of them (a job made them as another
    /// user), so they are never known to be on the disk.
    pub stamp: Option<String>,
    /// The list of the units that the job used is in the files, and this rule reads it. None: the job did not pass, or the
    /// output has no such rule.
    pub used: Option<PruneDecl>,
}

/// Everything in a folder of files.
#[derive(Debug, Default)]
pub(super) struct Look {
    pub files: Vec<PathBuf>,
    /// The folder itself is the last.
    pub dirs: Vec<PathBuf>,
    pub bytes: u64,
    /// The digest of each entry's path, kind, mode, time, size and link text. A new hard link of a file does not change it;
    /// a write, a `chmod`, a removal and a new entry do.
    pub stamp: String,
}

/// The entries of FILES.
pub(super) fn look(b: &saman::Blocking, files: &Path) -> std::io::Result<Look> {
    let (mut out, mut hash) = (Look::default(), Sha256::new());
    walk(b, files, files, &mut out, &mut hash)?;
    out.stamp = hash
        .finalize()
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect::<String>();
    Ok(out)
}

fn walk(
    b: &saman::Blocking,
    top: &Path,
    dir: &Path,
    out: &mut Look,
    hash: &mut Sha256,
) -> std::io::Result<()> {
    let mut all = eitri::fs::read_dir(b, dir)?
        .map(|e| e.map(|e| e.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    all.sort();
    for path in all {
        let m = eitri::fs::symlink_metadata(b, &path)?;
        let rel = path.strip_prefix(top).unwrap_or(&path);
        hash.update(rel.as_os_str().as_bytes());
        let size = if m.is_dir() { 0 } else { m.size() };
        for n in [
            u64::from(m.mode()),
            m.mtime().cast_unsigned(),
            m.mtime_nsec().cast_unsigned(),
            size,
        ] {
            hash.update(n.to_le_bytes());
        }
        if m.is_dir() {
            walk(b, top, &path, out, hash)?;
        } else if m.is_symlink() {
            hash.update(eitri::fs::read_link(b, &path)?.as_os_str().as_bytes());
        } else if m.is_file() {
            out.bytes += m.size();
            out.files.push(path);
        }
    }
    out.dirs.push(dir.to_path_buf());
    Ok(())
}

/// Whether the job wrote something in FILES: an entry that is not the list of the units it used.
pub(super) fn wrote(b: &saman::Blocking, files: &Path, prune: Option<&PruneDecl>) -> bool {
    let list = prune.and_then(|r| Path::new(&r.used).iter().next());
    eitri::fs::read_dir(b, files).is_ok_and(|rd| {
        rd.flatten()
            .any(|e| Some(e.file_name().as_os_str()) != list)
    })
}

/// The part DIR closed: its stamp and USED are written beside its files.
pub(super) fn close(b: &saman::Blocking, dir: &Path, used: Option<PruneDecl>) -> villa::Result<()> {
    let stamp = match look(b, &dir.join(FILES)) {
        Ok(l) => Some(l.stamp),
        Err(e) => {
            annall::eline!(
                "the results of builds: {}: not all of its files can be read, so it is never known to be on the disk: {e}",
                dir.display()
            );
            None
        }
    };
    let body = serde_json::to_vec(&Closed { stamp, used }).map_err(|e| io_err(CLOSED, e))?;
    eitri::replace_file(b, &dir.join(CLOSED), &body).map_err(|e| io_err(CLOSED, e))
}

pub(super) fn closed(b: &saman::Blocking, dir: &Path) -> villa::Result<Closed> {
    let text = eitri::read_string(b, &dir.join(CLOSED), eitri::SMALL_FILE)
        .map_err(|e| io_err(CLOSED, e))?;
    serde_json::from_str(&text).map_err(|e| io_err(CLOSED, e))
}

/// What a look at a closed part found.
pub(super) enum Seen {
    /// Its files are as its job left them.
    Same(Look),
    /// The runner cannot read all of them, and could not when its job ended.
    Blind,
    /// Something wrote in it past a mount, or its files cannot be read any more.
    Changed,
}

/// The closed part DIR against its stamp.
pub(super) fn seen(b: &saman::Blocking, dir: &Path) -> Seen {
    let stamp = match closed(b, dir) {
        Ok(Closed { stamp: None, .. }) => return Seen::Blind,
        Ok(Closed { stamp: Some(s), .. }) => s,
        Err(_) => return Seen::Changed,
    };
    match look(b, &dir.join(FILES)) {
        Ok(l) if l.stamp == stamp => Seen::Same(l),
        _ => Seen::Changed,
    }
}

/// The overlay's record that a job removed a file of a part under its own.
pub(super) fn whiteout(m: &std::fs::Metadata) -> bool {
    m.file_type().is_char_device() && m.rdev() == 0
}
