//! A child started without a fork of the hub, and the handle on it.
//!
//! On Linux [`start`] calls `posix_spawn` itself: glibc runs it with `clone(CLONE_VM | CLONE_VFORK)`, so the hub's
//! memory map is never copied (a `fork()` write-locks it and holds every allocator lock, so the hub's other threads
//! stand still: `docs/develop/standards/processes.md`). Everything the old `pre_exec` closure did is asked for, and
//! no code of ours runs in the child:
//!
//! - session, group, signals: `POSIX_SPAWN_SETSID` (or `SETPGROUP` with 0), `SETSIGDEF` for SIGPIPE, SIGINT and
//!   SIGQUIT, `SETSIGMASK` with an empty mask;
//! - descriptors: the parent copies each source with close-on-exec above the highest target, so it never holds a
//!   descriptor that a child could inherit; the child gets `adddup2` actions (`dup2` clears close-on-exec on the
//!   target, in the child only) and then `addclosefrom_np`, so nothing else reaches the program;
//! - the working directory: `addchdir_np`;
//! - the controlling terminal: with `SETSID`, an `addopen` of the terminal without `O_NOCTTY`: the session leader's
//!   first open of a terminal makes it the controlling terminal, so no `TIOCSCTTY`;
//! - the niceness: the thread that starts the child has it (on Linux it is a per-thread value that a child inherits
//!   from the creating thread), see `spawn::on_spawner`: there is no instant in which the child runs at the hub's
//!   niceness;
//! - the exit: `pidfd_open` and tokio's `AsyncFd` ([`Proc`]).
//!
//! `Opts::deny_syscall` (a seccomp filter in the child) needs code in the child: that start stays a fork
//! (`spawn::launch_by_fork`), and only a test harness uses it. Other systems than Linux use the fork too, until their
//! own `posix_spawn` start is made, and so does Linux on musl (no `addclosefrom_np` there).

use std::io;
use std::os::fd::OwnedFd;
use std::process::ExitStatus;
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;
use tokio::runtime::Handle;

/// What a start returns: the child's pid and the parent's ends of its pipes.
pub(crate) struct Started {
    pub pid: i32,
    pub stdin: Option<OwnedFd>,
    pub stdout: Option<OwnedFd>,
    pub stderr: Option<OwnedFd>,
}

/// A started child that nobody has reaped yet: its pid and a descriptor that is readable when it ends (a pidfd, a
/// kqueue). The pid cannot be reused before the reap, so the pid names this child until [`Proc::reaped`] is true.
///
/// Dropped before its reap, it hands its wait to a task of the runtime it was started in, so no zombie stays (the way
/// tokio's own `Child` did). A child with no runtime (a blocking caller's) is left to its owner.
pub(crate) struct Proc {
    pid: i32,
    watch: Option<OwnedFd>,
    ready: Option<AsyncFd<OwnedFd>>,
    reaped: bool,
    rt: Option<Handle>,
    /// The row of the early event: the next event finds the child not yet reapable.
    #[cfg(test)]
    early_event: bool,
}

/// The status of PID if it has ended, without waiting, and reaps it then.
fn reap_now(pid: i32) -> io::Result<Option<ExitStatus>> {
    use std::os::unix::process::ExitStatusExt;
    let mut raw: libc::c_int = 0;
    loop {
        // SAFETY: waitpid(2) writes one int into RAW.
        let r = unsafe { libc::waitpid(pid, &raw mut raw, libc::WNOHANG) };
        if r == pid {
            return Ok(Some(ExitStatus::from_raw(raw)));
        }
        if r == 0 {
            return Ok(None);
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

/// Wait on this thread until PID can be reaped, and leave its status there (`WNOWAIT`): the one who reaps is still the
/// handle, so a wait that its caller drops loses nothing, and no pid is waited for after it was reaped.
fn await_end(pid: i32) -> io::Result<()> {
    loop {
        // SAFETY: an all-zero siginfo_t is a valid value of a plain C struct.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: waitid(2) writes one siginfo_t into INFO.
        let r = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &raw mut info,
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        if r == 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

/// [`await_end`] on a blocking thread.
async fn reapable(pid: i32) -> io::Result<()> {
    saman::spawn_blocking("draugr-wait", move |_b| await_end(pid))
        .await
        .map_err(|e| io::Error::other(e.to_string()))?
}

/// The status of PID, waiting on this thread until it ends, and reaps it.
fn reap_wait(pid: i32) -> io::Result<ExitStatus> {
    use std::os::unix::process::ExitStatusExt;
    let mut raw: libc::c_int = 0;
    loop {
        // SAFETY: waitpid(2) writes one int into RAW.
        let r = unsafe { libc::waitpid(pid, &raw mut raw, 0) };
        if r == pid {
            return Ok(ExitStatus::from_raw(raw));
        }
        let e = io::Error::last_os_error();
        if r < 0 && e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

impl Proc {
    /// The handle on the started child PID. RT is the runtime that reaps it when this is dropped first.
    pub(crate) fn new(pid: i32, rt: Option<Handle>) -> Proc {
        let watch = crate::exit::open(pid).unwrap_or_else(|e| {
            tracing::warn!(pid, error = %e, "no watch on the child: its end is awaited on a blocking thread");
            None
        });
        Proc {
            pid,
            watch,
            ready: None,
            reaped: false,
            rt,
            #[cfg(test)]
            early_event: false,
        }
    }

    /// Whether the child ended: its status, once (the reap), else none.
    pub(crate) fn try_status(&mut self) -> io::Result<Option<ExitStatus>> {
        let status = reap_now(self.pid)?;
        self.reaped |= status.is_some();
        Ok(status)
    }

    /// The child's status, waiting on this thread.
    pub(crate) fn wait_blocking(&mut self) -> io::Result<ExitStatus> {
        let status = reap_wait(self.pid)?;
        self.reaped = true;
        Ok(status)
    }

    /// The child's status when it ends: the wait is the readiness of its pidfd, never a poll on a clock.
    pub(crate) async fn wait_async(&mut self) -> io::Result<ExitStatus> {
        if let Some(status) = self.try_status()? {
            return Ok(status);
        }
        if self.ready.is_none() {
            let Some(fd) = self.watch.take() else {
                // no descriptor to watch (the system refused one): a blocking thread waits for the end
                reapable(self.pid).await?;
                return self.wait_blocking();
            };
            // SAFETY: FD is an open pidfd that the `AsyncFd` now owns for as long as it lives.
            self.ready = Some(unsafe { AsyncFd::register_with_interest(fd, Interest::READABLE) }?);
        }
        let Some(ready) = self.ready.as_ref() else {
            return Err(io::Error::other("the child's watch is gone"));
        };
        loop {
            let guard = ready.readable().await?;
            #[cfg(test)]
            let early = std::mem::take(&mut self.early_event);
            #[cfg(not(test))]
            let early = false;
            if !early && let Some(status) = reap_now(self.pid)? {
                self.reaped = true;
                return Ok(status);
            }
            // A Mac can give the event of the end before the child can be reaped (measured on macOS 27: 12 of 22,092
            // starts of `true`), and its watch gives no second event, so there is no second wait for one: the child is
            // ending, a blocking thread waits for it, the readiness stays, and the next round of this loop reaps.
            drop(guard);
            reapable(self.pid).await?;
        }
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        if self.reaped {
            return;
        }
        let Some(rt) = self.rt.take() else {
            return;
        };
        let mut owner = Proc {
            pid: self.pid,
            watch: self.watch.take(),
            ready: self.ready.take(),
            reaped: false,
            rt: None,
            #[cfg(test)]
            early_event: false,
        };
        self.reaped = true;
        let _in_rt = rt.enter();
        saman::spawn("draugr-reap", async move {
            if let Err(e) = owner.wait_async().await {
                tracing::debug!(pid = owner.pid, error = %e, "the dropped child was not reaped");
            }
        })
        .detach("it ends with the child");
    }
}

/// A child for a caller that blocks (`spawn_direct`): the shape of `std::process::Child` (its pipes are the std ones),
/// started like every other child of this crate, with no fork of the parent.
pub struct StdChild {
    pub stdin: Option<std::process::ChildStdin>,
    pub stdout: Option<std::process::ChildStdout>,
    pub stderr: Option<std::process::ChildStderr>,
    pid: i32,
    proc: Proc,
    status: Option<ExitStatus>,
}

impl std::fmt::Debug for StdChild {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StdChild")
            .field("pid", &self.pid)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

impl StdChild {
    pub(crate) fn new(started: Started) -> StdChild {
        StdChild {
            stdin: started.stdin.map(std::process::ChildStdin::from),
            stdout: started.stdout.map(std::process::ChildStdout::from),
            stderr: started.stderr.map(std::process::ChildStderr::from),
            pid: started.pid,
            proc: Proc::new(started.pid, None),
            status: None,
        }
    }

    /// The child's pid.
    pub fn id(&self) -> u32 {
        u32::try_from(self.pid).unwrap_or(0)
    }

    /// The exit status, waiting for it. The stdin is closed first, as std's `Child::wait` does.
    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        if let Some(status) = self.status {
            return Ok(status);
        }
        drop(self.stdin.take());
        let status = self.proc.wait_blocking()?;
        self.status = Some(status);
        Ok(status)
    }

    /// The exit status if the child ended, without waiting.
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if self.status.is_some() {
            return Ok(self.status);
        }
        let status = self.proc.try_status()?;
        self.status = status;
        Ok(status)
    }

    /// What `std::process::Child::wait_with_output` does: the stdin is closed, stdout and stderr are read to their ends
    /// (both at once, so a child that fills one pipe while the caller reads the other does not stop), then the wait.
    pub fn wait_with_output(mut self) -> io::Result<std::process::Output> {
        drop(self.stdin.take());
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut open: Vec<(OwnedFd, &mut Vec<u8>)> = Vec::new();
        if let Some(fd) = self.stdout.take() {
            open.push((OwnedFd::from(fd), &mut out));
        }
        if let Some(fd) = self.stderr.take() {
            open.push((OwnedFd::from(fd), &mut err));
        }
        while !open.is_empty() {
            let mut polls: Vec<libc::pollfd> = open
                .iter()
                .map(|(fd, _)| libc::pollfd {
                    fd: std::os::fd::AsRawFd::as_raw_fd(fd),
                    events: libc::POLLIN,
                    revents: 0,
                })
                .collect();
            // SAFETY: poll(2) over descriptors this function owns; a negative timeout waits for the pipe's own event
            // (data or its end), which is the only wake this wait has.
            let n = unsafe {
                libc::poll(
                    polls.as_mut_ptr(),
                    libc::nfds_t::try_from(polls.len()).unwrap_or(2),
                    -1,
                )
            };
            if n < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            let mut at = 0;
            for p in &polls {
                if p.revents == 0 {
                    at += 1;
                    continue;
                }
                let (fd, buf) = &mut open[at];
                let mut chunk = [0u8; 8192];
                // SAFETY: read(2) into a local buffer from a descriptor this function owns.
                let got = unsafe {
                    libc::read(
                        std::os::fd::AsRawFd::as_raw_fd(fd),
                        chunk.as_mut_ptr().cast(),
                        chunk.len(),
                    )
                };
                match got {
                    0 => {
                        open.remove(at);
                    }
                    n if n > 0 => {
                        buf.extend_from_slice(&chunk[..usize::try_from(n).unwrap_or(0)]);
                        at += 1;
                    }
                    _ => {
                        let e = io::Error::last_os_error();
                        if e.kind() != io::ErrorKind::Interrupted {
                            return Err(e);
                        }
                        at += 1;
                    }
                }
            }
        }
        let status = self.wait()?;
        Ok(std::process::Output {
            status,
            stdout: out,
            stderr: err,
        })
    }

    /// SIGKILL to the child (not its group); nothing when it was waited for already.
    pub fn kill(&mut self) -> io::Result<()> {
        if self.status.is_some() {
            return Ok(());
        }
        // SAFETY: kill(2) on our own child, which is not reaped yet, so its pid is still its own.
        if unsafe { libc::kill(self.pid, libc::SIGKILL) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

// glibc only: musl has no `posix_spawn_file_actions_addclosefrom_np`, so a musl build (the runner bundle's `sleipnir`)
// starts its children with the fork (`spawn::launch_by_fork`, which closes the descriptors in the child).
#[cfg(all(target_os = "linux", not(target_env = "musl")))]
pub(crate) use spawn_linux::start;

#[cfg(all(target_os = "linux", not(target_env = "musl")))]
mod spawn_linux {
    use super::Started;
    use crate::spawn::{Moved, Opts, Redirect, Spec, dup_cloexec, targets_above};
    use std::ffi::{CStr, CString, OsString};
    use std::io;
    use std::mem::MaybeUninit;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    // glibc 2.29 and 2.34; the `libc` crate does not declare them for Linux.
    unsafe extern "C" {
        fn posix_spawn_file_actions_addchdir_np(
            actions: *mut libc::posix_spawn_file_actions_t,
            path: *const libc::c_char,
        ) -> libc::c_int;
        fn posix_spawn_file_actions_addclosefrom_np(
            actions: *mut libc::posix_spawn_file_actions_t,
            from: libc::c_int,
        ) -> libc::c_int;
    }

    /// `posix_spawn`'s calls answer with the error number itself (0 for success).
    fn check(rc: libc::c_int) -> io::Result<()> {
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(rc))
        }
    }

    /// The file actions of one start, destroyed at the end of it.
    struct Actions(libc::posix_spawn_file_actions_t);

    impl Actions {
        fn new() -> io::Result<Actions> {
            let mut a = MaybeUninit::<libc::posix_spawn_file_actions_t>::zeroed();
            // SAFETY: init fills the zeroed struct; it is read after a success only.
            check(unsafe { libc::posix_spawn_file_actions_init(a.as_mut_ptr()) })?;
            // SAFETY: init succeeded.
            Ok(Actions(unsafe { a.assume_init() }))
        }

        fn chdir(&mut self, dir: &CStr) -> io::Result<()> {
            // SAFETY: `self.0` is initialised; DIR lives for the call (glibc copies it).
            check(unsafe { posix_spawn_file_actions_addchdir_np(&raw mut self.0, dir.as_ptr()) })
        }

        fn open(&mut self, target: RawFd, path: &CStr, flags: libc::c_int) -> io::Result<()> {
            // SAFETY: as above; no `O_NOCTTY` unless the caller gave it.
            check(unsafe {
                libc::posix_spawn_file_actions_addopen(
                    &raw mut self.0,
                    target,
                    path.as_ptr(),
                    flags,
                    0,
                )
            })
        }

        fn dup2(&mut self, source: RawFd, target: RawFd) -> io::Result<()> {
            // SAFETY: as above.
            check(unsafe {
                libc::posix_spawn_file_actions_adddup2(&raw mut self.0, source, target)
            })
        }

        fn close(&mut self, fd: RawFd) -> io::Result<()> {
            // SAFETY: as above.
            check(unsafe { libc::posix_spawn_file_actions_addclose(&raw mut self.0, fd) })
        }

        fn close_from(&mut self, first: RawFd) -> io::Result<()> {
            // SAFETY: as above.
            check(unsafe { posix_spawn_file_actions_addclosefrom_np(&raw mut self.0, first) })
        }
    }

    impl Drop for Actions {
        fn drop(&mut self) {
            // SAFETY: `self.0` was initialised by `new`; nothing uses it after this.
            unsafe { libc::posix_spawn_file_actions_destroy(&raw mut self.0) };
        }
    }

    /// The attributes of one start (session or group, signals), destroyed at the end of it.
    struct Attr(libc::posix_spawnattr_t);

    impl Attr {
        fn new(new_session: bool, own_group: bool) -> io::Result<Attr> {
            let mut a = MaybeUninit::<libc::posix_spawnattr_t>::zeroed();
            // SAFETY: init fills the zeroed struct; it is read after a success only.
            check(unsafe { libc::posix_spawnattr_init(a.as_mut_ptr()) })?;
            // SAFETY: init succeeded.
            let mut attr = Attr(unsafe { a.assume_init() });
            // A parent run as a background job ignores INT and QUIT, and a Rust parent ignores PIPE; exec keeps an
            // ignored signal ignored, so each is put back to its default. The mask is empty (as std's child has).
            let mut default = empty_set()?;
            for sig in [libc::SIGPIPE, libc::SIGINT, libc::SIGQUIT] {
                // SAFETY: DEFAULT is an initialised set.
                if unsafe { libc::sigaddset(&raw mut default, sig) } != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            let mask = empty_set()?;
            // SAFETY: the attribute is initialised; the sets are read during the calls only.
            check(unsafe {
                libc::posix_spawnattr_setsigdefault(&raw mut attr.0, &raw const default)
            })?;
            // SAFETY: as above.
            check(unsafe { libc::posix_spawnattr_setsigmask(&raw mut attr.0, &raw const mask) })?;
            let mut flags =
                (libc::POSIX_SPAWN_SETSIGDEF | libc::POSIX_SPAWN_SETSIGMASK) as libc::c_short;
            // A session leader is its own group's leader; `setpgid` on it is refused, so one or the other.
            if new_session {
                flags |= libc::POSIX_SPAWN_SETSID;
            } else if own_group {
                flags |= libc::POSIX_SPAWN_SETPGROUP as libc::c_short;
                // SAFETY: as above; group 0 is the child's own pid.
                check(unsafe { libc::posix_spawnattr_setpgroup(&raw mut attr.0, 0) })?;
            }
            // SAFETY: as above.
            check(unsafe { libc::posix_spawnattr_setflags(&raw mut attr.0, flags) })?;
            Ok(attr)
        }
    }

    impl Drop for Attr {
        fn drop(&mut self) {
            // SAFETY: `self.0` was initialised by `new`; nothing uses it after this.
            unsafe { libc::posix_spawnattr_destroy(&raw mut self.0) };
        }
    }

    fn empty_set() -> io::Result<libc::sigset_t> {
        let mut set = MaybeUninit::<libc::sigset_t>::zeroed();
        // SAFETY: sigemptyset fills the set.
        if unsafe { libc::sigemptyset(set.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: sigemptyset succeeded.
        Ok(unsafe { set.assume_init() })
    }

    fn cstring(bytes: &[u8]) -> io::Result<CString> {
        CString::new(bytes).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "a program, argument or variable holds a NUL byte",
            )
        })
    }

    /// A pipe whose two ends are close-on-exec.
    fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: pipe2 fills two descriptors.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: pipe2 just made these two descriptors; nothing else owns them.
        Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
    }

    /// A copy of SOURCE (close-on-exec, at ABOVE or higher) that the child gets at TARGET.
    fn hold(moved: &mut Moved, source: RawFd, target: RawFd, above: RawFd) -> io::Result<()> {
        let fd = dup_cloexec(source, above)?;
        moved.pairs.push((fd.as_raw_fd(), target));
        moved.held.push(fd);
        Ok(())
    }

    /// The path of the terminal FD names (the pty owner's slave).
    fn tty_path(fd: RawFd) -> io::Result<CString> {
        let mut buf = [0 as libc::c_char; 256];
        // SAFETY: ttyname_r writes a NUL-ended name of at most the buffer's length.
        let rc = unsafe { libc::ttyname_r(fd, buf.as_mut_ptr(), buf.len()) };
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }
        // SAFETY: ttyname_r succeeded, so the buffer holds a NUL-ended string.
        Ok(unsafe { CStr::from_ptr(buf.as_ptr()) }.to_owned())
    }

    /// The program to run: a name with a slash as it is; a bare name found in the child's own `PATH` (the parent's
    /// when the child has none), as `execvp` in the child would.
    fn resolve(
        b: &saman::Blocking,
        program: &Path,
        env: &[(OsString, OsString)],
    ) -> io::Result<CString> {
        let name = program.as_os_str().as_bytes();
        if name.contains(&b'/') {
            return cstring(name);
        }
        let own = env
            .iter()
            .find(|(k, _)| k.as_os_str() == "PATH")
            .map(|(_, v)| v.to_string_lossy().into_owned());
        let lookup = match own {
            Some(path) => stig::Env::new(&[("PATH", path.as_str())], 0),
            None => stig::Env::process(),
        };
        let found = std::str::from_utf8(name)
            .ok()
            .and_then(|n| lookup.find_program(b, n));
        match found {
            Some(full) => cstring(full.as_os_str().as_bytes()),
            None => Err(io::Error::from_raw_os_error(libc::ENOENT)),
        }
    }

    /// Start SPEC's program with OPTS by `posix_spawn`: the parent holds no descriptor without close-on-exec, and no
    /// code of ours runs in the child. AFTER_MOVE runs once the descriptors are held and before the start (a test
    /// reads the parent's descriptors there).
    pub(crate) fn start(
        b: &saman::Blocking,
        spec: &Spec,
        opts: &Opts,
        after_move: impl FnOnce(&mut Moved),
    ) -> io::Result<Started> {
        let above = targets_above(&spec.pass_fds)?;
        let mut moved = Moved::default();
        let mut opens: Vec<(RawFd, CString, libc::c_int)> = Vec::new();
        let mut parent = Started {
            pid: 0,
            stdin: None,
            stdout: None,
            stderr: None,
        };
        // The terminal first: the session leader's open of it, with no `O_NOCTTY`, makes it the controlling terminal.
        // The stdio actions that come after replace descriptor 0, and the terminal stays the controlling one.
        if let Some(tty) = &opts.controlling_tty {
            opens.push((0, tty_path(tty.as_raw_fd())?, libc::O_RDWR));
        }
        match (&opts.stdin, spec.stdin_null) {
            (Some(fd), _) => hold(&mut moved, fd.as_raw_fd(), 0, above)?,
            (None, true) => opens.push((0, CString::from(c"/dev/null"), libc::O_RDONLY)),
            (None, false) => {
                let (read, write) = pipe()?;
                hold(&mut moved, read.as_raw_fd(), 0, above)?;
                parent.stdin = Some(write);
            }
        }
        for (target, redirect) in [(1, &opts.stdout), (2, &opts.stderr)] {
            match redirect {
                Redirect::Pipe => {
                    let (read, write) = pipe()?;
                    hold(&mut moved, write.as_raw_fd(), target, above)?;
                    if target == 1 {
                        parent.stdout = Some(read);
                    } else {
                        parent.stderr = Some(read);
                    }
                }
                Redirect::Null => opens.push((target, CString::from(c"/dev/null"), libc::O_WRONLY)),
                Redirect::Inherit => {}
                Redirect::To(fd) => hold(&mut moved, fd.as_raw_fd(), target, above)?,
            }
        }
        for p in &spec.pass_fds {
            hold(&mut moved, p.fd.as_raw_fd(), p.target, above)?;
        }
        after_move(&mut moved);

        let mut actions = Actions::new()?;
        if let Some(dir) = &spec.cwd {
            actions.chdir(&cstring(dir.as_os_str().as_bytes())?)?;
        }
        for (target, path, flags) in &opens {
            actions.open(*target, path, *flags)?;
        }
        for &(source, target) in &moved.pairs {
            actions.dup2(source, target)?;
        }
        if !opts.inherit_fds {
            // the copies above and every descriptor the parent has without close-on-exec above the targets
            actions.close_from(above)?;
            // and below them: a descriptor of 3 up to the highest target that is no target and has no close-on-exec
            // (a driver or a library opened it) would reach the program, as `closefrom(above)` does not see it
            let targets: Vec<RawFd> = spec.pass_fds.iter().map(|p| p.target).collect();
            for fd in 3..above {
                // SAFETY: F_GETFD on a number reads its flags: -1 for a closed one.
                let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
                if flags >= 0 && flags & libc::FD_CLOEXEC == 0 && !targets.contains(&fd) {
                    actions.close(fd)?;
                }
            }
        }
        let attr = Attr::new(spec.new_session, !opts.inherit_group)?;

        let program = resolve(b, &spec.program, &spec.env)?;
        let mut args = vec![cstring(spec.program.as_os_str().as_bytes())?];
        for a in &spec.args {
            args.push(cstring(a.as_bytes())?);
        }
        let mut env = Vec::with_capacity(spec.env.len());
        for (k, v) in &spec.env {
            let mut pair = k.as_bytes().to_vec();
            pair.push(b'=');
            pair.extend_from_slice(v.as_bytes());
            env.push(cstring(&pair)?);
        }
        let argv: Vec<*mut libc::c_char> = args
            .iter()
            .map(|a| a.as_ptr().cast_mut())
            .chain(std::iter::once(std::ptr::null_mut()))
            .collect();
        let envp: Vec<*mut libc::c_char> = env
            .iter()
            .map(|a| a.as_ptr().cast_mut())
            .chain(std::iter::once(std::ptr::null_mut()))
            .collect();

        let mut pid: libc::pid_t = 0;
        // Under hlaup's lock where unshare is refused: a file written meanwhile is never held open by this child.
        // SAFETY: every pointer is valid for the call (the strings, the arrays and the actions live until it
        // returns); argv and envp end with a null pointer.
        let rc = hlaup::spawn(|| unsafe {
            libc::posix_spawn(
                &raw mut pid,
                program.as_ptr(),
                &raw const actions.0,
                &raw const attr.0,
                argv.as_ptr(),
                envp.as_ptr(),
            )
        });
        // a failed exec (or file action) is the call's error: glibc reports it from the vfork child
        check(rc)?;
        drop(moved);
        parent.pid = pid;
        Ok(parent)
    }
}

#[cfg(test)]
mod end_tests {
    /// What a wait that its caller dropped leaves behind: the status, still for the handle to reap.
    #[test]
    fn a_wait_for_the_end_leaves_the_status_to_the_one_who_reaps() {
        let mut child = std::process::Command::new("true")
            .spawn()
            .expect("true starts");
        let pid = child.id() as i32;
        super::await_end(pid).expect("the end");
        super::await_end(pid).expect("the status is still there");
        assert!(super::reap_now(pid).expect("waitpid").is_some());
        assert!(super::await_end(pid).is_err(), "reaped: no child is left");
        assert!(child.wait().is_err(), "reaped by the handle's own reap");
    }

    /// A Mac's event can come before the child can be reaped, and no second one comes: the wait still ends.
    #[test]
    fn a_wait_ends_when_its_event_comes_before_the_child_can_be_reaped() {
        saman::block_on_current(async {
            let mut child = std::process::Command::new("sh")
                .args(["-c", "read x"])
                .stdin(std::process::Stdio::piped())
                .spawn()
                .expect("sh starts");
            let mut proc = super::Proc::new(child.id() as i32, None);
            proc.early_event = true;
            let stdin = child.stdin.take();
            let limit = std::time::Duration::from_secs(10);
            // the wait is first, so it looks at a child that still runs; then the child's stdin closes
            let (status, ()) = tokio::join!(stund::within(limit, proc.wait_async()), async move {
                drop(stdin)
            });
            status.expect("the wait ended").expect("waited");
            assert!(child.wait().is_err(), "the handle reaped it");
        });
    }

    /// The wait for a short child ends, every time: a count and not a time is its size. The children are std's own,
    /// for the rate: the wait under test is the handle's.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "macos-runner"]
    fn every_wait_for_a_short_child_ends() {
        saman::block_on_current(async {
            let tasks: Vec<_> = (0..8)
                .map(|_| {
                    saman::spawn("draugr-ends", async {
                        for n in 0..3000 {
                            let mut child = std::process::Command::new("/usr/bin/true")
                                .spawn()
                                .expect("true starts");
                            let mut proc = super::Proc::new(child.id() as i32, None);
                            let limit = std::time::Duration::from_secs(10);
                            let status = stund::within(limit, proc.wait_async())
                                .await
                                .unwrap_or_else(|_| panic!("child {n}: no end"))
                                .expect("waited");
                            assert!(status.success(), "child {n}: {status}");
                            assert!(child.wait().is_err(), "child {n}: not reaped by the handle");
                        }
                    })
                })
                .collect();
            for t in tasks {
                t.await.expect("every wait ended");
            }
        });
    }
}
