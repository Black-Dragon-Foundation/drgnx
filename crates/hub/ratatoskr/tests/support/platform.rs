//! Where the system tells of its processes.

use std::path::{Path, PathBuf};

/// REST under the folder that lists every process and the machine's load.
pub fn proc(rest: impl AsRef<Path>) -> PathBuf {
    Path::new("/proc").join(rest)
}
