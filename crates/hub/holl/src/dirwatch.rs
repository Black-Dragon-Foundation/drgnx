//! The OS's word that something in some folders changed (inotify, FSEvents): the event that replaces a look at a file on
//! an interval (`drgnx/AGENTS.md`, "Events, not timers"). It tells only that a change came, never what: the reader looks
//! at the file again, so no copy of the file's state is kept here.
//!
//! [`DirWatch`] is for folders that are there. [`Aim`] and [`FolderWatch`] are for one folder that may not be there yet, may
//! go, and may come back (a new home has no config folder).

use eitri::watch::{Kinds, Spec, Watch, watch_with};
use hattr::writing::Writing;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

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

/// DIR, or the nearest folder above it that exists.
fn nearest_folder(b: &saman::Blocking, dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .find(|d| eitri::fs::is_dir(b, d))
        .map(Path::to_path_buf)
}

/// The folder that an [`Aim`] watches now.
struct At {
    path: PathBuf,
    /// The OS watch hears nothing more, or lost events: the folder went, or the OS said that it lost some.
    over: Arc<AtomicBool>,
    _os: Watch,
}

/// A watch on one folder's entries, whether the folder is there or not. While it is not there, the nearest folder above it
/// is watched, and only for the next name on the way down: the making of that name is a word, and the reader's next
/// [`aim`](Self::aim) watches deeper. A folder that goes (removed or renamed) is a word too.
///
/// A reader aims, looks, then waits for a word. The watch is made before the look, so a change in between is not lost.
///
/// The limit: when a folder ABOVE the watched one is renamed, the watched folder gets no event, so the watch stays on the
/// folder that moved away. A watch on each folder up to the root would close it, and would wake the hub's watch thread for
/// every change in folders that others own.
pub struct Aim {
    dir: PathBuf,
    /// Where the events of a settings folder are told ([`Aim::of_settings`]).
    writing: Option<Arc<Writing>>,
    at: Option<At>,
    /// The last failure said, so one that stays is said once.
    failed: Option<String>,
}

impl Aim {
    /// The watch of DIR. It hears nothing before the first [`aim`](Self::aim).
    pub fn new(dir: PathBuf) -> Aim {
        Aim {
            dir,
            writing: None,
            at: None,
            failed: None,
        }
    }

    /// The watch of DIR, a folder of settings files: each event is told to WRITING first, then comes the word. The close of
    /// a written file is a word too.
    pub fn of_settings(dir: PathBuf, writing: Arc<Writing>) -> Aim {
        Aim {
            writing: Some(writing),
            ..Aim::new(dir)
        }
    }

    /// The folder itself is watched, and its watch still hears.
    fn holds(&self) -> bool {
        self.at
            .as_ref()
            .is_some_and(|at| at.path == self.dir && !at.over.load(Ordering::Acquire))
    }

    /// Watches the folder, or the nearest one above it while it is not there; its words go to TX. Nothing is done when that
    /// is so already. A folder that cannot be watched (the inotify limit) is told in the log, and the next call tries
    /// again: the reader goes on, for it may have other things to wait for.
    pub fn aim(&mut self, b: &saman::Blocking, tx: &UnboundedSender<()>) {
        if self.holds() {
            return;
        }
        let failed = match aimed(b, &self.dir, self.at.take(), tx, self.writing.as_ref()) {
            Ok(at) => {
                self.at = Some(at);
                None
            }
            Err(e) => Some(e.message().to_owned()),
        };
        if let Some(e) = failed.as_ref().filter(|e| self.failed.as_ref() != Some(*e)) {
            tracing::warn!(dir = %self.dir.display(), "the folder is not watched: {e}");
        }
        self.failed = failed;
    }
}

/// An [`Aim`] with its own channel, for an async reader. Its loop is: `aim`, look, wait for [`changed`](Self::changed).
pub struct FolderWatch {
    dir: PathBuf,
    /// None before the first [`aim`](Self::aim), and while one runs on its blocking thread.
    aim: Option<Aim>,
    tx: UnboundedSender<()>,
    rx: UnboundedReceiver<()>,
}

impl FolderWatch {
    /// The watch of DIR. It hears nothing before the first [`aim`](Self::aim).
    pub fn new(dir: PathBuf) -> FolderWatch {
        let (tx, rx) = unbounded_channel();
        FolderWatch {
            dir,
            aim: None,
            tx,
            rx,
        }
    }

    /// [`Aim::aim`], on a blocking thread when there is something to do.
    pub async fn aim(&mut self) {
        if self.aim.as_ref().is_some_and(Aim::holds) {
            return;
        }
        let mut aim = self
            .aim
            .take()
            .unwrap_or_else(|| Aim::new(self.dir.clone()));
        let tx = self.tx.clone();
        let aimed = crate::clock::blocking(move |b| {
            aim.aim(b, &tx);
            aim
        });
        match aimed.await {
            Ok(aim) => self.aim = Some(aim),
            Err(e) => {
                tracing::warn!(dir = %self.dir.display(), "the folder is not watched: {e}");
            }
        }
    }

    /// Waits for a word, then takes the ones that came with it.
    pub async fn changed(&mut self) {
        // this value holds a sender, so the channel never ends
        if self.rx.recv().await.is_some() {
            while self.rx.try_recv().is_ok() {}
        }
    }
}

/// The watch of DIR, or of the nearest folder above it: HELD when it is that one and still hears.
fn aimed(
    b: &saman::Blocking,
    dir: &Path,
    mut held: Option<At>,
    tx: &UnboundedSender<()>,
    writing: Option<&Arc<Writing>>,
) -> villa::Result<At> {
    loop {
        let near = nearest_folder(b, dir)
            .ok_or_else(|| villa::Error::not_found("no folder above it exists"))?;
        if let Some(at) = held.take_if(|at| at.path == near && !at.over.load(Ordering::Acquire)) {
            return Ok(at);
        }
        // the old watch ends before the new one begins: they may be of the same path
        held = None;
        if let Some(w) = writing {
            // the old watch's last words are told first, so none of them comes after this
            eitri::watch::flush();
            w.begins();
        }
        match watch_one(&near, dir, tx, writing) {
            // looked at once more: a folder further down may have come before the watch did
            Ok(at) => held = Some(at),
            Err(e) if nearest_folder(b, dir).as_ref() == Some(&near) => return Err(e),
            // it went in between
            Err(_) => {}
        }
    }
}

/// A watch on NEAR, which is DIR or a folder above it.
fn watch_one(
    near: &Path,
    dir: &Path,
    tx: &UnboundedSender<()>,
    writing: Option<&Arc<Writing>>,
) -> villa::Result<At> {
    let over = Arc::new(AtomicBool::new(false));
    // the next name on the way down to DIR; none in DIR itself, where every entry counts
    let next = dir
        .strip_prefix(near)
        .ok()
        .and_then(|rest| rest.components().next())
        .map(|name| near.join(name));
    // the files of a folder above are not the settings'
    let writing = writing.filter(|_| next.is_none()).cloned();
    let kinds = if writing.is_some() {
        hattr::writing::KINDS
    } else {
        Kinds::CHANGES
    };
    let (path, tx, ended) = (near.to_path_buf(), tx.clone(), over.clone());
    let os = watch_with(
        Spec {
            path: near.to_path_buf(),
            kinds,
            recursive: false,
        },
        move |ev| {
            if let Some(w) = &writing {
                w.heard(&ev);
            }
            let ends = ev.kinds.intersects(Kinds::OVERFLOW)
                || (ev.path == path && ev.kinds.intersects(Kinds::REMOVE_SELF));
            if ends {
                ended.store(true, Ordering::Release);
            }
            let counts = ends || next.as_ref().is_none_or(|next| ev.path == *next);
            if counts && tx.send(()).is_err() {
                tracing::debug!("a folder watch ended");
            }
        },
    )?;
    Ok(At {
        path: near.to_path_buf(),
        over,
        _os: os,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How many words W has now, once every event made before this call has been told.
    fn words(w: &mut FolderWatch) -> usize {
        if let Some(at) = w.aim.as_ref().and_then(|a| a.at.as_ref()) {
            at._os.flush();
        }
        std::iter::from_fn(|| w.rx.try_recv().ok()).count()
    }

    /// F in a new folder, on a runtime.
    fn in_a_folder(f: impl AsyncFnOnce(&saman::Blocking, &Path)) {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            saman::Executor::new(1).unwrap().drive(f(b, dir.path()));
        })
        .unwrap();
    }

    /// Pattern C: the OS's queue is taken to its end (`Watch::flush`) before each look; no wait and no clock.
    #[test]
    fn a_folder_that_is_not_there_is_heard_from_its_making_on() {
        in_a_folder(async |b, home| {
            let dir = home.join("config/drgnx");
            let mut w = FolderWatch::new(dir.clone());
            w.aim().await;
            eitri::fs::write(b, home.join("other"), "x").unwrap();
            assert_eq!(words(&mut w), 0, "another name of the folder above");
            eitri::fs::create_dir(b, home.join("config")).unwrap();
            assert_ne!(words(&mut w), 0, "the first folder on the way");
            w.aim().await;
            eitri::fs::create_dir(b, home.join("config/other")).unwrap();
            assert_eq!(words(&mut w), 0, "a neighbour of the folder");
            eitri::fs::create_dir(b, &dir).unwrap();
            assert_ne!(words(&mut w), 0, "the folder itself");
            w.aim().await;
            eitri::fs::write(b, dir.join("a"), "x").unwrap();
            assert_ne!(words(&mut w), 0, "a file in the folder");
        });
    }

    /// Pattern C, as above. The folder goes and comes back before the reader looks: the old watch is of the folder that went.
    #[test]
    fn a_folder_made_again_is_heard() {
        in_a_folder(async |b, home| {
            let dir = home.join("config");
            eitri::fs::create_dir(b, &dir).unwrap();
            let mut w = FolderWatch::new(dir.clone());
            w.aim().await;
            eitri::fs::remove_dir_all(b, &dir).unwrap();
            eitri::fs::create_dir(b, &dir).unwrap();
            assert_ne!(words(&mut w), 0, "the folder went");
            w.aim().await;
            eitri::fs::write(b, dir.join("a"), "x").unwrap();
            assert_ne!(words(&mut w), 0, "a file in the new folder");
        });
    }

    /// Pattern C, as above. A folder that is renamed went from where it was: the one that moved away is not heard, and the
    /// one made in its place is.
    #[test]
    fn a_folder_made_in_the_place_of_a_renamed_one_is_heard() {
        in_a_folder(async |b, home| {
            let (dir, moved) = (home.join("config"), home.join("config.old"));
            eitri::fs::create_dir(b, &dir).unwrap();
            let mut w = FolderWatch::new(dir.clone());
            w.aim().await;
            eitri::fs::rename(b, &dir, &moved).unwrap();
            assert_ne!(words(&mut w), 0, "the folder went");
            w.aim().await;
            eitri::fs::write(b, moved.join("a"), "x").unwrap();
            assert_eq!(words(&mut w), 0, "a file in the folder that moved away");
            eitri::fs::create_dir(b, &dir).unwrap();
            assert_ne!(words(&mut w), 0, "the new folder");
            w.aim().await;
            eitri::fs::write(b, dir.join("a"), "x").unwrap();
            assert_ne!(words(&mut w), 0, "a file in the new folder");
        });
    }
}
