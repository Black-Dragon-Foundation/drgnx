//! Starting a child: an explicit environment, its own process group, SIGPIPE at its default, stderr kept as a bounded
//! tail, exactly one exit status. Descriptors: the child gets 0–2 and the [`PassFd`]s at their numbers, nothing
//! else. Sandboxed children start from one long-lived thread ([`spawn_pinned`]).
//!
//! A start never forks the hub: on Linux it is a `posix_spawn` that draugr calls itself (`crate::native`). Only
//! `Opts::deny_syscall` (a seccomp filter in the child, for a test harness) and systems other than Linux fork
//! (`launch_by_fork`). A child's exit is awaited on its pidfd.

use crate::native::{Proc, Started, StdChild};
use std::ffi::OsString;
use std::future::Future;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::{ChildStdin, ChildStdout};
use tokio::runtime::Handle;
use tokio::sync::oneshot;

/// The longest any wait of a start may take: the queue of the start's thread and the start itself, the spawner thread's
/// queue, the registration of the group. A missed deadline is an error that names the program, never a hang (a hub
/// whose start waits for ever stops every start behind it, and its index).
pub const START_DEADLINE: Duration = Duration::from_secs(90);

/// The error of a start that did not end within DEADLINE.
fn timed_out(program: &Path, what: &str, deadline: Duration) -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        format!(
            "starting {}: {what} did not answer within {deadline:?}",
            program.display()
        ),
    )
}

/// FUT, with a real-time bound: DEADLINE passed is the error of [`timed_out`] for PROGRAM and WHAT.
async fn within<T>(
    fut: impl Future<Output = T>,
    program: &Path,
    what: &str,
    deadline: Duration,
) -> io::Result<T> {
    stund::real::timeout(deadline, fut)
        .await
        .map_err(|_| timed_out(program, what, deadline))
}

/// How much of a child's stderr is kept, in characters.
pub const STDERR_TAIL_CHARS: usize = 8000;

/// What to start. `env` is the child's whole environment (build it with [`crate::env::build`]); `cwd` `None` keeps
/// the hub's. With `stdin_null` the child's stdin is `/dev/null`, otherwise a pipe ([`Child::take_stdin`]).
/// `pass_fds` are the descriptors the child gets beside 0–2, each at its `target` number. With `new_session` the child
/// leads a session of its own (`setsid` before exec) instead of only a process group: gleipnir's reduced-tier helper
/// must call `setsid()` itself, which a process-group leader cannot. Either way the child's pid is its group's.
///
/// [`spawn`] consumes the spec and drops its `PassFd`s once the child is started, so the parent keeps no copy of a
/// pipe end it waits on for EOF. Never keep a clone of a spec that has `pass_fds`.
#[derive(Debug, Clone)]
pub struct Spec {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env: Vec<(OsString, OsString)>,
    pub cwd: Option<PathBuf>,
    pub stdin_null: bool,
    pub pass_fds: Vec<PassFd>,
    pub new_session: bool,
}

/// Where one of a child's output streams goes: by default into a pipe the parent reads ([`Child::take_stdout`], the
/// stderr tail).
#[derive(Debug, Clone, Default)]
pub enum Redirect {
    /// A pipe: stdout is [`Child::take_stdout`]'s, stderr is kept as the tail.
    #[default]
    Pipe,
    /// `/dev/null`.
    Null,
    /// The parent's own stream.
    Inherit,
    /// The file behind this descriptor (a log): the child writes to it directly, the parent reads nothing.
    To(Arc<OwnedFd>),
}

impl Redirect {
    fn stdio(&self) -> io::Result<Stdio> {
        Ok(match self {
            Redirect::Pipe => Stdio::piped(),
            Redirect::Null => Stdio::null(),
            Redirect::Inherit => Stdio::inherit(),
            Redirect::To(fd) => Stdio::from(fd.try_clone()?),
        })
    }
}

/// What a start may ask for beside the [`Spec`] (`Opts::default()` is a plain [`spawn`]).
#[derive(Debug, Clone, Default)]
pub struct Opts {
    /// The terminal (a pty's slave) that becomes the child's controlling terminal: the session leader opens it with no
    /// `O_NOCTTY` (so no `TIOCSCTTY` runs in the child), so the spec must have `new_session`. For a shell on a pty, and a
    /// harness that tests what a program does on one.
    pub controlling_tty: Option<Arc<OwnedFd>>,
    /// The child's stdin is this descriptor's file (a pty's slave), whatever `Spec::stdin_null` says.
    pub stdin: Option<Arc<OwnedFd>>,
    /// The child's niceness, for a job that must not slow the editor: the child is started by a thread that has it (one
    /// kept spawner thread for each value, `on_spawner`), so it never runs at the hub's niceness.
    pub nice: Option<i32>,
    pub stdout: Redirect,
    pub stderr: Redirect,
    /// The child keeps the descriptors it inherits (3 and up are not closed at its exec): only for a harness that tests
    /// what a sandbox does with descriptors it was handed. Everything else gets 0–2 and its `pass_fds`.
    pub inherit_fds: bool,
    /// An outer seccomp filter on the child (after `no_new_privs`) that answers this syscall number with `EPERM` and
    /// allows the rest, with no architecture check: only for a harness that tests what a sandbox does when the
    /// system refuses a call it needs.
    pub deny_syscall: Option<libc::c_long>,
    /// The child stays in the parent's process group (no group of its own, no session unless `new_session`): for a child
    /// that the terminal's signals must reach with its parent (`drgnx --wait`), and for a harness that tests a helper
    /// which must make its own session, since a group leader cannot. Its pid is then not its group's: never end it with
    /// `kill_group`.
    pub inherit_group: bool,
    /// A test's holds on the jobs of this start, in order; it releases one by dropping its sender.
    #[cfg(test)]
    holds: Arc<Mutex<std::collections::VecDeque<mpsc::Receiver<()>>>>,
    /// Keep all of the child's stderr, not its tail ([`StderrTail::get_all`]): for a check that must see every byte.
    pub stderr_all: bool,
    /// The `pass_fds` may hold listening sockets: a networked job's own proxy listeners, which its job-exec serves. Off,
    /// a listening socket among them is the hub's, never given to a child, and a debug build refuses it.
    pub pass_listeners: bool,
    /// Whose process the child's group is (`groups::Owner`): a hub child (the default) is reaped by the next start and
    /// ended by the forced end; a job's process outlives the hub and is the job store's to adopt or end.
    pub owner: crate::groups::Owner,
}

/// A descriptor the child gets at the number `target` (3 or more; each target once). The same `fd` may go to
/// several targets.
#[derive(Debug, Clone)]
pub struct PassFd {
    pub fd: Arc<OwnedFd>,
    pub target: i32,
}

/// How many spawns were tried again because a target number changed hands (`child_fds`); for the test.
static GUARD_RETRIES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The device and inode of FD's file.
#[allow(clippy::useless_conversion, clippy::unnecessary_cast)]
fn file_id(fd: RawFd) -> Option<(u64, u64)> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: fstat writes one `stat` into a buffer of that size
    if unsafe { libc::fstat(fd, st.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: fstat succeeded, so it filled the buffer
    let st = unsafe { st.assume_init() };
    Some((st.st_dev as u64, st.st_ino as u64))
}

/// Whether FD is a listening socket, asked of the kernel (`SO_ACCEPTCONN`): no child is given one as a [`PassFd`] (the
/// hub's sockets: call 14's invariant). Checked in debug builds, with nothing kept to register.
fn is_listening(fd: RawFd) -> bool {
    let mut on: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: getsockopt writes one int into a buffer of that size
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_ACCEPTCONN,
            (&raw mut on).cast(),
            &mut len,
        )
    };
    rc == 0 && on != 0
}

/// Bytes of stderr kept: enough for [`STDERR_TAIL_CHARS`] characters of up to four bytes each.
const TAIL_BYTES: usize = STDERR_TAIL_CHARS * 4;
/// After the exit, how long [`Child::wait`] lets the stderr reader catch up (a grandchild may hold stderr open).
const TAIL_SETTLE: Duration = Duration::from_millis(200);

/// A running child. Its pid is also its process-group id. Dropped without [`Child::wait`], it keeps running and a
/// task of its runtime reaps it when it exits.
pub struct Child {
    proc: Proc,
    stdin: Option<ChildStdin>,
    stdout: Option<ChildStdout>,
    pid: i32,
    tail: Arc<Mutex<Vec<u8>>>,
    end: Arc<End>,
    reader: Option<saman::Task<()>>,
    exited: bool,
}

/// Whether the child's stderr has ended. Its one writer is the reader task (its [`EndsOnDrop`] guard), so an aborted
/// reader ends it too; the readers of the tail wait on it, never on a clock.
#[derive(Debug, Default)]
struct End {
    over: Mutex<bool>,
    changed: std::sync::Condvar,
}

/// Marks the stderr as ended when the reader task ends, however it ends.
struct EndsOnDrop(Arc<End>);

impl Drop for EndsOnDrop {
    fn drop(&mut self) {
        *saman::lock(&self.0.over) = true;
        self.0.changed.notify_all();
    }
}

/// Start `spec`'s program in a process group of its own (a session of its own with `new_session`), with exactly
/// `spec.env` as its environment, and SIGPIPE, SIGINT and SIGQUIT at their defaults, as under std's `Command` (a
/// background-job parent ignores INT and QUIT; a Rust parent ignores PIPE, and a child that inherited that would see
/// EPIPE in a pipeline that should end it: `yes | head` printing "Broken pipe"). std also clears the signal mask; no
/// other disposition is changed. No `PR_SET_PDEATHSIG`: it fires when the forking thread exits, and tokio's threads come and go.
///
/// The child gets 0–2 and each [`PassFd`] at its target, nothing else (the copies in `native::start`, then
/// `addclosefrom_np`). The spec is consumed: its `PassFd`s are dropped once the child is started. The start waits at
/// most [`START_DEADLINE`]; a missed deadline is an error that names the program.
pub async fn spawn(spec: Spec) -> io::Result<Child> {
    spawn_launch(spec, &Opts::default(), |_| {}, START_DEADLINE).await
}

/// The start of [`spawn`] and [`spawn_with`], with AFTER_MOVE as in [`start_with`] (a test makes the start slow there)
/// and DEADLINE for every wait of the start. The start runs on the spawner thread ([`on_spawner`]), never on the
/// runtime's worker (a loaded machine delays the `exec` by seconds) and never on a thread of its pool: a parent-death
/// signal (bwrap's `--die-with-parent`, `PR_SET_PDEATHSIG`) fires when the thread that started the child ends, and a
/// runtime ends an idle thread of its pool after 10 s. So no caller has to think of it. The spawner enters the caller's
/// runtime, which the child's pipes register with. A caller that stops waiting leaves no child: the group of one already
/// started is ended ([`Unowned`]). A panic in the start (the debug check that no listening socket is passed) comes back
/// as the error of the call, with its text. A start with a niceness goes to the spawner thread of that niceness: the
/// child has the niceness of the thread that starts it.
async fn spawn_launch(
    spec: Spec,
    opts: &Opts,
    after_move: impl FnOnce(&mut Moved) + Send + 'static,
    deadline: Duration,
) -> io::Result<Child> {
    if opts.nice.is_some() {
        return spawn_pinned_within(spec, opts, deadline).await;
    }
    let program = spec.program.clone();
    let started_opts = opts.clone();
    let runtime = Handle::current();
    let (reply, answer) = oneshot::channel();
    let hold = held(opts);
    on_spawner(
        None,
        Box::new(move |b, _| {
            hold(b);
            let _rt = runtime.enter();
            let started = caught(|| start_with(b, spec, &started_opts, after_move));
            // the caller may have stopped waiting: a child that comes back, or that nobody takes, ends ([`Unowned`])
            drop(reply.send(started.map(Unowned::new)));
        }),
    )?;
    let child = within(answer, &program, "the start", deadline)
        .await?
        .map_err(|_| io::Error::other("the spawn was lost"))??;
    registered(child, opts, &program, deadline).await
}

/// START, with a panic in it as its error: the spawner thread lives on.
fn caught<T>(start: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(start)).unwrap_or_else(|panic| {
        let why = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied())
            .unwrap_or("no text");
        Err(io::Error::other(format!(
            "the child's start panicked: {why}"
        )))
    })
}

/// The start of RUN on the spawner thread of niceness NICE, waited for on this thread. PROGRAM names it in an error,
/// and UNWANTED ends what was started when nobody waits any more.
fn started_there<T: Send + 'static>(
    b: &saman::Blocking,
    nice: Option<i32>,
    program: &Path,
    run: impl FnOnce(&saman::Blocking) -> io::Result<T> + Send + 'static,
    unwanted: fn(T),
) -> io::Result<T> {
    let (tx, rx) = mpsc::channel();
    on_spawner(
        nice,
        Box::new(move |b, nice_failed| {
            let started = match nice_failed {
                Some(errno) => Err(io::Error::from_raw_os_error(errno)),
                None => caught(|| run(b)),
            };
            if let Err(mpsc::SendError(Ok(child))) = tx.send(started) {
                // the caller stopped waiting: nobody owns this child
                unwanted(child);
            }
        }),
    )?;
    match saman::recv_timeout(b, &rx, START_DEADLINE) {
        Ok(started) => started,
        Err(_) => Err(timed_out(program, "the spawner thread", START_DEADLINE)),
    }
}

/// [`spawn`] for a caller that holds the [`saman::Blocking`] token and cannot await (the hub's start, which runs inside
/// a runtime, in a setup message that the queue's owner runs at once): the child is registered on the caller's thread.
pub fn spawn_now(b: &saman::Blocking, spec: Spec) -> io::Result<Child> {
    let runtime = Handle::current();
    let program = spec.program.clone();
    let child = started_there(
        b,
        None,
        &program,
        move |b| {
            let _rt = runtime.enter();
            start(b, spec).map(Unowned::new)
        },
        drop,
    )?
    .hand_over()?;
    let opts = Opts::default();
    if !opts.inherit_group {
        crate::groups::register(b, child.pid, opts.owner);
    }
    crate::oom::write_child(b, child.pid);
    Ok(child)
}

/// [`spawn`] with OPTS: redirected streams, a controlling terminal, niceness, all of stderr.
pub async fn spawn_with(spec: Spec, opts: &Opts) -> io::Result<Child> {
    spawn_launch(spec, opts, |_| {}, START_DEADLINE).await
}

/// CHILD registered as a live group of OPTS's owner (the forced end of the hub kills the live groups, `groups`), unless
/// it stays in its parent's group. The registration reads the child's start time in `/proc`, on saman's `FS` class. A
/// child that cannot be registered is killed: nothing would end it with the hub. The wait for it ends at DEADLINE.
async fn registered(
    child: Unowned,
    opts: &Opts,
    program: &Path,
    deadline: Duration,
) -> io::Result<Child> {
    if let Some(pid) = child.pid().filter(|_| !opts.inherit_group) {
        let owner = opts.owner;
        let hold = held(opts);
        let register = saman::blocking::FS.run("draugr-register", move |b| {
            hold(b);
            crate::groups::register(b, pid, owner)
        });
        within(register, program, "the registration of its group", deadline)
            .await?
            .map_err(io::Error::other)?;
    }
    let child = child.hand_over()?;
    crate::oom::child_started(child.id()).await;
    Ok(child)
}

/// A child that is started and not handed over yet. Dropped, it ends the child's group: a caller that stops waiting at
/// any point (the reply sent and not taken, the group's registration under way) leaves no child, and neither does a
/// start that fails after the child began.
struct Unowned(Option<Child>);

impl Unowned {
    fn new(child: Child) -> Unowned {
        Unowned(Some(child))
    }

    fn pid(&self) -> Option<i32> {
        self.0.as_ref().map(|c| c.pid)
    }

    /// The child, its caller's from now on.
    fn hand_over(mut self) -> io::Result<Child> {
        self.0
            .take()
            .ok_or_else(|| io::Error::other("the child was handed over already"))
    }
}

impl Drop for Unowned {
    fn drop(&mut self) {
        // the kill comes before the child's own drop, which lets its pid be reaped
        if let Some(child) = &self.0 {
            kill_cancelled(-child.pid);
        }
    }
}

/// [`spawn_with`] for a caller with no runtime: the child is a [`StdChild`] (its pipes the std ones, nothing keeps
/// its stderr), its group and descriptors as for [`spawn`], started like every other child of this crate, with no fork
/// of this process (except for `Opts::deny_syscall`, a test harness's seccomp filter, and systems other than Linux).
/// For a caller that blocks: a worker, a helper, a CLI. The start waits for the child to exec (and for the spawn lock), so the caller shows the
/// [`saman::Blocking`] token. It runs on the spawner thread (of its niceness, when it has one), so that the child does
/// not end with the caller's thread, and the wait for it ends at [`START_DEADLINE`].
pub fn spawn_direct(b: &saman::Blocking, spec: &Spec, opts: &Opts) -> io::Result<StdChild> {
    let (job_spec, job_opts) = (spec.clone(), opts.clone());
    started_there(
        b,
        opts.nice,
        &spec.program,
        move |b| start_std(b, &job_spec, &job_opts),
        |mut child| {
            if let Err(e) = child.kill() {
                tracing::debug!(error = %e, "the cancelled child was not killed");
            }
        },
    )
}

/// The start of [`spawn_direct`], on the calling thread.
fn start_std(b: &saman::Blocking, spec: &Spec, opts: &Opts) -> io::Result<StdChild> {
    Ok(StdChild::new(launch(b, spec, opts, |_| {})?))
}

/// The calling process becomes SPEC's program (`exec`): its environment is exactly `spec.env`, its directory `spec.cwd`,
/// its SIGPIPE, SIGINT and SIGQUIT at their defaults. Only returns on a failure, with its error:
/// for a wrapper that must be the traced command itself, not its parent. `pass_fds`, `new_session` and `opts` do not
/// apply (the process keeps the descriptors and session it has).
pub fn exec(spec: &Spec) -> io::Error {
    use std::os::unix::process::CommandExt;
    let mut cmd = std::process::Command::new(&spec.program);
    cmd.args(&spec.args)
        .env_clear()
        .envs(spec.env.iter().map(|(k, v)| (k, v)));
    if let Some(cwd) = &spec.cwd {
        cmd.current_dir(cwd);
    }
    // SAFETY: runs in the forked child before exec; signal(2) is async-signal-safe.
    unsafe {
        cmd.pre_exec(|| {
            for sig in [libc::SIGPIPE, libc::SIGINT, libc::SIGQUIT] {
                if libc::signal(sig, libc::SIG_DFL) == libc::SIG_ERR {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    cmd.exec()
}

/// [`spawn`], started from one long-lived thread, `draugr-spawner` (made on first use, kept for the process's life),
/// which enters the caller's runtime for the start. Every sandboxed child starts here: bwrap's `--die-with-parent` and
/// `PR_SET_PDEATHSIG` fire when the *creating thread* exits, so a child created from a pool thread would be killed when
/// that thread retires.
pub async fn spawn_pinned(spec: Spec) -> io::Result<Child> {
    spawn_pinned_with(spec, &Opts::default()).await
}

/// [`spawn_pinned`] with OPTS (a job's process: `owner: JobStore`). With `opts.nice` the start is on the spawner
/// thread of that niceness.
pub async fn spawn_pinned_with(spec: Spec, opts: &Opts) -> io::Result<Child> {
    spawn_pinned_within(spec, opts, START_DEADLINE).await
}

/// [`spawn_pinned_with`] with DEADLINE for the wait on the spawner thread (a queue behind a start that does not end).
async fn spawn_pinned_within(spec: Spec, opts: &Opts, deadline: Duration) -> io::Result<Child> {
    let program = spec.program.clone();
    let job_opts = opts.clone();
    let runtime = Handle::current();
    let (reply, answer) = oneshot::channel();
    let hold = held(opts);
    on_spawner(
        opts.nice,
        Box::new(move |b, nice_failed| {
            hold(b);
            let _rt = runtime.enter();
            let started = match nice_failed {
                Some(errno) => Err(io::Error::from_raw_os_error(errno)),
                None => start_with(b, spec, &job_opts, |_| {}),
            };
            // the forced end of the hub kills the live groups (`groups`); a child in its parent's group is not one of
            // them
            if let Ok(child) = &started
                && !job_opts.inherit_group
            {
                crate::groups::register(b, child.pid, job_opts.owner);
            }
            // the caller may have stopped waiting: a child that comes back, or that nobody takes, ends ([`Unowned`])
            drop(reply.send(started.map(Unowned::new)));
        }),
    )?;
    let started = within(answer, &program, "the spawner thread", deadline)
        .await?
        .map_err(|_| io::Error::other("the draugr-spawner thread is gone"))?
        .and_then(Unowned::hand_over);
    if let Ok(child) = &started {
        crate::oom::child_started(child.id()).await;
    }
    started
}

/// What a job of a start runs first: nothing.
#[cfg(not(test))]
fn held(_opts: &Opts) -> impl FnOnce(&saman::Blocking) + Send + 'static + use<> {
    |_| {}
}

/// What a job of a start runs first: in a test, the wait for the test to release it (the next of `Opts::holds`).
#[cfg(test)]
fn held(opts: &Opts) -> impl FnOnce(&saman::Blocking) + Send + 'static + use<> {
    let hold = saman::lock(&opts.holds).pop_front();
    move |b: &saman::Blocking| {
        if let Some(rx) = hold {
            // the test releases by the drop of its sender; the bound ends a test that never does
            assert_eq!(
                saman::recv_timeout(b, &rx, START_DEADLINE),
                Err(mpsc::RecvTimeoutError::Disconnected),
                "the test did not release this step"
            );
        }
    }
}

/// A start for a spawner thread. The second argument is the error number when the thread could not take its
/// niceness (its jobs then fail with it).
type Job = Box<dyn FnOnce(&saman::Blocking, Option<i32>) + Send>;

/// The spawner threads' queues: slot 0 is the plain `draugr-spawner`, slot `n + 21` the thread of niceness `n`
/// (-20..=19). Each is set once, when its thread starts (none when it could not start).
static SPAWNERS: [OnceLock<Option<mpsc::Sender<Job>>>; 41] = [const { OnceLock::new() }; 41];

/// Held by a test to stall the spawner threads before they start the next job.
#[cfg(test)]
static SPAWNER_STALL: Mutex<()> = Mutex::new(());

/// Give JOB to the spawner thread of niceness NICE, making the thread on first use. The threads never exit. On Linux
/// the niceness is a value of the thread, and a child has the niceness of the thread that creates it: so a child with a
/// niceness is started by a thread that has it from its start, and no instant exists in which the child runs at the
/// hub's niceness (a `setpriority` on the pid after the start would leave one: a shell's first children run before
/// it). An unprivileged thread cannot lower its niceness again, so one thread is kept for each value in use.
fn on_spawner(nice: Option<i32>, job: Job) -> io::Result<()> {
    let slot = nice.map_or(0, |n| usize::try_from(n.clamp(-20, 19) + 21).unwrap_or(0));
    let name = match nice {
        None => "draugr-spawner".to_owned(),
        Some(n) => format!("draugr-nice{n}"),
    };
    let tx = SPAWNERS[slot]
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel::<Job>();
            saman::spawn_thread(&name, move |b| {
                let failed = nice
                    .and_then(|n| set_thread_nice(n).err())
                    .map(|e| e.raw_os_error().unwrap_or(libc::EPERM));
                for job in rx {
                    // a test holds this to keep the spawner from starting a job it has queued
                    #[cfg(test)]
                    drop(saman::lock(&SPAWNER_STALL));
                    job(b, failed);
                }
            })
            .ok()
            .map(|_| tx)
        })
        .clone()
        .ok_or_else(|| io::Error::other(format!("the {name} thread could not start")))?;
    tx.send(job)
        .map_err(|_| io::Error::other("the draugr-spawner thread is gone"))
}

/// The calling thread's niceness (Linux: per thread; elsewhere `setpriority` is the process's).
fn set_thread_nice(nice: i32) -> io::Result<()> {
    // SAFETY: setpriority(2) with plain integers; `who` 0 is the calling thread on Linux.
    if unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, nice) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// SIGKILL to `target`, the process group of a child whose caller stopped waiting (`start` made the child a group
/// leader, so its pid names the group: a negative `target`).
fn kill_cancelled(target: i32) {
    #[cfg(test)]
    saman::lock(&CANCELLED).push((std::thread::current().id(), target));
    // SAFETY: kill(2) has no memory effects; `target` is a child this thread just started.
    unsafe { libc::kill(target, libc::SIGKILL) };
}

/// The targets `kill_cancelled` was given, each with the thread that dropped the child, for the tests.
#[cfg(test)]
static CANCELLED: Mutex<Vec<(std::thread::ThreadId, i32)>> = Mutex::new(Vec::new());

fn start(b: &saman::Blocking, spec: Spec) -> io::Result<Child> {
    start_with(b, spec, &Opts::default(), |_| {})
}

/// [`start`], with `after_move` run once the descriptors are held and before the spawn (a test closes a held number
/// there, as another thread of the process could).
fn start_with(
    b: &saman::Blocking,
    spec: Spec,
    opts: &Opts,
    after_move: impl FnOnce(&mut Moved),
) -> io::Result<Child> {
    let started = launch(b, &spec, opts, after_move);
    drop(spec);
    let started = started?;
    let pid = started.pid;
    // from here a drop of the handle reaps the child, however this function ends
    let proc = Proc::new(pid, Handle::try_current().ok());
    let (stdin, stdout, stderr) = match tokio_pipes(started) {
        Ok(pipes) => pipes,
        Err(e) => {
            kill_cancelled(-pid);
            return Err(e);
        }
    };
    let tail = Arc::new(Mutex::new(Vec::new()));
    let keep = if opts.stderr_all {
        usize::MAX
    } else {
        TAIL_BYTES
    };
    let end = Arc::new(End::default());
    let reader = stderr.map(|mut stderr| {
        let tail = Arc::clone(&tail);
        let ends = EndsOnDrop(Arc::clone(&end));
        saman::spawn("draugr-stderr-tail", async move {
            let _ends = ends;
            let mut buf = [0u8; 4096];
            while let Ok(n @ 1..) = stderr.read(&mut buf).await {
                let mut t = saman::lock(&tail);
                t.extend_from_slice(&buf[..n]);
                let over = t.len().saturating_sub(keep);
                t.drain(..over);
            }
        })
    });
    // a child with no stderr pipe has nothing to wait for
    if reader.is_none() {
        drop(EndsOnDrop(Arc::clone(&end)));
    }
    // its caller registers it as a live group (`registered`, or the spawner thread)
    Ok(Child {
        proc,
        stdin,
        stdout,
        pid,
        tail,
        end,
        reader,
        exited: false,
    })
}

/// A child's stdin, stdout and stderr as the parent holds them.
type Pipes = (
    Option<ChildStdin>,
    Option<ChildStdout>,
    Option<tokio::process::ChildStderr>,
);

/// The parent's ends of a start's pipes as tokio's, registered with the runtime this runs in.
fn tokio_pipes(started: Started) -> io::Result<Pipes> {
    Ok((
        started
            .stdin
            .map(|fd| ChildStdin::from_std(std::process::ChildStdin::from(fd)))
            .transpose()?,
        started
            .stdout
            .map(|fd| ChildStdout::from_std(std::process::ChildStdout::from(fd)))
            .transpose()?,
        started
            .stderr
            .map(|fd| tokio::process::ChildStderr::from_std(std::process::ChildStderr::from(fd)))
            .transpose()?,
    ))
}

/// The spawns this process has tried since it began.
static STARTED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many processes this process has tried to start (every way in goes through one function). A test that says a
/// path "runs no process" reads it before and after; a look at a device, a timer's work, an idle minute.
pub fn started() -> u64 {
    STARTED.load(std::sync::atomic::Ordering::Relaxed)
}

/// The checks every start makes, and the count of [`started`].
fn checks(spec: &Spec, opts: &Opts) -> io::Result<()> {
    STARTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if opts.controlling_tty.is_some() && !spec.new_session {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a controlling terminal needs new_session",
        ));
    }
    if cfg!(debug_assertions) && !opts.pass_listeners {
        debug_assert!(
            !spec.pass_fds.iter().any(|p| is_listening(p.fd.as_raw_fd())),
            "a hub's listening socket was passed to a child"
        );
    }
    Ok(())
}

/// The start of every child that draugr holds ([`Child`], [`StdChild`]): the checks, then, on Linux with glibc,
/// `native::start` (`posix_spawn`, no fork of this process). A seccomp filter (`Opts::deny_syscall`, only a test harness
/// asks for one), other systems than Linux and Linux on musl (no `addclosefrom_np`) take [`launch_by_fork`].
fn launch(
    b: &saman::Blocking,
    spec: &Spec,
    opts: &Opts,
    after_move: impl FnOnce(&mut Moved),
) -> io::Result<Started> {
    checks(spec, opts)?;
    #[cfg(all(target_os = "linux", not(target_env = "musl")))]
    if opts.deny_syscall.is_none() {
        return crate::native::start(b, spec, opts, after_move);
    }
    #[cfg(not(all(target_os = "linux", not(target_env = "musl"))))]
    let _no_lookup_here = b;
    let mut child = launch_by_fork(spec, opts, after_move)?;
    let pid =
        i32::try_from(child.id()).map_err(|_| io::Error::other("the child's pid does not fit"))?;
    Ok(Started {
        pid,
        stdin: child.stdin.take().map(OwnedFd::from),
        stdout: child.stdout.take().map(OwnedFd::from),
        stderr: child.stderr.take().map(OwnedFd::from),
    })
}

/// The start that forks: std's `Command` with a `pre_exec` closure that sets up the child (session, signals,
/// descriptors, niceness, terminal, seccomp filter). Only a test harness (`Opts::deny_syscall`), systems with no
/// `posix_spawn` start of ours (not Linux) and Linux on musl come here: the fork of a hub stops its other threads.
fn launch_by_fork(
    spec: &Spec,
    opts: &Opts,
    after_move: impl FnOnce(&mut Moved),
) -> io::Result<std::process::Child> {
    // A target that holds another file in the child than it did in the parent (`child_fds`) is a spawn tried again:
    // the numbers are held anew. A few tries; a process that closes and opens descriptors that fast is refused.
    let mut after_move = Some(after_move);
    let mut tries = 0;
    loop {
        let mut moved = move_above_targets(&spec.pass_fds)?;
        if let Some(f) = after_move.take() {
            f(&mut moved);
        }
        let expect = std::mem::take(&mut moved.expect);
        let mut cmd = std::process::Command::new(&spec.program);
        cmd.args(&spec.args)
            .env_clear()
            .envs(spec.env.iter().map(|(k, v)| (k, v)))
            .stdin(match &opts.stdin {
                Some(fd) => Stdio::from(fd.try_clone()?),
                None if spec.stdin_null => Stdio::null(),
                None => Stdio::piped(),
            })
            .stdout(opts.stdout.stdio()?)
            .stderr(opts.stderr.stdio()?);
        // std's setpgid runs before the pre_exec closure, and a group leader cannot setsid: so one or the other.
        let new_session = spec.new_session;
        if !new_session && !opts.inherit_group {
            cmd.process_group(0);
        }
        if let Some(cwd) = &spec.cwd {
            cmd.current_dir(cwd);
        }
        let pairs = moved.pairs.clone();
        let guarded = !expect.is_empty();
        let inherit = opts.inherit_fds;
        let filter = opts.deny_syscall.map(filter::deny).transpose()?;
        let (nice, tty) = (
            opts.nice,
            opts.controlling_tty.as_ref().map(|f| f.as_raw_fd()),
        );
        // SAFETY: runs in the forked child before exec; setsid(2), signal(2), close_range(2), fcntl(2), getrlimit(2)
        // and dup2(2) are async-signal-safe and nothing here allocates (`pairs` was built in the parent). std runs
        // pre_exec closures after it has reset SIGPIPE to the default and set up 0–2.
        unsafe {
            cmd.pre_exec(move || {
                if new_session && libc::setsid() < 0 {
                    return Err(io::Error::last_os_error());
                }
                // a parent run as a background job ignores INT and QUIT, and a Rust parent ignores PIPE; exec keeps an
                // ignored signal ignored, so each is put back to its default, as std does for PIPE
                for sig in [libc::SIGPIPE, libc::SIGINT, libc::SIGQUIT] {
                    if libc::signal(sig, libc::SIG_DFL) == libc::SIG_ERR {
                        return Err(io::Error::last_os_error());
                    }
                }
                child_fds(&pairs, &expect, inherit)?;
                if let Some(n) = nice
                    && libc::setpriority(libc::PRIO_PROCESS, 0, n) < 0
                {
                    return Err(io::Error::last_os_error());
                }
                if let Some(fd) = tty
                    && libc::ioctl(fd, libc::TIOCSCTTY as _, 0) < 0
                {
                    return Err(io::Error::last_os_error());
                }
                if let Some(f) = &filter {
                    filter::install(f)?;
                }
                Ok(())
            });
        }
        // under hlaup's lock where unshare is refused: a file written meanwhile is never held open by this fork
        let r = hlaup::spawn(|| cmd.spawn());
        drop(moved);
        match r {
            Err(e) if guarded && tries < 4 && e.raw_os_error() == Some(libc::EBUSY) => {
                tries += 1;
                GUARD_RETRIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            r => return r,
        }
    }
}

/// The syscall filter of a child: seccomp, a Linux feature.
#[cfg(target_os = "linux")]
mod filter {
    use std::io;

    pub(super) type Filter = Vec<libc::sock_filter>;

    /// A filter that answers `nr` with EPERM and allows everything else (no architecture check).
    pub(super) fn deny(nr: libc::c_long) -> io::Result<Filter> {
        const LD_W_ABS: u16 = 0x20; // BPF_LD | BPF_W | BPF_ABS
        const JEQ_K: u16 = 0x15; // BPF_JMP | BPF_JEQ | BPF_K
        const RET_K: u16 = 0x06; // BPF_RET | BPF_K
        let nr = u32::try_from(nr).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "a syscall number out of range")
        })?;
        let f = |code, jt, jf, k| libc::sock_filter { code, jt, jf, k };
        Ok(vec![
            f(LD_W_ABS, 0, 0, 0),
            f(JEQ_K, 0, 1, nr),
            f(RET_K, 0, 0, libc::SECCOMP_RET_ERRNO | libc::EPERM as u32),
            f(RET_K, 0, 0, libc::SECCOMP_RET_ALLOW),
        ])
    }

    /// F on this process.
    ///
    /// # Safety
    /// Only in a forked child before exec: prctl(2) is async-signal-safe and nothing here allocates.
    pub(super) unsafe fn install(f: &Filter) -> io::Result<()> {
        let prog = libc::sock_fprog {
            len: f.len() as libc::c_ushort,
            filter: f.as_ptr().cast_mut(),
        };
        // SAFETY: `prog` points at `f`, which lives for both calls
        let failed = unsafe {
            libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
                || libc::prctl(
                    libc::PR_SET_SECCOMP,
                    libc::SECCOMP_MODE_FILTER,
                    &prog as *const libc::sock_fprog,
                ) != 0
        };
        if failed {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

/// No syscall filter off Linux: a spawn that asks for one is refused, never started without it.
#[cfg(not(target_os = "linux"))]
mod filter {
    use std::io;

    pub(super) enum Filter {}

    pub(super) fn deny(_nr: libc::c_long) -> io::Result<Filter> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "this platform has no syscall filter, so a child with a denied syscall cannot start",
        ))
    }

    /// # Safety
    /// As the Linux one's; there is no value to call it with.
    pub(super) unsafe fn install(f: &Filter) -> io::Result<()> {
        match *f {}
    }
}

/// The parent's side of passing descriptors: each source moved above the highest target, and the free numbers from
/// 3 to the highest target held, both until the child is started.
pub(crate) struct Moved {
    /// (the moved source, its target), for the child.
    pub(crate) pairs: Vec<(RawFd, RawFd)>,
    pub(crate) held: Vec<OwnedFd>,
    /// Each target number with the device and inode of the file open on it when the fillers were set: a filler, or
    /// a descriptor the process already held there. Only the forking start has fillers.
    expect: Vec<(RawFd, (u64, u64))>,
}

impl Moved {
    /// Nothing held yet.
    #[cfg(all(target_os = "linux", not(target_env = "musl")))]
    pub(crate) fn none() -> Moved {
        Moved {
            pairs: Vec::new(),
            held: Vec::new(),
            expect: Vec::new(),
        }
    }
}

/// Validates the targets (each 3 or more, each once) and gives the number above the highest one: the copies of the
/// sources are made from there up, so no `dup2` in the child overwrites a source not yet copied.
pub(crate) fn targets_above(pass: &[PassFd]) -> io::Result<RawFd> {
    let mut targets: Vec<RawFd> = pass.iter().map(|p| p.target).collect();
    targets.sort_unstable();
    let max = targets.last().copied().unwrap_or(2);
    let valid = targets.first().is_none_or(|&t| t >= 3) && targets.windows(2).all(|w| w[0] != w[1]);
    max.checked_add(1).filter(|_| valid).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "a passed descriptor's target is below 3, too large, or given twice",
        )
    })
}

/// Validates the targets, then copies every source with `F_DUPFD_CLOEXEC` to a number above the highest target, so no
/// `dup2` in the child overwrites a source not yet copied.
///
/// Then every free number from 3 to the highest target is filled with a close-on-exec copy until the child is
/// started. std opens the socket that reports a failed exec just before it forks, at the lowest free number; on a
/// target, the child's `dup2` would close it, and a failed exec would look like a start.
fn move_above_targets(pass: &[PassFd]) -> io::Result<Moved> {
    let above = targets_above(pass)?;
    let max = above - 1;
    let mut moved = Moved {
        pairs: Vec::with_capacity(pass.len()),
        held: Vec::with_capacity(pass.len()),
        expect: Vec::new(),
    };
    for p in pass {
        let fd = dup_cloexec(p.fd.as_raw_fd(), above)?;
        moved.pairs.push((fd.as_raw_fd(), p.target));
        moved.held.push(fd);
    }
    if let Some(&(first, _)) = moved.pairs.first() {
        loop {
            let filler = dup_cloexec(first, 3)?;
            if filler.as_raw_fd() > max {
                break;
            }
            moved.held.push(filler);
        }
        moved.expect = pass
            .iter()
            .filter_map(|p| file_id(p.target).map(|id| (p.target, id)))
            .collect();
    }
    Ok(moved)
}

pub(crate) fn dup_cloexec(fd: RawFd, lowest: RawFd) -> io::Result<OwnedFd> {
    // SAFETY: fcntl(2) on a descriptor we hold; on success the new descriptor is ours alone.
    let new = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, lowest) };
    if new < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `new` was just returned by fcntl and is owned by nobody else.
    Ok(unsafe { OwnedFd::from_raw_fd(new) })
}

/// In the forked child: every descriptor from 3 up is marked close-on-exec, then each moved source is `dup2`'d to
/// its target (`dup2` clears close-on-exec on the copy). So the child keeps exactly 0–2 and its targets, also
/// against descriptors the hub inherited without close-on-exec (from systemd, launchd or the host). No allocation.
///
/// Before any `dup2`, no target may hold another file than it did when the fillers were set (`Moved::expect`): a
/// number another thread of the parent closed after that can be the one std opened for reporting a failed exec, and
/// a `dup2` onto it would make that failure look like a start (GL-T6-1). Then the child refuses to go on (`EBUSY`),
/// and the failure comes back through the intact report socket. A number that is simply closed now is fine: nothing
/// took it, and the `dup2` fills it.
fn child_fds(
    pairs: &[(RawFd, RawFd)],
    expect: &[(RawFd, (u64, u64))],
    inherit: bool,
) -> io::Result<()> {
    for &(target, id) in expect {
        if file_id(target).is_some_and(|now| now != id) {
            return Err(io::Error::from_raw_os_error(libc::EBUSY));
        }
    }
    if !inherit {
        cloexec_from(3);
    }
    for &(src, target) in pairs {
        // SAFETY: dup2(2) on descriptors this child holds.
        while unsafe { libc::dup2(src, target) } < 0 {
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e);
            }
        }
    }
    Ok(())
}

/// Marks every descriptor from `first` up close-on-exec. Linux and Android (the same kernel call):
/// `close_range(first, ~0, CLOSE_RANGE_CLOEXEC)`; a kernel before 5.11 refuses it and the loop does the work.
/// No allocation, so it may run between a fork and an exec (the escape harness's runs without a sandbox use it too).
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn cloexec_from(first: RawFd) {
    const CLOSE_RANGE_CLOEXEC: libc::c_uint = 1 << 2;
    // SAFETY: a raw system call with integer arguments.
    let r = unsafe {
        libc::syscall(
            libc::SYS_close_range,
            first as libc::c_uint,
            libc::c_uint::MAX,
            CLOSE_RANGE_CLOEXEC,
        )
    };
    if r != 0 {
        cloexec_loop(first);
    }
}

/// Marks every descriptor from `first` up close-on-exec. macOS and the rest: no `close_range` with a close-on-exec
/// flag, so the loop. (Android is the branch above.)
#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub fn cloexec_from(first: RawFd) {
    cloexec_loop(first);
}

/// `fcntl(F_SETFD, FD_CLOEXEC)` on every number from `first` to the descriptor limit (a closed number answers
/// `EBADF`). An unlimited limit is taken as 2^20, Linux's default `nr_open`.
fn cloexec_loop(first: RawFd) {
    let mut lim = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit(2) writes into `lim`.
    let end = if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) } == 0 {
        lim.rlim_cur.min(1 << 20) as RawFd
    } else {
        1 << 20
    };
    for fd in first..end {
        // SAFETY: fcntl(2) with an integer argument; FD_CLOEXEC is the only descriptor flag.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
}

impl Child {
    /// The child's pid, which is also its process-group id.
    pub fn id(&self) -> i32 {
        self.pid
    }

    /// The child's stdin (a pipe unless the spec had `stdin_null`). [`Child::wait`] closes it if it was not taken.
    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.stdin.take()
    }

    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.stdout.take()
    }

    /// The exit status, once: `Ok(Some(status))` the first time, `Ok(None)` on every later call.
    pub async fn wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if self.exited {
            return Ok(None);
        }
        // the stdin is closed first, as tokio's `Child::wait` does: a child that reads it to its end can then end
        drop(self.stdin.take());
        let status = self.proc.wait_async().await?;
        self.exited = true;
        crate::groups::forget(self.pid);
        if let Some(reader) = self.reader.take() {
            // real time, whatever clock a test installed: the grandchild holding stderr open is a real process
            tokio::select! {
                _ = reader => {}
                () = stund::real::sleep(TAIL_SETTLE) => {}
            }
        }
        Ok(Some(status))
    }

    /// [`Child::wait`], but once DEADLINE has passed on the installed clock the child's whole process group is killed
    /// (SIGKILL: a grandchild in the group goes too) and its status is the kill's. The processes standard's deadline
    /// (docs/develop/standards/processes.md).
    pub async fn wait_deadline(&mut self, deadline: Duration) -> io::Result<Option<ExitStatus>> {
        if let Ok(done) = stund::timeout(deadline, self.wait()).await {
            return done;
        }
        // SAFETY: kill(2) on the child's own group (its pid is the group's id, never ours: `spawn` makes a new group)
        if unsafe { libc::kill(-self.pid, libc::SIGKILL) } != 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::ESRCH) {
                return Err(e);
            }
        }
        self.wait().await
    }

    /// The last [`STDERR_TAIL_CHARS`] characters the child wrote to stderr so far (invalid UTF-8 replaced).
    pub fn stderr_tail(&self) -> String {
        self.stderr().get()
    }

    /// The same tail as a handle that outlives a move of the child (into a task that waits for it).
    pub fn stderr(&self) -> StderrTail {
        StderrTail(self.tail.clone(), self.end.clone())
    }
}

/// A child's stderr tail, readable from anywhere while the child runs and after ([`Child::stderr`]).
#[derive(Clone, Debug)]
pub struct StderrTail(Arc<Mutex<Vec<u8>>>, Arc<End>);

impl StderrTail {
    /// [`Child::stderr_tail`].
    pub fn get(&self) -> String {
        let bytes = saman::lock(&self.0);
        let text = String::from_utf8_lossy(&bytes);
        let skip = text.chars().count().saturating_sub(STDERR_TAIL_CHARS);
        text.chars().skip(skip).collect()
    }

    /// The tail once the child's stderr has ended (the child ended, or closed it): the reader that fills the tail marks
    /// the end, and this wakes on that. WITHIN bounds the wait for a child that keeps its stderr open.
    pub fn ended(&self, within: Duration) -> String {
        let over = saman::lock(&self.1.over);
        // timer: deadline — the caller's own bound; the reader's end wakes this sooner
        drop(
            self.1
                .changed
                .wait_timeout_while(over, within, |over| !*over)
                .unwrap_or_else(|e| e.into_inner()),
        );
        self.get()
    }

    /// Everything kept: all of stderr when the child was started with `Opts::stderr_all`, else the tail's bytes.
    pub fn get_all(&self) -> String {
        String::from_utf8_lossy(&saman::lock(&self.0)).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, BufReader};

    fn sh(script: &str, stdin_null: bool) -> Spec {
        Spec {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            env: crate::env::build(&["PATH"], &[], &[]),
            cwd: None,
            stdin_null,
            pass_fds: vec![],
            new_session: false,
        }
    }

    fn pipe() -> (OwnedFd, OwnedFd) {
        let mut fds = [0; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: pipe(2) just returned these two descriptors, owned by nobody else.
        let (r, w) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        for fd in [&r, &w] {
            assert_eq!(
                unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) },
                0
            );
        }
        (r, w)
    }

    /// Everything readable from `r` until EOF, or the timeout when no EOF came within 30 s (a writer is still open; the
    /// deadline only bounds a failure).
    fn read_to_eof(
        b: &saman::Blocking,
        r: OwnedFd,
    ) -> Result<String, std::sync::mpsc::RecvTimeoutError> {
        let (tx, rx) = std::sync::mpsc::channel();
        saman::spawn_thread("read-to-eof", move |_| {
            let mut s = String::new();
            if let Err(e) = io::Read::read_to_string(&mut std::fs::File::from(r), &mut s) {
                tracing::debug!(error = %e, "the read ended early");
            }
            if tx.send(s).is_err() {
                tracing::debug!("the reader gave up first");
            }
        })
        .unwrap();
        saman::recv_timeout(b, &rx, Duration::from_secs(30))
    }

    fn pass(fd: &Arc<OwnedFd>, target: i32) -> PassFd {
        PassFd {
            fd: Arc::clone(fd),
            target,
        }
    }

    /// The debug check panics ("a hub's listening socket was passed to a child") on the start's thread, which the async
    /// spawn gives back as the error of the call, never as a child.
    #[cfg(debug_assertions)]
    #[test]
    fn a_hubs_listening_socket_is_never_passed() {
        let dir = tempfile::tempdir().unwrap();
        let sock =
            saman::entry(|b| eitri::socket::listen_unix(b, dir.path().join("s")).unwrap()).unwrap();
        saman::block_on_current(async {
            let fd = Arc::new(OwnedFd::from(sock.try_clone().unwrap()));
            let mut spec = sh("exit 0", true);
            spec.pass_fds.push(pass(&fd, 3));
            let Err(e) = spawn(spec).await else {
                panic!("a listening socket was passed to a child");
            };
            assert!(
                e.to_string()
                    .contains("a hub's listening socket was passed to a child"),
                "{e}"
            );
        })
    }

    #[test]
    fn passed_fds_arrive_at_their_numbers() {
        saman::entry(|b| {
            saman::block_on_current(async {
                // Targets 3, 4, 5, listed out of order.
                let pipes: Vec<_> = (0..3).map(|_| pipe()).collect();
                let mut spec = sh(
                    "for n in 3 4 5; do echo fd$n > /dev/fd/$n; done; exit 0",
                    true,
                );
                for (i, target) in [(0, 5), (1, 3), (2, 4)] {
                    spec.pass_fds.push(PassFd {
                        fd: Arc::new(pipes[i].1.try_clone().unwrap()),
                        target,
                    });
                }
                let reads: Vec<OwnedFd> = pipes.into_iter().map(|(r, _)| r).collect();
                let mut child = spawn(spec).await.unwrap();
                assert!(child.wait().await.unwrap().unwrap().success());
                let got: Vec<_> = reads.into_iter().map(|r| read_to_eof(b, r)).collect();
                assert_eq!(
                    got,
                    [Ok("fd5\n".into()), Ok("fd3\n".into()), Ok("fd4\n".into())]
                );

                // Targets that are the sources' own numbers, rotated: a dup2 in list order would overwrite a source
                // before it is moved.
                let pipes: Vec<_> = (0..3).map(|_| pipe()).collect();
                let nums: Vec<i32> = pipes.iter().map(|(_, w)| w.as_raw_fd()).collect();
                let script = format!(
                    "for n in {} {} {}; do echo fd$n > /dev/fd/$n; done; exit 0",
                    nums[0], nums[1], nums[2]
                );
                let mut spec = sh(&script, true);
                let (reads, writes): (Vec<OwnedFd>, Vec<OwnedFd>) = pipes.into_iter().unzip();
                let writes: Vec<Arc<OwnedFd>> = writes.into_iter().map(Arc::new).collect();
                for i in 0..3 {
                    spec.pass_fds.push(pass(&writes[i], nums[(i + 1) % 3]));
                }
                drop(writes);
                let mut child = spawn(spec).await.unwrap();
                assert!(child.wait().await.unwrap().unwrap().success());
                let got: Vec<_> = reads.into_iter().map(|r| read_to_eof(b, r)).collect();
                let want: Vec<_> = (0..3)
                    .map(|i| Ok(format!("fd{}\n", nums[(i + 1) % 3])))
                    .collect();
                assert_eq!(got, want);
            })
        })
        .unwrap();
    }

    #[test]
    fn nothing_else_leaks() {
        saman::block_on_current(async {
            // The parent holds a descriptor without close-on-exec, above the targets.
            let (_r, w) = pipe();
            let leaky = unsafe { libc::fcntl(w.as_raw_fd(), libc::F_DUPFD, 100) };
            assert!(leaky >= 100);
            // SAFETY: fcntl just returned this descriptor.
            let leaky = unsafe { OwnedFd::from_raw_fd(leaky) };
            assert_eq!(
                unsafe { libc::fcntl(leaky.as_raw_fd(), libc::F_SETFD, 0) },
                0
            );
            assert_eq!(unsafe { libc::fcntl(leaky.as_raw_fd(), libc::F_GETFD) }, 0);
            let pipes: Vec<_> = (0..3).map(|_| pipe()).collect();
            // The shell's own descriptors, tested by `[ -e /dev/fd/N ]` (a stat; the shell opens nothing for it).
            let mut spec = sh(
                "i=0; while [ $i -lt 512 ]; do [ -e /dev/fd/$i ] && printf '%s ' $i; i=$((i+1)); done",
                true,
            );
            for (i, (_, w)) in pipes.iter().enumerate() {
                spec.pass_fds
                    .push(pass(&Arc::new(w.try_clone().unwrap()), 3 + i as i32));
            }
            let mut child = spawn(spec).await.unwrap();
            let mut out = String::new();
            child
                .take_stdout()
                .unwrap()
                .read_to_string(&mut out)
                .await
                .unwrap();
            assert!(child.wait().await.unwrap().unwrap().success());
            assert_eq!(
                out.trim_end(),
                "0 1 2 3 4 5",
                "leaky fd {}",
                leaky.as_raw_fd()
            );
        })
    }

    #[test]
    fn spawn_drops_passed_fds() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let (r, w) = pipe();
                let mut spec = sh("exit 0", true);
                spec.pass_fds.push(PassFd {
                    fd: Arc::new(w),
                    target: 3,
                });
                let mut child = spawn(spec).await.unwrap();
                assert!(child.wait().await.unwrap().unwrap().success());
                assert_eq!(
                    read_to_eof(b, r),
                    Ok(String::new()),
                    "a copy of the write end is still open"
                );
            })
        })
        .unwrap();
    }

    /// GL-T6-1: another thread closes a held number that is a target; std's exec-report socket may take it, and the
    /// child's `dup2` onto it must not make a failed exec look like a start: the child stops (`EBUSY`), the spawn is
    /// tried again, and the exec failure is then reported as it is.
    ///
    /// Fd numbers are the process's: under `cargo test` the other tests' threads open files meanwhile and can take the
    /// numbers this test frees before std's report pipe does, so the guard never fires (the escape lane, 2026-11-22).
    /// The test therefore runs itself again as the only test of a process of its own (nextest gives each test one).
    #[cfg(target_os = "linux")] // the start it forks for is the seccomp filter's
    #[test]
    fn a_failed_exec_is_reported_when_a_held_number_was_closed() {
        saman::block_on_current(async {
            const NAME: &str =
                "spawn::tests::a_failed_exec_is_reported_when_a_held_number_was_closed";
            if stig::var_os("DRAUGR_TEST_ALONE").is_none() {
                let out = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", NAME, "--test-threads", "1", "--nocapture"])
                    .env("DRAUGR_TEST_ALONE", "1")
                    .output()
                    .unwrap();
                let text = format!(
                    "{}{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
                assert!(out.status.success(), "the test alone failed:\n{text}");
                assert!(
                    text.contains("1 passed"),
                    "the test alone did not run:\n{text}"
                );
                return;
            }
            let (_r, w) = pipe();
            let w = Arc::new(w);
            let mut spec = sh("exit 0", true);
            spec.program = "/nonexistent/glp-no-such-program".into();
            // targets 3..=40, every filler gone: std opens /dev/null, two pipes for stdout and stderr, then its report pipe,
            // on the lowest free numbers (the test process holds most of 3..22), so the report pipe's write end (the
            // child's) lands on a target
            spec.pass_fds = (3..=40).map(|t| pass(&w, t)).collect();
            let before = GUARD_RETRIES.load(std::sync::atomic::Ordering::Relaxed);
            // the forking start (a seccomp filter asks for it): the other start has no report socket to guard
            let forking = Opts {
                deny_syscall: Some(libc::SYS_uname),
                ..Opts::default()
            };
            let err = saman::spawn_blocking("forking-start", move |b| {
                start_with(b, spec, &forking, |moved| {
                    moved.held.retain(|f| f.as_raw_fd() > 40)
                })
            })
            .await
            .expect("the start thread ran")
            .err()
            .expect("a failed exec is an error");
            // the guard stopped the first try (EBUSY), the second try held the numbers again and std reported the exec
            assert!(
                GUARD_RETRIES.load(std::sync::atomic::Ordering::Relaxed) > before,
                "the guard never fired"
            );
            assert_eq!(err.raw_os_error(), Some(libc::ENOENT), "{err}");
        })
    }

    #[test]
    fn bad_targets_are_refused() {
        saman::block_on_current(async {
            // 2_000_000: above any descriptor limit (Linux's nr_open is at most 2^20 by default), so the parent's
            // F_DUPFD_CLOEXEC refuses it (EINVAL).
            for targets in [vec![2], vec![-1], vec![3, 3], vec![2_000_000]] {
                let (_r, w) = pipe();
                let w = Arc::new(w);
                let mut spec = sh("exit 0", true);
                spec.pass_fds = targets.iter().map(|&t| pass(&w, t)).collect();
                let err = spawn(spec).await.err().expect("refused");
                assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{targets:?}");
            }
        })
    }

    // Linux only, as the next test.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_direct_start_outlives_its_callers_thread() {
        saman::entry(|b| {
            let args = [
                "--pdeathsig",
                "KILL",
                "--",
                "/bin/sh",
                "-c",
                "echo ready; sleep 1",
            ];
            let spec = Spec {
                program: "/usr/bin/setpriv".into(),
                args: args.map(OsString::from).to_vec(),
                ..sh("", false)
            };
            let short = saman::spawn_thread("short", move |b| {
                let mut child = spawn_direct(b, &spec, &Opts::default()).unwrap();
                // the death signal is set once the program speaks
                let mut line = String::new();
                let out = child.stdout.take().unwrap();
                std::io::BufRead::read_line(&mut std::io::BufReader::new(out), &mut line).unwrap();
                assert_eq!(line, "ready\n");
                child
            })
            .unwrap();
            let mut child = saman::join(b, short).unwrap();
            let status = child.wait().unwrap();
            assert!(status.success(), "{status:?}");
        })
        .unwrap();
    }

    // Linux only: PR_SET_PDEATHSIG is a Linux prctl (Android: the same kernel, but the test needs util-linux's
    // setpriv, which Android lacks).
    #[cfg(target_os = "linux")]
    #[test]
    fn pinned_spawn_survives_its_callers_thread() {
        use tokio::io::AsyncWriteExt;
        // The runtime reports each thread that retires (its tid, from the thread itself).
        let (stopped_tx, mut stopped) = tokio::sync::mpsc::unbounded_channel();
        let rt = saman::Executor::tuned(1, |b| {
            b.thread_keep_alive(Duration::from_millis(100))
                .on_thread_stop(move || {
                    // a closed channel means the test ended first
                    stopped_tx
                        .send(unsafe { libc::gettid() })
                        .unwrap_or_default();
                });
        })
        .unwrap();
        rt.block_on(async {
            let spec = Spec {
                program: "/usr/bin/setpriv".into(),
                args: [
                    "--pdeathsig",
                    "KILL",
                    "--",
                    "/bin/sh",
                    "-c",
                    "read x; echo alive",
                ]
                .map(OsString::from)
                .to_vec(),
                ..sh("", false)
            };
            let mut child = saman::spawn_blocking("pinned-spawn", |_| {
                Handle::current().block_on(spawn_pinned(spec))
            })
            .await
            .unwrap()
            .unwrap();
            // The blocking thread retires after 100 ms idle; a child forked there would get SIGKILL as the thread
            // exits. Wait for the retirement itself: the runtime says it is stopping, and its /proc entry goes after
            // the kernel has sent the signals of its exit. (The deadline only bounds a failure.)
            let tid = stund::real::timeout(Duration::from_secs(30), stopped.recv())
                .await
                .expect("the blocking thread retired within 30 s")
                .expect("the runtime is running");
            let entry = format!("/proc/self/task/{tid}");
            stund::real::timeout(Duration::from_secs(30), async {
                while eitri::fs::present_async(&std::path::Path::new(&entry)).await {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the retired thread exited within 30 s");
            // Alive now means alive for good: the child answers, and a SIGKILL sent before this would have ended it.
            let mut stdin = child.take_stdin().unwrap();
            stdin.write_all(b"\n").await.unwrap();
            let mut lines = BufReader::new(child.take_stdout().unwrap()).lines();
            let said = lines.next_line().await.unwrap();
            if said.is_none() {
                unsafe { libc::kill(-child.id(), libc::SIGKILL) };
            }
            assert_eq!(
                said.as_deref(),
                Some("alive"),
                "the child died with its caller's thread"
            );
            assert!(child.wait().await.unwrap().unwrap().success());
        });
    }

    /// GL-T6-3: a caller that stopped waiting leaves a child nobody owns; the spawner kills its whole group (a
    /// negative target), not only its leader.
    #[test]
    fn a_cancelled_pinned_spawn_kills_the_group() {
        saman::block_on_current(async {
            use std::future::Future;
            let stall = saman::lock(&SPAWNER_STALL);
            let before = saman::lock(&CANCELLED).len();
            // queue the job, then drop the caller before the spawner may start it
            let mut fut = Box::pin(spawn_pinned(sh("sleep 30", true)));
            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            assert!(
                fut.as_mut().poll(&mut cx).is_pending(),
                "the spawner was stalled"
            );
            drop(fut);
            drop(stall);
            let sent =
                skuld::wait_until_async("the spawner killed the cancelled child", 10, || async {
                    let fresh: Vec<i32> = saman::lock(&CANCELLED)[before..]
                        .iter()
                        .map(|&(_, target)| target)
                        .collect();
                    (!fresh.is_empty()).then_some(fresh)
                })
                .await;
            assert!(
                sent.iter().all(|&t| t < -1),
                "the group is killed (a negative pid), not the leader alone: {sent:?}"
            );
        })
    }

    /// START taken through STEPS of its jobs, then dropped with no other poll: what that last step gave is ready and
    /// nobody took it. Each job is held until the start waits for it, so no poll can find it done. The targets that the
    /// drop killed, on this thread.
    async fn dropped_after(
        opts: &Opts,
        steps: u32,
        start: impl Future<Output = io::Result<Child>>,
    ) -> Vec<i32> {
        struct Ring(tokio::sync::Notify);
        impl std::task::Wake for Ring {
            fn wake(self: Arc<Self>) {
                self.0.notify_one();
            }
        }
        let ring = Arc::new(Ring(tokio::sync::Notify::new()));
        let waker = std::task::Waker::from(ring.clone());
        let holds: Vec<mpsc::Sender<()>> = (0..steps)
            .map(|_| {
                let (release, held) = mpsc::channel();
                saman::lock(&opts.holds).push_back(held);
                release
            })
            .collect();
        let before = saman::lock(&CANCELLED).len();
        let mut start = Box::pin(start);
        for (release, step) in holds.into_iter().zip(1..) {
            let mut cx = std::task::Context::from_waker(&waker);
            assert!(
                start.as_mut().poll(&mut cx).is_pending(),
                "the start ended before step {step}"
            );
            drop(release);
            stund::real::timeout(Duration::from_secs(30), ring.0.notified())
                .await
                .expect("the step ended within 30 s");
        }
        drop(start);
        let here = std::thread::current().id();
        saman::lock(&CANCELLED)[before..]
            .iter()
            .filter(|(thread, _)| *thread == here)
            .map(|&(_, target)| target)
            .collect()
    }

    /// The caller of a start may stop waiting when the child runs already: its reply is sent and not taken (step 1), or
    /// its group is registered and the child not handed over (step 2). Nobody owns the child then, so its group ends.
    #[test]
    fn a_start_dropped_at_any_step_ends_the_group() {
        saman::block_on_current(async {
            for steps in [1, 2] {
                let opts = Opts::default();
                let start = spawn_launch(sh("sleep 600", true), &opts, |_| {}, START_DEADLINE);
                let killed = dropped_after(&opts, steps, start).await;
                assert_eq!(killed.len(), 1, "a drop after step {steps}: {killed:?}");
                assert!(killed[0] < -1, "the group, not the leader: {killed:?}");
                skuld::wait_until_async("the child's group to go", 30, || async {
                    // SAFETY: signal 0 only tests for existence.
                    (unsafe { libc::kill(killed[0], 0) } != 0).then_some(())
                })
                .await;
            }
        })
    }

    /// The same for a start on a spawner thread: its reply is sent and not taken.
    #[test]
    fn a_pinned_start_dropped_with_its_reply_sent_ends_the_group() {
        saman::block_on_current(async {
            let opts = Opts::default();
            let start = spawn_pinned_with(sh("sleep 600", true), &opts);
            let killed = dropped_after(&opts, 1, start).await;
            assert_eq!(killed.len(), 1, "{killed:?}");
            assert!(killed[0] < -1, "the group, not the leader: {killed:?}");
        })
    }

    #[test]
    fn pinned_spawn_passes_fds_too() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let (r, w) = pipe();
                let mut spec = sh("echo pinned >&3", true);
                spec.pass_fds.push(PassFd {
                    fd: Arc::new(w),
                    target: 3,
                });
                let mut child = spawn_pinned(spec).await.unwrap();
                assert!(child.wait().await.unwrap().unwrap().success());
                assert_eq!(read_to_eof(b, r), Ok("pinned\n".to_owned()));
            })
        })
        .unwrap();
    }

    /// The start of an async `spawn` waits for the child to reach `exec` (std's spawn reads the exec report), which a
    /// loaded machine can delay by seconds: it must not hold the runtime's worker meanwhile. The hook stands for the slow
    /// start; it waits (bounded) for a task of the same current-thread runtime to run, which only happens when the start
    /// is off the worker.
    #[test]
    fn an_async_spawn_leaves_the_runtime_free_while_the_child_starts() {
        saman::block_on_current(async {
            let (tick_tx, tick) = std::sync::mpsc::channel::<()>();
            let (seen_tx, seen) = oneshot::channel::<bool>();
            // the slow start: it looks for the other task's tick, for 2 s at most (the bound of a failure)
            let hook = move |_: &mut Moved| {
                let began = stund::real::instant();
                let mut ran = false;
                while !ran && began.elapsed() < Duration::from_secs(2) {
                    ran = tick.try_recv().is_ok();
                    std::thread::yield_now();
                }
                seen_tx.send(ran).unwrap();
            };
            saman::spawn("test-tick", async move {
                tick_tx.send(()).unwrap();
            })
            .detach("it ends at once");
            let mut child =
                spawn_launch(sh("exit 0", true), &Opts::default(), hook, START_DEADLINE)
                    .await
                    .unwrap();
            assert!(
                stund::real::timeout(Duration::from_secs(10), seen)
                    .await
                    .expect("the hook answered within 10 s")
                    .unwrap(),
                "the runtime's other task did not run while the child started"
            );
            assert!(child.wait().await.unwrap().unwrap().success());
        })
    }

    #[test]
    fn own_process_group() {
        saman::block_on_current(async {
            let mut child = spawn(sh("echo alive; read x; exit 0", false))
                .await
                .unwrap();
            let pid = child.id();
            let mut lines = BufReader::new(child.take_stdout().unwrap()).lines();
            let first = lines.next_line().await.unwrap();
            assert_eq!(first.as_deref(), Some("alive"));
            // While the child waits on its stdin: it leads its own group, not ours.
            assert_eq!(unsafe { libc::getpgid(pid) }, pid);
            assert_ne!(pid, unsafe { libc::getpgrp() });
            drop(child.take_stdin());
            assert!(child.wait().await.unwrap().unwrap().success());
        })
    }

    /// A child has SIGPIPE at its default, as under std's `Command`: `yes | head -c 10` ends at once, and `yes` dies of
    /// the signal instead of reporting "Broken pipe" on its stderr. (An ignored SIGPIPE would make every pipeline a
    /// user's job or tool runs over-produce.)
    #[test]
    fn a_child_gets_sigpipe_at_its_default() {
        saman::block_on_current(async {
            let mut child = spawn(sh("yes | head -c 10 >/dev/null", true))
                .await
                .unwrap();
            assert!(child.wait().await.unwrap().unwrap().success());
            assert_eq!(
                child.stderr_tail(),
                "",
                "yes saw EPIPE: SIGPIPE was ignored"
            );
        })
    }

    /// A parent started as a background job (`nohup`, a script's `&`) has SIGINT and SIGQUIT ignored, and a child
    /// inherits that: a shell then cannot trap SIGINT and a kernel's interrupt would do nothing. The child gets both
    /// at their defaults.
    #[test]
    fn a_child_gets_sigint_and_sigquit_at_their_defaults_whatever_the_parent_ignores() {
        saman::block_on_current(async {
            // SAFETY: signal(2) on our own disposition, restored right after the spawn (the child has forked by then).
            let (int, quit) = unsafe {
                (
                    libc::signal(libc::SIGINT, libc::SIG_IGN),
                    libc::signal(libc::SIGQUIT, libc::SIG_IGN),
                )
            };
            let child = spawn(sh(
            "trap 'echo got-int' INT; trap 'echo got-quit' QUIT; kill -INT $$; kill -QUIT $$; echo done",
            true,
        ))
        .await;
            // SAFETY: as above
            unsafe {
                libc::signal(libc::SIGINT, int);
                libc::signal(libc::SIGQUIT, quit);
            }
            let mut child = child.unwrap();
            let mut lines = BufReader::new(child.take_stdout().unwrap()).lines();
            let mut said = Vec::new();
            while let Some(l) = lines.next_line().await.unwrap() {
                said.push(l);
            }
            assert_eq!(said, ["got-int", "got-quit", "done"]);
        })
    }

    /// `new_session`: the child leads a session of its own (so it can never take this process's terminal, and the
    /// reduced-tier helper's own `setsid()` is not refused), and its pid is still its process group's, so the
    /// group can be killed as one.
    #[test]
    fn new_session_leads_a_session_and_its_group() {
        saman::block_on_current(async {
            for new_session in [false, true] {
                let mut spec = sh("read x; exit 0", false);
                spec.new_session = new_session;
                let mut child = spawn_pinned(spec).await.unwrap();
                let pid = child.id();
                // SAFETY: plain queries about our own child.
                let (pgid, sid) = unsafe { (libc::getpgid(pid), libc::getsid(pid)) };
                drop(child.take_stdin());
                assert!(child.wait().await.unwrap().unwrap().success());
                assert_eq!(pgid, pid, "new_session {new_session}: leads its group");
                if new_session {
                    assert_eq!(sid, pid, "leads a session of its own");
                } else {
                    assert_eq!(sid, unsafe { libc::getsid(0) }, "stays in ours");
                }
            }
        })
    }

    #[test]
    fn exit_reported_once() {
        saman::block_on_current(async {
            let mut child = spawn(sh("exit 3", true)).await.unwrap();
            assert_eq!(child.wait().await.unwrap().unwrap().code(), Some(3));
            assert!(child.wait().await.unwrap().is_none());
        })
    }

    #[test]
    fn the_tail_after_the_end_holds_the_text_that_came_late() {
        saman::block_on_current(async {
            let mut child = spawn(sh("sleep 0.3; printf late >&2", true)).await.unwrap();
            let tail = child.stderr();
            let text = saman::spawn_blocking("tail-ended", move |_b| {
                tail.ended(std::time::Duration::from_secs(20))
            })
            .await
            .unwrap();
            assert_eq!(
                text, "late",
                "the wait ends when the stderr does, not before"
            );
            assert!(child.wait().await.unwrap().unwrap().success());
        });
    }

    #[test]
    fn the_tail_wait_ends_at_its_bound_while_the_child_runs() {
        saman::block_on_current(async {
            let child = spawn(sh("printf early >&2; sleep 600", true))
                .await
                .unwrap();
            let tail = child.stderr();
            let text = saman::spawn_blocking("tail-bound", move |_b| {
                tail.ended(std::time::Duration::from_millis(300))
            })
            .await
            .unwrap();
            assert_eq!(text, "early");
            drop(child);
        });
    }

    #[test]
    fn stderr_tail_keeps_the_last_8000_characters() {
        saman::block_on_current(async {
            let mut child = spawn(sh(
                "head -c 9000 /dev/zero | tr '\\0' a >&2; printf b >&2",
                true,
            ))
            .await
            .unwrap();
            assert!(child.wait().await.unwrap().unwrap().success());
            let tail = child.stderr_tail();
            assert_eq!(tail.chars().count(), STDERR_TAIL_CHARS);
            assert!(tail.ends_with("ab"), "{}", &tail[tail.len() - 10..]);
        })
    }

    fn opts(f: impl FnOnce(&mut Opts)) -> Opts {
        let mut o = Opts::default();
        f(&mut o);
        o
    }

    #[test]
    fn a_stream_sent_to_a_file_is_written_there_and_not_piped() {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let log = eitri::open_append_async(&dir.path().join("log"), Some(0o600))
                .await
                .unwrap();
            let fd: OwnedFd = log.into();
            let to = Redirect::To(Arc::new(fd));
            let o = opts(|o| {
                o.stdout = to.clone();
                o.stderr = to.clone();
            });
            let mut child = spawn_with(sh("echo out; echo err >&2", true), &o)
                .await
                .unwrap();
            assert!(child.take_stdout().is_none(), "stdout is not a pipe");
            assert!(child.wait().await.unwrap().unwrap().success());
            assert_eq!(child.stderr_tail(), "", "stderr is not kept");
            let text = eitri::read_string_async(&dir.path().join("log"), 1 << 20)
                .await
                .unwrap();
            assert!(text.contains("out") && text.contains("err"), "{text}");
        })
    }

    #[test]
    fn a_null_stream_is_empty_and_all_of_stderr_can_be_kept() {
        saman::block_on_current(async {
            let o = opts(|o| o.stdout = Redirect::Null);
            let mut child = spawn_with(sh("echo gone", true), &o).await.unwrap();
            assert!(child.take_stdout().is_none());
            assert!(child.wait().await.unwrap().unwrap().success());
            let all = opts(|o| o.stderr_all = true);
            let mut child = spawn_with(
                sh(
                    "head -c 40000 /dev/zero | tr '\\0' a >&2; printf z >&2",
                    true,
                ),
                &all,
            )
            .await
            .unwrap();
            assert!(child.wait().await.unwrap().unwrap().success());
            let kept = child.stderr().get_all();
            assert_eq!(kept.len(), 40001, "all of stderr, not a tail");
            assert!(kept.starts_with('a') && kept.ends_with('z'));
        })
    }

    #[test]
    fn a_niced_child_runs_at_that_niceness() {
        saman::block_on_current(async {
            let o = opts(|o| o.nice = Some(7));
            let mut child = spawn_with(sh("nice", true), &o).await.unwrap();
            let mut out = String::new();
            child
                .take_stdout()
                .unwrap()
                .read_to_string(&mut out)
                .await
                .unwrap();
            assert!(child.wait().await.unwrap().unwrap().success());
            let base: i32 = {
                let mut plain = spawn(sh("nice", true)).await.unwrap();
                let mut o = String::new();
                plain
                    .take_stdout()
                    .unwrap()
                    .read_to_string(&mut o)
                    .await
                    .unwrap();
                plain.wait().await.unwrap();
                o.trim().parse().unwrap()
            };
            assert_eq!(out.trim().parse::<i32>().unwrap(), base + 7);
        })
    }

    #[test]
    fn a_controlling_terminal_is_the_childs_and_needs_a_session() {
        saman::block_on_current(async {
            // field 7 of /proc/self/stat is the controlling terminal's number: 0 without one
            let probe = "cut -d' ' -f7 /proc/self/stat";
            // SAFETY: posix_openpt and friends on descriptors this test owns
            let (master, slave) = unsafe {
                let m = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
                assert!(m >= 0 && libc::grantpt(m) == 0 && libc::unlockpt(m) == 0);
                let name = libc::ptsname(m);
                let s = libc::open(name, libc::O_RDWR | libc::O_NOCTTY);
                assert!(s >= 0);
                (OwnedFd::from_raw_fd(m), OwnedFd::from_raw_fd(s))
            };
            let slave = Arc::new(slave);
            let mut spec = sh(probe, true);
            spec.new_session = true;
            let o = opts(|o| o.controlling_tty = Some(slave.clone()));
            let mut child = spawn_with(spec, &o).await.unwrap();
            let mut out = String::new();
            child
                .take_stdout()
                .unwrap()
                .read_to_string(&mut out)
                .await
                .unwrap();
            assert!(child.wait().await.unwrap().unwrap().success());
            assert_ne!(out.trim(), "0", "the child has a controlling terminal");
            let no_session = sh(probe, true);
            let err = spawn_with(no_session, &o).await.err().expect("refused");
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
            drop(master);
        })
    }

    #[test]
    fn exec_replaces_the_process_with_the_program() {
        if stig::var_os("DRAUGR_EXEC_CHILD").is_some() {
            let mut spec = sh("exit 7", true);
            spec.env = crate::env::build(&["PATH"], &[], &[]);
            let e = exec(&spec);
            panic!("exec returned: {e}");
        }
        let spec = Spec {
            program: std::env::current_exe().unwrap(),
            args: [
                "--exact",
                "spawn::tests::exec_replaces_the_process_with_the_program",
                "--nocapture",
                "--test-threads",
                "1",
            ]
            .map(Into::into)
            .into(),
            env: crate::env::build(&["PATH"], &[], &[("DRAUGR_EXEC_CHILD", "1".as_ref())]),
            cwd: None,
            stdin_null: true,
            pass_fds: vec![],
            new_session: false,
        };
        let out = saman::entry(|b| crate::run::run(b, spec, Duration::from_secs(60)))
            .unwrap()
            .unwrap();
        assert_eq!(out.status.code(), Some(7), "{}", out.stderr_text());
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(
            !said.contains("test result"),
            "the test harness ended itself: {said}"
        );
    }

    #[test]
    fn a_std_child_leads_its_group_and_writes_where_it_was_sent() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let log: OwnedFd = eitri::open_append(b, &dir.path().join("log"), Some(0o600))
                .unwrap()
                .into();
            let to = Redirect::To(Arc::new(log));
            let o = opts(|o| {
                o.stdout = to.clone();
                o.stderr = to.clone();
                o.stdin = Some(Arc::new(eitri::fs::open(b, "/dev/null").unwrap().into()));
            });
            let mut child =
                spawn_direct(b, &sh("echo std-child; ps -o pgid= -p $$", true), &o).unwrap();
            assert!(child.wait().unwrap().success());
            let text = eitri::read_string(b, &dir.path().join("log"), 1 << 20).unwrap();
            assert!(text.contains("std-child"), "{text}");
            let pgid: i32 = text.lines().last().unwrap().trim().parse().unwrap();
            assert_eq!(pgid, child.id() as i32, "the child leads its group");
        })
        .unwrap();
    }

    #[test]
    fn an_inherited_descriptor_reaches_the_child_only_when_asked_for() {
        saman::block_on_current(async {
            let mut fds = [0 as libc::c_int; 2];
            // SAFETY: pipe(2) fills two descriptors, which this test owns and does not mark close-on-exec
            let (keep, other) = unsafe {
                assert_eq!(libc::pipe(fds.as_mut_ptr()), 0);
                (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))
            };
            let n = keep.as_raw_fd();
            let probe =
                format!("if [ -e /proc/self/fd/{n} ]; then echo held; else echo closed; fi");
            let ask = |o: &Opts| {
                let (o, probe) = (o.clone(), probe.clone());
                async move {
                    let mut child = spawn_with(sh(&probe, true), &o).await.unwrap();
                    let mut out = String::new();
                    child
                        .take_stdout()
                        .unwrap()
                        .read_to_string(&mut out)
                        .await
                        .unwrap();
                    child.wait().await.unwrap();
                    out.trim().to_owned()
                }
            };
            assert_eq!(
                ask(&Opts::default()).await,
                "closed",
                "a plain spawn gives 0-2 only"
            );
            assert_eq!(ask(&opts(|o| o.inherit_fds = true)).await, "held");
            drop((keep, other));
        })
    }

    /// (audit D1) A descriptor of the parent below the highest target, with no close-on-exec and no target, does not
    /// reach the child: the start closes every descriptor that is not a target, not only those above the highest one.
    #[test]
    fn a_descriptor_below_the_highest_target_does_not_reach_the_child() {
        saman::block_on_current(async {
            let mut fds = [0 as libc::c_int; 2];
            // SAFETY: pipe(2) fills two descriptors, which this test owns and does not mark close-on-exec
            let (leaked, _other) = unsafe {
                assert_eq!(libc::pipe(fds.as_mut_ptr()), 0);
                (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))
            };
            let n = leaked.as_raw_fd();
            let (r, w) = pipe();
            let mut spec = sh(
                &format!(
                    "if [ -e /proc/self/fd/{n} ]; then echo leaked; else echo closed; fi; \
                     if [ -e /proc/self/fd/{} ]; then echo target; else echo no-target; fi",
                    n + 5
                ),
                true,
            );
            spec.pass_fds.push(PassFd {
                fd: Arc::new(w),
                target: n + 5,
            });
            let mut child = spawn_with(spec, &Opts::default()).await.unwrap();
            let mut out = String::new();
            child
                .take_stdout()
                .unwrap()
                .read_to_string(&mut out)
                .await
                .unwrap();
            child.wait().await.unwrap();
            assert_eq!(
                out.lines().collect::<Vec<_>>(),
                ["closed", "target"],
                "fd {n} is below the target {}",
                n + 5
            );
            drop((leaked, r));
        })
    }

    /// The descriptors from 3 up that lack close-on-exec.
    fn inheritable() -> Vec<RawFd> {
        (3..1024)
            .filter(|&fd| {
                // SAFETY: F_GETFD on a number: -1 for a closed one
                let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
                flags >= 0 && flags & libc::FD_CLOEXEC == 0
            })
            .collect()
    }

    /// The parent never holds a descriptor without close-on-exec that a child of another start could inherit: at the
    /// moment before the start (the hook), every descriptor of 3 and up that is open now and was not before has it.
    /// (A guard: the fork start held its copies close-on-exec too.)
    #[test]
    fn the_parent_holds_no_descriptor_a_child_could_inherit() {
        saman::block_on_current(async {
            let before = inheritable();
            let (r, w) = pipe();
            let mut spec = sh("exit 0", false);
            spec.pass_fds.push(PassFd {
                fd: Arc::new(w),
                target: 7,
            });
            let (seen_tx, seen) = std::sync::mpsc::channel();
            let hook = move |moved: &mut Moved| {
                assert!(!moved.held.is_empty(), "the start holds its copies here");
                seen_tx.send(inheritable()).unwrap();
            };
            let mut child = spawn_launch(spec, &Opts::default(), hook, START_DEADLINE)
                .await
                .unwrap();
            // the hook ran before the start returned
            let during = seen.try_recv().unwrap();
            assert_eq!(
                during, before,
                "a descriptor without close-on-exec is held while a start is made"
            );
            assert!(child.wait().await.unwrap().unwrap().success());
            drop(r);
        })
    }

    /// A failed start is the call's error and names what failed: no program of that name, a file that is not
    /// executable, a bare name that is not on the child's own `PATH`, a directory that is not there.
    #[test]
    fn a_failed_start_is_an_error_of_the_call() {
        saman::block_on_current(async {
            let mut missing = sh("exit 0", true);
            missing.program = "/nonexistent/draugr-no-such-program".into();
            let err = spawn(missing).await.err().expect("a start with no program");
            assert_eq!(err.raw_os_error(), Some(libc::ENOENT), "{err}");

            let mut not_exec = sh("exit 0", true);
            not_exec.program = "/etc/passwd".into();
            let err = spawn(not_exec).await.err().expect("a start of a text file");
            assert_eq!(err.raw_os_error(), Some(libc::EACCES), "{err}");

            // the child's own PATH is searched, not ours
            let mut bare = sh("exit 0", true);
            bare.program = "sh".into();
            bare.env = vec![("PATH".into(), "/nonexistent-dir".into())];
            let err = spawn(bare).await.err().expect("a name not on the PATH");
            assert_eq!(err.raw_os_error(), Some(libc::ENOENT), "{err}");

            let mut no_dir = sh("exit 0", true);
            no_dir.cwd = Some("/nonexistent/draugr-no-such-dir".into());
            let err = spawn(no_dir).await.err().expect("a start in no directory");
            assert_eq!(err.raw_os_error(), Some(libc::ENOENT), "{err}");

            // and the next start is fine: nothing was left held
            let mut ok = spawn(sh("exit 0", true)).await.unwrap();
            assert!(ok.wait().await.unwrap().unwrap().success());
        })
    }

    /// The working directory is the child's, set by the start itself.
    #[test]
    fn the_child_starts_in_its_working_directory() {
        saman::block_on_current(async {
            let dir = tempfile::tempdir().unwrap();
            let mut spec = sh("pwd -P", true);
            spec.cwd = Some(dir.path().to_path_buf());
            let mut child = spawn(spec).await.unwrap();
            let mut out = String::new();
            child
                .take_stdout()
                .unwrap()
                .read_to_string(&mut out)
                .await
                .unwrap();
            assert!(child.wait().await.unwrap().unwrap().success());
            let name = dir.path().file_name().unwrap().to_str().unwrap();
            assert!(out.trim().ends_with(name), "{out:?} is not in {name}");
        })
    }

    /// Every wait of a start has a deadline, and a missed one is an error that names the program. The start thread is
    /// held by the hook (it waits until the test drops the gate, after the call returned): the call must return at its own deadline, not at the hook's end.
    #[test]
    fn a_start_that_does_not_end_is_an_error_at_its_deadline() {
        saman::block_on_current(async {
            let (release, wait) = gate();
            let hook = move |_: &mut Moved| wait();
            let began = stund::real::instant();
            let err = spawn_launch(
                sh("exit 0", true),
                &Opts::default(),
                hook,
                Duration::from_millis(300),
            )
            .await
            .err()
            .expect("the start ended at its deadline");
            let took = began.elapsed();
            assert_eq!(err.kind(), io::ErrorKind::TimedOut, "{err}");
            assert!(
                err.to_string().contains("/bin/sh"),
                "no program named: {err}"
            );
            assert!(
                took < Duration::from_secs(4),
                "it waited for the hook: {took:?}"
            );
            drop(release);
        })
    }

    /// A gate for a test: the returned function blocks its thread until the first value is dropped.
    fn gate() -> (std::os::fd::OwnedFd, impl FnOnce() + Send + 'static) {
        use std::os::fd::{AsRawFd, OwnedFd};
        // close-on-exec at both ends, on Linux and on a Mac
        let (read, write) = std::io::pipe().expect("a pipe");
        let (read, write) = (OwnedFd::from(read), OwnedFd::from(write));
        (write, move || {
            let mut byte = 0u8;
            // SAFETY: read(2) into one local byte; it returns 0 when the write end is gone.
            unsafe { libc::read(read.as_raw_fd(), (&raw mut byte).cast(), 1) };
        })
    }

    /// The same for the spawner thread's queue: a job queued behind one that does not end.
    #[test]
    fn a_start_behind_a_stalled_spawner_is_an_error_at_its_deadline() {
        saman::block_on_current(async {
            let (release, wait) = gate();
            // the stall: a job that holds the spawner thread of niceness 19 (an unprivileged thread may take it)
            on_spawner(Some(19), Box::new(move |_b, _| wait())).unwrap();
            let niced = opts(|o| o.nice = Some(19));
            let began = stund::real::instant();
            let err = spawn_pinned_within(sh("exit 0", true), &niced, Duration::from_millis(300))
                .await
                .err()
                .expect("the start ended at its deadline");
            let took = began.elapsed();
            assert_eq!(err.kind(), io::ErrorKind::TimedOut, "{err}");
            assert!(
                err.to_string().contains("/bin/sh"),
                "no program named: {err}"
            );
            assert!(
                took < Duration::from_secs(4),
                "it waited for the job: {took:?}"
            );
            drop(release);
        })
    }

    /// The spawner thread of a niceness has it before its first job: a child has the niceness of the thread that
    /// creates it, so no child of it ever runs at the hub's niceness.
    #[test]
    fn the_spawner_of_a_niceness_has_it_before_its_first_job() {
        let (tx, rx) = std::sync::mpsc::channel();
        on_spawner(
            Some(11),
            Box::new(move |_b, failed| {
                // SAFETY: getpriority(2) with plain integers; `who` 0 is the calling thread on Linux.
                let nice = unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
                tx.send((failed, nice)).unwrap_or_default();
            }),
        )
        .unwrap();
        let (failed, nice) =
            saman::entry(|b| saman::recv_timeout(b, &rx, Duration::from_secs(30)).unwrap())
                .unwrap();
        assert_eq!(failed, None);
        assert_eq!(nice, 11);
    }

    /// What a niced child starts at once has its niceness: the shell's first children, many times (a niceness set
    /// after the start would lose the race to a child that runs meanwhile; the spawner test above is the sure check).
    #[test]
    fn a_grandchild_of_a_niced_child_has_the_niceness_at_once() {
        saman::block_on_current(async {
            let base = {
                let mut plain = spawn(sh("nice", true)).await.unwrap();
                let mut o = String::new();
                plain
                    .take_stdout()
                    .unwrap()
                    .read_to_string(&mut o)
                    .await
                    .unwrap();
                plain.wait().await.unwrap();
                o.trim().parse::<i32>().unwrap()
            };
            let o = opts(|o| o.nice = Some(6));
            for round in 0..40 {
                let mut child = spawn_with(sh("sh -c nice; nice", true), &o).await.unwrap();
                let mut out = String::new();
                child
                    .take_stdout()
                    .unwrap()
                    .read_to_string(&mut out)
                    .await
                    .unwrap();
                assert!(child.wait().await.unwrap().unwrap().success());
                let got: Vec<i32> = out.split_whitespace().map(|w| w.parse().unwrap()).collect();
                assert_eq!(got, [base + 6, base + 6], "round {round}");
            }
        })
    }
}
