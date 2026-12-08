//! The one parser of `os-release`, and the system it names.

use std::path::Path;

use super::System;

/// The fields of `os-release` that the places read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OsRelease {
    pub id: String,
    pub id_like: Vec<String>,
    pub version_id: Option<String>,
}

/// The fields of the `os-release` TEXT.
pub fn os_release_from(_text: &str) -> OsRelease {
    OsRelease::default()
}

/// The `os-release` under ROOT: `etc/os-release` (a link on most systems: it is followed), else `usr/lib/os-release`.
pub fn os_release_in(_root: &Path) -> villa::Result<OsRelease> {
    Err(villa::Error::internal("os_release_in is not written yet"))
}

/// This machine's `os-release`.
pub fn os_release() -> villa::Result<OsRelease> {
    os_release_in(Path::new("/"))
}

/// The system that OS names on TARGET_OS (`std::env::consts::OS`) and ARCH (`std::env::consts::ARCH`).
pub fn system_for(_target_os: &str, _arch: &str, _os: &OsRelease) -> System {
    System::OtherLinux
}

/// This machine's system.
pub fn system() -> System {
    let os = os_release().unwrap_or_default();
    system_for(std::env::consts::OS, std::env::consts::ARCH, &os)
}
