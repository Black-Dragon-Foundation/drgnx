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
use sha2::{Digest, Sha256};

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

/// Writes S whole and atomically (a new file renamed into place), and returns its digest. A record that is there already
/// is the same value: it is not written again.
pub fn put(b: &saman::Blocking, root: &Path, s: &Source) -> villa::Result<String> {
    let bytes = serde_json::to_vec(s)
        .map_err(|e| villa::Error::internal(format!("a source record: {e}")))?;
    let digest = digest_of(&bytes);
    let at = path_of(root, &digest);
    // a record there is the same value; one that does not read whole is written again
    if get(b, root, &digest).is_some() {
        return Ok(digest);
    }
    eitri::fs::create_dir_all(b, root.join(DIR))
        .map_err(|e| villa::Error::io(format!("the source records: {e}")))?;
    eitri::replace_file(b, &at, &bytes)
        .map_err(|e| villa::Error::io(format!("a source record: {e}")))?;
    Ok(digest)
}

/// The record DIGEST names: none when the file is missing, does not parse or is not the value its name says.
pub fn get(b: &saman::Blocking, root: &Path, digest: &str) -> Option<Source> {
    let bytes = eitri::fs::read(b, path_of(root, digest)).ok()?;
    if digest_of(&bytes) != digest {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

/// Removes the records under ROOT that NAMED does not hold (the caller holds the register's lock): what a crash between
/// the file and the transition that names it left, and what no entry names any more. Returns how many went.
pub fn sweep(b: &saman::Blocking, root: &Path, named: &BTreeSet<String>) -> usize {
    let Ok(rd) = eitri::fs::read_dir(b, root.join(DIR)) else {
        return 0;
    };
    let mut gone = 0;
    for e in rd.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        let held = name
            .strip_suffix(".json")
            .is_some_and(|d| named.contains(d));
        if !held && eitri::fs::remove_file(b, e.path()).is_ok() {
            gone += 1;
        }
    }
    gone
}

/// The digest of BYTES: sha256, in lower-case hex.
fn digest_of(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut s, x| {
            s.push_str(&format!("{x:02x}"));
            s
        })
}
