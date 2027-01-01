//! The private view as a mounted file system (FUSE, read-only): each request goes to [`View`] on the pool of the caller,
//! and the answer goes back from there. Linux only.
//!
//! - **The kernel keeps no permission.** Each open and each listing asks the view, and a file's text is dropped at each
//!   open. A folder's name is kept for [`A_FOLDER`]: that saves a lookup for each part of a path, and opening or listing
//!   anything below it still asks. When the rule changes, [`Mounted::rejudge`] drops the text of the open files too.
//! - **A file's name and attributes are kept for [`FOR_A_MOMENT`]**, so the several questions of one program about one
//!   file ask once. The view is not told when the disk changes, and the kernel cuts a read at the size that it keeps: so
//!   an open compares the file's size and time with what the kernel was last told, and drops the kept attributes when
//!   they differ. That a file became private changes neither answer: its name and size show, only its text is kept back.
//! - **An inode is a path.** A name that moves outside the view is another inode here; no number is used again.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use eitri::FsError;
use fuser::{
    BackgroundSession, Config, Errno, FileAttr, FileHandle, FileType, Filesystem, FopenFlags,
    Generation, INodeNo, LockOwner, MountOption, Notifier, OpenFlags, ReplyAttr, ReplyData,
    ReplyDirectory, ReplyEmpty, ReplyEntry, ReplyOpen, Request,
};

use super::{Attr, Entry, Opened, Refused, Rule, View};

/// How long the kernel may answer a file's name or its attributes by itself. An open mends a size that moved; a `stat`
/// alone can say an old size, or a name that was removed, for this long. A descriptor that is open while its file grows
/// reads up to the kept size, and finds the new end at its first read after this time.
const FOR_A_MOMENT: Duration = Duration::from_millis(100);

/// How long the kernel may keep a folder's name and attributes.
const A_FOLDER: Duration = Duration::from_secs(1);

/// The threads that read requests, each with its own queue. The work of a request is done on the pool.
const READERS: usize = 8;

/// The requests that the view counts, in the order of [`Mounted::counts`].
const COUNTED: [&str; 6] = ["lookup", "getattr", "open", "read", "release", "readdir"];

#[derive(Debug, Default)]
struct Counts([AtomicU64; 6]);

impl Counts {
    fn add(&self, request: usize) {
        self.0[request].fetch_add(1, Ordering::Relaxed);
    }
}

fn kept_for(kind: Entry) -> Duration {
    if kind == Entry::Dir {
        A_FOLDER
    } else {
        FOR_A_MOMENT
    }
}

/// The paths that the kernel knows by a number.
#[derive(Debug)]
struct Inodes {
    /// Number to the path below the view's folder, and how often the kernel was told of it.
    by_number: BTreeMap<u64, (PathBuf, u64)>,
    by_path: BTreeMap<PathBuf, u64>,
    /// Number to the size and time that the kernel was last told.
    said: BTreeMap<u64, (u64, i64)>,
    next: u64,
}

impl Inodes {
    fn new() -> Inodes {
        let root = INodeNo::ROOT.0;
        Inodes {
            by_number: BTreeMap::from([(root, (PathBuf::new(), 1))]),
            by_path: BTreeMap::from([(PathBuf::new(), root)]),
            said: BTreeMap::new(),
            next: root + 1,
        }
    }

    fn path(&self, number: u64) -> Option<PathBuf> {
        self.by_number.get(&number).map(|(path, _)| path.clone())
    }

    /// The number of PATH, which the kernel is told of one more time.
    fn told(&mut self, path: &Path) -> u64 {
        if let Some(number) = self.by_path.get(path) {
            if let Some(entry) = self.by_number.get_mut(number) {
                entry.1 += 1;
            }
            return *number;
        }
        let number = self.next;
        self.next += 1;
        self.by_number.insert(number, (path.to_path_buf(), 1));
        self.by_path.insert(path.to_path_buf(), number);
        number
    }

    /// The kernel is told ATTR of NUMBER.
    fn say(&mut self, number: u64, attr: Attr) {
        self.said.insert(number, (attr.size, attr.mtime_s));
    }

    /// The kernel may keep another size or time of NUMBER than those of ATTR.
    fn outdated(&self, number: u64, attr: Attr) -> bool {
        self.said.get(&number) != Some(&(attr.size, attr.mtime_s))
    }

    /// The kernel forgets TIMES of what it was told of NUMBER.
    fn forget(&mut self, number: u64, times: u64) {
        let Some(entry) = self.by_number.get_mut(&number) else {
            return;
        };
        entry.1 = entry.1.saturating_sub(times);
        if entry.1 == 0
            && number != INodeNo::ROOT.0
            && let Some((path, _)) = self.by_number.remove(&number)
        {
            self.by_path.remove(&path);
            self.said.remove(&number);
        }
    }
}

#[derive(Clone, Debug)]
enum Held {
    File(u64, Arc<Opened>),
    Folder(Arc<Vec<(OsString, Entry)>>),
}

#[derive(Debug)]
struct Known {
    inodes: Inodes,
    open: BTreeMap<u64, Held>,
    next_handle: u64,
}

impl Known {
    fn hold(&mut self, held: Held) -> FileHandle {
        self.next_handle += 1;
        self.open.insert(self.next_handle, held);
        FileHandle(self.next_handle)
    }
}

struct Served<R> {
    view: Arc<View<R>>,
    known: Arc<Mutex<Known>>,
    pool: saman::Handle,
    counts: Arc<Counts>,
    /// Set once the view is mounted.
    notify: Arc<OnceLock<Notifier>>,
    /// The user that every name is shown as owned by.
    owner: (u32, u32),
}

fn errno(refused: Refused) -> Errno {
    match refused {
        Refused::Private(_) => Errno::EACCES,
        Refused::Disk(FsError::Io(e)) => Errno::from(e),
        Refused::Disk(FsError::NotDir) => Errno::ENOTDIR,
        Refused::Disk(_) => Errno::EACCES,
    }
}

fn kind_of(entry: Entry) -> FileType {
    match entry {
        Entry::File => FileType::RegularFile,
        Entry::Dir => FileType::Directory,
        Entry::Link => FileType::Symlink,
        // shown, and never opened
        Entry::Other => FileType::Socket,
    }
}

fn file_attr(number: u64, attr: Attr, owner: (u32, u32)) -> FileAttr {
    let time =
        u64::try_from(attr.mtime_s).map_or(UNIX_EPOCH, |s| UNIX_EPOCH + Duration::from_secs(s));
    FileAttr {
        ino: INodeNo(number),
        size: attr.size,
        blocks: attr.size.div_ceil(512),
        atime: time,
        mtime: time,
        ctime: time,
        crtime: SystemTime::UNIX_EPOCH,
        kind: kind_of(attr.kind),
        // no set-id bit reaches the view
        perm: u16::try_from(attr.mode & 0o777).unwrap_or(0),
        nlink: 1,
        uid: owner.0,
        gid: owner.1,
        rdev: 0,
        blksize: 4096,
        flags: 0,
    }
}

impl<R: Rule + 'static> Served<R> {
    fn run(&self, work: impl Future<Output = ()> + Send + 'static) {
        self.pool
            .spawn("private-view-request", work)
            .detach("ends with its answer to the kernel");
    }

    fn path(&self, number: INodeNo) -> Option<PathBuf> {
        saman::lock(&self.known).inodes.path(number.0)
    }

    fn held(&self, handle: FileHandle) -> Option<Held> {
        saman::lock(&self.known).open.get(&handle.0).cloned()
    }
}

impl<R: Rule + 'static> Filesystem for Served<R> {
    fn lookup(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
        self.counts.add(0);
        let Some(parent) = self.path(parent) else {
            return reply.error(Errno::ENOENT);
        };
        let rel = parent.join(name);
        let (view, known, owner) = (self.view.clone(), self.known.clone(), self.owner);
        self.run(async move {
            match view.attr(&rel).await {
                Ok(attr) => {
                    let number = {
                        let mut known = saman::lock(&known);
                        let number = known.inodes.told(&rel);
                        known.inodes.say(number, attr);
                        number
                    };
                    reply.entry(
                        &kept_for(attr.kind),
                        &file_attr(number, attr, owner),
                        Generation(0),
                    );
                }
                Err(why) => reply.error(errno(why)),
            }
        });
    }

    fn forget(&self, _req: &Request, ino: INodeNo, nlookup: u64) {
        saman::lock(&self.known).inodes.forget(ino.0, nlookup);
    }

    fn getattr(&self, _req: &Request, ino: INodeNo, _fh: Option<FileHandle>, reply: ReplyAttr) {
        self.counts.add(1);
        let Some(rel) = self.path(ino) else {
            return reply.error(Errno::ENOENT);
        };
        let (view, known, owner) = (self.view.clone(), self.known.clone(), self.owner);
        self.run(async move {
            match view.attr(&rel).await {
                Ok(attr) => {
                    saman::lock(&known).inodes.say(ino.0, attr);
                    reply.attr(&kept_for(attr.kind), &file_attr(ino.0, attr, owner));
                }
                Err(why) => reply.error(errno(why)),
            }
        });
    }

    fn readlink(&self, _req: &Request, ino: INodeNo, reply: ReplyData) {
        let Some(rel) = self.path(ino) else {
            return reply.error(Errno::ENOENT);
        };
        let view = self.view.clone();
        self.run(async move {
            match view.link(&rel).await {
                Ok(to) => reply.data(to.as_os_str().as_encoded_bytes()),
                Err(why) => reply.error(errno(why)),
            }
        });
    }

    fn open(
        &self,
        _req: &Request,
        ino: INodeNo,
        _flags: OpenFlags,
        _kill_suid_gid: bool,
        reply: ReplyOpen,
    ) {
        self.counts.add(2);
        let Some(rel) = self.path(ino) else {
            return reply.error(Errno::ENOENT);
        };
        let (view, known) = (self.view.clone(), self.known.clone());
        let notify = self.notify.clone();
        self.run(async move {
            match view.open(&rel).await {
                Ok(opened) => {
                    let outdated = saman::lock(&known).inodes.outdated(ino.0, opened.attr());
                    // Before the answer, so the program's first read asks the size again. It cannot lock against this
                    // open: with a negative offset the kernel only marks the attributes of the inode as old
                    // (fs/fuse/inode.c, fuse_reverse_inval_inode: no page lock and no inode lock; the pages and the
                    // names, inval_entry, are what libfuse warns of). Nothing kept is an error here, and fine.
                    if outdated
                        && let Some(notify) = notify.get()
                        && let Err(e) = notify.inval_inode(ino, -1, 0)
                    {
                        tracing::debug!("private view: nothing to drop: {e}");
                    }
                    let handle = saman::lock(&known).hold(Held::File(ino.0, Arc::new(opened)));
                    // no flag: the text of the last open is dropped, and a program may map the file
                    // a close asks nothing: the view has nothing to write
                    reply.opened(handle, FopenFlags::FOPEN_NOFLUSH);
                }
                Err(why) => reply.error(errno(why)),
            }
        });
    }

    fn read(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        size: u32,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyData,
    ) {
        self.counts.add(3);
        let Some(Held::File(_, opened)) = self.held(fh) else {
            return reply.error(Errno::EBADF);
        };
        let view = self.view.clone();
        self.run(async move {
            match view.read(&opened, offset, size as usize).await {
                Ok(text) => reply.data(&text),
                Err(why) => reply.error(errno(why)),
            }
        });
    }

    fn release(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        _flush: bool,
        reply: ReplyEmpty,
    ) {
        self.counts.add(4);
        saman::lock(&self.known).open.remove(&fh.0);
        reply.ok();
    }

    fn opendir(&self, _req: &Request, ino: INodeNo, _flags: OpenFlags, reply: ReplyOpen) {
        let Some(rel) = self.path(ino) else {
            return reply.error(Errno::ENOENT);
        };
        let (view, known) = (self.view.clone(), self.known.clone());
        self.run(async move {
            match view.list(&rel).await {
                Ok(names) => {
                    let handle = saman::lock(&known).hold(Held::Folder(Arc::new(names)));
                    reply.opened(handle, FopenFlags::empty());
                }
                Err(why) => reply.error(errno(why)),
            }
        });
    }

    fn readdir(
        &self,
        _req: &Request,
        ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        mut reply: ReplyDirectory,
    ) {
        self.counts.add(5);
        let Some(Held::Folder(names)) = self.held(fh) else {
            return reply.error(Errno::EBADF);
        };
        // a name that no lookup asked for has no number yet: any number but none
        let unknown = INodeNo(u64::from(u32::MAX));
        let dots = [".", ".."].map(|d| (OsStr::new(d), Entry::Dir));
        let all = dots
            .into_iter()
            .chain(names.iter().map(|(name, kind)| (name.as_os_str(), *kind)));
        let skip = usize::try_from(offset).unwrap_or(usize::MAX);
        for (at, (name, kind)) in all.enumerate().skip(skip) {
            let number = if at == 0 { ino } else { unknown };
            if reply.add(number, at as u64 + 1, kind_of(kind), name) {
                break;
            }
        }
        reply.ok();
    }

    fn releasedir(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        _flags: OpenFlags,
        reply: ReplyEmpty,
    ) {
        saman::lock(&self.known).open.remove(&fh.0);
        reply.ok();
    }
}

/// A view that is mounted. Dropping it unmounts it.
pub struct Mounted {
    known: Arc<Mutex<Known>>,
    notify: Notifier,
    counts: Arc<Counts>,
    _session: BackgroundSession,
}

impl Mounted {
    /// How often the kernel asked each kind of request since the mount (a measurement's).
    pub fn counts(&self) -> [(&'static str, u64); 6] {
        std::array::from_fn(|i| (COUNTED[i], self.counts.0[i].load(Ordering::Relaxed)))
    }

    /// The rule can answer otherwise now: what the kernel holds of each open file is dropped, so its next read asks.
    pub fn rejudge(&self) {
        let numbers: Vec<u64> = saman::lock(&self.known)
            .open
            .values()
            .filter_map(|held| match held {
                Held::File(number, _) => Some(*number),
                Held::Folder(_) => None,
            })
            .collect();
        for number in numbers {
            // an inode of which the kernel holds nothing is an error here, and nothing to do
            if let Err(e) = self.notify.inval_inode(INodeNo(number), 0, 0) {
                tracing::debug!("private view: nothing to drop: {e}");
            }
        }
    }
}

/// Mounts VIEW read-only on the folder AT. The requests run on POOL.
pub fn mount<R: Rule + 'static>(
    view: View<R>,
    at: &Path,
    pool: saman::Handle,
) -> std::io::Result<Mounted> {
    let known = Arc::new(Mutex::new(Known {
        inodes: Inodes::new(),
        open: BTreeMap::new(),
        next_handle: 0,
    }));
    let counts = Arc::new(Counts::default());
    let notify = Arc::new(OnceLock::new());
    let served = Served {
        notify: notify.clone(),
        view: Arc::new(view),
        known: known.clone(),
        pool,
        counts: counts.clone(),
        owner: (
            rustix::process::getuid().as_raw(),
            rustix::process::getgid().as_raw(),
        ),
    };
    let mut config = Config::default();
    config.mount_options = vec![
        MountOption::RO,
        MountOption::NoSuid,
        MountOption::NoDev,
        MountOption::DefaultPermissions,
        MountOption::FSName("drgnx-private".to_owned()),
    ];
    config.n_threads = Some(READERS);
    config.clone_fd = true;
    let session = fuser::spawn_mount(served, at, &config)?;
    // no program can have looked at a file of a folder whose mount has not returned
    notify.get_or_init(|| session.notifier());
    Ok(Mounted {
        known,
        notify: session.notifier(),
        counts,
        _session: session,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_lives_as_long_as_the_kernel_knows_it() {
        let mut inodes = Inodes::new();
        let a = inodes.told(Path::new("a"));
        assert_eq!(inodes.told(Path::new("a")), a);
        inodes.forget(a, 1);
        assert_eq!(inodes.path(a), Some(PathBuf::from("a")));
        inodes.forget(a, 1);
        assert_eq!(inodes.path(a), None);
        assert_ne!(inodes.told(Path::new("a")), a, "a number is not used again");
        inodes.forget(INodeNo::ROOT.0, 9);
        assert_eq!(inodes.path(INodeNo::ROOT.0), Some(PathBuf::new()));
    }
}
