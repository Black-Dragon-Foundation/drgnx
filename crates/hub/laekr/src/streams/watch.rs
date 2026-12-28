//! What starts an intake or a worktree check: the OS's events on a journal folder and on an agent's worktree, never a timer.
//!
//! The OS watches of the service (subscribers of the process's one OS watch), and one thread that takes their words. A burst of events is one pass: the intake
//! reads every journal from the store's own position (so an event that was lost costs nothing the next one does not give),
//! and each worktree that changed is checked for the paths that changed.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::TrySendError;

use eitri::watch::{Event, Kinds, Spec, Watch as OsWatch, watch_with};
use skra::StreamId;

use super::Service;
use super::worktrees::{agent_of, check_inner, record_back, write_back};

/// The words the OS watch has queued for the consumer at most; more than this is one lost word.
const QUEUE_CAP: usize = 1024;

/// The producer's end of the queue ([`queue`]).
struct Sender {
    tx: std::sync::mpsc::SyncSender<Vec<PathBuf>>,
    /// A word was dropped because the queue was full: everything is looked at again.
    lost: Arc<AtomicBool>,
}

/// The consumer's end of the queue.
struct Receiver {
    rx: std::sync::mpsc::Receiver<Vec<PathBuf>>,
    lost: Arc<AtomicBool>,
}

/// A queue of CAP words at most. A word is the paths the OS named; an empty one says that words were lost, so everything
/// is looked at again. A word that finds the queue full is dropped and leaves that mark: the queue never grows, and
/// nothing is lost without the consumer knowing.
fn queue(cap: usize) -> (Sender, Receiver) {
    let (tx, rx) = std::sync::mpsc::sync_channel(cap);
    let lost = Arc::new(AtomicBool::new(false));
    (
        Sender {
            tx,
            lost: lost.clone(),
        },
        Receiver { rx, lost },
    )
}

impl Sender {
    /// WORD queued. False once the consumer is gone.
    fn send(&self, word: Vec<PathBuf>) -> bool {
        match self.tx.try_send(word) {
            Ok(()) => true,
            Err(TrySendError::Disconnected(_)) => false,
            Err(TrySendError::Full(_)) => {
                self.lost.store(true, Ordering::SeqCst);
                // the consumer may have emptied the queue meanwhile: a lost word then wakes it (in a full queue it
                // finds the mark after the words it holds)
                match self.tx.try_send(Vec::new()) {
                    Ok(()) | Err(TrySendError::Full(_)) => true,
                    Err(TrySendError::Disconnected(_)) => false,
                }
            }
        }
    }
}

impl Receiver {
    /// The next words, all that are queued, as one: the paths of them, or none when any of them said that words were
    /// lost (or the queue overflowed). None when the producer is gone and nothing is queued.
    fn next(&self, b: &saman::Blocking) -> Option<Vec<PathBuf>> {
        let mut paths = saman::recv(b, &self.rx).ok()?;
        let mut lost = paths.is_empty();
        while let Ok(more) = self.rx.try_recv() {
            lost |= more.is_empty();
            if !lost {
                paths.extend(more);
            }
        }
        lost |= self.lost.swap(false, Ordering::SeqCst);
        Some(if lost { Vec::new() } else { paths })
    }
}

/// Whether P is build output of an agent's worktree (`<worktrees>/<id>/target/…`): a build makes the most events and
/// none of them is a change the streams look at.
fn is_build_output(p: &Path, worktrees: &Path) -> bool {
    p.strip_prefix(worktrees).is_ok_and(|rel| {
        let mut parts = rel.components();
        parts.next().is_some() && parts.next().is_some_and(|c| c.as_os_str() == "target")
    })
}

/// The word the OS watch's answer RES makes for the queue: None for an answer the streams do not look at (an access, or
/// events of build output only), an empty word for a lost one.
fn word_of(ev: Event, worktrees: &Path) -> Option<Vec<PathBuf>> {
    if ev.kinds.intersects(Kinds::OVERFLOW) {
        // a lost word: everything is looked at again
        return Some(Vec::new());
    }
    if is_build_output(&ev.path, worktrees) {
        return None;
    }
    Some(vec![ev.path])
}

/// The OS watches of the service: one subscriber of the process's one OS watch (`eitri::watch`) for each folder, all
/// feeding one queue. They end when this drops; the queue then closes and the consumer's thread ends.
pub(super) struct Watches {
    tx: Arc<Sender>,
    worktrees: PathBuf,
    held: BTreeMap<PathBuf, OsWatch>,
}

impl Watches {
    /// The watch follows DIR (its tree) too: a folder that cannot be watched is told and left.
    fn add(&mut self, dir: &Path) {
        if self.held.contains_key(dir) {
            return;
        }
        let (tx, worktrees) = (self.tx.clone(), self.worktrees.clone());
        let spec = Spec {
            path: dir.to_path_buf(),
            kinds: Kinds::CHANGES,
            recursive: true,
        };
        match watch_with(spec, move |ev| {
            let Some(paths) = word_of(ev, &worktrees) else {
                return;
            };
            if !tx.send(paths) {
                tracing::debug!("streams: the OS watch ended");
            }
        }) {
            Ok(w) => {
                self.held.insert(dir.to_path_buf(), w);
            }
            Err(e) => {
                tracing::info!(dir = %dir.display(), "streams: a folder is not watched: {e}");
            }
        }
    }
}

impl Service {
    /// Follows the journal folder of the project at `root` and the worktrees: an event on either asks for an intake or a
    /// check. Stops when the service ends.
    pub fn follow(self: &Arc<Self>, b: &saman::Blocking, root: &Path) -> villa::Result<()> {
        if self.is_stopped() {
            return Err(villa::Error::cancelled("the streams service has ended"));
        }
        let dir = self.journal_dir(root);
        eitri::fs::create_dir_all(b, &dir)?;
        {
            let mut w = saman::lock(&self.watcher);
            if w.is_none() {
                *w = Some(self.start_watch()?);
            }
        }
        self.watch_path(&dir);
        Ok(())
    }

    /// The watch also follows `dir` (when [`Service::follow`] made one): a folder that cannot be watched is told and left.
    pub(super) fn watch_path(&self, dir: &Path) {
        if let Some(w) = saman::lock(&self.watcher).as_mut() {
            w.add(dir);
        }
    }

    fn start_watch(self: &Arc<Self>) -> villa::Result<Watches> {
        let (tx, rx) = queue(QUEUE_CAP);
        let os = Watches {
            tx: Arc::new(tx),
            worktrees: self.dir.join("worktrees"),
            held: BTreeMap::new(),
        };
        let weak = Arc::downgrade(self);
        let thread = saman::spawn_thread("streams-watch", move |b| {
            // the watcher is dropped by the service's stop (or with it), which closes the channel and ends this loop
            while let Some(paths) = rx.next(b) {
                let Some(svc) = weak.upgrade() else {
                    break;
                };
                svc.on_seen(b, &paths);
            }
        })?;
        *saman::lock(&self.watch_thread) = Some(thread);
        Ok(os)
    }

    /// One pass for the paths the OS named (none: a lost word, so every journal is read).
    fn on_seen(&self, b: &saman::Blocking, paths: &[PathBuf]) {
        let journals = self.dir.join("journals");
        let worktrees = self.dir.join("worktrees");
        let mut intake = paths.is_empty();
        let mut changed: BTreeMap<u64, BTreeSet<PathBuf>> = BTreeMap::new();
        for p in paths {
            if p.starts_with(&journals) {
                intake = true;
            } else if let Ok(rel) = p.strip_prefix(&worktrees) {
                let mut parts = rel.components();
                if let Some(id) = parts
                    .next()
                    .and_then(|c| c.as_os_str().to_str())
                    .and_then(|s| s.parse::<u64>().ok())
                {
                    changed
                        .entry(id)
                        .or_default()
                        .insert(parts.as_path().to_path_buf());
                }
            }
        }
        if intake && let Err(e) = self.intake_here(b, self.projects()) {
            tracing::warn!("streams: a pass over the journals failed: {}", e.message());
        }
        let hooks = self.hooks();
        for (id, rels) in changed {
            let s = StreamId(id);
            let (dir, h) = (self.worktree_path(s), hooks.clone());
            let rels: Vec<PathBuf> = rels.into_iter().collect();
            let at = dir.clone();
            let found = self.call_sync(b, move |b, st| {
                let Some(who) = agent_of(st, s) else {
                    return Ok(None);
                };
                let (violations, back) = check_inner(b, st, &h, &who, &at, s, &rels)?;
                villa::Result::Ok(Some((who, violations, back)))
            });
            let done = found.and_then(|found| {
                let Some((who, violations, back)) = found? else {
                    return Ok(Vec::new());
                };
                if !back.is_empty() {
                    // the writes sync: on this thread, not the store's
                    let written = write_back(b, &dir, back);
                    self.call_sync(b, move |b, st| record_back(b, st, &who, &dir, s, written))??;
                }
                Ok(violations)
            });
            match done {
                Ok(violations) => violations.iter().for_each(|v| (hooks.note)(v)),
                Err(e) => {
                    tracing::warn!(
                        stream = id,
                        "streams: a worktree check failed: {}",
                        e.message()
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (memory only).
    use super::*;

    fn word(p: &str) -> Vec<PathBuf> {
        vec![PathBuf::from(p)]
    }

    /// Words within the cap come out as one, in order.
    #[test]
    fn queued_words_come_out_as_one() {
        saman::entry(|b| {
            let (tx, rx) = queue(8);
            assert!(tx.send(word("a")));
            assert!(tx.send(word("b")));
            assert_eq!(
                rx.next(b),
                Some(vec![PathBuf::from("a"), PathBuf::from("b")])
            );
            drop(tx);
            assert_eq!(rx.next(b), None, "the producer is gone");
        })
        .unwrap();
    }

    /// A burst past the cap is one lost word: the queue does not grow, and the consumer looks at everything.
    #[test]
    fn a_burst_past_the_cap_is_one_lost_word() {
        saman::entry(|b| {
            let (tx, rx) = queue(2);
            for n in 0..50 {
                assert!(tx.send(word(&format!("f{n}"))));
            }
            assert_eq!(
                rx.next(b),
                Some(Vec::new()),
                "lost: everything is looked at"
            );
            assert!(tx.send(word("after")));
            assert_eq!(rx.next(b), Some(word("after")), "the loss is told once");
        })
        .unwrap();
    }

    /// A lost word among others stays lost: the paths of the others do not hide it.
    #[test]
    fn a_lost_word_is_not_hidden_by_paths() {
        saman::entry(|b| {
            let (tx, rx) = queue(8);
            assert!(tx.send(word("a")));
            assert!(tx.send(Vec::new()));
            assert!(tx.send(word("b")));
            assert_eq!(rx.next(b), Some(Vec::new()));
        })
        .unwrap();
    }

    /// What a build writes under an agent's worktree is not a change the streams look at.
    #[test]
    fn build_output_is_not_watched() {
        let wt = Path::new("/s/worktrees");
        assert!(is_build_output(
            Path::new("/s/worktrees/3/target/debug/x.o"),
            wt
        ));
        assert!(is_build_output(Path::new("/s/worktrees/3/target"), wt));
        assert!(!is_build_output(
            Path::new("/s/worktrees/3/src/target.rs"),
            wt
        ));
        assert!(!is_build_output(
            Path::new("/s/worktrees/3/crates/a/target/x"),
            wt
        ));
        assert!(!is_build_output(Path::new("/s/journals/3/target/x"), wt));
    }

    fn created(path: &str) -> Event {
        Event {
            path: PathBuf::from(path),
            kinds: Kinds::CREATE,
            ..Default::default()
        }
    }

    /// The OS watch's callback queues no word for events of build output only; it queues the others.
    #[test]
    fn the_callback_drops_build_output_and_keeps_the_rest() {
        let wt = Path::new("/s/worktrees");
        assert_eq!(word_of(created("/s/worktrees/3/target/x.o"), wt), None);
        assert_eq!(
            word_of(created("/s/worktrees/3/a.rs"), wt),
            Some(word("/s/worktrees/3/a.rs"))
        );
        assert_eq!(
            word_of(created("/s/journals/1/x"), wt),
            Some(word("/s/journals/1/x"))
        );
        let lost = Event {
            path: PathBuf::from("/s/journals"),
            kinds: Kinds::OVERFLOW,
            ..Default::default()
        };
        assert_eq!(word_of(lost, wt), Some(Vec::new()));
    }
}
