//! One folder watched by the OS, for a command that waits on a file (`drgnx/AGENTS.md`, "Events, not timers"): the
//! command wakes when the OS says something changed in the folder, or when a process it started ends, and looks again.
//! The bound of a wait is the command's own limit; it is the only timer, one wait, never a tick.
//!
//! No standard owns file events (`docs/develop/standards/`); the hub's own watches (`ratatoskr`'s settings and explorer,
//! `erindi`, `kanna`) use `notify` directly, and so does this module.

use notify::{RecursiveMode, Watcher};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

/// What a wait came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Heard {
    /// Something in the folder changed: the reader looks again.
    Word,
    /// The watched process ended.
    Exited,
    /// The bound passed first.
    Bound,
}

/// The watch on one folder, and optionally on one process.
pub struct Folder {
    _os: notify::RecommendedWatcher,
    rx: Mutex<Receiver<Heard>>,
}

impl Folder {
    /// Watch DIR (the folder, not its tree). With EXIT, the end of that process (watched for at most the given bound)
    /// is a word too. Made before the first look, so no change in between is missed.
    pub fn of(dir: &Path, exit: Option<(i32, Duration)>) -> villa::Result<Folder> {
        Folder::build(dir, RecursiveMode::NonRecursive, None, exit)
    }

    /// Watch the tree under DIR (an existing folder on the way to TARGETS) for one of TARGETS to come: a word only for a
    /// target itself or a folder on the way to it.
    pub fn toward(
        dir: &Path,
        targets: &[&Path],
        exit: Option<(i32, Duration)>,
    ) -> villa::Result<Folder> {
        let targets = targets.iter().map(|t| t.to_path_buf()).collect();
        Folder::build(dir, RecursiveMode::Recursive, Some(targets), exit)
    }

    fn build(
        dir: &Path,
        mode: RecursiveMode,
        targets: Option<Vec<PathBuf>>,
        exit: Option<(i32, Duration)>,
    ) -> villa::Result<Folder> {
        let (tx, rx) = channel();
        let told = tx.clone();
        let mut os = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let Ok(ev) = res else {
                return;
            };
            if matches!(ev.kind, notify::EventKind::Access(_)) {
                return;
            }
            if let Some(ts) = &targets
                && !ev.paths.iter().any(|p| ts.iter().any(|t| t.starts_with(p)))
            {
                return;
            }
            // the command ended: nobody reads the word
            annall::done(told.send(Heard::Word), "folder");
        })
        .map_err(|e| villa::Error::io(format!("the OS watch: {e}")))?;
        os.watch(dir, mode)
            .map_err(|e| villa::Error::io(format!("cannot watch {}: {e}", dir.display())))?;
        if let Some((pid, within)) = exit {
            watch_exit(pid, within, tx)?;
        }
        Ok(Folder {
            _os: os,
            rx: Mutex::new(rx),
        })
    }

    /// Wait for a word, up to WITHIN, and take the ones that came with it.
    pub fn word(&self, b: &saman::Blocking, within: Duration) -> Heard {
        let rx = saman::lock(&self.rx);
        // timer: deadline — the command's own bound on this wait; a word from the folder ends it sooner
        let mut got = match saman::recv_timeout(b, &rx, within) {
            Ok(h) => h,
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => Heard::Bound,
        };
        while let Ok(h) = rx.try_recv() {
            if h == Heard::Exited {
                got = Heard::Exited;
            }
        }
        got
    }
}

/// A thread that waits for the end of PID (at most WITHIN) and says so on TX.
fn watch_exit(pid: i32, within: Duration, tx: Sender<Heard>) -> villa::Result<()> {
    saman::spawn_thread("kvedja-folder-exit", move |_b| {
        if draugr::exit_wait::ends(pid, Some(within)).unwrap_or(true) {
            // the command ended: nobody reads the word
            annall::done(tx.send(Heard::Exited), "folder");
        }
    })
    .map(drop)
}

/// The nearest folder that exists on the way to PATH (its parent, or higher).
pub fn nearest_existing(b: &saman::Blocking, path: &Path) -> PathBuf {
    path.ancestors()
        .skip(1)
        .find(|d| eitri::fs::present(b, d))
        .map_or_else(|| PathBuf::from("/"), Path::to_path_buf)
}
