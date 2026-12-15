//! The OS's word that something in some folders changed (inotify, FSEvents): the event that replaces a look at a file on
//! an interval (`drgnx/AGENTS.md`, "Events, not timers"). It tells only that a change came, never what: the reader looks
//! at the file again, so no copy of the file's state is kept here.

use eitri::watch::{Kinds, Spec, Watch, watch_with};
use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

/// A watch on folders (not recursive). It ends when dropped. Each folder is a subscriber of the process's one OS watch
/// (`eitri::watch`).
pub struct DirWatch {
    _os: Vec<Watch>,
    /// One unit for each OS word that passed the name filter. A reader takes all that wait, then looks once.
    pub rx: UnboundedReceiver<()>,
}

impl DirWatch {
    /// Watch DIRS. NAMED says which file names count (every event of a folder when it returns true for all). A folder
    /// that cannot be watched (gone, the inotify limit) is an error.
    pub fn of(
        dirs: &[PathBuf],
        named: impl Fn(&OsStr) -> bool + Send + Sync + 'static,
    ) -> villa::Result<DirWatch> {
        let (tx, rx) = unbounded_channel();
        let named = Arc::new(named);
        let mut os = Vec::new();
        for dir in dirs {
            let (tx, named) = (tx.clone(), named.clone());
            let spec = Spec {
                path: dir.clone(),
                kinds: Kinds::CHANGES,
                recursive: false,
            };
            os.push(watch_with(spec, move |ev| {
                // an overflow is a rescan: the reader looks again
                let counts = ev.kinds.intersects(Kinds::OVERFLOW)
                    || ev.path.file_name().is_some_and(|n| named(n));
                if counts && tx.send(()).is_err() {
                    tracing::debug!("a folder watch ended");
                }
            })?);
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
