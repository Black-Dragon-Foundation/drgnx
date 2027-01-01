//! What hrafn asks of the operating system (`docs/develop/standards/platform.md`): the file watcher over the kernel's
//! change notices ([`watch`]) and the name by which a checked library is loaded.

use std::path::{Path, PathBuf};

pub mod watch;

/// The name to load the library FILE by, which was opened and checked at LIB: the descriptor, where there is a `/proc` to
/// name it by (Linux); elsewhere the path (macOS has no replaced-file race the sandbox's read-only grant of the one
/// file leaves open).
pub(crate) fn load_path(file: &std::fs::File, lib: &Path) -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        let _named_by_its_descriptor = lib;
        PathBuf::from(format!(
            "/proc/self/fd/{}",
            std::os::fd::AsRawFd::as_raw_fd(file)
        ))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _by_path_here = file;
        lib.to_path_buf()
    }
}
