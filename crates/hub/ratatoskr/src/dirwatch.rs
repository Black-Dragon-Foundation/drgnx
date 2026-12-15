//! The OS's word that something in some folders changed (inotify, FSEvents): the event that replaces a look at a file on
//! an interval (`drgnx/AGENTS.md`, "Events, not timers"). It tells only that a change came, never what: the reader looks
//! at the file again, so no copy of the file's state is kept here.

use notify::Watcher;
use std::ffi::OsStr;
use std::path::PathBuf;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

/// A watch on folders (not recursive). It ends when dropped.
pub struct DirWatch {
    _os: notify::RecommendedWatcher,
    /// One unit for each OS word that passed the name filter. A reader takes all that wait, then looks once.
    pub rx: UnboundedReceiver<()>,
}

impl DirWatch {
    /// Watch DIRS. NAMED says which file names count (every event of a folder when it returns true for all). A folder
    /// that cannot be watched (gone, the inotify limit) is an error.
    pub fn of(
        dirs: &[PathBuf],
        named: impl Fn(&OsStr) -> bool + Send + 'static,
    ) -> villa::Result<DirWatch> {
        let (tx, rx) = unbounded_channel();
        let mut os = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let counts = match &res {
                Ok(ev) if matches!(ev.kind, notify::EventKind::Access(_)) => false,
                Ok(ev) => {
                    ev.need_rescan() || ev.paths.iter().any(|p| p.file_name().is_some_and(&named))
                }
                // a failed watch is a rescan: the reader looks again
                Err(_) => true,
            };
            if counts && tx.send(()).is_err() {
                tracing::debug!("a folder watch ended");
            }
        })
        .map_err(|e| villa::Error::internal(format!("the OS watch: {e}")))?;
        for dir in dirs {
            os.watch(dir, notify::RecursiveMode::NonRecursive)
                .map_err(|e| {
                    villa::Error::internal(format!("cannot watch {}: {e}", dir.display()))
                })?;
        }
        Ok(DirWatch { _os: os, rx })
    }

    /// Wait for a word, then take the ones that came with it: false when the watch ended.
    pub async fn changed(&mut self) -> bool {
        if self.rx.recv().await.is_none() {
            return false;
        }
        while self.rx.try_recv().is_ok() {}
        true
    }
}
