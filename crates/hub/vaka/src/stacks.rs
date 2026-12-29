//! The hub dumps its own state on demand (`ratatoskr debug stacks`; docs/develop/hub.md, "Debug"): the way to see where a
//! hub that stopped answering is stuck, while the hub stays non-dumpable (`server::harden`: no `ptrace`, no `/proc/PID/mem`).
//!
//! **The trigger is a signal, never the socket.** `SIGUSR2` runs a handler that writes one byte to a pipe (all it may do
//! in a handler); a thread of its own, `hub-stacks`, reads the pipe and writes the dump. Nothing here uses the runtime,
//! the accept path or the queue's owner thread to be asked, so a hub whose workers or queue are stuck still answers.
//!
//! **The dump** is one file, `<state>/hub/log/stacks-<unix ms>.txt` (written whole by `eitri`: a reader never sees half
//! of it), in parts. Each part runs on a thread of its own and has [`PART_WAIT`] to answer; one that does not is named as
//! such and the others go in. The parts:
//!
//! 1. the hub's threads: each OS thread's id, name and kernel state (`/proc/self/task`: what a process may read about
//!    itself; Linux);
//! 2. the accept loop: when it last accepted, and how many connections are being served;
//! 3. the queue's owner thread: its phase and for how long, the mailbox's depth, the last batch (from atomics);
//! 4. the last frames the queue was given;
//! 5. the runtime's tasks: each named task and where it waits, told by the task itself at one poll
//!    (`saman::Handle::task_dump`; Linux x86-64 and arm64 builds with `tokio_unstable`; else it says "not built in"). No
//!    worker is stopped for it, so it is made during a stall too: a task whose worker is held is listed as one that gave no
//!    answer;
//! 6. in the hub, the jobs service: what its control socket says of its queue, and the dump that it makes of itself.
//!
//! No secret is in any part: threads and counters are not secret, and a frame is its text without bytes,
//! a `key` frame only named (`leidangr`'s ring). A part that is added keeps to that, and prints a secret never (`hulda`).

use crate::host::QueueDump;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::Duration;
use stofn::dump::{PREFIX, SIGNAL, SUFFIX};

/// How long one part may take to answer.
pub const PART_WAIT: Duration = Duration::from_secs(2);

/// How long the tasks part waits inside [`PART_WAIT`]: the unwind tables and the names of the frames can need a long read
/// of the disk, and a held worker's tasks never answer. What came by then is written.
const TASK_BOUNDS: saman::stall::dump::Bounds = saman::stall::dump::Bounds {
    tables: Duration::from_millis(500),
    answers: Duration::from_millis(500),
    names: Duration::from_millis(500),
};

// ---- the accept loop's counters: written by the accept loop alone, read by the dump ----

static LAST_ACCEPT_MS: AtomicU64 = AtomicU64::new(0);
static SERVING: AtomicUsize = AtomicUsize::new(0);

fn wall_ms() -> u64 {
    stund::real::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// A connection the accept loop took: held for as long as the connection is served.
pub struct Serving(());

/// The accept loop took a connection now; drop the answer when the connection ends.
pub fn accepted() -> Serving {
    LAST_ACCEPT_MS.store(wall_ms(), Ordering::Relaxed);
    SERVING.fetch_add(1, Ordering::Relaxed);
    Serving(())
}

/// FUT, the serving of a connection the accept loop took just now: counted from this call until FUT ends (the dump's
/// counters, `debug stacks`). Every accept loop of the hub spawns its connections through this.
pub fn counted<F: std::future::Future>(fut: F) -> impl std::future::Future<Output = F::Output> {
    let serving = accepted();
    async move {
        let _serving = serving;
        fut.await
    }
}

impl Drop for Serving {
    fn drop(&mut self) {
        SERVING.fetch_sub(1, Ordering::Relaxed);
    }
}

fn accept_text() -> String {
    let last = LAST_ACCEPT_MS.load(Ordering::Relaxed);
    let when = if last == 0 {
        "never".to_string()
    } else {
        format!("{} ms ago", wall_ms().saturating_sub(last))
    };
    format!(
        "last accept: {when}\nconnections being served now: {}\n(connections waiting in the socket's queue are not counted: `ss -xl` shows its Recv-Q)",
        SERVING.load(Ordering::Relaxed)
    )
}

// ---- the sources the hub gives once it has them ----

/// The runners queue, once the runner of this process is open: the jobs service's, or the hub's.
type QueueSource = Arc<dyn Fn() -> Option<Arc<dyn QueueDump>> + Send + Sync>;

static QUEUE: OnceLock<QueueSource> = OnceLock::new();
static RUNTIME: OnceLock<saman::Handle> = OnceLock::new();

/// Where the queue is found from now on (the hub's runner).
pub fn set_queue(source: QueueSource) {
    // set once, at start: a second call leaves the first
    if QUEUE.set(source).is_err() {
        tracing::debug!("stacks: the queue source was already set");
    }
}

pub(crate) fn queue() -> Option<Arc<dyn QueueDump>> {
    QUEUE.get().and_then(|f| f())
}

/// What the jobs service says of itself, asked with a bound inside [`PART_WAIT`]; true: the user asked for the dump.
type ServiceSource = Arc<dyn Fn(&saman::Blocking, bool) -> String + Send + Sync>;

static SERVICE: OnceLock<ServiceSource> = OnceLock::new();

/// How the hub's dump asks the jobs service from now on (a hub that runs it as a process of its own).
pub fn set_service(source: ServiceSource) {
    // set once, at start: a second call leaves the first
    if SERVICE.set(source).is_err() {
        tracing::debug!("stacks: the service source was already set");
    }
}

// ---- the parts ----

/// One part of a dump: its title and what it says.
#[derive(Clone)]
pub struct Part {
    pub title: &'static str,
    /// The part's text, read on the part's own thread (with that thread's token).
    pub text: Arc<dyn Fn(&saman::Blocking) -> String + Send + Sync>,
    /// Taken while the part's thread runs: a dump that finds it taken waits for it, and does not start a second thread.
    place: Option<&'static Place>,
}

impl Part {
    /// A part with no place: every dump asks it.
    pub fn new(title: &'static str, text: impl Fn() -> String + Send + Sync + 'static) -> Part {
        Part {
            title,
            text: Arc::new(move |_b: &saman::Blocking| text()),
            place: None,
        }
    }

    /// A part whose PLACE outlives the dump that made it, so the next dump sees a thread that has not ended.
    fn placed(
        title: &'static str,
        place: &'static Place,
        text: impl Fn(&saman::Blocking) -> String + Send + Sync + 'static,
    ) -> Part {
        Part {
            title,
            text: Arc::new(text),
            place: Some(place),
        }
    }
}

/// The held readers of the stores (`status.held_readers`), once the hub has its front.
type ReadersSource = Arc<dyn Fn() -> Vec<runstav::methods::hub::StoreReaders> + Send + Sync>;

static READERS: OnceLock<ReadersSource> = OnceLock::new();

/// Where the held readers are found from now on (the hub's front).
pub fn set_readers(source: ReadersSource) {
    // set once, at start: a second call leaves the first
    if READERS.set(source).is_err() {
        tracing::debug!("stacks: the readers source was already set");
    }
}

/// The reads that hold their snapshot past the limit, by store: the code line that asked and how long each has run.
fn readers_text() -> String {
    let rows = READERS.get().map(|f| f()).unwrap_or_default();
    if rows.is_empty() {
        return "no read holds its snapshot past the limit".to_string();
    }
    rows.iter()
        .flat_map(|s| {
            s.readers
                .iter()
                .map(move |r| format!("{}: {} for {} s", s.store, r.label, r.held_s))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The places of the hub's parts, in the order of [`parts`].
static PLACES: [Place; 8] = [const { Place::new() }; 8];

/// The hub's parts, in the order they are written.
pub fn parts() -> Vec<Part> {
    vec![
        Part::placed("threads", &PLACES[0], threads_text),
        Part::placed("accept loop", &PLACES[1], |_b| accept_text()),
        Part::placed(
            "runners queue: owner thread",
            &PLACES[2],
            |_b| match queue() {
                None => "no runners queue yet".to_string(),
                Some(q) => format!("{}\n{}", owner_text(&q.owner_report()), q.owner_kinds()),
            },
        ),
        Part::placed("runners queue: last frames", &PLACES[3], |_b| {
            match queue() {
                None => "no runners queue yet".to_string(),
                Some(q) => q.recent_frames().join("\n"),
            }
        }),
        Part::placed("runtime workers", &PLACES[4], |_b| {
            workers_lines(&saman::stall::holders(Duration::ZERO))
        }),
        Part::placed("runtime tasks", &PLACES[5], tasks_text),
        Part::placed("held readers", &PLACES[6], |_b| readers_text()),
        // last: the hub's own parts are read and written also when the service does not answer
        Part::placed("the jobs service", &PLACES[7], |b| match SERVICE.get() {
            None => "this process runs no jobs service".to_string(),
            Some(ask) => ask(b, THIS_DUMP_IS_USERS.load(Ordering::Relaxed)),
        }),
    ]
}

/// What the runners queue's owner thread does, from its report (atomics, so it reads while the thread is busy): its
/// phase and for how long, the mailbox's depth and the first waiting message's wait, the last batch, and the batches taken.
pub fn owner_text(r: &saman::owner::ReportNow) -> String {
    use saman::owner::Phase;
    let phase = match r.phase {
        Phase::Idle => "idle (waiting for a message)",
        Phase::Message => "handling the messages of a batch",
        Phase::Tick => "running a tick",
    };
    format!(
        "{phase}, for {} ms\nmessages waiting: {}; the next waits {} ms; the first of the last batch waited {} ms\nthe last batch took {} ms; batches taken: {}\njobs.db's writer: {} batches wait, the oldest {} ms",
        r.age_ms,
        r.depth,
        r.head_wait_ms,
        r.oldest_wait_ms,
        r.last_batch_ms,
        r.batches,
        r.behind_depth,
        r.behind_age_ms
    )
}

/// Each thread that is inside a task's poll now (`saman::stall::holders`: thread, id, task, ms), the longest first: a
/// worker that is stuck in a poll shows here, with the time; in the task part its task gives no answer.
pub fn workers_lines(rows: &[(String, i64, String, u128)]) -> String {
    if rows.is_empty() {
        return "no runtime thread is inside a task's poll now".into();
    }
    let mut rows = rows.to_vec();
    rows.sort_by_key(|r| std::cmp::Reverse(r.3));
    rows.iter()
        .map(|(thread, tid, task, ms)| {
            format!("{tid} {thread}: task `{task}`, {ms} ms in this poll")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The thread list's lines: for each thread (kernel id, name, kernel state), and under one in the disk wait (state `D`) the
/// blocking call it runs, from [`saman::blocking::calls`]: a thread that waits for the disk has no stack in the dump, so
/// its call is the only name of what it waits in.
pub fn threads_lines(rows: &[(i64, String, String)], calls: &[saman::blocking::Call]) -> String {
    let mut out = format!("{} threads\n", rows.len());
    for (tid, name, kernel) in rows {
        out.push_str(&format!("{tid} {name}: {kernel}"));
        if kernel.starts_with("state D")
            && let Some(c) = calls.iter().find(|c| c.tid == *tid)
        {
            out.push_str(&format!(
                ", in the `{}` blocking call `{}` for {} ms",
                c.class, c.task, c.age_ms
            ));
        }
        out.push('\n');
    }
    out
}

fn threads_text(b: &saman::Blocking) -> String {
    if !cfg!(target_os = "linux") {
        return "the thread list is read from /proc: Linux only".into();
    }
    let Ok(dir) = eitri::fs::read_dir(b, "/proc/self/task") else {
        return "/proc/self/task cannot be read".into();
    };
    let mut tids: Vec<i64> = dir
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
        .collect();
    tids.sort_unstable();
    let rows: Vec<(i64, String, String)> = tids
        .into_iter()
        .map(|tid| {
            let name = eitri::fs::read_to_string(b, format!("/proc/self/task/{tid}/comm"))
                .map(|s| s.trim().to_owned())
                .unwrap_or_default();
            (tid, name, eykt::stall::kernel(b, tid))
        })
        .collect();
    threads_lines(&rows, &saman::blocking::calls())
}

/// Set by the signal and by [`request`] (the user's asks); read and cleared by the dump thread, which makes every dump
/// not so asked a stall's.
static USER_ASKED: AtomicBool = AtomicBool::new(false);

/// Whether the dump being made now was asked for by the user (the jobs service's part reads it: only the user's dump asks
/// the service for one of its own). A dump made outside the dump thread (a test) is the user's.
static THIS_DUMP_IS_USERS: AtomicBool = AtomicBool::new(true);

/// How many dump files the user asked for this hub has written (test-hooks: a held worker lets go once one is written).
#[cfg(feature = "test-hooks")]
static DUMPS_WRITTEN: AtomicU64 = AtomicU64::new(0);

/// The count of the user's dump files written so far (the test hook `__test_block_workers` with `until_dump`).
#[cfg(feature = "test-hooks")]
pub fn dumps_written() -> u64 {
    DUMPS_WRITTEN.load(Ordering::Acquire)
}

/// Holds this thread (blocked, for real) until a dump file has been written after the count SEEN, at most GUARD: the
/// guard only ends a hold that no dump ever releases (the test's own failure).
#[cfg(feature = "test-hooks")]
pub fn hold_until_dump(seen: u64, guard: Duration) {
    let mut lease = stund::Lease::new("a dump file is written", Duration::from_millis(10), guard);
    while dumps_written() <= seen && lease.tick_real_blocking().is_ok() {}
}

fn tasks_text(b: &saman::Blocking) -> String {
    match RUNTIME.get() {
        None => "the runtime is not known yet".into(),
        Some(runtime) => runtime.task_dump(b, TASK_BOUNDS),
    }
}

// ---- the dump ----

/// A part's place: held by its thread, freed when the thread ends (by a panic too). One thread at most per part,
/// however many dumps ask.
struct Place {
    busy: Mutex<bool>,
    free: Condvar,
}

impl Place {
    const fn new() -> Place {
        Place {
            busy: Mutex::new(false),
            free: Condvar::new(),
        }
    }

    /// The place, as soon as it is free; none when its thread runs still after BOUND.
    fn enter(&'static self, _b: &saman::Blocking, bound: Duration) -> Option<Running> {
        // the thread's end wakes this; timer: peer-may-vanish — a thread that is stuck in the kernel never ends
        let (mut busy, _) = self
            .free
            .wait_timeout_while(saman::lock(&self.busy), bound, |busy| *busy)
            .unwrap_or_else(PoisonError::into_inner);
        if *busy {
            return None;
        }
        *busy = true;
        Some(Running(self))
    }
}

/// The thread that holds a [`Place`].
struct Running(&'static Place);

impl Drop for Running {
    fn drop(&mut self) {
        *saman::lock(&self.0.busy) = false;
        self.0.free.notify_all();
    }
}

/// PART asked on a thread of its own, which holds its place: the channel of its text, or why there is no thread.
fn asked(part: &Part, running: Option<Running>) -> Result<Receiver<String>, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let text = part.text.clone();
    saman::spawn_thread("hub-stacks-part", move |b| {
        let _running = running;
        // a dump that gave up on this part no longer listens
        saman::delivered(tx.send(text(b)), "a stacks part");
    })
    .map(|_| rx)
    .map_err(|e| e.to_string())
}

/// PARTS run at once, each on a thread of its own; every one has WAIT from now, so the whole takes WAIT at most. The text:
/// a header with the pid and the time, then each part under its title, in order. A part that did not answer says so. A
/// part whose thread from an earlier dump is still at work is asked when that thread ends, inside the same WAIT: a thread
/// that is stuck gets no second one beside it, else each dump during a long stall would leave one more behind.
pub fn render(b2: &saman::Blocking, header: &str, parts: &[Part], wait: Duration) -> String {
    let started = eykt::clock::real_now();
    let left = || wait.saturating_sub(started.elapsed());
    // first every part that can start now: none of them waits for the place of another
    let begun: Vec<_> = parts
        .iter()
        .map(|part| match part.place {
            None => Some(asked(part, None)),
            Some(place) => place
                .enter(b2, Duration::ZERO)
                .map(|running| asked(part, Some(running))),
        })
        .collect();
    let pending: Vec<_> = parts
        .iter()
        .zip(begun)
        .map(|(part, begun)| {
            let rx = begun.unwrap_or_else(|| {
                match part.place.and_then(|place| place.enter(b2, left())) {
                    Some(running) => asked(part, Some(running)),
                    None => Err("its thread from an earlier dump has not ended".into()),
                }
            });
            (part.title, rx)
        })
        .collect();
    let mut out = format!("{header}\n");
    for (title, rx) in pending {
        let body = match rx {
            Err(e) => format!("no thread to read it on: {e}"),
            Ok(rx) => match saman::recv_timeout(b2, &rx, left()) {
                Ok(text) => text,
                Err(_) => format!(
                    "no answer within {} ms: this part is stuck (its thread is still in the thread list above)",
                    wait.as_millis()
                ),
            },
        };
        out.push_str(&format!("\n== {title} ==\n{}\n", body.trim_end()));
    }
    out
}

/// The dump of build COMMIT made now into DIR, as `stacks-<unix ms>.txt`: its path.
pub fn dump_to(
    b: &saman::Blocking,
    dir: &Path,
    commit: &str,
    parts: &[Part],
    wait: Duration,
) -> villa::Result<PathBuf> {
    dump_at(b, dir, commit, wall_ms(), parts, wait)
}

/// The path of the dump made at unix time NOW (ms) in DIR.
fn dump_path(dir: &Path, now: u64) -> PathBuf {
    dir.join(format!("{PREFIX}{now}{SUFFIX}"))
}

/// [`dump_to`], named by the time NOW (ms) it was asked for.
fn dump_at(
    b: &saman::Blocking,
    dir: &Path,
    commit: &str,
    now: u64,
    parts: &[Part],
    wait: Duration,
) -> villa::Result<PathBuf> {
    let header = format!(
        "ratatoskr stacks dump: pid {}, build {commit}, unix ms {now}",
        std::process::id()
    );
    let text = render(b, &header, parts, wait);
    let path = dump_path(dir, now);
    eitri::fs::write(b, &path, text.as_bytes())
        .map_err(|e| villa::Error::io(format!("{}: {e}", path.display())))?;
    // a stall's own dump does not count: the stall holds until the user's ask has its dump
    #[cfg(feature = "test-hooks")]
    if THIS_DUMP_IS_USERS.load(Ordering::Relaxed) {
        DUMPS_WRITTEN.fetch_add(1, Ordering::AcqRel);
    }
    Ok(path)
}

// ---- the signal ----

/// The write end of the pipe the signal handler writes to.
static WAKE_FD: AtomicI32 = AtomicI32::new(-1);

/// Where the dumps go, set by [`install`].
static DIR: OnceLock<PathBuf> = OnceLock::new();

/// The unix time (ms) of a dump asked for through [`request`] and not yet made (0: none). The dump thread takes it, so
/// every ask before the dump starts gets the one dump and the one path.
static REQUESTED: AtomicU64 = AtomicU64::new(0);

/// Ask the dump thread for a dump, without a signal and without waiting: the path the dump will have, none when the
/// dump is not installed. A dump already asked for and not yet started is the answer too (one file for both asks).
pub fn request() -> Option<PathBuf> {
    USER_ASKED.store(true, Ordering::Release);
    request_dump()
}

/// [`request`] for a stall (the control watch): the jobs service is asked for no dump of its own; a user's ask that comes
/// before the dump starts makes the dump the user's.
pub fn request_for_stall() -> Option<PathBuf> {
    request_dump()
}

fn request_dump() -> Option<PathBuf> {
    let dir = DIR.get()?;
    let now = wall_ms().max(1);
    let at = match REQUESTED.compare_exchange(0, now, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => now,
        Err(pending) => pending,
    };
    wake();
    Some(dump_path(dir, at))
}

/// One byte into the pipe: the dump thread wakes.
fn wake() {
    let fd = WAKE_FD.load(Ordering::Relaxed);
    if fd >= 0 {
        let byte = 1u8;
        // SAFETY: write(2) of one live byte to the pipe's non-blocking end; a full pipe drops the byte (a dump waits).
        unsafe { libc::write(fd, (&raw const byte).cast(), 1) };
    }
}

extern "C" fn on_signal(_sig: libc::c_int) {
    // an atomic store is async-signal-safe: the signal is the user's ask
    USER_ASKED.store(true, Ordering::Release);
    let fd = WAKE_FD.load(Ordering::Relaxed);
    if fd >= 0 {
        write_byte_keeping_errno(fd);
    }
}

/// The address of the calling thread's `errno`.
fn errno_place() -> *mut libc::c_int {
    // SAFETY: both functions return the address of the calling thread's own errno; they take no argument and cannot fail.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    unsafe {
        libc::__errno_location()
    }
    // SAFETY: as above.
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    unsafe {
        libc::__error()
    }
}

/// One byte into the pipe FD, `errno` as it was before (signal-safety(7): a handler saves and restores it, or the
/// interrupted code reads the failure of a call it never made). A full pipe (EAGAIN) drops the byte: a dump is already
/// waiting to be made.
fn write_byte_keeping_errno(fd: i32) {
    let byte = 1u8;
    let place = errno_place();
    // SAFETY: `place` is this thread's errno, read and written by this thread only; write(2) is async-signal-safe and the
    // pointer names one live byte.
    unsafe {
        let saved = *place;
        libc::write(fd, (&raw const byte).cast(), 1);
        *place = saved;
    }
}

fn pipe() -> std::io::Result<(i32, i32)> {
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: pipe(2) fills the two descriptors of the array it is given.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    for fd in fds {
        // SAFETY: fcntl(2) on a descriptor this function just made.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    // the handler's end never blocks the signalled thread
    // SAFETY: as above.
    unsafe { libc::fcntl(fds[1], libc::F_SETFL, libc::O_NONBLOCK) };
    Ok((fds[0], fds[1]))
}

/// The hub's dump: the signal caught, and the thread that writes into DIR started. Call once, early (before the runtime
/// has anything to stall): RUNTIME is the hub's runtime, for the task dump; COMMIT is the hub's build, for the header.
pub fn install(dir: PathBuf, runtime: saman::Handle, commit: &'static str) -> villa::Result<()> {
    if RUNTIME.set(runtime).is_err() {
        tracing::debug!("stacks: the runtime was already set");
    }
    let (read_fd, write_fd) =
        pipe().map_err(|e| villa::Error::io(format!("the dump's pipe: {e}")))?;
    WAKE_FD.store(write_fd, Ordering::Relaxed);
    if DIR.set(dir.clone()).is_err() {
        tracing::debug!("stacks: the dump's folder was already set");
    }
    // SAFETY: a zeroed sigaction is a valid starting value; the handler is async-signal-safe (above).
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as usize;
    action.sa_flags = libc::SA_RESTART;
    // SAFETY: the mask is the action's own; the call installs the handler for one signal.
    let installed = unsafe {
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(SIGNAL, &action, std::ptr::null_mut())
    };
    if installed != 0 {
        return Err(villa::Error::io(format!(
            "the dump's signal handler: {}",
            std::io::Error::last_os_error()
        )));
    }
    saman::spawn_thread("hub-stacks", move |b| {
        let mut byte = 0u8;
        loop {
            // SAFETY: read(2) of one byte into a live byte; the descriptor is this thread's for the process's life.
            let n = unsafe { libc::read(read_fd, (&raw mut byte).cast(), 1) };
            if n < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            if n <= 0 {
                return;
            }
            let at = match REQUESTED.swap(0, Ordering::AcqRel) {
                0 => wall_ms(),
                asked => asked,
            };
            THIS_DUMP_IS_USERS.store(USER_ASKED.swap(false, Ordering::AcqRel), Ordering::Relaxed);
            let made = dump_at(b, &dir, commit, at, &parts(), PART_WAIT);
            THIS_DUMP_IS_USERS.store(true, Ordering::Relaxed);
            match made {
                Ok(path) => tracing::warn!("stacks dump written: {}", path.display()),
                Err(e) => tracing::error!("stacks dump failed: {e}"),
            }
        }
    })
    .map_err(|e| villa::Error::internal(format!("the dump's thread: {e}")))?;
    Ok(())
}

#[cfg(test)]
mod tests;
