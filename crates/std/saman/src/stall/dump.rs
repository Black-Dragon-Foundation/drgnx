//! Where each named task waits: every task tells it itself, at one poll that the dump asks for.
//!
//! tokio's own dump (`runtime::Handle::dump`) stops all the workers at a barrier, and its frame walk takes the one lock of
//! the `backtrace` crate on a worker. The same lock is held for seconds while a dump turns addresses into names, so the
//! diagnosis of a stall was a stall. This dump stops nobody:
//!
//! 1. Each [`super::Named`] task has an [`Entry`] here, with the waker of its last poll.
//! 2. The dump has the unwind tables read into memory by a thread of its own ([`Tables`]).
//! 3. The dump puts its question into each entry and wakes the task once.
//! 4. At that poll the task first runs its future under tokio's `trace_with`: each of tokio's waits that the future reaches
//!    calls [`walk`]'s closure, which stores raw return addresses. Then it runs the future again, for real.
//! 5. The dump's own threads turn the addresses into names.
//!
//! **No lock that another thread can hold for long is taken on a worker.** The walk is `trace_unsynchronized`, which takes
//! none ([`walks_without_a_lock`]). A worker takes the lock of the task's own entry, and the lock of the list when a named
//! task is made or dropped; the dump holds each of them only to copy a few pointers.
//!
//! **No worker waits for the disk to read the unwind tables.** A walk looks each frame up in them, and they are pages of
//! the program's file: a page that is not in memory makes the thread that walks wait for the disk, and on a loaded disk each
//! worker stood still for seconds. So a task walks only when the tables were just read. When they do not come in time, the
//! task says only that it was polled. With no dump nothing is read.
//!
//! **Why the traced run has a waker that wakes nobody.** Under `trace_with` a wait of tokio's answers "pending" before it
//! keeps the waker, and tokio wakes the waker it was given so that the task runs again. The real run follows at once in the
//! same poll and gives each wait the task's waker, so that second wake is not needed: a dump costs a task one poll. (A
//! future that gives its parts wakers of its own, such as a `FuturesUnordered`, can get one more.)

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use crate::{Blocking, Serial};

/// The return addresses of one wait, the innermost first.
type Trace = Vec<usize>;

/// What a task said to a dump.
enum Said {
    /// It polled: each wait of tokio's that the poll reached.
    Waits(Vec<Trace>),
    /// It polled, and the dump asked for no walk.
    Polled,
    /// It ended before it could say.
    Ended,
}

/// A dump's question to one task. Dropped with no answer, it says that the task ended.
pub(super) struct Asked {
    task: usize,
    /// Whether the task may walk its stack: the unwind tables are in memory.
    walk: bool,
    to: Option<Sender<(usize, Said)>>,
}

impl Asked {
    fn tell(&mut self, said: Said) {
        if let Some(to) = self.to.take() {
            // a dump that gave up on this task no longer listens
            crate::delivered(to.send((self.task, said)), "a task dump");
        }
    }
}

impl Drop for Asked {
    fn drop(&mut self) {
        self.tell(Said::Ended);
    }
}

/// How a dump reaches a task.
#[derive(Default)]
struct Reach {
    /// The waker of the last poll; none before the first.
    waker: Option<Waker>,
    asked: Option<Asked>,
    ended: bool,
}

/// One named task in the list, from the time its [`super::Named`] is made until that is dropped.
pub(super) struct Entry {
    id: u64,
    name: Cow<'static, str>,
    /// The runtime and the task that poll it, from its first poll; none inside for a future that no task polls.
    on: OnceLock<Option<(tokio::runtime::Id, tokio::task::Id)>>,
    reach: Mutex<Reach>,
}

static TASKS: Mutex<BTreeMap<u64, Arc<Entry>>> = Mutex::new(BTreeMap::new());
static NEXT: AtomicU64 = AtomicU64::new(0);

/// One dump at a time: an entry holds one question.
static TURN: Serial = Serial::new();

thread_local! {
    /// Whether this thread is in the traced run of a poll: a named task inside another says nothing there (its waits are
    /// the outer one's), and answers for itself in the real run.
    static TRACING: Cell<bool> = const { Cell::new(false) };
}

/// The traced run of a poll, until it is dropped (by a panic too).
struct Tracing;

impl Tracing {
    fn start() -> Tracing {
        TRACING.set(true);
        Tracing
    }
}

impl Drop for Tracing {
    fn drop(&mut self) {
        TRACING.set(false);
    }
}

impl Entry {
    /// A named task joins the list.
    pub(super) fn join(name: Cow<'static, str>) -> Arc<Entry> {
        let entry = Arc::new(Entry {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            name,
            on: OnceLock::new(),
            reach: Mutex::default(),
        });
        crate::lock(&TASKS).insert(entry.id, entry.clone());
        entry
    }

    /// The task leaves the list. Its waker goes with it: a waker holds the task's memory.
    pub(super) fn leave(&self) {
        let listed = crate::lock(&TASKS).remove(&self.id);
        let last = std::mem::replace(
            &mut *crate::lock(&self.reach),
            Reach {
                ended: true,
                ..Reach::default()
            },
        );
        // dropped with no lock held: a question left in it is answered here
        drop((listed, last));
    }

    /// The task is polled with WAKER: the question of a dump, when one waits for this poll.
    pub(super) fn polled(&self, waker: &Waker) -> Option<Asked> {
        if TRACING.get() {
            return None;
        }
        self.on.get_or_init(|| {
            let runtime = tokio::runtime::Handle::try_current().ok()?;
            Some((runtime.id(), tokio::task::try_id()?))
        });
        let mut reach = crate::lock(&self.reach);
        if !reach.waker.as_ref().is_some_and(|w| w.will_wake(waker)) {
            reach.waker = Some(waker.clone());
        }
        reach.asked.take()
    }

    /// The question ASKED waits for the task's next poll: the waker that makes one. None for a task that was not polled yet
    /// (its first poll comes by itself) or that ended.
    fn ask(&self, asked: Asked) -> Option<Waker> {
        let mut reach = crate::lock(&self.reach);
        if reach.ended {
            return None;
        }
        reach.asked = Some(asked);
        reach.waker.clone()
    }

    /// The dump no longer waits for the task: a later poll is not traced.
    fn give_up(&self) {
        let unanswered = crate::lock(&self.reach).asked.take();
        drop(unanswered);
    }
}

/// One poll of FUT with CX that answers ASKED: the traced run, then the real one (see the module). With no walk asked, the
/// real one alone.
pub(super) fn traced_poll<F: Future>(
    mut fut: Pin<&mut F>,
    mut asked: Asked,
    cx: &mut Context<'_>,
) -> Poll<F::Output> {
    if !asked.walk {
        let polled = fut.poll(cx);
        if polled.is_pending() {
            asked.tell(Said::Polled);
        }
        return polled;
    }
    let (first, waits) = {
        let _tracing = Tracing::start();
        let mut nobody = Context::from_waker(Waker::noop());
        walk::traced(poll_of_task::<F> as *const (), || {
            poll_of_task(fut.as_mut(), &mut nobody)
        })
    };
    if first.is_ready() {
        return first;
    }
    asked.tell(Said::Waits(waits));
    fut.poll(cx)
}

/// The poll of a task's own future in the traced run. The walk ends at this function: what is below it is the dump's and
/// the runtime's.
#[inline(never)]
fn poll_of_task<F: Future>(fut: Pin<&mut F>, cx: &mut Context<'_>) -> Poll<F::Output> {
    let polled = fut.poll(cx);
    // work after the call: the compiler cannot make it a jump, which leaves no frame of this function
    std::hint::black_box(&polled);
    polled
}

/// How long a dump waits. Each bound only ends a wait for what does not come.
#[derive(Clone, Copy, Debug)]
pub struct Bounds {
    /// For the unwind tables, which are read from the disk. Without them the tasks say only that they were polled.
    pub tables: Duration,
    /// For the tasks' answers. A task whose worker is held gives none.
    pub answers: Duration,
    /// For the names of the frames. The first name can take seconds: the debug information is read from the disk.
    pub names: Duration,
}

/// The reader of the unwind tables: one thread at most, started by a dump and never by anything else. Nothing keeps "they
/// were read" for a later dump, because the kernel can drop the pages at any time: each dump has them read again, which
/// takes no disk while they are in memory.
struct Tables {
    reads: Mutex<Reads>,
    ended: Condvar,
}

struct Reads {
    /// A reader is at work.
    now: bool,
    /// How many readers came to the end of the tables.
    whole: u64,
}

static TABLES: Tables = Tables {
    reads: Mutex::new(Reads {
        now: false,
        whole: 0,
    }),
    ended: Condvar::new(),
};

impl Tables {
    /// The place of the one reader; none while another reader has it.
    fn reader(&'static self) -> Option<Reader> {
        let mut reads = crate::lock(&self.reads);
        if reads.now {
            return None;
        }
        reads.now = true;
        Some(Reader(self))
    }

    /// Whether the tables were read to their end within BOUND, by a reader of this dump or by a late one of a dump before.
    fn read(&'static self, _b: &Blocking, bound: Duration) -> bool {
        let before = crate::lock(&self.reads).whole;
        if let Some(reader) = self.reader() {
            let started = crate::spawn_thread("hub-stacks-tables", move |_b| {
                walk::read_tables();
                reader.whole();
            });
            if let Err(e) = started {
                tracing::debug!("no thread to read the unwind tables: {e}");
                return false;
            }
        }
        // the reader's end wakes this; timer: peer-may-vanish — the reader can wait for the disk
        let (reads, _) = self
            .ended
            .wait_timeout_while(crate::lock(&self.reads), bound, |reads| reads.now)
            .unwrap_or_else(PoisonError::into_inner);
        reads.whole > before
    }
}

/// The place of the one reader, free again when this is dropped (by a panic too, and when no thread could start).
struct Reader(&'static Tables);

impl Reader {
    /// It came to the end of the tables.
    fn whole(self) {
        crate::lock(&self.0.reads).whole += 1;
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        crate::lock(&self.0.reads).now = false;
        self.0.ended.notify_all();
    }
}

/// What the text says on a build with no trace.
const NOT_BUILT_IN: &str = "task dump: not built in (Linux builds carry `--cfg tokio_unstable` from .cargo/config.toml, and a RUSTFLAGS in the environment replaces it)";

/// Whether the walk of a stack takes no lock here: glibc 2.35 and later, whose `_dl_find_object` finds the unwind table of
/// an address with none (the unwinder's own lock is for tables that a program registers, and this one registers none).
pub fn walks_without_a_lock() -> bool {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // SAFETY: gnu_get_libc_version returns a static NUL-ended string.
        let text = unsafe { std::ffi::CStr::from_ptr(libc::gnu_get_libc_version()) };
        let text = text.to_string_lossy();
        let mut parts = text.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
        let (major, minor) = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
        (major, minor) >= (2, 35)
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    {
        false
    }
}

/// Every named task and where it waits, as text; see [`crate::Handle::task_dump`].
pub(crate) fn text(b: &Blocking, runtime: &tokio::runtime::Handle, bounds: Bounds) -> String {
    if !walk::BUILT_IN {
        return NOT_BUILT_IN.to_owned();
    }
    if !walks_without_a_lock() {
        return "task dump: not made (the unwinder of this libc can take a lock, which a worker must not wait for)"
            .to_owned();
    }
    let _turn = TURN.enter(b);
    let walk = TABLES.read(b, bounds.tables);
    let tasks: Vec<Arc<Entry>> = crate::lock(&TASKS).values().cloned().collect();
    let said = ask_all(b, &tasks, walk, bounds.answers);
    let alive = runtime.metrics().num_alive_tasks();

    // the tasks of this runtime that are in the list; one that was never polled does not know its runtime yet
    let mut unpolled = 0;
    let mut here = BTreeSet::new();
    for (task, said) in tasks.iter().zip(&said) {
        match task.on.get() {
            _ if matches!(said, Some(Said::Ended)) => {}
            None => unpolled += 1,
            Some(Some((on, id))) if *on == runtime.id() => {
                here.insert(id.to_string());
            }
            Some(_) => {}
        }
    }
    let unnamed = alive.saturating_sub(here.len() + unpolled);
    let mut out = format!(
        "named tasks: {}; tasks without a name: {unnamed} (counted only: this list does not show where they wait)\n",
        tasks.len()
    );

    let frames: BTreeSet<usize> = said
        .iter()
        .flatten()
        .filter_map(|s| match s {
            Said::Waits(waits) => Some(waits),
            Said::Polled | Said::Ended => None,
        })
        .flatten()
        .flatten()
        .copied()
        .collect();
    let names = names_of(b, frames, bounds.names);
    let maps = super::maps_now().unwrap_or_default();
    for (task, said) in tasks.iter().zip(&said) {
        out.push_str(&format!("\ntask `{}`: ", task.name));
        match said {
            None => out.push_str(&format!(
                "gave no answer in {} ms (no worker polled it: its worker is held, or every worker is)\n",
                bounds.answers.as_millis()
            )),
            Some(Said::Ended) => out.push_str("ended during the dump\n"),
            Some(Said::Polled) => out.push_str(&format!(
                "polled; where it waits is not known (the unwind tables were not in memory after {} ms)\n",
                bounds.tables.as_millis()
            )),
            Some(Said::Waits(waits)) if waits.is_empty() => {
                out.push_str("no frames (it waits on a future that tokio cannot see)\n");
            }
            Some(Said::Waits(waits)) => {
                out.push_str(&format!("waits: {}\n", waits.len()));
                for (n, wait) in waits.iter().enumerate() {
                    out.push_str(&format!("  wait {}:\n", n + 1));
                    for ip in wait {
                        match names.get(ip).filter(|names| !names.is_empty()) {
                            Some(names) => {
                                for name in names {
                                    out.push_str(&format!("    {name}\n"));
                                }
                            }
                            None => out.push_str(&format!("    {}\n", place(*ip, &maps))),
                        }
                    }
                }
            }
        }
    }
    out
}

/// What each of TASKS says within BOUND, in their order; none for one that did not. With WALK each tells where it waits.
fn ask_all(b: &Blocking, tasks: &[Arc<Entry>], walk: bool, bound: Duration) -> Vec<Option<Said>> {
    let (to, answers) = channel();
    let wakers: Vec<Waker> = tasks
        .iter()
        .enumerate()
        .filter_map(|(task, entry)| {
            entry.ask(Asked {
                task,
                walk,
                to: Some(to.clone()),
            })
        })
        .collect();
    drop(to);
    // woken with no lock held
    wakers.into_iter().for_each(Waker::wake);
    let mut said: Vec<Option<Said>> = tasks.iter().map(|_| None).collect();
    let by = stund::real::instant() + bound;
    // it ends when the last question is gone; timer: peer-may-vanish — a task whose worker is held says nothing
    while let Ok((task, answer)) = crate::recv_timeout(
        b,
        &answers,
        by.saturating_duration_since(stund::real::instant()),
    ) {
        said[task] = Some(answer);
    }
    drop(answers);
    tasks.iter().for_each(|t| t.give_up());
    said
}

/// The names of the functions at each of FRAMES (more than one where a function is inlined), as many as are read within
/// BOUND. The names are read on a thread of their own, under the lock of the `backtrace` crate: a reader that is late ends
/// after the name it is at.
fn names_of(
    b: &Blocking,
    frames: BTreeSet<usize>,
    bound: Duration,
) -> BTreeMap<usize, Vec<String>> {
    let mut names = BTreeMap::new();
    let by = stund::real::instant() + bound;
    let (to, named) = channel();
    let started = crate::spawn_thread("hub-stacks-names", move |_b| {
        for ip in frames {
            if !crate::delivered(to.send((ip, walk::names(ip))), "a frame's name") {
                return;
            }
        }
    });
    if let Err(e) = started {
        tracing::debug!("no thread to read the names of the frames: {e}");
        return names;
    }
    // it ends with the reader's thread; timer: peer-may-vanish — the reader can wait for the disk
    while let Ok((ip, of)) = crate::recv_timeout(
        b,
        &named,
        by.saturating_duration_since(stund::real::instant()),
    ) {
        names.insert(ip, of);
    }
    names
}

/// The place of the return address IP with no name: the file of its code and the offset in it, which a build with symbols
/// turns into a name. The address itself is never written: it would tell where the process is loaded.
fn place(ip: usize, maps: &[super::Mapping]) -> String {
    let ip = ip as u64;
    let Some(code) = maps
        .iter()
        .find(|m| m.start <= ip && ip < m.end && m.path.starts_with('/'))
    else {
        return "a function with no name".to_owned();
    };
    let base = maps
        .iter()
        .filter(|m| m.path == code.path)
        .map(|m| m.start)
        .min()
        .unwrap_or(code.start);
    let file = code.path.rsplit('/').next().unwrap_or_default();
    format!("{file}+{:#x} (no name)", ip - base)
}

/// The trace of a poll, where the build has it.
#[cfg(all(
    tokio_unstable,
    target_os = "linux",
    target_env = "gnu",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod walk {
    use super::Trace;
    use std::ffi::{c_int, c_void};
    use std::ops::Range;

    pub const BUILT_IN: bool = true;

    /// The most frames kept of one wait.
    const DEPTH: usize = 96;

    /// No page of memory is smaller than this on the targets.
    const PAGE: usize = 4096;

    /// POLL run under tokio's `trace_with`: its result, and the frames of each of tokio's waits that it reached, down to the
    /// function ROOT.
    pub fn traced<R>(root: *const (), poll: impl FnOnce() -> R) -> (R, Vec<Trace>) {
        let mut waits = Vec::new();
        let out = tokio::runtime::dump::trace_with(poll, |leaf| {
            waits.push(frames(leaf.trace_leaf_addr, root));
        });
        (out, waits)
    }

    /// The return addresses between tokio's function LEAF and ROOT. It runs on a worker: addresses only, never a name.
    fn frames(leaf: *const c_void, root: *const ()) -> Trace {
        let mut out = Trace::with_capacity(DEPTH);
        let mut inside = false;
        // SAFETY: the unsynchronized walk reads this thread's own stack and changes nothing that another thread reads. The
        // lock that it leaves out orders the crate's name reader, which is not called here.
        unsafe {
            backtrace::trace_unsynchronized(|frame| {
                let function = frame.symbol_address().cast_const();
                if std::ptr::eq(function, root.cast()) {
                    return false;
                }
                if inside {
                    out.push(frame.ip() as usize);
                }
                inside |= std::ptr::eq(function, leaf);
                out.len() < DEPTH
            });
        }
        out
    }

    /// The unwind tables read into memory, and the unwinder's one-time set-up, on the calling thread. It waits for the disk.
    pub fn read_tables() {
        // the two ends of each piece: no page has neither
        for piece in tables().chunks(PAGE) {
            std::hint::black_box((piece.first().copied(), piece.last().copied()));
        }
        // SAFETY: as in `frames`.
        unsafe { backtrace::trace_unsynchronized(|_| false) };
    }

    /// The unwind tables of the module (the program, in each build of ours) that this code is in; empty when it has none.
    pub fn tables() -> &'static [u8] {
        let mut found: &'static [u8] = &[];
        // SAFETY: the loader calls `look` on this thread, before it returns, with this pointer to `found`.
        unsafe { libc::dl_iterate_phdr(Some(look), (&raw mut found).cast()) };
        found
    }

    /// The loader's callback: FOUND gets the tables when the module of INFO is the one that this code is in.
    unsafe extern "C" fn look(
        info: *mut libc::dl_phdr_info,
        _size: libc::size_t,
        found: *mut c_void,
    ) -> c_int {
        // SAFETY: the loader gives a whole record, whose program headers are in memory while the call lasts.
        let (base, headers) = unsafe {
            let info = &*info;
            if info.dlpi_phdr.is_null() {
                return 0;
            }
            let count = usize::from(info.dlpi_phnum);
            (
                info.dlpi_addr,
                std::slice::from_raw_parts(info.dlpi_phdr, count),
            )
        };
        let here = (look as *const ()).addr() as u64;
        let Some(at) = range(base, headers, here) else {
            return 0;
        };
        let start = at.start as usize as *const u8;
        let len = (at.end - at.start) as usize;
        // SAFETY: FOUND is the slice of `tables`, which nothing else uses during the call. The bytes are of a segment that
        // the loader mapped from the file to be read only, in the module that runs this code: it is never unloaded.
        unsafe { *found.cast::<&'static [u8]>() = std::slice::from_raw_parts(start, len) };
        1
    }

    /// Where the unwind tables are in a module loaded at BASE with these program HEADERS: from the start of the index
    /// (`.eh_frame_hdr`) to the end of its segment, which holds the table (`.eh_frame`) after it. None for a module that has
    /// no index, or that the address HERE is not in.
    fn range(base: u64, headers: &[libc::Elf64_Phdr], here: u64) -> Option<Range<u64>> {
        let segment = |at: u64| {
            headers
                .iter()
                .filter(|h| h.p_type == libc::PT_LOAD)
                .map(|h| h.p_vaddr..h.p_vaddr + h.p_filesz)
                .find(|segment| segment.contains(&at))
        };
        segment(here.checked_sub(base)?)?;
        let index = headers.iter().find(|h| h.p_type == libc::PT_GNU_EH_FRAME)?;
        let end = segment(index.p_vaddr)?.end;
        Some(base + index.p_vaddr..base + end)
    }

    /// The functions at the return address IP, the innermost first, each with its place in the source when that is known.
    pub fn names(ip: usize) -> Vec<String> {
        let mut out = Vec::new();
        // the address is after the call: `resolve` itself goes one byte back, into it
        backtrace::resolve(ip as *mut c_void, |symbol| {
            let Some(name) = symbol.name() else { return };
            out.push(match (symbol.filename(), symbol.lineno()) {
                (Some(file), Some(line)) => format!("{name:#} at {}:{line}", file.display()),
                _ => format!("{name:#}"),
            });
        });
        out
    }
}

/// A build with no trace: no task is ever asked.
#[cfg(not(all(
    tokio_unstable,
    target_os = "linux",
    target_env = "gnu",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
mod walk {
    use super::Trace;

    pub const BUILT_IN: bool = false;

    pub fn traced<R>(_root: *const (), poll: impl FnOnce() -> R) -> (R, Vec<Trace>) {
        (poll(), Vec::new())
    }

    pub fn read_tables() {}

    pub fn names(_ip: usize) -> Vec<String> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame with no name is told by its file and the offset in it, never by its address.
    #[test]
    fn a_frame_with_no_name_is_a_file_and_an_offset() {
        let maps = super::super::parse_maps(
            "561500000000-561500100000 r--p 00000000 00:2a 11 /opt/hub/drgnx\n\
             561500100000-561501000000 r-xp 00100000 00:2a 11 /opt/hub/drgnx\n",
        );
        assert_eq!(place(0x5615_0012_3456, &maps), "drgnx+0x123456 (no name)");
        assert_eq!(place(0x1000, &maps), "a function with no name");
    }

    /// The range is the index of the unwinder (its first byte is the version, 1) and more than the index alone.
    #[cfg(all(
        tokio_unstable,
        target_os = "linux",
        target_env = "gnu",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    #[test]
    fn the_unwind_tables_of_this_program_are_found() {
        let tables = walk::tables();
        assert_eq!(tables.first(), Some(&1));
        // the index has 8 bytes for each function, after a head of 12: the table that it points to is larger
        let functions = u32::from_ne_bytes(tables[8..12].try_into().unwrap()) as usize;
        assert!(functions > 0);
        assert!(
            tables.len() > 2 * (12 + 8 * functions),
            "{} bytes for {functions} functions",
            tables.len()
        );
    }

    /// The stall of the workers during a dump: each walk waited for the disk to read the unwind tables. While their reader
    /// is at work (the test has its place), a task is asked for no walk, and says that it was polled. A reader that ended
    /// before the end of the tables does not count: the next dump reads them itself, and has the frames.
    #[cfg(all(
        tokio_unstable,
        target_os = "linux",
        target_env = "gnu",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    #[test]
    fn no_task_walks_its_stack_before_the_unwind_tables_are_read() {
        /// Ends a failure only.
        const WAIT: Duration = Duration::from_secs(20);
        crate::entry(|b| {
            let ex = crate::Executor::new(1).unwrap();
            let (tx, rx) = channel();
            let _task = ex.spawn(
                "parked",
                crate::stall::Named::new("parked".into(), async move {
                    tx.send(()).unwrap_or_default();
                    tokio::sync::Notify::new().notified().await;
                }),
            );
            assert_eq!(crate::recv_timeout(b, &rx, WAIT), Ok(()));

            let reader = TABLES.reader().expect("no reader is at work");
            let unread = Bounds {
                tables: Duration::ZERO,
                answers: WAIT,
                names: Duration::ZERO,
            };
            let text = ex.handle().task_dump(b, unread);
            assert!(
                text.contains("\ntask `parked`: polled; where it waits is not known"),
                "{text}"
            );

            drop(reader);
            let read = Bounds {
                tables: WAIT,
                ..unread
            };
            let text = ex.handle().task_dump(b, read);
            assert!(text.contains("\ntask `parked`: waits: 1\n"), "{text}");
            ex.shutdown_background();
        })
        .unwrap();
    }
}
