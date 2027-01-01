//! What the tests read of the system.

use std::path::PathBuf;

/// The folder that lists every process.
pub fn proc() -> PathBuf {
    PathBuf::from("/proc")
}

/// The file that tells the state, the group and the terminal of PID.
pub fn stat(pid: impl std::fmt::Display) -> PathBuf {
    proc().join(pid.to_string()).join("stat")
}
