//! Seeing the files a shell step opens (layer 2 of the Work space's reads through shell commands;
//! docs/develop/sandbox.md, "Seeing the files a shell step opens"). It only records and never decides: every notified
//! call is answered "continue", and the kernel then applies Landlock and the deny-list to it as before.
//!
//! - [`install`]: a seccomp filter on the calling thread that sends `open`, `openat` and `openat2` to a listener fd
//!   (`SECCOMP_FILTER_FLAG_NEW_LISTENER`), after `no_new_privs`. Every other call goes on at BPF speed. A deny rule's
//!   `ERRNO` outranks `USER_NOTIF`, so a call the deny-list refuses is never notified.
//! - The hand-off, over a Unix socket a supervisor outside the sandbox listens on: the traced side [`offer`]s a
//!   [`Hello`] (its command) and parks; the supervisor [`accept`]s it and answers `skip` or `trace`. Only on `trace`
//!   does the traced side install the listener, and then it sends the fd (`SCM_RIGHTS`), or says `busy` when a
//!   listener is already above it (one per thread, `EBUSY`). No supervisor, no answer in time or EOF: the command runs
//!   untraced. A side that ends gives EOF at once, so the limits guard only against one that hangs: a shell step waits
//!   [`HANDOFF_SHORT`] for the answer (the agent's command is held), every other wait is [`HANDOFF_WAIT`].
//! - [`listen`]: njosn's answering threads (docs/develop/njosn.md) with an adapter that turns the opens among their
//!   events into [`Open`]s. The listener is njosn's alone: it reads a path with `process_vm_readv` per call, never
//!   from a cached `/proc/<pid>/mem` (F1), keeps tasks by `TaskId` (F2) and reports i386 and x32 calls (F3). It ends
//!   when every task the filter covers is gone or when asked ([`Listener::stop`]). No sync wake-up unless asked.
//! - [`wrapper_main`]: `gleipnir-trace CMD`, the per-step wrapper (Claude Code's `CLAUDE_CODE_SHELL_PREFIX`).
//!
//! A path read this way is an observation, not a check: a program can change it between the read and the kernel's
//! open (seccomp_unotify(2)). Linux only; elsewhere [`install`], [`accept`] and [`listen`] say unsupported, and
//! [`offer`] leaves the command untraced.

use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::Duration;

use stund::real::Instant;

/// The wrapper finds the supervisor's socket here.
pub const SOCK_ENV: &str = "GLEIPNIR_TRACE_SOCK";
/// The name the wrapper is started by (the inner helper runs as the wrapper under this name).
pub const WRAPPER_NAME: &str = "gleipnir-trace";
/// The hello's version.
pub const VERSION: u32 = 1;
/// The longest command offered; a longer one runs untraced.
pub const HELLO_MAX: usize = 256 * 1024;
/// How long a shell step's wrapper waits for the hub's answer: a hub that hangs must not hold the agent's command.
pub const HANDOFF_SHORT: Duration = Duration::from_secs(2);
/// Every other wait of the hand-off: it holds a thread of the supervisor's own, or the start of an agent (whose limit
/// for the sandbox's status line counts it). Long, so that a machine that stands still loses no listener.
pub const HANDOFF_WAIT: Duration = Duration::from_secs(30);

/// How long the traced side of SCOPE waits for the answer.
#[cfg(target_os = "linux")]
fn answer_wait(scope: Scope) -> Duration {
    match scope {
        Scope::Step => HANDOFF_SHORT,
        Scope::Tree => HANDOFF_WAIT,
    }
}

/// What is traced: one shell step (the wrapper), or a process's whole tree (the inner helper).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Step,
    Tree,
}

/// The traced side's first line: what it is about to run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hello {
    pub v: u32,
    pub scope: Scope,
    pub command: String,
}

/// How an [`offer`] ended, on the traced side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Offered {
    /// The listener is installed and its fd is the supervisor's.
    Traced,
    /// The supervisor answered `skip`: nothing installed.
    Skipped,
    /// A listener is already above this one (`EBUSY`), and the supervisor was told.
    Busy,
    /// Nothing installed, for this reason.
    Untraced(String),
    /// The listener is installed but its fd did not reach the supervisor: every later open would fail (`ENOSYS`).
    Lost(String),
}

/// What the traced side sent after `trace`, on the supervisor's side.
#[derive(Debug)]
pub enum Handed {
    Listener(OwnedFd),
    Busy,
    Failed(String),
}

/// One of the calls the listener sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Call {
    Open,
    Openat,
    Openat2,
}

/// One notified open, as the answering thread read it.
#[derive(Debug, Clone)]
pub struct Open {
    /// The opening task, in the supervisor's pid namespace.
    pub pid: u32,
    pub call: Call,
    /// The path argument as given (maybe relative).
    pub path: PathBuf,
    /// For a relative path: the directory it is relative to (the working directory, or the dirfd's target).
    pub base: Option<PathBuf>,
    pub flags: u64,
    /// When it was received.
    pub at: Instant,
}

/// `O_WRONLY | O_RDWR | O_CREAT | O_TRUNC`, Linux's numbers on every architecture gleipnir filters.
const WRITE_FLAGS: u64 = 0o1 | 0o2 | 0o100 | 0o1000;

impl Open {
    /// The path, absolute when it can be: as given, or joined to its base.
    pub fn full(&self) -> Option<PathBuf> {
        if self.path.is_absolute() {
            Some(self.path.clone())
        } else {
            self.base.as_ref().map(|b| b.join(&self.path))
        }
    }

    /// Opened to write (or create or truncate), by its flags.
    pub fn writes(&self) -> bool {
        self.flags & WRITE_FLAGS != 0
    }
}

/// How [`listen`] answers.
#[derive(Debug, Clone, Default)]
pub struct ListenOptions {
    /// Ask for `SECCOMP_USER_NOTIF_FD_SYNC_WAKE_UP` (6.6+); without it, or when the kernel refuses, the plain mode.
    pub sync_wakeup: bool,
    /// Whole-tree mode: opens by this thread group (the agent's CLI itself) are continued unread.
    pub ignore_tgid: Option<u32>,
    /// Test hook: the sync wake-up's ioctl fails with this errno (the `ENOSYS` fallback).
    #[cfg(feature = "test-hooks")]
    pub set_flags_errno: Option<i32>,
}

/// What the answering threads did, when they ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ended {
    pub notifications: u64,
    /// Opens of the ignored thread group.
    pub ignored: u64,
    /// Continued without reading ([`Listener::set_reading`] off).
    pub unread: u64,
    /// The receive's errno, when it ended the loop.
    pub error: Option<i32>,
}

/// A running listener: njosn's answering threads, and a thread that turns the opens among njosn's events into
/// [`Open`]s. [`Listener::join`] waits for both and gives what was counted.
#[cfg(target_os = "linux")]
pub struct Listener {
    inner: njosn::Listener,
    adapter: saman::owner::ThreadEnd,
}

/// No listener off Linux: none is ever made.
#[cfg(not(target_os = "linux"))]
pub struct Listener(std::convert::Infallible);

#[cfg(target_os = "linux")]
impl Listener {
    /// Whether the sync wake-up is on.
    pub fn sync(&self) -> bool {
        self.inner.sync()
    }

    /// Off: every later open is continued without reading its path (only the round trip is left: the over-budget
    /// answer, since a filter cannot be removed).
    pub fn set_reading(&self, on: bool) {
        self.inner.set_reading(on);
    }

    /// Notifications so far.
    pub fn notifications(&self) -> u64 {
        self.inner.notifications()
    }

    /// Time spent answering so far (receive to continue), in ns.
    pub fn answering_ns(&self) -> u64 {
        self.inner.answering_ns()
    }

    /// Ask the threads to end now (they end by themselves once every traced task is gone).
    pub fn stop(&mut self) {
        self.inner.stop();
    }

    /// Wait for the end: when every traced task is gone, or after [`Listener::stop`]. Every open has reached the
    /// caller's channel when this returns.
    pub fn join(mut self) -> Ended {
        let ended = self.inner.join();
        if self.adapter.wait_blocking() == saman::tree::End::Panicked {
            tracing::debug!("the open adapter panicked");
        }
        Ended {
            notifications: ended.notifications,
            ignored: ended.ignored,
            unread: ended.unread,
            error: match ended.error {
                Some(njosn::EndError::Errno(e)) => Some(e),
                _ => None,
            },
        }
    }
}

#[cfg(not(target_os = "linux"))]
impl Listener {
    pub fn sync(&self) -> bool {
        match self.0 {}
    }
    pub fn set_reading(&self, _on: bool) {
        match self.0 {}
    }
    pub fn notifications(&self) -> u64 {
        match self.0 {}
    }
    pub fn answering_ns(&self) -> u64 {
        match self.0 {}
    }
    pub fn stop(&mut self) {
        match self.0 {}
    }
    pub fn join(self) -> Ended {
        match self.0 {}
    }
}

/// Install the listener's filter on the calling thread (and so on everything it execs and starts from now on), after
/// `no_new_privs`, and return the listener fd, close-on-exec. `EBUSY`: a listener is already above this thread.
pub fn install() -> io::Result<OwnedFd> {
    #[cfg(target_os = "linux")]
    {
        linux::install()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(unsupported())
    }
}

/// Offer the command at `sock` (the traced side; see the module). Never refuses the command: every outcome but
/// [`Offered::Lost`] lets it run.
#[cfg(target_os = "linux")]
pub fn offer(b: &saman::Blocking, sock: &Path, scope: Scope, command: &str) -> Offered {
    linux::offer(b, sock, scope, command)
}

/// Offer the command: untraced off Linux.
#[cfg(not(target_os = "linux"))]
pub fn offer(_b: &saman::Blocking, _sock: &Path, _scope: Scope, _command: &str) -> Offered {
    Offered::Untraced("opens are traced on Linux only".into())
}

/// A hello the supervisor has read, waiting for its answer.
pub struct Offer {
    pub hello: Hello,
    /// The traced side's pid in the supervisor's namespace (`SO_PEERCRED`): the wrapper becomes the command's shell,
    /// the inner helper the agent's CLI.
    pub peer_pid: Option<i32>,
    stream: UnixStream,
}

/// Read the hello on a connection the supervisor accepted (waiting at most [`HANDOFF_WAIT`], as for the listener).
pub fn accept(stream: UnixStream) -> io::Result<Offer> {
    #[cfg(target_os = "linux")]
    {
        linux::accept(stream)
    }
    #[cfg(not(target_os = "linux"))]
    {
        drop(stream);
        Err(unsupported())
    }
}

impl Offer {
    /// Answer `skip`: the command runs untraced.
    pub fn skip(self) -> io::Result<()> {
        use std::io::Write;
        (&self.stream).write_all(b"skip\n")
    }

    /// Answer `trace` and take what comes back: the listener fd, or `busy`, or why it failed.
    pub fn trace(self) -> io::Result<Handed> {
        #[cfg(target_os = "linux")]
        {
            linux::trace(self.stream)
        }
        #[cfg(not(target_os = "linux"))]
        {
            drop(self.stream);
            Err(unsupported())
        }
    }
}

/// Start the answering thread on listener `fd`; each open it read goes to `out`.
#[cfg(target_os = "linux")]
pub fn listen(fd: OwnedFd, opts: ListenOptions, out: Sender<Open>) -> io::Result<Listener> {
    linux::listen(fd, opts, out)
}

/// Start the answering thread: refused off Linux.
#[cfg(not(target_os = "linux"))]
pub fn listen(_fd: OwnedFd, _opts: ListenOptions, _out: Sender<Open>) -> io::Result<Listener> {
    Err(unsupported())
}

#[cfg(not(target_os = "linux"))]
fn unsupported() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, "opens are traced on Linux only")
}

/// `gleipnir-trace CMD`: offer CMD at `$GLEIPNIR_TRACE_SOCK`, then `exec bash -c CMD` whatever the answer. The
/// command's output and exit are its own; the wrapper writes nothing unless the hand-off left it unable to run (the
/// listener installed but not handed over: 125).
pub fn wrapper_main(b: &saman::Blocking, args: Vec<OsString>) -> i32 {
    let [_, cmd] = args.as_slice() else {
        annall::err_line(&format!("usage: {WRAPPER_NAME} COMMAND"));
        return 2;
    };
    if let (Some(sock), Some(text)) = (stig::var_os(SOCK_ENV), cmd.to_str())
        && let Offered::Lost(why) = offer(b, Path::new(&sock), Scope::Step, text)
    {
        annall::err_line(&format!("{WRAPPER_NAME}: {why}"));
        return 125;
    }
    // the traced command is the process itself, with the environment the step had
    let run = |program: &str| {
        draugr::exec(&draugr::Spec {
            program: program.into(),
            args: vec!["-c".into(), cmd.clone()],
            env: stig::vars(),
            cwd: None,
            stdin_null: false,
            pass_fds: Vec::new(),
            new_session: false,
        })
    };
    let mut e = run("bash");
    if e.kind() == io::ErrorKind::NotFound {
        e = run("/bin/bash");
    }
    annall::err_line(&format!("{WRAPPER_NAME}: cannot run bash: {e}"));
    if e.kind() == io::ErrorKind::NotFound {
        127
    } else {
        126
    }
}

// Linux only: seccomp user notification. Android: no backend; fails closed.
#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::io::{Read, Write};
    use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, RawFd};

    pub(super) fn install() -> io::Result<OwnedFd> {
        njosn::install(&njosn::InstallOptions::recorder(
            njosn::CallSet::Opens,
            &njosn::probe::kernel(),
        ))
    }

    /// The `Call` of an open call's number, `None` for any other call.
    fn call_of(nr: u32) -> Option<Call> {
        match njosn::call_name(nr)? {
            "open" => Some(Call::Open),
            "openat" => Some(Call::Openat),
            "openat2" => Some(Call::Openat2),
            _ => None,
        }
    }

    pub(super) fn listen(
        fd: OwnedFd,
        opts: ListenOptions,
        out: Sender<Open>,
    ) -> io::Result<Listener> {
        #[cfg(feature = "test-hooks")]
        let forced = opts.set_flags_errno.is_some();
        #[cfg(not(feature = "test-hooks"))]
        let forced = false;
        let (tx, rx) = std::sync::mpsc::sync_channel(1024);
        let o = njosn::Options {
            sync_wakeup: opts.sync_wakeup && !forced,
            ignore_tgid: opts.ignore_tgid,
            ..njosn::Options::default()
        };
        let inner = njosn::Listener::start(fd, o, tx)?;
        let adapter = saman::owner::ThreadEnd::start(
            WRAPPER_NAME,
            // the adapter ends when njosn's sink closes, which its last answering thread does
            || (),
            move |b| {
                while let Ok(e) = saman::recv(b, &rx) {
                    let njosn::Event::Call(c) = e else { continue };
                    if c.kind != njosn::CallKind::Open {
                        continue;
                    }
                    let (Some(call), Some(path)) = (call_of(c.nr), c.path) else {
                        continue;
                    };
                    let open = Open {
                        pid: c.task.tid,
                        call,
                        path,
                        base: c.base,
                        flags: c.flags,
                        at: stund::real::instant(),
                    };
                    if out.send(open).is_err() {
                        // nobody reads: ending drops the queue, and njosn turns its reading off
                        break;
                    }
                }
            },
        )
        .map_err(io::Error::other)?;
        Ok(Listener { inner, adapter })
    }

    /// One line (without its `\n`) of at most `max` bytes. Nothing after the line is sent before it is answered, so
    /// reading in chunks never takes more than the line.
    fn read_line(mut s: &UnixStream, max: usize) -> io::Result<String> {
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = s.read(&mut buf)?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the other side closed",
                ));
            }
            out.extend_from_slice(&buf[..n]);
            if out.last() == Some(&b'\n') {
                out.pop();
                return String::from_utf8(out)
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "not UTF-8"));
            }
            if out.len() > max {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "too long"));
            }
        }
    }

    fn deadlines(s: &UnixStream, wait: Duration) -> io::Result<()> {
        s.set_read_timeout(Some(wait))?;
        s.set_write_timeout(Some(wait))
    }

    pub(super) fn offer(b: &saman::Blocking, sock: &Path, scope: Scope, command: &str) -> Offered {
        if command.len() > HELLO_MAX {
            return Offered::Untraced(format!("the command is longer than {HELLO_MAX} bytes"));
        }
        let s = match eitri::socket::connect_unix(b, sock) {
            Ok(s) => s,
            Err(e) => {
                return Offered::Untraced(format!("no supervisor at {}: {e}", sock.display()));
            }
        };
        if let Err(e) = deadlines(&s, answer_wait(scope)) {
            return Offered::Untraced(format!("the hand-off socket: {e}"));
        }
        let hello = Hello {
            v: VERSION,
            scope,
            command: command.to_owned(),
        };
        let mut line = serde_json::to_vec(&hello).unwrap_or_default();
        line.push(b'\n');
        if let Err(e) = (&s).write_all(&line) {
            return Offered::Untraced(format!("the hello: {e}"));
        }
        match read_line(&s, 64).as_deref() {
            Ok("trace") => {}
            Ok("skip") => return Offered::Skipped,
            Ok(other) => return Offered::Untraced(format!("the supervisor answered {other:?}")),
            Err(e) => return Offered::Untraced(format!("no answer: {e}")),
        }
        // a listener that is installed must reach the supervisor: no short limit from here on
        if let Err(e) = s.set_write_timeout(Some(HANDOFF_WAIT)) {
            return Offered::Untraced(format!("the hand-off socket: {e}"));
        }
        match install() {
            Ok(fd) => match send_fd(&s, fd.as_fd(), b"fd\n") {
                Ok(()) => Offered::Traced,
                Err(e) => Offered::Lost(format!(
                    "the open listener is installed but did not reach the supervisor: {e}"
                )),
            },
            Err(e) if e.raw_os_error() == Some(libc::EBUSY) => {
                if let Err(e) = (&s).write_all(b"busy\n") {
                    tracing::debug!(error = %e, "the supervisor did not hear `busy`");
                }
                Offered::Busy
            }
            Err(e) => {
                if let Err(w) = (&s).write_all(format!("failed: {e}\n").as_bytes()) {
                    tracing::debug!(error = %w, "the supervisor did not hear `failed`");
                }
                Offered::Untraced(format!("the open listener: {e}"))
            }
        }
    }

    fn send_fd(s: &UnixStream, fd: BorrowedFd<'_>, payload: &[u8]) -> io::Result<()> {
        let raw = fd.as_raw_fd();
        // SAFETY: the message, its iovec and its control buffer outlive the call; CMSG_* stay inside the buffer.
        unsafe {
            let mut iov = libc::iovec {
                iov_base: payload.as_ptr() as *mut _,
                iov_len: payload.len(),
            };
            let space = libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) as usize;
            let mut cbuf = vec![0u8; space];
            let mut msg: libc::msghdr = std::mem::zeroed();
            msg.msg_iov = &mut iov;
            msg.msg_iovlen = 1;
            msg.msg_control = cbuf.as_mut_ptr() as *mut _;
            msg.msg_controllen = space as _;
            let c = libc::CMSG_FIRSTHDR(&msg);
            (*c).cmsg_level = libc::SOL_SOCKET;
            (*c).cmsg_type = libc::SCM_RIGHTS;
            (*c).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as _;
            std::ptr::write_unaligned(libc::CMSG_DATA(c) as *mut RawFd, raw);
            if libc::sendmsg(s.as_raw_fd(), &msg, libc::MSG_NOSIGNAL) < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    /// One message up to its `\n`, and the fd that came with it, if any (close-on-exec on our side).
    fn recv_fd(s: &UnixStream) -> io::Result<(Option<OwnedFd>, String)> {
        let mut text = Vec::new();
        let mut got: Option<OwnedFd> = None;
        while text.last() != Some(&b'\n') {
            let mut buf = [0u8; 512];
            // SAFETY: as in send_fd; a received fd is owned at once.
            let n = unsafe {
                let mut iov = libc::iovec {
                    iov_base: buf.as_mut_ptr() as *mut _,
                    iov_len: buf.len(),
                };
                let space = libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) as usize;
                let mut cbuf = vec![0u8; space];
                let mut msg: libc::msghdr = std::mem::zeroed();
                msg.msg_iov = &mut iov;
                msg.msg_iovlen = 1;
                msg.msg_control = cbuf.as_mut_ptr() as *mut _;
                msg.msg_controllen = space as _;
                let n = libc::recvmsg(s.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC);
                if n < 0 {
                    return Err(io::Error::last_os_error());
                }
                let c = libc::CMSG_FIRSTHDR(&msg);
                if !c.is_null()
                    && (*c).cmsg_level == libc::SOL_SOCKET
                    && (*c).cmsg_type == libc::SCM_RIGHTS
                {
                    let fd = std::ptr::read_unaligned(libc::CMSG_DATA(c) as *const RawFd);
                    got = Some(OwnedFd::from_raw_fd(fd));
                }
                n as usize
            };
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the traced side closed",
                ));
            }
            text.extend_from_slice(&buf[..n]);
            if text.len() > 4096 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "too long"));
            }
        }
        text.pop();
        Ok((got, String::from_utf8_lossy(&text).into_owned()))
    }

    fn peer_pid(s: &UnixStream) -> Option<i32> {
        let mut cred = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: a buffer of the option's size.
        let r = unsafe {
            libc::getsockopt(
                s.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                &mut cred as *mut _ as *mut _,
                &mut len,
            )
        };
        (r == 0 && cred.pid > 0).then_some(cred.pid)
    }

    pub(super) fn accept(stream: UnixStream) -> io::Result<Offer> {
        deadlines(&stream, HANDOFF_WAIT)?;
        let line = read_line(&stream, HELLO_MAX + 4096)?;
        let hello: Hello = serde_json::from_str(&line)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("the hello: {e}")))?;
        if hello.v != VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("hello version {} is not {VERSION}", hello.v),
            ));
        }
        Ok(Offer {
            peer_pid: peer_pid(&stream),
            hello,
            stream,
        })
    }

    pub(super) fn trace(stream: UnixStream) -> io::Result<Handed> {
        (&stream).write_all(b"trace\n")?;
        let (fd, text) = recv_fd(&stream)?;
        Ok(match (fd, text.as_str()) {
            (Some(fd), "fd") => Handed::Listener(fd),
            (None, "busy") => Handed::Busy,
            (_, t) => Handed::Failed(t.strip_prefix("failed: ").unwrap_or(t).to_owned()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pattern D. Read or write by the flags; a relative path joins its base.
    #[test]
    fn an_open_is_a_write_by_its_flags() {
        let o = |path: &str, base: Option<&str>, flags: u64| Open {
            pid: 1,
            call: Call::Openat,
            path: path.into(),
            base: base.map(PathBuf::from),
            flags,
            at: skuld::origin(),
        };
        assert!(!o("a", Some("/w"), 0).writes());
        assert_eq!(o("a", Some("/w"), 0).full(), Some(PathBuf::from("/w/a")));
        assert_eq!(o("a", None, 0).full(), None);
        assert_eq!(o("/x/a", None, 0).full(), Some(PathBuf::from("/x/a")));
        for f in [0o1, 0o2, 0o100, 0o1000, 0o1101] {
            assert!(o("c", Some("/w"), f).writes(), "{f:o}");
        }
        assert!(
            !o("c", Some("/w"), 0o2000000 | 0o400000).writes(),
            "O_CLOEXEC | O_NOFOLLOW read"
        );
    }

    // Fault: a machine that stands still for a moment loses the listener (the supervisor gives up after the short wait),
    // or a hub that hangs holds an agent's shell step for the long one.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_supervisor_waits_long_and_a_step_waits_short_for_its_answer() {
        use std::io::Write;
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        theirs
            .write_all(b"{\"v\":1,\"scope\":\"tree\",\"command\":\"x\"}\n")
            .unwrap();
        let offer = accept(ours).unwrap();
        assert_eq!(offer.stream.read_timeout().unwrap(), Some(HANDOFF_WAIT));
        assert_eq!(answer_wait(Scope::Tree), HANDOFF_WAIT);
        assert_eq!(answer_wait(Scope::Step), HANDOFF_SHORT);
    }

    /// The hello's wire form.
    #[test]
    fn the_hello_round_trips() {
        let h = Hello {
            v: VERSION,
            scope: Scope::Step,
            command: "cat 'a b'\nx".into(),
        };
        let line = serde_json::to_string(&h).unwrap();
        assert!(!line.contains('\n'));
        assert_eq!(serde_json::from_str::<Hello>(&line).unwrap(), h);
        assert!(
            serde_json::from_str::<Hello>(r#"{"v":1,"scope":"step","command":"x","fd":3}"#)
                .is_err()
        );
    }
}
