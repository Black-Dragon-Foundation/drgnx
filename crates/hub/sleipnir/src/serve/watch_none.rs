//! [`watch`](super::watch) where the OS has no inotify (a Mac, until its own events are wired: FSEvents or kqueue): no
//! watch can be made, so `serve` takes every attempt on each pump pass and keeps the pass to one a `TICK`
//! ([`super::pump`]).

use super::Event;
use super::calls::AttemptKey;
use std::io;
use std::path::Path;
use std::sync::mpsc::Sender;

/// Whether a pump pass takes an attempt: every one, where nothing reports changes.
pub(super) fn takes_pass(_watched: bool, _dirty: bool) -> bool {
    true
}

/// The word a watch tells for the attempts it names, as on an OS that has one.
pub(super) type Tell = fn(Vec<AttemptKey>) -> Event;

/// No watch: [`Watch::new`] always refuses.
pub(super) struct Watch;

impl Watch {
    pub(super) fn new(
        _door: &Path,
        _events: Sender<Event>,
        _folder: Tell,
        _unit: Tell,
    ) -> io::Result<Watch> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "no file watch on this OS",
        ))
    }

    pub(super) fn has(&self, _key: &AttemptKey) -> bool {
        false
    }

    pub(super) fn has_unit(&self, _key: &AttemptKey) -> bool {
        false
    }

    pub(super) fn add_unit(&mut self, _key: AttemptKey, _events: &Path) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(super) fn watched(&self) -> Vec<AttemptKey> {
        Vec::new()
    }

    pub(super) fn add(&mut self, _key: AttemptKey, _dir: &Path) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(super) fn remove(&mut self, _key: &AttemptKey) {}
}
