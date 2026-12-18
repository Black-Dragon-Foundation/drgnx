//! The label of the helper's listening socket (recorded keys): a socket made with the process's own SELinux type
//! (`unconfined_service_t`) is one that the job's container (`container_t`) may not `connect` to. The helper makes the
//! socket with the container's type instead (`/proc/thread-self/attr/sockcreate`, set just before `bind` and reset just
//! after, on the one thread that binds), so the job's own mount of that socket is the isolation: only a job that has it
//! mounted can reach it.

use std::io;
use std::path::Path;

/// The attribute file of the calling thread.
pub const SOCKCREATE: &str = "/proc/thread-self/attr/sockcreate";

/// Runs F with LABEL as the label of every socket that the calling thread makes, ATTR being the attribute file. A write
/// that is refused (no SELinux, or not allowed) does not stop F: it is returned, for the caller to log (STUB).
pub fn with_socket_label<T>(
    _b: &saman::Blocking,
    _attr: &Path,
    _label: &str,
    f: impl FnOnce() -> T,
) -> (T, Option<io::Error>) {
    (f(), None)
}

#[cfg(test)]
mod tests {
    mod rk;
}
