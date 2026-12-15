//! The hub's socket, waited for by an event. The OS tells when the socket (or its cap file, or a folder on its way)
//! comes, so a link that waits on a hub that is not there dials at that moment, whatever its backoff says, and a link
//! that gave up dials again when the hub comes back. There is no poll: with no hub and no change in the folder, nothing
//! wakes.
//!
//! The watch is a subscriber of the process's one OS watch (`eitri::watch`, the watch standard).

use eitri::watch::{Kinds, Spec, Watch, watch_with};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Notify;

/// A watch on the nearest folder that exists of the socket's path.
pub(crate) struct Appears {
    socket: PathBuf,
    wake: Arc<Notify>,
    /// The watch on `dir`.
    os: Option<Watch>,
    /// The folder watched now.
    dir: Option<PathBuf>,
}

impl Appears {
    /// The watch for SOCKET, set by the link's task before its first dial ([`Appears::rearm`]: this reads no disk). Where
    /// the OS gives no watch, the link has its backoff only (said when the watch is refused).
    pub(crate) fn new(socket: &Path) -> Appears {
        Appears {
            socket: socket.to_path_buf(),
            wake: Arc::new(Notify::new()),
            os: None,
            dir: None,
        }
    }

    /// Ends at the next change that touches the socket's path: the socket, its cap file, or a folder above them.
    pub(crate) async fn changed(&self) {
        self.wake.notified().await;
    }

    /// The watch on the nearest folder that exists now (the hub's own folder may not be made yet).
    pub(crate) async fn rearm(&mut self) {
        let mut want = None;
        for d in self.socket.ancestors().skip(1) {
            if eitri::fs::is_dir_async(d).await {
                want = Some(d.to_path_buf());
                break;
            }
        }
        self.watch(want);
    }

    /// The watch moved to WANT, the nearest folder that exists (it moves only when that changed).
    fn watch(&mut self, want: Option<PathBuf>) {
        if want == self.dir {
            return;
        }
        self.os = None;
        self.dir = None;
        if let Some(dir) = want {
            let (sock, cap) = (self.socket.clone(), self.socket.with_extension("cap"));
            let told = self.wake.clone();
            let spec = Spec {
                path: dir.clone(),
                kinds: Kinds::CHANGES,
                recursive: false,
            };
            let made = watch_with(spec, move |ev| {
                // the socket, its cap file, or a folder on the way to them: nothing else in the folder wakes the link
                if ev.path == sock || ev.path == cap || sock.starts_with(&ev.path) {
                    told.notify_one();
                }
            });
            match made {
                Ok(w) => {
                    self.os = Some(w);
                    self.dir = Some(dir);
                }
                Err(e) => tracing::warn!(
                    dir = %dir.display(),
                    "erindi: the hub's socket is not watched, the redial has its backoff only: {e}"
                ),
            }
        }
    }

    /// Whether the socket is there now.
    pub(crate) async fn here(&self) -> bool {
        eitri::fs::present_async(&self.socket).await
    }
}
