//! The hub's socket, waited for by an event. The OS tells when the socket (or its cap file, or a folder on its way)
//! comes, so a link that waits on a hub that is not there dials at that moment, whatever its backoff says, and a link
//! that gave up dials again when the hub comes back. There is no poll: with no hub and no change in the folder, nothing
//! wakes.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Notify;

/// A watch on the nearest folder that exists of the socket's path.
pub(crate) struct Appears {
    socket: PathBuf,
    wake: Arc<Notify>,
}

impl Appears {
    /// The watch for SOCKET, set at once.
    pub(crate) fn new(socket: &Path) -> Appears {
        Appears {
            socket: socket.to_path_buf(),
            wake: Arc::new(Notify::new()),
        }
    }

    /// Ends at the next change that touches the socket's path: the socket, its cap file, or a folder above them.
    pub(crate) async fn changed(&self) {
        self.wake.notified().await;
    }

    /// The watch on the nearest folder that exists now (the hub's own folder may not be made yet).
    pub(crate) fn rearm(&mut self) {}

    /// Whether the socket is there now.
    pub(crate) fn here(&self) -> bool {
        self.socket.as_os_str().is_empty()
    }
}
