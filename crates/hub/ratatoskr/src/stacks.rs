//! The hub dumps its own state on demand (`ratatoskr debug stacks`; docs/develop/hub.md, "Debug"): the way to see where a
//! hub that stopped answering is stuck, while the hub stays non-dumpable (`server::harden`: no `ptrace`, no `/proc/PID/mem`).
//!
//! **The trigger is a signal, never the socket.** `SIGUSR2` runs a handler that writes one byte to a pipe (all it may do
//! in a handler); a thread of its own, `hub-stacks`, reads the pipe and writes the dump. Nothing here uses the runtime,
//! the accept path or the queue's lock to be asked, so a hub whose workers or lock are stuck still answers.
//!
//! **The dump** is one file, `<state>/hub/log/stacks-<unix ms>.txt` (written whole by `eitri`: a reader never sees half
//! of it), in parts. Each part runs on a thread of its own and has [`PART_WAIT`] to answer; one that does not is named as
//! such and the others go in. The parts:
//!
//! 1. the hub's threads: each OS thread's id, name and kernel state (`/proc/self/task`: what a process may read about
//!    itself; Linux);
//! 2. the accept loop: when it last accepted, and how many connections are being served;
//! 3. the runners queue's lock: free, or held, by which thread and for how long;
//! 4. the queue's owner thread: its phase and for how long, the mailbox's depth, the last batch (from atomics);
//! 5. the last frames the queue was given;
//! 6. the runtime's tasks (tokio's task dump through `saman::Handle::task_dump`, Linux x86-64 and arm64 builds with
//!    `tokio_unstable`; else it says "not built in").
//!
//! No secret is in any part: threads, counters and a lock's holder are not secret, and a frame is its text without bytes,
//! a `key` frame only named (`leidangr`'s ring). A part that is added keeps to that, and prints a secret never (`hulda`).

use leidangr::runners::queue::Queue;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// How long one part may take to answer.
pub const PART_WAIT: Duration = Duration::from_secs(2);

/// The signal that asks for a dump.
pub const SIGNAL: libc::c_int = libc::SIGUSR2;

/// The prefix and suffix of a dump's file name.
pub const PREFIX: &str = "stacks-";
pub const SUFFIX: &str = ".txt";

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

/// The runners queue, once the hub's runner is open.
type QueueSource = Arc<dyn Fn() -> Option<Arc<Queue>> + Send + Sync>;

static QUEUE: OnceLock<QueueSource> = OnceLock::new();
static RUNTIME: OnceLock<saman::Handle> = OnceLock::new();

/// Where the queue is found from now on (the hub's runner).
pub fn set_queue(source: QueueSource) {
    // set once, at start: a second call leaves the first
    if QUEUE.set(source).is_err() {
        tracing::debug!("stacks: the queue source was already set");
    }
}

fn queue() -> Option<Arc<Queue>> {
    QUEUE.get().and_then(|f| f())
}

// ---- the parts ----

/// One part of a dump: its title and what it says.
#[derive(Clone)]
pub struct Part {
    pub title: &'static str,
    pub text: Arc<dyn Fn() -> String + Send + Sync>,
}

impl Part {
    pub fn new(title: &'static str, text: impl Fn() -> String + Send + Sync + 'static) -> Part {
        Part {
            title,
            text: Arc::new(text),
        }
    }
}

/// The hub's parts, in the order they are written.
pub fn parts() -> Vec<Part> {
    vec![
        Part::new("threads", threads_text),
        Part::new("accept loop", accept_text),
        Part::new("runners queue lock", || match queue() {
            None => "no runners queue yet".to_string(),
            Some(q) => {
                let r = q.lock_report(Duration::from_millis(500));
                if r.free {
                    format!(
                        "free (taken within {} ms); the last thread to take it: {}, {} ms ago",
                        r.waited_ms,
                        thread_name(r.holder_tid),
                        r.held_ms
                    )
                } else {
                    format!(
                        "HELD for at least {} ms: the thread that took it last (its holder): {}, {} ms ago",
                        r.waited_ms,
                        thread_name(r.holder_tid),
                        r.held_ms
                    )
                }
            }
        }),
        Part::new("runners queue: owner thread", || match queue() {
            None => "no runners queue yet".to_string(),
            Some(q) => owner_text(&q.owner_report()),
        }),
        Part::new("runners queue: last frames", || match queue() {
            None => "no runners queue yet".to_string(),
            Some(q) => q.recent_frames().join("\n"),
        }),
        Part::new("runtime workers", || {
            workers_lines(&saman::stall::holders(Duration::ZERO))
        }),
        Part::new("runtime tasks", tasks_text),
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
        "{phase}, for {} ms\nmessages waiting: {}; the first of the last batch waited {} ms\nthe last batch took {} ms; batches taken: {}",
        r.age_ms, r.depth, r.oldest_wait_ms, r.last_batch_ms, r.batches
    )
}

/// Each thread that is inside a task's poll now (`saman::stall::holders`: thread, id, task, ms), the longest first: a
/// worker that is stuck in a poll shows here, where the task dump cannot show it (a dump waits for every worker).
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

/// A thread's `id (name)`, from `/proc/self/task`.
fn thread_name(tid: u32) -> String {
    if tid == 0 {
        return "unknown".into();
    }
    let name = eitri::fs::read_to_string(format!("/proc/self/task/{tid}/comm"))
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();
    format!("{tid} ({name})")
}

fn threads_text() -> String {
    if !cfg!(target_os = "linux") {
        return "the thread list is read from /proc: Linux only".into();
    }
    let Ok(dir) = std::fs::read_dir("/proc/self/task") else {
        return "/proc/self/task cannot be read".into();
    };
    let mut tids: Vec<i64> = dir
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
        .collect();
    tids.sort_unstable();
    let mut out = format!("{} threads\n", tids.len());
    for tid in tids {
        let name = eitri::fs::read_to_string(format!("/proc/self/task/{tid}/comm"))
            .map(|s| s.trim().to_owned())
            .unwrap_or_default();
        out.push_str(&format!("{tid} {name}: {}\n", eykt::stall::kernel(tid)));
    }
    out
}

fn tasks_text() -> String {
    let Some(handle) = RUNTIME.get() else {
        return "the runtime is not known yet".into();
    };
    // the dump never finishes while a worker is blocked for over 250 ms (tokio's note): this part's own time limit ends
    // the wait, and the part says so. A build without the dump says "not built in" (saman).
    saman::block_on_current(handle.task_dump())
}

// ---- the dump ----

/// PARTS run at once, each on a thread of its own; every one has WAIT from now, so the whole takes WAIT at most. The text:
/// a header with the pid and the time, then each part under its title, in order. A part that did not answer says so.
pub fn render(header: &str, parts: &[Part], wait: Duration) -> String {
    let started = crate::clock::real_now();
    let pending: Vec<_> = parts
        .iter()
        .map(|p| {
            let (tx, rx) = std::sync::mpsc::channel();
            let text = p.text.clone();
            let spawned = saman::spawn_thread("hub-stacks-part", move || {
                // a dump that gave up on this part no longer listens
                saman::delivered(tx.send(text()), "a stacks part");
            });
            (p.title, spawned.map(|_| rx))
        })
        .collect();
    let mut out = format!("{header}\n");
    for (title, rx) in pending {
        let body = match rx {
            Err(e) => format!("no thread to read it on: {e}"),
            Ok(rx) => {
                let left = wait.saturating_sub(started.elapsed());
                match rx.recv_timeout(left) {
                    Ok(text) => text,
                    Err(_) => format!(
                        "no answer within {} ms: this part is stuck (its thread is still in the thread list above)",
                        wait.as_millis()
                    ),
                }
            }
        };
        out.push_str(&format!("\n== {title} ==\n{}\n", body.trim_end()));
    }
    out
}

/// The dump made now into DIR, as `stacks-<unix ms>.txt`: its path.
pub fn dump_to(dir: &Path, parts: &[Part], wait: Duration) -> villa::Result<PathBuf> {
    let now = wall_ms();
    let header = format!(
        "ratatoskr stacks dump: pid {}, build {}, unix ms {now}",
        std::process::id(),
        crate::version::COMMIT
    );
    let text = render(&header, parts, wait);
    let path = dir.join(format!("{PREFIX}{now}{SUFFIX}"));
    eitri::fs::write(&path, text.as_bytes())
        .map_err(|e| villa::Error::io(format!("{}: {e}", path.display())))?;
    Ok(path)
}

// ---- the signal ----

/// The write end of the pipe the signal handler writes to.
static WAKE_FD: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_signal(_sig: libc::c_int) {
    let fd = WAKE_FD.load(Ordering::Relaxed);
    if fd >= 0 {
        let byte = 1u8;
        // SAFETY: write(2) is async-signal-safe; the pointer names one live byte. A full pipe (EAGAIN) drops the byte:
        // a dump is already waiting to be made.
        unsafe { libc::write(fd, (&raw const byte).cast(), 1) };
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
/// has anything to stall): RUNTIME is the hub's runtime, for the task dump.
pub fn install(dir: PathBuf, runtime: saman::Handle) -> villa::Result<()> {
    if RUNTIME.set(runtime).is_err() {
        tracing::debug!("stacks: the runtime was already set");
    }
    let (read_fd, write_fd) =
        pipe().map_err(|e| villa::Error::io(format!("the dump's pipe: {e}")))?;
    WAKE_FD.store(write_fd, Ordering::Relaxed);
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
    saman::spawn_thread("hub-stacks", move || {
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
            match dump_to(&dir, &parts(), PART_WAIT) {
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
