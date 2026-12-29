//! Which settings files a program is writing in place now.
//!
//! A program that saves a file in place first makes it empty, then writes it, then closes it. A read in between gives an
//! empty text or a part of one: with it, every setting of the file would have its default for a moment. So the hub takes
//! nothing of a file between its first change and its close.
//!
//! [`Writing`] is told each event of the settings files' folders by the one watch that follows them (`ratatoskr`'s
//! `settings::watch`), and it is the one place that says whether a file is being written. The read of a file is between
//! two looks here ([`Writing::whole`]), each after the queued events of the OS were told ([`eitri::watch::flush`]). The close
//! is an event too, so the reader looks again then: no timer.
//!
//! The limits:
//! - A folder that is not watched yet (the hub's start), and a file that is a link into another folder, are read as they are.
//! - A program that keeps the file open after its write: its text is taken when it closes the file.
//! - A system that does not tell the close ([`Kinds::CLOSE_IS_TOLD`]): only a change during the read itself is seen.

use eitri::watch::{Event, Kinds};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use super::load::{FILE, MACHINE_FILE};

/// The kinds a watch must ask for to tell [`Writing::heard`].
pub const KINDS: Kinds = Kinds::CHANGES.union(Kinds::CLOSE_WRITE);

/// The settings files that are being written (the module's text).
#[derive(Debug, Default)]
pub struct Writing {
    heard: Mutex<Heard>,
}

#[derive(Debug, Default)]
struct Heard {
    files: BTreeMap<PathBuf, File>,
    /// How many times a watch began, or the OS lost events: what was heard before counts no more.
    begun: u64,
}

#[derive(Debug, Default)]
struct File {
    /// Its bytes changed, and the program that writes it did not close it yet.
    open: bool,
    /// How many events it had.
    changes: u64,
}

impl Writing {
    /// An event of a watched folder, in the order of the OS. It is told here before the reader is woken.
    pub fn heard(&self, ev: &Event) {
        if ev.kinds.intersects(Kinds::OVERFLOW) {
            self.begins();
            return;
        }
        let ours = |n: &std::ffi::OsStr| n == FILE || n == MACHINE_FILE;
        if !ev.path.file_name().is_some_and(ours) {
            return;
        }
        let mut heard = saman::lock(&self.heard);
        let file = heard.files.entry(ev.path.clone()).or_default();
        file.changes += 1;
        if ev.kinds.intersects(Kinds::MODIFY) {
            file.open = Kinds::CLOSE_IS_TOLD;
        } else if !ev.kinds.intersects(Kinds::ATTRIB) {
            // closed, or another file has the name now, or none
            file.open = false;
        }
    }

    /// A new watch begins, or events were lost: a close may have been missed, so no file is held to be open.
    pub fn begins(&self) {
        let mut heard = saman::lock(&self.heard);
        heard.begun += 1;
        heard.files.clear();
    }

    /// Whether a program is writing PATH now.
    pub(crate) fn open(&self, path: &Path) -> bool {
        self.mark(path).is_none()
    }

    /// What was heard of PATH until now; none while it is being written.
    fn mark(&self, path: &Path) -> Option<(u64, u64)> {
        eitri::watch::flush();
        let heard = saman::lock(&self.heard);
        match heard.files.get(path) {
            Some(f) if f.open => None,
            f => Some((heard.begun, f.map_or(0, |f| f.changes))),
        }
    }

    /// What READ gives of PATH, when no program wrote the file from before the read until after it. A change that ended during
    /// the read, or a watch that began then, does not refuse: the file is read again as it is now. While a program is writing
    /// it: an `Unavailable` error; the event of its close wakes the reader again.
    pub(crate) fn whole<T>(
        &self,
        path: &Path,
        mut read: impl FnMut() -> villa::Result<T>,
    ) -> villa::Result<T> {
        let mut before = self.mark(path);
        while before.is_some() {
            let got = read();
            let after = self.mark(path);
            if after == before {
                return got;
            }
            before = after;
        }
        Err(villa::Error::unavailable(format!(
            "a program is writing {} now: try again when it is saved",
            path.display()
        )))
    }
}

#[cfg(test)]
mod tests;
