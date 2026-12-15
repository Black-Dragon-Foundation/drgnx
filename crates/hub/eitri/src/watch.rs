//! File watches: the one owner of the OS's file events (the watch standard, docs/develop/standards/watch.md).
//!
//! STUB of the red run: each call compiles and answers wrongly. The code follows after the red run.

use std::ops::BitOr;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

/// A set of change kinds (a bit set).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Kinds(u16);

impl Kinds {
    /// An entry was made in a watched folder.
    pub const CREATE: Kinds = Kinds(1);
    /// A file's bytes changed.
    pub const MODIFY: Kinds = Kinds(1 << 1);
    /// A file opened for writing was closed.
    pub const CLOSE_WRITE: Kinds = Kinds(1 << 2);
    /// An entry was moved into a watched folder.
    pub const MOVED_IN: Kinds = Kinds(1 << 3);
    /// An entry was moved out of a watched folder.
    pub const MOVED_OUT: Kinds = Kinds(1 << 4);
    /// An entry in a watched folder was removed.
    pub const REMOVE: Kinds = Kinds(1 << 5);
    /// The watched path itself was removed.
    pub const REMOVE_SELF: Kinds = Kinds(1 << 6);
    /// A file's metadata changed.
    pub const ATTRIB: Kinds = Kinds(1 << 7);
    /// The OS lost events: the reader looks again.
    pub const OVERFLOW: Kinds = Kinds(1 << 8);

    /// Whether the two sets share a kind.
    pub fn intersects(self, other: Kinds) -> bool {
        self.0 & other.0 != 0
    }
}

impl BitOr for Kinds {
    type Output = Kinds;
    fn bitor(self, other: Kinds) -> Kinds {
        Kinds(self.0 | other.0)
    }
}

/// What to watch.
#[derive(Clone, Debug)]
pub struct Spec {
    /// The file or folder.
    pub path: PathBuf,
    /// The kinds the watcher wants.
    pub kinds: Kinds,
    /// A folder's whole tree, including folders made later.
    pub recursive: bool,
}

/// One change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    /// The entry that changed, or the watched path.
    pub path: PathBuf,
    /// What happened.
    pub kinds: Kinds,
    /// Pairs a `MOVED_OUT` with its `MOVED_IN`.
    pub cookie: Option<u32>,
}

/// A watch. Dropping it removes the watch.
#[derive(Debug)]
pub struct Watch {
    _stub: (),
}

impl Drop for Watch {
    fn drop(&mut self) {}
}

/// What the system refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    /// The user's inotify instances are all used (`fs.inotify.max_user_instances`).
    Instances,
    /// The user's inotify watches are all used (`fs.inotify.max_user_watches`).
    Watches,
}

impl Limit {
    /// The error for this limit, with what to raise.
    pub fn error(self) -> villa::Error {
        villa::Error::invalid("stub")
    }
}

/// The limit that ERRNO means, if it is one.
pub fn limit_from_errno(_errno: i32) -> Option<Limit> {
    None
}

/// The limit that ERR carries, if it carries one.
pub fn limit(_err: &villa::Error) -> Option<Limit> {
    None
}

/// Watch SPEC; the events come on the receiver.
pub fn watch(_spec: Spec) -> villa::Result<(Watch, Receiver<Event>)> {
    let (_tx, rx) = channel();
    Ok((Watch { _stub: () }, rx))
}

/// Watch SPEC; each event goes through MAP onto TX (several watches may share one TX).
pub fn watch_into<T: Send + 'static>(
    _spec: Spec,
    _tx: Sender<T>,
    _map: impl Fn(Event) -> Option<T> + Send + 'static,
) -> villa::Result<Watch> {
    Ok(Watch { _stub: () })
}

/// How many OS watch instances this process holds (0 or 1 on Linux).
pub fn instances() -> usize {
    0
}

/// Whether an event at EVENT belongs to a watch on WATCHED: the path itself, its entries, and with RECURSIVE its whole
/// tree (a path match by components, never by text prefix).
pub fn reaches(_watched: &Path, _recursive: bool, _event: &Path) -> bool {
    false
}
