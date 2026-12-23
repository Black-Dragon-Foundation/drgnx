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
/// The folder of the table in the attempt's own folder.
pub const TABLE_FOLDER: &str = "view.d";
/// The file of the table that is no executable's: the mount classes.
pub const MOUNTS_FILE: &str = "mounts.json";

/// Where the runner mounts the folder that the wrapper writes its failures in (one file for each unit), and the folder in
/// the attempt's own folder that it is.
pub const FAILURES_DIR: &str = "/run/drgnx/view.f";
pub const FAILURES_FOLDER: &str = "view-failures";

/// Where the runner mounts the folder that the wrapper keeps its seen records in (one file for each program: the hash
/// is made once for each attempt), and the folder in the attempt's own folder that it is.
pub const SEEN_DIR: &str = "/run/drgnx/view.s";
pub const SEEN_FOLDER: &str = "view-seen";

/// What makes a file the same file: its device, inode, size and the times of its content and of its inode. A write
/// changes the mtime and the ctime; a restored mtime (`touch -d`) still changes the ctime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStat {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub mtime_s: i64,
    pub mtime_ns: i64,
    pub ctime_s: i64,
    pub ctime_ns: i64,
}

impl FileStat {
    /// The stat of the file that M describes.
    pub fn of(m: &std::fs::Metadata) -> FileStat {
        use std::os::unix::fs::MetadataExt;
        FileStat {
            dev: m.dev(),
            ino: m.ino(),
            size: m.size(),
            mtime_s: m.mtime(),
            mtime_ns: m.mtime_nsec(),
            ctime_s: m.ctime(),
            ctime_ns: m.ctime_nsec(),
        }
    }
}

/// The record of a program that the wrapper hashed: its sha256 and the stat it had then.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub sha256: String,
    pub stat: FileStat,
}

/// A view that could not be made: the wrapper writes one such record for each unit (`FAILURES_DIR`), the runner puts them
/// in the attempt's result (`view_failures`), and the hub writes no pass for the unit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewFailure {
    pub unit: String,
    pub step: String,
    pub error: String,
}

/// The step of a [`ViewFailure`] that the runner finds, not the wrapper: the unit's programs ran, if they ran, without
/// the wrapper, so with no view.
pub const NOT_STARTED: &str = "start";

/// Each unit of the view table of the attempt in DIR of which the wrapper saw no program (it leaves a seen record of each
/// program that it starts, for a listing too): the test tool did not start the unit through the wrapper. One program that
/// was seen is enough, because a tool may leave out a program that its own filter names and starts all others in one way.
/// By unit; an attempt with no table has none.
pub fn never_seen(b: &saman::Blocking, dir: &Path) -> Vec<ViewFailure> {
    let Ok(table) = eitri::fs::read_dir(b, dir.join(TABLE_FOLDER)) else {
        return vec![];
    };
    let seen = dir.join(SEEN_FOLDER);
    // each unit, and whether one of its programs was seen
    let mut units: std::collections::BTreeMap<String, bool> = Default::default();
    for e in table.flatten().filter(|e| e.file_name() != MOUNTS_FILE) {
        let entry = eitri::read_string(b, &e.path(), eitri::SMALL_FILE)
            .ok()
            .and_then(|text| serde_json::from_str::<ExeEntry>(&text).ok());
        if let Some(entry) = entry {
            *units.entry(entry.view.unit).or_default() |=
                eitri::fs::present(b, seen.join(e.file_name()));
        }
    }
    units
        .into_iter()
        .filter(|(_, seen)| !seen)
        .map(|(unit, _)| ViewFailure {
            unit,
            step: NOT_STARTED.into(),
            error: "no program of the unit was started through the view program".into(),
        })
        .collect()
}

/// The name of UNIT's file of failures: the sha256 of its name, in hex (a unit name is no file name).
pub fn failure_name(unit: &str) -> String {
    let hex: String = Sha256::digest(unit.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("{hex}.json")
}

/// The most failure files the runner reads, and the most bytes of each.
pub const MOST_FAILURES: usize = 1000;
pub const FAILURE_BYTES: u64 = 4096;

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

fn json<T: Serialize>(v: &T) -> villa::Result<String> {
    serde_json::to_string(v).map_err(|e| villa::Error::internal(format!("the view table: {e}")))
}

/// Writes the table into DIR: `mounts.json` from CLASSES, and for each program of PROGRAMS that is a test executable of
/// the unit of one of VIEWS, the file of its path under CLASSES' output folder with the program's sha256 and that view,
/// unchanged. No other entry is made and none is dropped.
pub fn write_table(
    b: &saman::Blocking,
    dir: &Path,
    classes: &MountClasses,
    views: &[UnitView],
    programs: &[crate::proto::ProgramDigest],
) -> villa::Result<()> {
    let io = |what: &Path, e: std::io::Error| villa::Error::io(format!("{}: {e}", what.display()));
    eitri::fs::create_dir_all(b, dir).map_err(|e| io(dir, e))?;
    // a table that is written again holds the new plan only
    for old in eitri::fs::read_dir(b, dir).map_err(|e| io(dir, e))? {
        let old = old.map_err(|e| io(dir, e))?;
        eitri::fs::remove_file(b, old.path()).map_err(|e| io(&old.path(), e))?;
    }
    let put = |name: String, text: String| -> villa::Result<()> {
        let path = dir.join(name);
        eitri::fs::write_atomic(b, &path, &text).map_err(|e| io(&path, e))
    };
    put(MOUNTS_FILE.into(), json(classes)?)?;
    for p in programs
        .iter()
        .filter(|p| p.kind == forseti::unitkey::ProgramKind::Test)
    {
        let Some(view) = views.iter().find(|v| v.unit == p.unit) else {
            continue;
        };
        let exe = Path::new(&classes.out_root).join(&p.path);
        let entry = ExeEntry {
            sha256: p.sha256.clone(),
            view: view.clone(),
        };
        put(entry_name(&exe), json(&entry)?)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
