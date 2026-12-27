//! The mapped original a rope's leaves borrow from, with the hazards of a mapped file turned into errors:
//! - **Truncation under the mapping:** a read past the new end raises SIGBUS. A process-wide handler checks whether the
//!   faulting address lies in one of our mappings; if so it maps a zero page over that page (MAP_FIXED, anonymous),
//!   marks the mapping poisoned and returns, so the read finishes on zeros. Every read goes through
//!   [`Original::read`], which checks the poison flag afterwards and returns a `Conflict`. Faults anywhere else go on to
//!   the previous handler (Rust's stack-overflow guard) or the default action.
//! - **Rewrite in place:** a MAP_PRIVATE page we never wrote shows the new bytes. On Linux an inotify watch
//!   (`IN_MODIFY`, a subscriber of the process's one instance, `eitri::watch`) on the file is read (`Watch::sync`, no
//!   wait) before and after every read: the kernel queues the event inside the writer's `write(2)`, so a read that
//!   starts after the write returns sees it. Elsewhere the file's length and
//!   modification time are compared with the ones at open. The original is then stale and every read is a `Conflict`.
//!   A view of a file that only reads ([`Original::open_growing`]) is not stale when the file is only longer: a log
//!   grows all the time, and the bytes up to the length at open are shown.
//! - **Save over its own mapping:** a save writes a temporary file and renames it; the mapping keeps the old inode.
//!
//! The file is opened through eitri (a link in the path is refused); the map is `memmap2`'s.

use std::fs::File;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use memmap2::Mmap;

const TRUNCATED: &str = "the file changed under the editor (truncated)";
const STALE: &str = "the file was modified on disk; the text is stale";

const SLOTS: usize = 64;

/// One mapping the SIGBUS handler knows: its address range and whether a fault hit it.
struct Slot {
    start: AtomicUsize,
    end: AtomicUsize,
    poisoned: AtomicBool,
}

impl Slot {
    const fn new() -> Slot {
        Slot {
            start: AtomicUsize::new(0),
            end: AtomicUsize::new(0),
            poisoned: AtomicBool::new(false),
        }
    }
}

static REGISTRY: [Slot; SLOTS] = [const { Slot::new() }; SLOTS];
/// Whether the handler was installed: set once, by the first call of [`install_guard`], and the answer of every call.
static INSTALL: OnceLock<bool> = OnceLock::new();
/// The system's page size; 0 until the guard is installed (no file is mapped before that).
static PAGE: AtomicUsize = AtomicUsize::new(0);
static mut PREVIOUS: std::mem::MaybeUninit<libc::sigaction> = std::mem::MaybeUninit::uninit();

#[cfg(target_os = "linux")]
unsafe fn fault_addr(info: *mut libc::siginfo_t) -> usize {
    unsafe { (*info).si_addr() as usize }
}

#[cfg(not(target_os = "linux"))]
unsafe fn fault_addr(info: *mut libc::siginfo_t) -> usize {
    unsafe { (*info).si_addr as usize }
}

/// Where this thread's `errno` is.
#[cfg(target_os = "linux")]
unsafe fn errno_ptr() -> *mut libc::c_int {
    unsafe { libc::__errno_location() }
}

/// Where this thread's `errno` is.
#[cfg(not(target_os = "linux"))]
unsafe fn errno_ptr() -> *mut libc::c_int {
    unsafe { libc::__error() }
}

extern "C" fn on_sigbus(sig: libc::c_int, info: *mut libc::siginfo_t, ctx: *mut libc::c_void) {
    // async-signal-safe: atomics, mmap(2), and the previous handler. `mmap` can change `errno`, and the faulting code may
    // read it after the handler returns (signal-safety(7)), so it is kept and put back.
    // SAFETY: the pointer is this thread's own `errno`.
    let saved_errno = unsafe { *errno_ptr() };
    let addr = unsafe { fault_addr(info) };
    for slot in REGISTRY.iter() {
        let (s, e) = (
            slot.start.load(Ordering::Acquire),
            slot.end.load(Ordering::Acquire),
        );
        if s != 0 && addr >= s && addr < e {
            let page = page_of(addr, page_size());
            let p = unsafe {
                libc::mmap(
                    page as *mut libc::c_void,
                    page_size(),
                    libc::PROT_READ,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED,
                    -1,
                    0,
                )
            };
            if p != libc::MAP_FAILED {
                slot.poisoned.store(true, Ordering::Release);
                // SAFETY: as above.
                unsafe { *errno_ptr() = saved_errno };
                return;
            }
        }
    }
    // not ours: the previous disposition
    unsafe {
        let prev = &*std::ptr::addr_of!(PREVIOUS).cast::<libc::sigaction>();
        if prev.sa_sigaction == libc::SIG_DFL || prev.sa_sigaction == libc::SIG_IGN {
            libc::signal(sig, libc::SIG_DFL);
            return; // the fault repeats and kills the process with the default action
        }
        if prev.sa_flags & libc::SA_SIGINFO != 0 {
            let f: extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut libc::c_void) =
                std::mem::transmute(prev.sa_sigaction);
            f(sig, info, ctx);
        } else {
            let f: extern "C" fn(libc::c_int) = std::mem::transmute(prev.sa_sigaction);
            f(sig);
        }
    }
}

/// The start of the page of size `page` (a power of two) that holds `addr`.
fn page_of(addr: usize, page: usize) -> usize {
    addr & !(page - 1)
}

/// The system's page size: read once by [`install_guard`] before the handler is installed (4 KiB on x86-64, 16 KiB on
/// Apple silicon, 4, 16 or 64 KiB on arm64 Linux). The handler reads the atomic; it calls no function that may allocate.
fn page_size() -> usize {
    PAGE.load(Ordering::Relaxed)
}

/// Installs the SIGBUS handler once. Every caller gets the outcome of that one install: a failure is returned to each of
/// them, so no file is mapped with no guard.
fn install_guard() -> villa::Result<()> {
    let ok = *INSTALL.get_or_init(|| {
        // SAFETY: `sysconf` and `sigaction` are plain calls; `PREVIOUS` is written here once, before the handler can run.
        unsafe {
            let page = libc::sysconf(libc::_SC_PAGESIZE);
            if page <= 0 {
                return false;
            }
            PAGE.store(page as usize, Ordering::Relaxed);
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_sigbus as *const () as usize;
            sa.sa_flags = libc::SA_SIGINFO | libc::SA_NODEFER;
            libc::sigemptyset(&mut sa.sa_mask);
            let prev = std::ptr::addr_of_mut!(PREVIOUS).cast::<libc::sigaction>();
            libc::sigaction(libc::SIGBUS, &sa, prev) == 0
        }
    });
    if !ok {
        return Err(villa::Error::io(
            "the text cannot guard a mapped file against truncation",
        ));
    }
    Ok(())
}

/// How a change of the file on disk is seen.
enum Watch {
    /// A subscriber of the process's one inotify instance (`eitri::watch`).
    #[cfg(target_os = "linux")]
    Os(eitri::watch::Watch),
    #[cfg(not(target_os = "linux"))]
    Stat {
        len: u64,
        mtime: Option<std::time::SystemTime>,
    },
}

/// A read-only, privately mapped file.
pub struct Original {
    map: Option<Mmap>,
    len: usize,
    slot: Option<usize>,
    watch: Watch,
    stale: AtomicBool,
    path: PathBuf,
    /// For the file's length now, and for the stat comparison where there is no inotify.
    file: File,
    /// A longer file is not a changed one.
    grows: bool,
    /// For a file that may grow: the last bytes it had when it was mapped. A file that was cut and written again does
    /// not hold them at the same place.
    tail: Vec<u8>,
}

/// How many of the last bytes show that a longer file is the old one with more added.
const TAIL: usize = 64;

/// The bytes of FILE before byte END, at most [`TAIL`] of them; none when the file does not hold them.
fn tail_at(file: &File, end: usize) -> Option<Vec<u8>> {
    let mut bytes = vec![0; end.min(TAIL)];
    let from = (end - bytes.len()) as u64;
    std::os::unix::fs::FileExt::read_exact_at(file, &mut bytes, from).ok()?;
    Some(bytes)
}

impl Original {
    /// [`Original::open`] for a view that only reads: what is added to the file later is accepted.
    pub fn open_growing(b: &saman::Blocking, path: &Path) -> villa::Result<Original> {
        let mut orig = Original::open(b, path)?;
        orig.grows = true;
        // a file that changed since it was mapped has no tail to compare, and a later change then makes it stale
        orig.tail = tail_at(&orig.file, orig.len).unwrap_or_default();
        Ok(orig)
    }

    /// Maps the regular file at the absolute path `path`.
    pub fn open(b: &saman::Blocking, path: &Path) -> villa::Result<Original> {
        install_guard()?;
        let file = eitri::open_read(b, path)?;
        let len = file.metadata()?.len() as usize;
        let map = if len == 0 {
            None
        } else {
            // SAFETY: the map is private and read-only; a truncation under it ends in the SIGBUS guard above.
            Some(unsafe { Mmap::map(&file) }?)
        };
        let watch = Self::watch_of(path, &file)?;
        let mut slot = None;
        if let Some(m) = &map {
            let ptr = m.as_ptr() as usize;
            let map_len = len.div_ceil(page_size()) * page_size();
            for (i, s) in REGISTRY.iter().enumerate() {
                if s.start
                    .compare_exchange(0, usize::MAX, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    s.poisoned.store(false, Ordering::Release);
                    s.end.store(ptr + map_len, Ordering::Release);
                    s.start.store(ptr, Ordering::Release);
                    slot = Some(i);
                    break;
                }
            }
            if slot.is_none() {
                return Err(villa::Error::unavailable(
                    "too many mapped files are open at once",
                ));
            }
        }
        Ok(Original {
            map,
            len,
            slot,
            watch,
            stale: AtomicBool::new(false),
            path: path.into(),
            file,
            grows: false,
            tail: Vec::new(),
        })
    }

    #[cfg(target_os = "linux")]
    fn watch_of(path: &Path, _file: &File) -> villa::Result<Watch> {
        // no function to run: the watch only notes that an event came (`Watch::heard`)
        let watch = eitri::watch::watch_with(
            eitri::watch::Spec {
                path: path.to_path_buf(),
                kinds: eitri::watch::Kinds::MODIFY,
                recursive: false,
            },
            |_| {},
        )?;
        Ok(Watch::Os(watch))
    }

    #[cfg(not(target_os = "linux"))]
    fn watch_of(_path: &Path, file: &File) -> villa::Result<Watch> {
        let m = file.metadata()?;
        Ok(Watch::Stat {
            len: m.len(),
            mtime: m.modified().ok(),
        })
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether the file has been modified on disk since it was mapped.
    pub fn is_stale(&self) -> bool {
        if self.stale.load(Ordering::Acquire) {
            return true;
        }
        let changed = match &self.watch {
            #[cfg(target_os = "linux")]
            Watch::Os(watch) => {
                // the events the kernel queued before this call are taken now: a read that starts after a write
                // returned sees it
                watch.sync();
                watch.heard()
            }
            #[cfg(not(target_os = "linux"))]
            Watch::Stat { len, mtime } => self
                .file
                .metadata()
                .map(|m| m.len() != *len || m.modified().ok() != *mtime)
                .unwrap_or(true),
        };
        // the file only grew: it still holds, at the old end, what it held there
        if changed && self.grows && tail_at(&self.file, self.len).is_some_and(|t| t == self.tail) {
            return false;
        }
        if changed {
            self.stale.store(true, Ordering::Release);
        }
        changed
    }

    pub fn is_poisoned(&self) -> bool {
        self.slot
            .is_some_and(|s| REGISTRY[s].poisoned.load(Ordering::Acquire))
    }

    /// `Conflict` when the file was truncated under the mapping or modified on disk.
    pub fn check(&self) -> villa::Result<()> {
        if self.is_poisoned() {
            return Err(villa::Error::conflict(TRUNCATED));
        }
        if self.is_stale() {
            return Err(villa::Error::conflict(STALE));
        }
        Ok(())
    }

    /// Runs `f` over the mapped bytes of `range`, then turns a caught SIGBUS or a modification into an error.
    pub fn read<R>(&self, range: Range<usize>, f: impl FnOnce(&[u8]) -> R) -> villa::Result<R> {
        self.check()?;
        let r = f(self.slice_unchecked(range));
        self.check()?;
        Ok(r)
    }

    /// Gives back the memory of the pages that lie whole in `range`: they are read from the file again when they are
    /// asked for. An index of a huge file reads every byte once, and this keeps the file out of the process's memory.
    pub fn release(&self, range: Range<usize>) {
        #[cfg(unix)]
        if let Some(m) = &self.map {
            let page = page_size();
            let (from, to) = (range.start.div_ceil(page) * page, range.end / page * page);
            if from < to {
                // SAFETY: the map is private, read-only and of a file: no page of it holds anything of its own, so a
                // page that is dropped reads the same file again.
                let done = unsafe {
                    m.unchecked_advise_range(memmap2::UncheckedAdvice::DontNeed, from, to - from)
                };
                // an advice the kernel does not take costs memory only
                drop(done);
            }
        }
    }

    /// The mapped bytes without the checks. Only for code that checks afterwards (summaries computed inside the
    /// tree), so that a SIGBUS there still ends in an error from the next [`Original::check`].
    pub fn slice_unchecked(&self, range: Range<usize>) -> &[u8] {
        assert!(range.end <= self.len);
        match &self.map {
            Some(m) => &m[range],
            None => &[],
        }
    }
}

impl Drop for Original {
    fn drop(&mut self) {
        if let Some(s) = self.slot {
            let s = &REGISTRY[s];
            s.start.store(0, Ordering::Release);
            s.end.store(0, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The handler zeroes the page the system has, not a 4 KiB one (16 KiB on Apple silicon, up to 64 KiB on arm64 Linux),
    /// and every caller of the install gets its outcome.
    #[test]
    fn the_guard_uses_the_system_page_size_and_every_caller_gets_the_install_outcome() {
        install_guard().expect("the first call installs");
        install_guard().expect("a later call gets the same outcome");
        // SAFETY: `sysconf` reads a constant of the system.
        let os =
            usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).expect("a page size");
        assert_eq!(page_size(), os);
        assert!(page_size().is_power_of_two());
    }

    /// The page the handler remaps is worked out from the page size as a value, so a 16 KiB (Apple silicon) and a 64 KiB
    /// (arm64 Linux) page are proven on any host.
    #[test]
    fn the_page_of_an_address_follows_the_page_size() {
        assert_eq!(page_of(0x1_2345, 4096), 0x1_2000);
        assert_eq!(page_of(0x1_2345, 16 * 1024), 0x1_0000);
        assert_eq!(page_of(0x2_7fff, 16 * 1024), 0x2_4000);
        assert_eq!(page_of(0x2_7fff, 64 * 1024), 0x2_0000);
        assert_eq!(
            page_of(0x3_0000, 64 * 1024),
            0x3_0000,
            "an address at a page start"
        );
    }
}
