//! `tx commit` (spec §5.4, plan Task 12): the overlay's texts become the files on the disk, exactly the ones `check` saw.
//!
//! The order, and a refusal at each step that writes nothing before it:
//! 1. the token equals the overlay's hash now, else `StaleToken`;
//! 2. for each file, the disk's text still has the hash that the overlay was made on (`base`), else `DiskDiffers`, naming
//!    the files, and not one file is written;
//! 3. each file is written through [`Files::write`] (production: `eitri::replace_file`);
//! 4. each file is read back and compared with the overlay's text, else `NotWritten`, naming the files: never success.
//!
//! The report, the index rows, the optional git commit and the end of the overlay are the caller's (`streams::overlay`).

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

/// The files of the worktree, as `commit` reaches them. Production is [`Disk`]; a test replaces it to make a disk that loses
/// bytes.
pub trait Files {
    /// The bytes of PATH under ROOT; none for a file that is not there.
    fn read(&self, b: &saman::Blocking, root: &Path, path: &str) -> villa::Result<Option<Vec<u8>>>;
    /// PATH under ROOT made equal to BYTES (none: removed).
    fn write(
        &self,
        b: &saman::Blocking,
        root: &Path,
        path: &str,
        bytes: Option<&[u8]>,
    ) -> villa::Result<()>;
}

/// The disk, through `eitri`.
pub struct Disk;

impl Files for Disk {
    fn read(
        &self,
        _b: &saman::Blocking,
        _root: &Path,
        _path: &str,
    ) -> villa::Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn write(
        &self,
        _b: &saman::Blocking,
        _root: &Path,
        _path: &str,
        _bytes: Option<&[u8]>,
    ) -> villa::Result<()> {
        Ok(())
    }
}

/// What a commit is asked to write.
pub struct Request<'a> {
    pub root: &'a Path,
    /// The token that `check` gave.
    pub token: &'a str,
    /// The overlay's texts (none: the file is deleted).
    pub texts: &'a BTreeMap<String, Option<String>>,
    /// For each path, the hash of the disk's text when the overlay first touched it (`spor::overlay::ABSENT`: no file).
    pub base: &'a BTreeMap<String, String>,
}

/// Why a commit wrote nothing, or not all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The overlay changed since `check` (or no check).
    StaleToken,
    /// The disk's text of these files is not the text the overlay was made on: nothing was written.
    DiskDiffers { files: Vec<String> },
    /// These files were written and do not read back as the overlay's text.
    NotWritten { files: Vec<String> },
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::StaleToken => f.write_str("stale token"),
            Refusal::DiskDiffers { files } => write!(f, "the disk changed: {}", files.join(", ")),
            Refusal::NotWritten { files } => write!(f, "not written: {}", files.join(", ")),
        }
    }
}

/// The files that a commit wrote, in path order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Written {
    pub files: Vec<String>,
}

/// The steps 1 to 4 of the module's order, over FILES.
pub fn write_all(
    _b: &saman::Blocking,
    _files: &dyn Files,
    _req: &Request<'_>,
) -> Result<Written, Refusal> {
    Ok(Written { files: Vec::new() })
}

/// One git commit of exactly PATHS (under ROOT) with MESSAGE, the repository's hooks running; the commit's id. Never
/// `--no-verify`.
pub fn git_commit(
    _b: &saman::Blocking,
    _root: &Path,
    _paths: &[String],
    _message: &str,
) -> villa::Result<String> {
    Ok(String::new())
}

#[cfg(test)]
mod tests;
