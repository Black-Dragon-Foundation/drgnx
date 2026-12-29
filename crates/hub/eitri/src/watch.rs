//! File watches: the one owner of the OS's file events (the watch standard, docs/develop/standards/watch.md).
//!
//! The OS caps the watchers of a user (on Linux 128 inotify instances, `fs.inotify.max_user_instances`), and a hub, an
//! editor and their tools share that cap. So a process opens one watch instance, on first use, and every watch in the
//! process is a subscriber of it: [`watch`] gives a [`Watch`] (a drop removes it) and the events of its path. Two
//! watchers of one path both hear each event, each only for the [`Kinds`] it asked for.
//!
//! The one per-process owner is allowed here because it owns an OS resource of the process (the instance), as `saman`'s
//! executor owns the process's threads. Its thread blocks on the instance's descriptor and wakes on an event only: no
//! timer, no poll. Linux and Android: inotify (`linux.rs`); macOS: one FSEvents stream through `notify` (`mac.rs`).
//! No other crate opens an inotify instance or a `notify` watcher (`standards.toml`, `watch`).

use std::fmt;
use std::ops::BitOr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};

#[cfg(any(target_os = "linux", target_os = "android"))]
mod linux;
#[cfg(any(target_os = "linux", target_os = "android"))]
use linux::Owner;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
use mac::Owner;
#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
mod none;
#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
use none::Owner;

/// A set of change kinds (a bit set).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Kinds(u16);

impl Kinds {
    /// No kind.
    pub const NONE: Kinds = Kinds(0);
    /// An entry was made in a watched folder.
    pub const CREATE: Kinds = Kinds(1);
    /// A file's bytes changed.
    pub const MODIFY: Kinds = Kinds(1 << 1);
    /// A file opened for writing was closed (macOS says [`Kinds::MODIFY`] instead).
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
    /// The OS lost events: the reader looks again. Every watcher hears it, whatever kinds it asked for.
    pub const OVERFLOW: Kinds = Kinds(1 << 8);

    /// Every change of a file or folder (the kinds a reader that looks again on any change asks for): no close, no
    /// overflow (an overflow comes to every watcher).
    pub const CHANGES: Kinds = Kinds(1 | 1 << 1 | 1 << 3 | 1 << 4 | 1 << 5 | 1 << 6 | 1 << 7);

    /// Whether this system tells the close of a written file ([`Kinds::CLOSE_WRITE`]). Where it does not, no event says
    /// that a program is done with a file.
    pub const CLOSE_IS_TOLD: bool = cfg!(any(target_os = "linux", target_os = "android"));

    /// The kinds of both sets (`|`, for a constant).
    pub const fn union(self, other: Kinds) -> Kinds {
        Kinds(self.0 | other.0)
    }

    /// Whether the two sets share a kind.
    pub fn intersects(self, other: Kinds) -> bool {
        self.0 & other.0 != 0
    }

    /// Whether the set holds no kind.
    pub fn is_empty(self) -> bool {
        self.0 == 0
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
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Event {
    /// The entry that changed, or the watched path.
    pub path: PathBuf,
    /// What happened.
    pub kinds: Kinds,
    /// Pairs a [`Kinds::MOVED_OUT`] with its [`Kinds::MOVED_IN`].
    pub cookie: Option<u32>,
    /// The entry is a folder (not for an event about the watched path itself).
    pub is_dir: bool,
}

/// What a subscriber runs for each event.
pub type Handler = Arc<dyn Fn(Event) + Send + Sync>;

/// One subscriber of the owner: what it asked for, and where its events go.
pub(crate) struct Sub {
    pub(crate) root: PathBuf,
    pub(crate) kinds: Kinds,
    pub(crate) recursive: bool,
    send: Handler,
    /// Set when an event of its kinds (or an overflow) was taken for it; [`Watch::heard`] reads it.
    heard: Arc<AtomicBool>,
}

/// One event for one subscriber, collected under the owner's lock and run after it is released: a subscriber's function
/// may take a lock of its own, and a caller of [`watch`] or a drop may hold that lock while it waits for the owner's.
pub(crate) struct Tell(Handler, Event);

impl Tell {
    pub(crate) fn run(self) {
        (self.0)(self.1);
    }
}

impl Sub {
    /// Adds the telling of EVENT to OUT if the subscriber asked for its kinds (an overflow always). An overflow is told
    /// once to a function that several watches share.
    pub(crate) fn hear(&self, event: Event, out: &mut Vec<Tell>) {
        if !event.kinds.intersects(self.kinds | Kinds::OVERFLOW) {
            return;
        }
        self.heard.store(true, Ordering::Release);
        let lost = event.kinds.intersects(Kinds::OVERFLOW);
        if lost
            && out
                .iter()
                .any(|t| Arc::ptr_eq(&t.0, &self.send) && t.1.kinds.intersects(Kinds::OVERFLOW))
        {
            return;
        }
        out.push(Tell(self.send.clone(), event));
    }

    /// Adds the telling that the OS lost events to OUT.
    pub(crate) fn lost(&self, out: &mut Vec<Tell>) {
        self.hear(
            Event {
                path: self.root.clone(),
                kinds: Kinds::OVERFLOW,
                ..Event::default()
            },
            out,
        );
    }
}

/// A watch. Dropping it removes the watch: an event made after the drop returns never reaches it (one the owner took
/// before may still be on its way).
pub struct Watch {
    owner: Arc<Owner>,
    id: u64,
    heard: Arc<AtomicBool>,
}

impl fmt::Debug for Watch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Watch").field("id", &self.id).finish()
    }
}

impl Watch {
    /// Takes the events the OS has queued so far, so that [`Watch::heard`] answers for every change made before this
    /// call (the owner thread would take them a moment later). The functions of the events run in order, on the owner's
    /// thread or on this one (whichever delivers first). No wait. On macOS the OS delivers late whatever is done: no effect.
    pub fn sync(&self) {
        self.owner.sync();
    }

    /// [`Watch::sync`], and waits until the functions of every event taken so far have run (so a wake that they write
    /// is written). It waits for the functions of other watches too: use it where they are short. Called from inside a
    /// watch's own function it does not wait (that function is one of them).
    pub fn flush(&self) {
        self.owner.flush();
    }

    /// Whether an event of this watch's kinds (or a loss of events) was taken since the watch began. It is set where the
    /// event is taken, not where its function runs: after [`Watch::sync`] it holds for every change made before the call.
    pub fn heard(&self) -> bool {
        self.heard.load(Ordering::Acquire)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.owner.remove(self.id);
    }
}

/// What the system refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    /// The user's inotify instances are all used (`fs.inotify.max_user_instances`).
    Instances,
    /// The user's inotify watches are all used (`fs.inotify.max_user_watches`).
    Watches,
}

/// The source of a limit error: what [`limit`] reads.
#[derive(Debug)]
struct Refusal(Limit);

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the system's file-watch limit: {:?}", self.0)
    }
}

impl std::error::Error for Refusal {}

impl Limit {
    /// The error for this limit, with what to raise.
    pub fn error(self) -> villa::Error {
        let message = match self {
            Limit::Instances => {
                "The system has no file-watch instance left (fs.inotify.max_user_instances). \
                 Raise it, for example: sysctl fs.inotify.max_user_instances=512"
            }
            Limit::Watches => {
                "The system has no file watch left (fs.inotify.max_user_watches). \
                 Raise it, for example: sysctl fs.inotify.max_user_watches=524288"
            }
        };
        villa::Error::unavailable(message).with_source(Refusal(self))
    }
}

/// The limit that ERRNO means, if it is one: EMFILE (no instance left), ENOSPC (no watch left).
pub fn limit_from_errno(errno: i32) -> Option<Limit> {
    match errno {
        libc::EMFILE => Some(Limit::Instances),
        libc::ENOSPC => Some(Limit::Watches),
        _ => None,
    }
}

/// The limit that ERR carries, if it carries one.
pub fn limit(err: &villa::Error) -> Option<Limit> {
    std::error::Error::source(err)?
        .downcast_ref::<Refusal>()
        .map(|r| r.0)
}

/// The error for a failed watch on PATH.
pub(crate) fn refused(path: &Path, e: std::io::Error) -> villa::Error {
    if let Some(l) = e.raw_os_error().and_then(limit_from_errno) {
        return l.error();
    }
    let kind = match e.kind() {
        std::io::ErrorKind::NotFound => villa::Kind::NotFound,
        std::io::ErrorKind::PermissionDenied => villa::Kind::Refused,
        _ => villa::Kind::Io,
    };
    villa::Error::new(kind, format!("cannot watch {}: {e}", path.display())).with_source(e)
}

/// The process's one door to its owner. The process has one OS watch instance, so its holder is the process's: the
/// door is made once, and the owner inside it is made by the first watch. A failed start leaves none, so the next watch
/// tries again.
struct Door {
    owner: Mutex<Option<Arc<Owner>>>,
}

static DOOR: OnceLock<Door> = OnceLock::new();

fn door() -> &'static Door {
    DOOR.get_or_init(|| Door {
        owner: Mutex::new(None),
    })
}

fn owner() -> villa::Result<Arc<Owner>> {
    let mut slot = saman::lock(&door().owner);
    if let Some(o) = &*slot {
        return Ok(o.clone());
    }
    let o = Arc::new(Owner::start()?);
    *slot = Some(o.clone());
    Ok(o)
}

/// The owner is gone (its reader failed): the next watch makes a new one. Only the inotify reader can fail so.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn forget() {
    saman::lock(&door().owner).take();
}

/// Watch SPEC; the events come on the receiver.
pub fn watch(spec: Spec) -> villa::Result<(Watch, Receiver<Event>)> {
    let (tx, rx) = channel();
    let w = watch_into(spec, tx, Some)?;
    Ok((w, rx))
}

/// Watch SPEC; each event goes through MAP onto TX (several watches may share one TX). MAP runs on the owner's thread:
/// it must not block.
pub fn watch_into<T: Send + 'static>(
    spec: Spec,
    tx: Sender<T>,
    map: impl Fn(Event) -> Option<T> + Send + Sync + 'static,
) -> villa::Result<Watch> {
    watch_with(spec, move |e| {
        if let Some(t) = map(e)
            && tx.send(t).is_err()
        {
            tracing::trace!("a watch's receiver is gone");
        }
    })
}

/// Watch SPEC; SEND runs for each event, on the owner's thread: it must not block (a wake-up, a channel send).
pub fn watch_with(
    spec: Spec,
    send: impl Fn(Event) + Send + Sync + 'static,
) -> villa::Result<Watch> {
    watch_shared(spec, Arc::new(send))
}

/// [`watch_with`] for a function that several watches share (one [`Handler`] for many folders): a loss of events is told
/// to it once, not once for each folder.
pub fn watch_shared(spec: Spec, send: Handler) -> villa::Result<Watch> {
    let owner = owner()?;
    let heard = Arc::new(AtomicBool::new(false));
    let sub = Sub {
        root: spec.path,
        kinds: spec.kinds,
        recursive: spec.recursive,
        send,
        heard: heard.clone(),
    };
    let id = owner.add(sub)?;
    Ok(Watch { owner, id, heard })
}

/// [`Watch::flush`] for a reader that holds no watch itself: every change made before this call has been told to every
/// watch of the process when it returns. Nothing to do when the process watches nothing.
pub fn flush() {
    let owner = saman::lock(&door().owner).clone();
    if let Some(o) = owner {
        o.flush();
    }
}
/// How many OS watch instances this process holds (0 before the first watch, then 1).
pub fn instances() -> usize {
    usize::from(saman::lock(&door().owner).is_some())
}

/// Whether an event at EVENT belongs to a watch on WATCHED: the path itself, its entries, and with RECURSIVE its whole
/// tree (a match by components, never by text prefix).
pub fn reaches(watched: &Path, recursive: bool, event: &Path) -> bool {
    event == watched || event.parent() == Some(watched) || (recursive && event.starts_with(watched))
}
