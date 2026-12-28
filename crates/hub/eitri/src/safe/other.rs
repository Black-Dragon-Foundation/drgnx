//! Without a file lease (macOS has none), whether a program has a file open for writing is not known: the displaced
//! file is kept, not removed. Not tested: the checks run on Linux.

use std::fs::File;
use std::path::Path;

use super::Writers;

pub(super) fn writers(_path: &Path) -> Writers {
    Writers::Unknown
}

pub(super) fn writers_on(_file: &File, _path: &Path) -> Writers {
    Writers::Unknown
}

/// Mounts of one file system that share a device number are a matter of Linux.
pub(super) fn mount_of(_path: &Path) -> Option<u64> {
    None
}
