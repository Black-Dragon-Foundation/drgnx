//! The view table of an attempt (`docs/develop/sleipnir.md`, "The view"): the files that the runner writes before the
//! run of an output-keyed stage and that `drgnx-view` reads in the container. This part is the same on every platform: the
//! runner writes the table (a Mac writes none), and the wrapper (`crate::view`, Linux only) reads it.
//!
//! One file for each unit executable, named by the sha256 of its path ([`entry_name`]), holds the executable's sha256 and
//! the [`UnitView`] that the hub resolved. `mounts.json` ([`MountClasses`]) says which mount points of the container are
//! the tree, the output folder, the git folders and the covered ones. The runner computes no entry: it writes what the
//! plan holds.

use forseti::unitkey::UnitView;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;

/// Where the runner mounts the wrapper, and its table.
pub const HELPER: &str = "/run/drgnx/view";
pub const TABLE_DIR: &str = "/run/drgnx/view.d";
/// The file of the table that is no executable's: the mount classes.
pub const MOUNTS_FILE: &str = "mounts.json";

/// The mount points of the container by class (the design's 6.2), as the runner built them. The tree and the output
/// folder are replaced by a tmpfs that shows the unit's entries; the git folders and the covered mount points are
/// hidden unless the view shows git; the scratch folders are new and private for each process.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountClasses {
    /// The project's tree inside the container (`/work`).
    pub tree: String,
    /// The folder that the entries of `outputs` and of `exes` are relative to (`/outputs`).
    pub out_root: String,
    /// The git folders (`/work/.git`, `/gitobjects`).
    pub git: Vec<String>,
    /// The cache and runner mounts: covered by an empty read-only tmpfs.
    #[serde(default)]
    pub hidden: Vec<String>,
    /// A new private tmpfs for each process.
    #[serde(default = "scratch")]
    pub scratch: Vec<String>,
    /// An argument of the test's that means "a listing": the program is checked and runs with no view.
    #[serde(default)]
    pub skip_args: Vec<String>,
}

fn scratch() -> Vec<String> {
    vec!["/tmp".into(), "/dev/shm".into()]
}

/// One executable's file of the table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExeEntry {
    /// The sha256 of the program, as the hub keyed it.
    pub sha256: String,
    pub view: UnitView,
}

/// The name of EXE's file in the table: the sha256 of its path, in hex.
pub fn entry_name(exe: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    Sha256::digest(exe.as_os_str().as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Writes the table into DIR: `mounts.json` from CLASSES, and for each program of PROGRAMS that is a test executable of
/// the unit of one of VIEWS, the file of its path under CLASSES' output folder with the program's sha256 and that view,
/// unchanged. No other entry is made and none is dropped.
pub fn write_table(
    _b: &saman::Blocking,
    _dir: &Path,
    _classes: &MountClasses,
    _views: &[UnitView],
    _programs: &[crate::proto::ProgramDigest],
) -> villa::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests;
