//! The event numbers of one writer: one counter for every document of the editor's set (spec 4.7.1).
//!
//! The hub knows an event by `(writer, seq)` in its stream and drops one it already has, so two documents of one writer
//! must never draw the same number. The counter belongs to the writer, not to the document (as a Yjs client's clock does):
//! [`crate::Docs`] holds one [`SeqSpace`] and every document of the set draws from it. It starts above every number the
//! journals under the editor's journal root hold (a restart) and above the hub's floor ([`SeqSpace::raise`]).
//!
//! Two things are kept apart (`concurrency/no-guard-across-token`). The numbers sit behind a short data lock that no
//! disk step runs under. The steps that must run one at a time for the whole space (draw a number, queue its event in a
//! journal, take the number; read the journals of a root once) take a turn of the space's [`saman::Serial`]
//! ([`SeqSpace::enter`]). So no two holders draw the same number, and each journal holds its events in number order.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use saman::{Serial, Turn};
use skra::{Journal, WriterId};

/// The counters and the journal roots they were seeded from.
#[derive(Debug, Default)]
pub(crate) struct Numbers {
    next: BTreeMap<WriterId, u64>,
    seeded: BTreeSet<PathBuf>,
}

impl Numbers {
    /// `writer`'s next number.
    pub(crate) fn next(&self, writer: WriterId) -> u64 {
        self.next.get(&writer).copied().unwrap_or(0)
    }

    /// Makes `writer`'s next number at least `next`. Never lowers it.
    pub(crate) fn raise(&mut self, writer: WriterId, next: u64) {
        let n = self.next.entry(writer).or_insert(0);
        *n = (*n).max(next);
    }
}

/// What the clones of one space share: the numbers (a short data lock) and the turn of the space's disk steps.
#[derive(Debug, Default)]
struct Shared {
    numbers: Mutex<Numbers>,
    steps: Serial,
}

/// Each writer's next event number, shared by the documents of one set.
#[derive(Clone, Debug, Default)]
pub struct SeqSpace {
    inner: Arc<Shared>,
}

impl SeqSpace {
    pub fn new() -> SeqSpace {
        SeqSpace::default()
    }

    /// The numbers, for one short step that takes no token while the guard is alive.
    fn lock(&self) -> MutexGuard<'_, Numbers> {
        saman::lock(&self.inner.numbers)
    }

    /// The space's turn: one holder at a time draws a number, queues its event and takes the number ([`crate::Document`]'s
    /// edit), or reads a root's journals ([`Self::seed`]). It waits for the holder before it, so it takes the token. The
    /// holder reads and raises the numbers through the short locks of [`Self::next`] and [`Self::raise`].
    pub(crate) fn enter(&self, b: &saman::Blocking) -> Turn<'_> {
        self.inner.steps.enter(b)
    }

    /// Makes `writer`'s next number at least `next`: a floor from the hub's answer or from a journal. Never lowers it.
    pub fn raise(&self, writer: WriterId, next: u64) {
        self.lock().raise(writer, next);
    }

    /// `writer`'s next number now.
    pub fn next(&self, writer: WriterId) -> u64 {
        self.lock().next(writer)
    }

    /// Every writer's next number, as a journal's save records hold them.
    pub(crate) fn snapshot(&self) -> Vec<(WriterId, u64)> {
        self.lock().next.iter().map(|(w, n)| (*w, *n)).collect()
    }

    /// Raises the counters to every number the journals under `root` hold; once for each root. The read of the journals
    /// runs in the space's turn, with no data lock held: no number is drawn while it runs, and a second caller for the
    /// same root finds it seeded. The editor calls it on a file thread at its start, so that the first key press does not
    /// read them.
    pub fn seed(&self, b: &saman::Blocking, root: &Path) -> villa::Result<()> {
        let _turn = self.enter(b);
        if self.lock().seeded.contains(root) {
            return Ok(());
        }
        let found = Journal::next_seqs(b, root)?;
        let mut n = self.lock();
        for (w, next) in found {
            n.raise(w, next);
        }
        n.seeded.insert(root.to_path_buf());
        Ok(())
    }

    /// Takes in what `other` has (a document that joins the set): its numbers and the roots it seeded from.
    pub(crate) fn absorb(&self, other: &SeqSpace) {
        if Arc::ptr_eq(&self.inner, &other.inner) {
            return;
        }
        let theirs = other.lock();
        let mut mine = self.lock();
        for (w, n) in &theirs.next {
            mine.raise(*w, *n);
        }
        mine.seeded.extend(theirs.seeded.iter().cloned());
    }
}
