//! The memory of this process: what its allocator keeps after it was freed, what the process has, and the large owners
//! by name. The hub, the runners' service and the search service are long-lived processes with many threads; glibc gives
//! each thread group an arena of its own and keeps what is freed in it, so at 20,000 vectors a search held 147 MiB where
//! 40 MiB were in use (measured 2026-12-25; with two arenas 96 MiB, and the index and a question took the same time).
//! Three answers, all only of the glibc allocator: [`limit_arenas`] once, at a process's start, [`trim`] at an event
//! that freed much (a pass or a merge that ended, a project that closed), and [`trim_if_grown`] at the end of each call
//! that a service answers. Where there is no such allocator they say [`villa::Kind::Unavailable`].
//!
//! The report: [`usage`] is the process's own numbers, and each large owner says its bytes through [`Owners`]. The
//! allocator cannot say who asked for a byte, so what no owner names stays visible as the rest.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// The arenas of a long-lived process of the hub.
pub const ARENAS: i32 = 2;

/// The allocator makes at most [`ARENAS`] arenas from now on. Call it before the process has threads: an arena that a
/// thread already has stays.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn limit_arenas() -> villa::Result<()> {
    // SAFETY: it sets a number of the allocator's own.
    match unsafe { libc::mallopt(libc::M_ARENA_MAX, ARENAS) } {
        0 => Err(villa::Error::unavailable(
            "the allocator did not take a limit of arenas",
        )),
        _ => Ok(()),
    }
}

/// A process has grown by this much, past what its last trim left, before [`trim_if_grown`] trims again: less than this
/// is not worth holding every thread for.
pub const GROWN: u64 = 64 << 20;

/// The private memory that the last [`trim_if_grown`] left (or the least seen since).
static LEFT: AtomicU64 = AtomicU64::new(0);

/// What the allocator held free after the last [`trim_if_grown`] (or the least seen since): it counts the pages that a
/// trim gave back too, so only its growth says that there are new ones.
static FREE_LEFT: AtomicU64 = AtomicU64::new(0);

/// Whether a process of PRIVATE bytes, of which LEFT were left by its last trim, has grown enough to trim again.
fn grown(private: u64, left: u64) -> bool {
    private >= left.saturating_add(GROWN)
}

/// [`trim`] when the private memory, or what the allocator holds free, grew by [`GROWN`] since the last one: what a
/// long-lived process calls at the end of each of its works. The free memory counts by itself, as a work that ends may
/// free what an earlier trim found in use, with no growth after it. A small work costs two reads. Whether it trimmed.
pub fn trim_if_grown(b: &saman::Blocking) -> villa::Result<bool> {
    let private = own(b)?.private;
    let free = || allocator().map_or(0, |(_, free)| free);
    let now_free = free();
    if !grown(private, LEFT.load(Ordering::Relaxed))
        && !grown(now_free, FREE_LEFT.load(Ordering::Relaxed))
    {
        LEFT.fetch_min(private, Ordering::Relaxed);
        FREE_LEFT.fetch_min(now_free, Ordering::Relaxed);
        return Ok(false);
    }
    trim()?;
    LEFT.store(own(b)?.private, Ordering::Relaxed);
    FREE_LEFT.store(free(), Ordering::Relaxed);
    Ok(true)
}
/// The trims of this process so far.
static TRIMS: AtomicU64 = AtomicU64::new(0);

/// How many times this process gave its free pages back ([`trim`]).
#[must_use]
pub fn trims() -> u64 {
    TRIMS.load(Ordering::Relaxed)
}

/// The free pages of every arena go back to the system. It holds each arena's lock in turn: about 10 ms at 150 MiB, so
/// call it on a thread that may block.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn trim() -> villa::Result<()> {
    // SAFETY: it only gives free pages back.
    unsafe { libc::malloc_trim(0) };
    TRIMS.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn not_here() -> villa::Error {
    villa::Error::unavailable("this system's allocator has no such call")
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn limit_arenas() -> villa::Result<()> {
    Err(not_here())
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn trim() -> villa::Result<()> {
    Err(not_here())
}

/// The memory of this process, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    /// What is the process's own: its anonymous memory in RAM and in swap.
    pub private: u64,
    /// The part of `private` that is in swap.
    pub swap: u64,
    /// The most that was resident at one time.
    pub peak: u64,
    /// What the allocator has given out and not got back; none where the allocator cannot say, or was not asked.
    pub in_use: Option<u64>,
    /// What the allocator holds free in its arenas, at most what it could give back: a trim does not make it smaller.
    pub free: Option<u64>,
}

/// The numbers of the status text of a process (`/proc/PID/status`); `in_use` is none.
fn of_status(status: &str) -> Usage {
    // `VmSwap:\t      50 kB`
    let bytes = |key: &str| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(key)?.strip_prefix(':'))
            .and_then(|rest| rest.trim().strip_suffix("kB")?.trim().parse::<u64>().ok())
            .map_or(0, |kib| kib * 1024)
    };
    let swap = bytes("VmSwap");
    Usage {
        private: bytes("RssAnon") + swap,
        swap,
        peak: bytes("VmHWM"),
        in_use: None,
        free: None,
    }
}

/// What the allocator has given out (the bytes in its arenas and the blocks it mapped alone), and what it holds free.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn allocator() -> Option<(u64, u64)> {
    // SAFETY: it only reads the allocator's own numbers, under its own locks.
    let m = unsafe { libc::mallinfo2() };
    Some(((m.uordblks + m.hblkhd) as u64, m.fordblks as u64))
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn allocator() -> Option<(u64, u64)> {
    None
}

/// The memory of this process now, without a question to the allocator (`in_use` and `free` are none).
pub fn own(b: &saman::Blocking) -> villa::Result<Usage> {
    // by the pid: `self` is a link, and `eitri` follows none
    let own = format!("/proc/{}/status", std::process::id());
    let status = eitri::read_string(b, std::path::Path::new(&own), 1 << 20)?;
    Ok(of_status(&status))
}

/// [`own`] with what the allocator says. It takes the lock of each arena, so call it on a thread that may block.
pub fn usage(b: &saman::Blocking) -> villa::Result<Usage> {
    let said = allocator();
    Ok(Usage {
        in_use: said.map(|(used, _)| used),
        free: said.map(|(_, free)| free),
        ..own(b)?
    })
}

type Count = Arc<dyn Fn() -> Option<u64> + Send + Sync>;

/// Each owner of the list with the number that takes it off.
type List = Arc<Mutex<Vec<(u64, &'static str, Count)>>>;

/// The list of the large owners of memory of a process. The process makes one and hands it to who owns much.
#[derive(Clone, Default)]
pub struct Owners {
    list: List,
    next: Arc<AtomicU64>,
}

/// An owner of memory on a list; it leaves the list when this drops.
pub struct Owner {
    list: List,
    id: u64,
}

impl Drop for Owner {
    fn drop(&mut self) {
        saman::lock(&self.list).retain(|o| o.0 != self.id);
    }
}

impl Owners {
    /// COUNT says the bytes of NAME, and runs only when somebody asks; none: its lock is busy.
    pub fn owner(
        &self,
        name: &'static str,
        count: impl Fn() -> Option<u64> + Send + Sync + 'static,
    ) -> Owner {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        saman::lock(&self.list).push((id, name, Arc::new(count)));
        Owner {
            list: self.list.clone(),
            id,
        }
    }

    /// The owners on the list, each with its bytes now.
    pub fn counted(&self) -> Vec<(&'static str, Option<u64>)> {
        // counted with the list free: a count may wait, and another may join or leave meanwhile
        let all: Vec<(&'static str, Count)> = saman::lock(&self.list)
            .iter()
            .map(|(_, name, count)| (*name, Arc::clone(count)))
            .collect();
        all.into_iter()
            .map(|(name, count)| (name, count()))
            .collect()
    }
}

/// The bytes of one kind of thing that a process holds: a count that each holder of bytes adds to ([`Tally::hold`]) and
/// takes back when it drops. An owner reads it with no lock.
pub struct Tally(AtomicU64);

impl Tally {
    #[must_use]
    pub const fn new() -> Tally {
        Tally(AtomicU64::new(0))
    }

    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }

    /// BYTES more, until the [`Held`] drops.
    #[must_use]
    pub fn hold(&'static self, bytes: usize) -> Held {
        let bytes = bytes as u64;
        self.0.fetch_add(bytes, Ordering::Relaxed);
        Held { of: self, bytes }
    }
}

impl Default for Tally {
    fn default() -> Tally {
        Tally::new()
    }
}

/// Bytes that a [`Tally`] counts while this lives.
pub struct Held {
    of: &'static Tally,
    bytes: u64,
}

impl Held {
    /// The holder has BYTES now.
    pub fn resize(&mut self, bytes: usize) {
        let bytes = bytes as u64;
        self.of.0.fetch_add(bytes, Ordering::Relaxed);
        self.of.0.fetch_sub(self.bytes, Ordering::Relaxed);
        self.bytes = bytes;
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.of.0.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

impl std::fmt::Debug for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Held({})", self.bytes)
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (D): a status text and this process's own allocator; no clock, no wait.
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    const MIB: u64 = 1 << 20;

    #[test]
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    fn the_allocator_of_this_system_takes_both_calls() {
        limit_arenas().unwrap();
        trim().unwrap();
    }

    #[test]
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    fn a_system_without_the_calls_says_so() {
        for r in [limit_arenas(), trim()] {
            assert_eq!(r.unwrap_err().kind(), villa::Kind::Unavailable);
        }
    }

    #[test]
    fn private_adds_the_swap_of_a_status_text() {
        let u = of_status(
            "Name:\tx\nVmHWM:\t     300 kB\nRssAnon:\t     100 kB\nRssFile:\t 7 kB\nVmSwap:\t      50 kB\n",
        );
        assert_eq!((u.private, u.swap, u.peak), (153_600, 51_200, 307_200));
        assert_eq!(u.in_use, None);
    }

    #[test]
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    fn a_block_of_64_mib_is_in_private_and_in_use() {
        saman::entry(|b| {
            let now = || {
                let u = usage(b).unwrap();
                (u.private, u.in_use.unwrap())
            };
            let near = |got: u64, want: u64| got.abs_diff(want) <= 4 * MIB;
            let before = now();
            let block = std::hint::black_box(vec![7u8; 64 * MIB as usize]);
            let with = now();
            assert!(near(with.0, before.0 + 64 * MIB), "{before:?} {with:?}");
            assert!(near(with.1, before.1 + 64 * MIB), "{before:?} {with:?}");
            drop(block);
            trim().unwrap();
            let after = now();
            assert!(near(after.0, before.0), "{before:?} {after:?}");
            assert!(near(after.1, before.1), "{before:?} {after:?}");
        })
        .unwrap();
    }

    #[test]
    fn an_owner_counts_only_when_asked_and_goes_when_dropped() {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&calls);
        let list = Owners::default();
        let held = list.owner("test owner", move || {
            seen.fetch_add(1, Ordering::SeqCst);
            Some(5)
        });
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(list.counted(), [("test owner", Some(5))]);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        drop(held);
        assert_eq!(list.counted(), []);
    }

    #[test]
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    fn a_process_that_grew_much_gives_its_free_pages_back_once() {
        saman::entry(|b| {
            let start = own(b).unwrap().private;
            LEFT.store(start, Ordering::Relaxed);
            // small blocks, so they come from an arena; every 64th stays, so the free pages are holes
            let mut blocks: Vec<Vec<u8>> = (0..200_000).map(|_| vec![7u8; 1024]).collect();
            let kept: Vec<Vec<u8>> = blocks.iter_mut().step_by(64).map(std::mem::take).collect();
            drop(blocks);
            let grown = own(b).unwrap().private;
            assert!(grown >= start + GROWN, "{start} {grown}");
            assert!(trim_if_grown(b).unwrap());
            let left = own(b).unwrap().private;
            assert!(left < start + GROWN / 2, "{start} {grown} {left}");
            assert!(!trim_if_grown(b).unwrap(), "nothing grew since");
            drop(std::hint::black_box(kept));
        })
        .unwrap();
    }

    // Proves: memory that is freed after a trim found it in use is given back, with no growth of the process.
    #[test]
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    fn memory_freed_after_a_trim_is_given_back_without_growth() {
        saman::entry(|b| {
            let mut blocks: Vec<Vec<u8>> = (0..200_000).map(|_| vec![7u8; 1024]).collect();
            let kept: Vec<Vec<u8>> = blocks.iter_mut().step_by(64).map(std::mem::take).collect();
            trim_if_grown(b).unwrap();
            let held = own(b).unwrap().private;
            drop(blocks);
            assert!(trim_if_grown(b).unwrap(), "the freed memory counts");
            let left = own(b).unwrap().private;
            assert!(left + GROWN < held, "{held} {left}");
            assert!(!trim_if_grown(b).unwrap(), "nothing freed since");
            drop(std::hint::black_box(kept));
        })
        .unwrap();
    }

    #[test]
    #[cfg(all(target_os = "linux", not(target_env = "gnu")))]
    fn another_allocator_gives_no_in_use() {
        saman::entry(|b| assert_eq!(usage(b).unwrap().in_use, None)).unwrap();
    }
}
