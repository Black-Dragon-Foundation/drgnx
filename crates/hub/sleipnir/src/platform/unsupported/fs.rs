//! No file system facts on a system this runner does not support: nothing clones, nothing is opaque, no overlay mounts.

use std::fs;
use std::path::Path;

pub fn clone_file(_b: &saman::Blocking, _to: &fs::File, _from: &fs::File) -> bool {
    false
}

pub fn clone_new(_from: &fs::File, _to: &Path) -> bool {
    false
}

pub fn opaque_dir(_b: &saman::Blocking, _path: &Path) -> bool {
    false
}

pub fn overlay_probe(_b: &saman::Blocking, _tmp: &Path) -> villa::Result<Option<u32>> {
    Ok(None)
}

/// The kernel's work folder of an overlay: there is no overlay here ([`crate::platform::HAS_OVERLAY`] is false), so there
/// is no such folder to open.
pub fn open_work(_b: &saman::Blocking, _w: &Path) {}

/// There is no overlay here, so no record of a removed file.
#[cfg(test)]
pub fn make_whiteout(_at: &Path) -> bool {
    false
}
