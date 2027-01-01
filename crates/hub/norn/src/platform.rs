//! What the operating system decides for the policy's files (`docs/develop/standards/platform.md`).

use std::fs;

/// Whether the volumes of this system fold case by default (macOS does; Linux and Android tell the cases apart).
pub(crate) const FOLDS_CASE: bool = cfg!(target_os = "macos");

/// Group- or other-writable (Linux, macOS and Android are all `unix`).
#[cfg(unix)]
pub(crate) fn loose_mode(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o022 != 0
}

/// No mode bits to read here.
#[cfg(not(unix))]
pub(crate) fn loose_mode(_: &fs::Metadata) -> bool {
    false
}

/// The file's inode and change time: a save that puts another file in the place moves them.
#[cfg(unix)]
pub(crate) fn changed(meta: &fs::Metadata) -> (u64, i64, i64) {
    use std::os::unix::fs::MetadataExt;
    (meta.ino(), meta.ctime(), meta.ctime_nsec())
}

/// Not known here.
#[cfg(not(unix))]
pub(crate) fn changed(_: &fs::Metadata) -> (u64, i64, i64) {
    (0, 0, 0)
}
