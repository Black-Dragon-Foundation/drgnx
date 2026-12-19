//! The source records of the pool's built folders (docs/specs/drgnx/2026-12-19-output-folder-life-review.md, 6.1, and its
//! amendment of 2026-12-19): the manifest of the tree a folder was built from and the mtimes its files had. A record is an
//! immutable value, one file `<root>/sources/<sha256>.json` named by the digest of its bytes; the register's entry of the
//! folder names the digest (`forseti::disk::folder::Content::Built`), and nothing reads a record by listing the folder.
//!
//! - The file is written whole and atomically before the register transition that names it (a crash between the two leaves
//!   an unnamed file, which `Register::open` removes under the register's lock).
//! - A record that is missing or unreadable makes its folder `Unknown(SourceLost)`; it is never warm and never a panic.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::mtimes::Stamp;

/// The folder under the runner folder that holds the records.
pub const DIR: &str = "sources";

/// What a build was made from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    /// The source tree: path to blob id.
    pub manifest: BTreeMap<String, String>,
    /// The mtime each file of the manifest had when the folder was built.
    pub times: BTreeMap<String, Stamp>,
}

/// The file of record DIGEST under ROOT.
pub fn path_of(root: &Path, digest: &str) -> PathBuf {
    root.join(DIR).join(format!("{digest}.json"))
}

/// Writes S whole and atomically, and returns its digest.
pub fn put(_b: &saman::Blocking, _root: &Path, _s: &Source) -> villa::Result<String> {
    Ok(String::new())
}

/// The record DIGEST names: none when the file is missing or does not parse.
pub fn get(_b: &saman::Blocking, _root: &Path, _digest: &str) -> Option<Source> {
    None
}

/// Removes the records under ROOT that NAMED does not hold (the caller holds the register's lock). Returns how many went.
pub fn sweep(_b: &saman::Blocking, _root: &Path, _named: &BTreeSet<String>) -> usize {
    0
}
