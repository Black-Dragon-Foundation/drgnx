//! Where each named task waits: every task tells it itself, at one poll that the dump asks for.
//!
//! tokio's own dump (`runtime::Handle::dump`) stops all the workers at a barrier, and its frame walk takes the one lock of
//! the `backtrace` crate on a worker. The same lock is held for seconds while a dump turns addresses into names, so the
//! diagnosis of a stall was a stall. This dump stops nobody:
//!
//! 1. Each [`super::Named`] task has an [`Entry`] here, with the waker of its last poll.
//! 2. The dump puts its question into each entry and wakes the task once.
//! 3. At that poll the task first runs its future under tokio's `trace_with`: each of tokio's waits that the future reaches
//!    calls [`walk`]'s closure, which stores raw return addresses. Then it runs the future again, for real.
//! 4. The dump's own threads turn the addresses into names.
//!
//! **No lock that another thread can hold for long is taken on a worker.** The walk is `trace_unsynchronized`, which takes
//! none ([`walks_without_a_lock`]). A worker takes the lock of the task's own entry, and the lock of the list when a named
//! task is made or dropped; the dump holds each of them only to copy a few pointers.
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
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use crate::{Blocking, Serial};

/// The return addresses of one wait, the innermost first.
type Trace = Vec<usize>;

/// What a task said to a dump.
enum Said {
    /// It polled: each wait of tokio's that the poll reached.
    Waits(Vec<Trace>),
    /// It ended before it could say.
    Ended,
}

/// A dump's question to one task. Dropped with no answer, it says that the task ended.
pub(super) struct Asked {
    task: usize,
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

/// One poll of FUT with CX that answers ASKED: the traced run, then the real one (see the module).
pub(super) fn traced_poll<F: Future>(
    mut fut: Pin<&mut F>,
    mut asked: Asked,
    cx: &mut Context<'_>,
) -> Poll<F::Output> {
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
    /// For the tasks' answers. A task whose worker is held gives none.
    pub answers: Duration,
    /// For the names of the frames. The first name can take seconds: the debug information is read from the disk.
    pub names: Duration,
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
    // the unwinder's one-time set-up runs here, not on a worker
    walk::warm();
    let tasks: Vec<Arc<Entry>> = crate::lock(&TASKS).values().cloned().collect();
    let said = ask_all(b, &tasks, bounds.answers);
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
            Said::Ended => None,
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

/// What each of TASKS says within BOUND, in their order; none for one that did not.
fn ask_all(b: &Blocking, tasks: &[Arc<Entry>], bound: Duration) -> Vec<Option<Said>> {
    let (to, answers) = channel();
    let wakers: Vec<Waker> = tasks
        .iter()
        .enumerate()
        .filter_map(|(task, entry)| {
            entry.ask(Asked {
                task,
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
    use std::ffi::c_void;

    pub const BUILT_IN: bool = true;

    /// The most frames kept of one wait.
    const DEPTH: usize = 96;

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

    /// The unwinder's one-time set-up, done on the calling thread.
    pub fn warm() {
        // SAFETY: as in `frames`.
        unsafe { backtrace::trace_unsynchronized(|_| false) };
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

    pub fn warm() {}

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
}
