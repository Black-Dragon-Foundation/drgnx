//! The label of the helper's listening socket (recorded keys): a socket made with the process's own SELinux type
//! (`unconfined_service_t`) is one that the job's container (`container_t`) may not `connect` to. The helper makes the
//! socket with the container's type instead (the `sockcreate` attribute of the thread that binds, set just before `bind`
//! and reset just after), so the job's own mount of that socket is the isolation: only a job that has it mounted can
//! reach it. (The level of the label does not isolate: a container with other categories connects as well.)

use std::io;
use std::path::{Path, PathBuf};

/// What clears the attribute: a newline is no label, and the kernel takes it as "none".
const CLEAR: &[u8] = b"\n";

/// The `sockcreate` file of the calling thread. A path without a link in it: the file writer follows none.
pub fn sockcreate_path() -> PathBuf {
    // SAFETY: `gettid` takes no argument and cannot fail.
    let tid = unsafe { libc::gettid() };
    PathBuf::from(format!("/proc/self/task/{tid}/attr/sockcreate"))
}

/// Runs F with LABEL as the label of every socket that the calling thread makes, ATTR being the attribute file. A write
/// that is refused (no SELinux, or not allowed) does not stop F: it is returned, for the caller to log.
pub fn with_socket_label<T>(
    b: &saman::Blocking,
    attr: &Path,
    label: &str,
    f: impl FnOnce() -> T,
) -> (T, Option<io::Error>) {
    if let Err(e) = eitri::fs::write_in_place(b, attr, label.as_bytes()) {
        return (f(), Some(e));
    }
    let made = f();
    // a label left on the thread would go on to every later socket of the helper
    let reset = eitri::fs::write_in_place(b, attr, CLEAR).err();
    (made, reset)
}

#[cfg(test)]
mod tests {
    mod rk;
}
