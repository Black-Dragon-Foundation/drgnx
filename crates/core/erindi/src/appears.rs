//! The hub's socket, waited for by an event. The OS tells when the socket (or its cap file, or a folder on its way)
//! comes, so a link that waits on a hub that is not there dials at that moment, whatever its backoff says, and a link
//! that gave up dials again when the hub comes back. There is no poll: with no hub and no change in the folder, nothing
//! wakes.
//!
//! No standard owns file events (`docs/develop/standards/`); the hub's own watches (`ratatoskr`'s settings and explorer)
//! use `notify` directly, and so does this module, in the one place the editor needs it.

use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Notify;

/// A watch on the nearest folder that exists of the socket's path.
pub(crate) struct Appears {
    socket: PathBuf,
    wake: Arc<Notify>,
    os: Option<RecommendedWatcher>,
    /// The folder watched now.
    dir: Option<PathBuf>,
}

impl Appears {
    /// The watch for SOCKET, set at once. Where the OS gives no watch, the link has its backoff only (said once).
    pub(crate) fn new(b: &saman::Blocking, socket: &Path) -> Appears {
        let wake = Arc::new(Notify::new());
        let (sock, cap) = (socket.to_path_buf(), socket.with_extension("cap"));
        let told = wake.clone();
        let os = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let Ok(ev) = res else {
                return;
            };
            if matches!(ev.kind, notify::EventKind::Access(_)) {
                return;
            }
            // the socket, its cap file, or a folder on the way to them: nothing else in the folder wakes the link
            if ev
                .paths
                .iter()
                .any(|p| *p == sock || *p == cap || sock.starts_with(p))
            {
                told.notify_one();
            }
        });
        let os = match os {
            Ok(os) => Some(os),
            Err(e) => {
                tracing::warn!(
                    "erindi: the hub's socket is not watched, the redial has its backoff only: {e}"
                );
                None
            }
        };
        let mut a = Appears {
            socket: socket.to_path_buf(),
            wake,
            os,
            dir: None,
        };
        a.rearm(b);
        a
    }

    /// Ends at the next change that touches the socket's path: the socket, its cap file, or a folder above them.
    pub(crate) async fn changed(&self) {
        self.wake.notified().await;
    }

    /// The watch on the nearest folder that exists now (the hub's own folder may not be made yet).
    pub(crate) fn rearm(&mut self, b: &saman::Blocking) {
        let want = self
            .socket
            .ancestors()
            .skip(1)
            .find(|d| eitri::fs::is_dir(b, d))
            .map(Path::to_path_buf);
        self.watch(want);
    }

    /// [`Appears::rearm`] for the link's task.
    pub(crate) async fn rearm_async(&mut self) {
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
        let Some(os) = self.os.as_mut() else {
            return;
        };
        if want == self.dir {
            return;
        }
        if let Some(old) = self.dir.take()
            && let Err(e) = os.unwatch(&old)
        {
            tracing::debug!(dir = %old.display(), "erindi: unwatch: {e}");
        }
        if let Some(dir) = want {
            match os.watch(&dir, RecursiveMode::NonRecursive) {
                Ok(()) => self.dir = Some(dir),
                Err(e) => {
                    tracing::info!(dir = %dir.display(), "erindi: a folder is not watched: {e}");
                }
            }
        }
    }

    /// Whether the socket is there now.
    pub(crate) fn here(&self, b: &saman::Blocking) -> bool {
        eitri::fs::present(b, &self.socket)
    }

    /// [`Appears::here`] for the link's task.
    pub(crate) async fn here_async(&self) -> bool {
        eitri::fs::present_async(&self.socket).await
    }
}
