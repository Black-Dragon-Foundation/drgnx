//! `ratatoskr browser-host`: Chromium over a pipe, inside the session's sandbox, started and stopped by the hub
//! (docs/develop/hub.md, "The browser host").
//!
//! The inner helper forks it under the browser layer (its own Landlock domain and seccomp filter) with the hub's end
//! of a socketpair at fd 3 and a ready pipe at fd 4. The host makes `DIR/profile` and `DIR/downloads`, says `ready`,
//! and then reads frames (`heimdall::codec`) from the hub:
//! - `{"op":"start"}` starts Chromium with the fixed flags, the CDP pipe at its fds 3 and 4, and only `HOME`,
//!   `XDG_CACHE_HOME` and `TMPDIR` (all `DIR`) in its environment; the host answers `{"ev":"started","pid":N}`;
//! - a CDP frame goes to Chromium's pipe, and each NUL-ended message from the pipe comes back as one;
//! - `{"op":"stop","why":W}` sends SIGTERM to Chromium's process group, closes the pipe, and SIGKILL after 2 s;
//! - Chromium's end, stopped or not, is `{"ev":"exited","code":N|null,"signal":N|null}`, after its process group is
//!   killed, so nothing of it is left;
//! - EOF on the hub's end (the hub is gone) stops Chromium, and the host exits 0.
//!
//! Chromium's stderr lines go out as `{"ev":"stderr","line":S}`, at most one a second, and its last 16 KiB are kept
//! in `DIR/stderr.tail`.
//!
//! The host refuses to run unless it is layered ([`check_layered`]); only a `test-hooks` build has `--unconfined`.
//! There is no async runtime: one thread reads the hub, and each started Chromium gets a writer, a reader, a stderr
//! reader and a waiter thread.

use std::collections::VecDeque;
use std::ffi::{CString, OsString};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use stund::real::Instant;

use heimdall::codec::{FrameDecoder, HEADER_LEN, KIND_CDP, KIND_CONTROL, Nul};
use serde_json::{Value, json};

/// The largest CDP message by default (`agents-browser-max-message`); the hub passes its setting as `--max-message`.
pub const DEFAULT_MAX_MESSAGE: usize = 64 << 20;
/// A frame from the hub may be this much over the message limit (its control JSON, a CDP message's frame).
pub const FRAME_SLACK: usize = 64;
/// How long a stopped Chromium has between SIGTERM and SIGKILL.
pub const STOP_GRACE: Duration = Duration::from_secs(2);

/// How much of Chromium's stderr `DIR/stderr.tail` keeps.
pub const STDERR_TAIL_MAX: usize = 16 * 1024;
/// At most one `stderr` event per this.
pub const STDERR_EVERY: Duration = Duration::from_secs(1);
/// The file in `DIR` with the tail of Chromium's stderr.
pub const STDERR_TAIL_FILE: &str = "stderr.tail";
/// A longer stderr line is cut into pieces of this size.
const LINE_MAX: usize = 4096;
/// After Chromium's main process ends, how long its pipe's last messages may take to come through (a browser that leads
/// no group of its own; with a group, what the pipe held when the group died is read, with no wait for its end).
const DRAIN: Duration = Duration::from_secs(1);
/// Exit: the hub's end closed (the usual way the host ends).
pub const EXIT_OK: i32 = 0;
/// Exit: the host refused to run, or the hub's stream broke.
pub const EXIT_FAILED: i32 = 1;
/// Exit: the arguments do not parse.
pub const EXIT_USAGE: i32 = 2;

/// What the host runs: its arguments but the fds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostCfg {
    /// The Chromium binary (absolute).
    pub program: PathBuf,
    /// The browser's own dir: its profile, downloads, cache and temporary files.
    pub dir: PathBuf,
    /// The web relay's port inside the sandbox: Chromium's proxy.
    pub web_port: u16,
    /// The largest CDP message, either way.
    pub max_message: usize,
    /// `--headless-shell`: the program is `chrome-headless-shell`, which takes no `--headless`.
    pub headless_shell: bool,
    /// How long a stopped browser has between SIGTERM and SIGKILL ([`STOP_GRACE`]; a unit test sets its own, so it
    /// asserts the order and never a clock against the constant).
    pub stop_grace: Duration,
}

/// `browser-host`'s arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostArgs {
    pub hub_fd: RawFd,
    pub ready_fd: RawFd,
    pub cfg: HostCfg,
    /// `--unconfined` (test-hooks builds only): run without the layer check, for the container tests.
    pub unconfined: bool,
}

/// `--hub-fd N --ready-fd N --program P --dir D --web-port N [--max-message B] [--headless-shell|--full]
/// [--unconfined]`.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> villa::Result<HostArgs> {
    use lexopt::Arg::Long;
    use lexopt::ValueExt;
    let mut p = lexopt::Parser::from_args(args);
    let e = |e: lexopt::Error| villa::Error::invalid(e.to_string());
    let (mut hub_fd, mut ready_fd, mut program, mut dir, mut web_port) =
        (None, None, None, None, None);
    let mut max_message = DEFAULT_MAX_MESSAGE;
    let mut kind: Option<bool> = None;
    #[cfg_attr(not(feature = "test-hooks"), allow(unused_mut))]
    let mut unconfined = false;
    while let Some(arg) = p.next().map_err(e)? {
        match arg {
            Long("hub-fd") => hub_fd = Some(p.value().map_err(e)?.parse::<RawFd>().map_err(e)?),
            Long("ready-fd") => ready_fd = Some(p.value().map_err(e)?.parse::<RawFd>().map_err(e)?),
            Long("program") => program = Some(PathBuf::from(p.value().map_err(e)?)),
            Long("dir") => dir = Some(PathBuf::from(p.value().map_err(e)?)),
            Long("web-port") => web_port = Some(p.value().map_err(e)?.parse::<u16>().map_err(e)?),
            Long("max-message") => {
                max_message = p.value().map_err(e)?.parse::<usize>().map_err(e)?
            }
            Long("headless-shell") if kind.is_none() => kind = Some(true),
            Long("full") if kind.is_none() => kind = Some(false),
            #[cfg(feature = "test-hooks")]
            Long("unconfined") => unconfined = true,
            other => return Err(villa::Error::invalid(other.unexpected().to_string())),
        }
    }
    let need = |what: &str| format!("browser-host needs --{what}");
    let hub_fd = hub_fd
        .ok_or_else(|| need("hub-fd"))
        .map_err(|e| villa::Error::invalid(e.to_string()))?;
    let ready_fd = ready_fd
        .ok_or_else(|| need("ready-fd"))
        .map_err(|e| villa::Error::invalid(e.to_string()))?;
    let program = program
        .ok_or_else(|| need("program"))
        .map_err(|e| villa::Error::invalid(e.to_string()))?;
    let dir = dir
        .ok_or_else(|| need("dir"))
        .map_err(|e| villa::Error::invalid(e.to_string()))?;
    let web_port = web_port
        .ok_or_else(|| need("web-port"))
        .map_err(|e| villa::Error::invalid(e.to_string()))?;
    if hub_fd < 3 || ready_fd < 3 || hub_fd == ready_fd {
        return Err(villa::Error::invalid(format!(
            "the hub's fd ({hub_fd}) and the ready fd ({ready_fd}) must be two numbers from 3"
        )));
    }
    for (name, path) in [("program", &program), ("dir", &dir)] {
        if !path.is_absolute() || path.to_str().is_none() {
            return Err(villa::Error::invalid(format!(
                "--{name} must be an absolute UTF-8 path: {}",
                path.display()
            )));
        }
    }
    if web_port == 0 || max_message == 0 {
        return Err(villa::Error::invalid(
            "--web-port and --max-message must be above 0",
        ));
    }
    Ok(HostArgs {
        hub_fd,
        ready_fd,
        cfg: HostCfg {
            program,
            dir,
            web_port,
            max_message,
            headless_shell: kind.unwrap_or(false),
            stop_grace: STOP_GRACE,
        },
        unconfined,
    })
}

/// `ratatoskr browser-host …`: parse, check the layer, take the two fds, [`serve`]. Its exit code.
pub fn main(b: &saman::Blocking, args: Vec<OsString>) -> i32 {
    let a = match parse(args) {
        Ok(a) => a,
        Err(e) => {
            annall::err_line(&format!("ratatoskr browser-host: {e}"));
            return EXIT_USAGE;
        }
    };
    // before anything else: an unlayered host touches no fd and makes no dir
    if !a.unconfined
        && let Err(why) = check_layered(b)
    {
        annall::err_line(&format!(
            "ratatoskr browser-host: refusing to run outside the browser layer: {why}"
        ));
        return EXIT_FAILED;
    }
    let (hub, ready) = match (take_fd(a.hub_fd), take_fd(a.ready_fd)) {
        (Ok(h), Ok(r)) => (h, r),
        (Err(e), _) | (_, Err(e)) => {
            annall::err_line(&format!("ratatoskr browser-host: {e}"));
            return EXIT_FAILED;
        }
    };
    serve(b, &a.cfg, hub, ready)
}

/// Whether this process runs under the browser layer: `no_new_privs` is set (`/proc/self/status`), and a TCP bind on
/// loopback is refused. The browser layer binds no port at all; the agent's own layer and an unsandboxed process may.
pub fn check_layered(b: &saman::Blocking) -> villa::Result<()> {
    let status = eitri::fs::read_to_string(b, "/proc/self/status")
        .map_err(|e| villa::Error::io(format!("cannot read /proc/self/status: {e}")))?;
    let nnp = status
        .lines()
        .find_map(|l| l.strip_prefix("NoNewPrivs:"))
        .map(str::trim);
    if nnp != Some("1") {
        return Err(villa::Error::invalid("no_new_privs is not set"));
    }
    match std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)) {
        Ok(_) => Err(villa::Error::invalid(
            "a TCP bind on loopback was allowed, which the browser layer refuses",
        )),
        Err(e) if matches!(e.raw_os_error(), Some(libc::EACCES | libc::EPERM)) => Ok(()),
        Err(e) => Err(villa::Error::invalid(format!(
            "a TCP bind on loopback failed, but was not refused: {e}"
        ))),
    }
}

/// The fd at `fd`, which must be open.
fn take_fd(fd: RawFd) -> Result<OwnedFd, String> {
    // SAFETY: F_GETFD only asks whether the number is an open descriptor.
    if unsafe { libc::fcntl(fd, libc::F_GETFD) } < 0 {
        return Err(format!("no descriptor at fd {fd}"));
    }
    // SAFETY: the helper passed it at this number for the host alone, and nothing else in this process owns it.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// A duplicate of `fd` at 10 or above, close-on-exec: never at a number a child's `dup2` writes to.
fn high(fd: &OwnedFd) -> io::Result<OwnedFd> {
    // SAFETY: F_DUPFD_CLOEXEC makes a new descriptor, which nothing else owns.
    let n = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 10) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `n` was just made, for this owner alone.
    Ok(unsafe { OwnedFd::from_raw_fd(n) })
}

/// Chromium's argv: the program, then exactly the flags of the design's Global Constraints, `--headless` unless the
/// program is the headless shell, and `about:blank`.
pub fn chromium_argv(cfg: &HostCfg) -> Vec<String> {
    let dir = cfg.dir.to_string_lossy();
    let mut v: Vec<String> = vec![
        cfg.program.to_string_lossy().into_owned(),
        "--remote-debugging-pipe".into(),
        format!("--user-data-dir={dir}/profile"),
        "--no-sandbox".into(),
        "--disable-gpu".into(),
        format!("--proxy-server=http://127.0.0.1:{}", cfg.web_port),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        "--disable-background-networking".into(),
        "--disable-component-update".into(),
        "--disable-sync".into(),
        "--disable-crash-reporter".into(),
        "--disable-breakpad".into(),
        "--disk-cache-size=67108864".into(),
        "--renderer-process-limit=4".into(),
    ];
    if !cfg.headless_shell {
        v.push("--headless".into());
    }
    v.push("about:blank".into());
    v
}

/// Chromium's whole environment: `HOME`, `XDG_CACHE_HOME` and `TMPDIR`, each the browser's own dir.
pub fn chromium_env(cfg: &HostCfg) -> Vec<(String, String)> {
    let dir = cfg.dir.to_string_lossy().into_owned();
    [stig::HOME_VAR, stig::Xdg::Cache.var(), "TMPDIR"]
        .map(|k| (k.to_owned(), dir.clone()))
        .to_vec()
}

/// The host's work after the checks: make the dirs, say `ready` on `ready`, then serve the hub on `hub` until it
/// closes. Its exit code: [`EXIT_OK`] after the hub's EOF, [`EXIT_FAILED`] when the stream broke.
pub fn serve(b2: &saman::Blocking, cfg: &HostCfg, hub: OwnedFd, ready: OwnedFd) -> i32 {
    let fail = |what: String| {
        annall::err_line(&format!("ratatoskr browser-host: {what}"));
        EXIT_FAILED
    };
    // off fd 3, where the inherited end is not close-on-exec
    let moved = high(&hub);
    drop(hub);
    let hub = match moved {
        Ok(h) => h,
        Err(e) => return fail(format!("the hub's fd: {e}")),
    };
    for sub in ["profile", "downloads"] {
        let d = cfg.dir.join(sub);
        let made = std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&d)
            .and_then(|()| {
                eitri::fs::set_permissions(b2, &d, std::fs::Permissions::from_mode(0o700))
            });
        if let Err(e) = made {
            return fail(format!("{}: {e}", d.display()));
        }
    }
    let mut ready = File::from(ready);
    if let Err(e) = ready.write_all(b"ready\n") {
        return fail(format!("the ready line: {e}"));
    }
    drop(ready);
    let mut input = File::from(hub);
    let out = match input.try_clone() {
        Ok(w) => Out(Arc::new(Mutex::new(w))),
        Err(e) => return fail(format!("the hub's fd: {e}")),
    };
    let sink = Arc::new(StderrSink::new(cfg.dir.join(STDERR_TAIL_FILE), out.clone()));
    let mut decoder = FrameDecoder::new(cfg.max_message + FRAME_SLACK);
    // The hub's end is read on a thread of its own, so the frames are taken off the socket while this thread is held
    // in a stop's grace period (SIGTERM, then SIGKILL after it): the hub's writes never wait on a stopping browser,
    // and its closing is seen at once; the frames are acted on here, in order, once the stop is done.
    let (to_main, from_hub) = mpsc::channel::<FromHub>();
    annall::done(
        saman::spawn_thread("ratatoskr:host", move |_b| {
            let mut buf = vec![0u8; 64 * 1024];
            let end = loop {
                let n = match input.read(&mut buf) {
                    Ok(0) => break EXIT_OK,
                    Ok(n) => n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    // the hub closed its end before it read what the host last sent (an exit event, say): the hub went,
                    // as with EOF
                    Err(e) if e.kind() == io::ErrorKind::ConnectionReset => break EXIT_OK,
                    Err(e) => {
                        annall::err_line(&format!("ratatoskr browser-host: reading the hub: {e}"));
                        break EXIT_FAILED;
                    }
                };
                match decoder.push(&buf[..n]) {
                    Ok(frames) => {
                        if to_main.send(FromHub::Frames(frames)).is_err() {
                            return;
                        }
                    }
                    Err(e) => {
                        annall::err_line(&format!("ratatoskr browser-host: the hub's stream: {e}"));
                        break EXIT_FAILED;
                    }
                }
            };
            annall::done(to_main.send(FromHub::End(end)), "to_main send");
        }),
        "thread",
    );
    let mut browser: Option<Browser> = None;
    let code = loop {
        let frames = match saman::recv(b2, &from_hub) {
            Ok(FromHub::Frames(f)) => f,
            Ok(FromHub::End(code)) => break code,
            Err(_) => break EXIT_OK,
        };
        for f in frames {
            if browser.as_ref().is_some_and(Browser::ended) {
                browser = None;
            }
            match f.kind {
                KIND_CDP => match &browser {
                    Some(b) => b.send(f.payload),
                    None => annall::err_line(
                        "ratatoskr browser-host: a CDP message while no browser runs: dropped",
                    ),
                },
                KIND_CONTROL => control(b2, cfg, &f.payload, &mut browser, &out, &sink),
                k => annall::err_line(&format!(
                    "ratatoskr browser-host: a frame of unknown kind {k}: dropped"
                )),
            }
        }
    };
    if let Some(b) = browser.take() {
        b.stop(b2, "hub");
    }
    code
}

/// What the thread that reads the hub's end tells the host's own thread.
enum FromHub {
    Frames(Vec<heimdall::codec::Frame>),
    End(i32),
}

/// One control frame from the hub.
fn control(
    b2: &saman::Blocking,
    cfg: &HostCfg,
    payload: &[u8],
    browser: &mut Option<Browser>,
    out: &Out,
    sink: &Arc<StderrSink>,
) {
    let v: Value = serde_json::from_slice(payload).unwrap_or(Value::Null);
    match v["op"].as_str() {
        Some("start") => match browser {
            // a start that crossed an `exited` on its way gets the running one
            Some(b) => out.control(json!({"ev": "started", "pid": b.pid})),
            None => *browser = Browser::start(b2, cfg, out, sink),
        },
        Some("stop") => {
            if let Some(b) = browser.take() {
                b.stop(b2, v["why"].as_str().unwrap_or("unknown"));
            }
        }
        _ => annall::err_line(&format!(
            "ratatoskr browser-host: an unknown control frame: {}",
            String::from_utf8_lossy(&payload[..payload.len().min(200)])
        )),
    }
}

/// The writing half of the hub's socket, shared by the threads: one whole frame at a time.
#[derive(Clone)]
struct Out(Arc<Mutex<File>>);

impl Out {
    fn frame(&self, kind: u8, payload: &[u8]) -> io::Result<()> {
        let mut w = saman::lock(&self.0);
        write_frame(&mut w, kind, payload)
    }

    /// A control event; a hub that is gone is the reading side's to notice.
    fn control(&self, v: Value) {
        annall::done(self.frame(KIND_CONTROL, v.to_string().as_bytes()), "host");
    }

    /// [`Self::control`], then THEN while no other frame can be written: whoever takes the stream after sees THEN's
    /// effect along with the event.
    fn control_then(&self, v: Value, then: impl FnOnce()) {
        let mut w = saman::lock(&self.0);
        annall::done(
            write_frame(&mut w, KIND_CONTROL, v.to_string().as_bytes()),
            "write_frame",
        );
        then();
    }

    /// F, once no frame is being written.
    fn between_frames<T>(&self, f: impl FnOnce() -> T) -> T {
        let _w = saman::lock(&self.0);
        f()
    }
}

fn write_frame(w: &mut File, kind: u8, payload: &[u8]) -> io::Result<()> {
    let len = u32::try_from(payload.len()).map_err(|_| io::Error::other("a frame over 4 GiB"))?;
    let mut header = [0u8; HEADER_LEN];
    header[0] = kind;
    header[1..].copy_from_slice(&len.to_be_bytes());
    w.write_all(&header)?;
    w.write_all(payload)
}

/// Chromium's stderr, for every start: the tail file and the rate-limited events.
struct StderrSink {
    path: PathBuf,
    out: Out,
    state: Mutex<Tail>,
}

/// The last of Chromium's stderr, and when an event for it was last sent (a rate limit, not a cache).
struct Tail {
    bytes: VecDeque<u8>,
    sent: Option<Instant>,
}

impl StderrSink {
    fn new(path: PathBuf, out: Out) -> StderrSink {
        StderrSink {
            path,
            out,
            state: Mutex::new(Tail {
                bytes: VecDeque::new(),
                sent: None,
            }),
        }
    }

    /// One line (without its newline). It is sent when no line was sent in the last [`STDERR_EVERY`], and the tail
    /// file is written then.
    fn line(&self, b: &saman::Blocking, line: &[u8]) {
        // the tail is copied out of the lock: the file is written after it is let go
        let due = {
            let mut st = saman::lock(&self.state);
            let Tail { bytes, sent } = &mut *st;
            bytes.extend(line);
            bytes.push_back(b'\n');
            let over = bytes.len().saturating_sub(STDERR_TAIL_MAX);
            bytes.drain(..over);
            if sent.is_none_or(|t| t.elapsed() >= STDERR_EVERY) {
                // the browser host is its own process, outside the hub's clock
                *sent = Some(crate::clock::real_now());
                Some(bytes.make_contiguous().to_vec())
            } else {
                None
            }
        };
        if let Some(tail) = due {
            // the file first: whoever reads the event finds the line in it
            write_tail(b, &self.path, &tail);
            self.out
                .control(json!({"ev": "stderr", "line": String::from_utf8_lossy(line)}));
        }
    }

    /// At the end of a stderr: the tail file holds every line.
    fn flush(&self, b: &saman::Blocking) {
        let tail = saman::lock(&self.state).bytes.make_contiguous().to_vec();
        write_tail(b, &self.path, &tail);
    }
}

fn write_tail(b: &saman::Blocking, path: &Path, tail: &[u8]) {
    if let Err(e) = eitri::fs::write(b, path, tail) {
        annall::err_line(&format!("ratatoskr browser-host: {}: {e}", path.display()));
    }
}

/// A started Chromium.
struct Browser {
    pid: libc::pid_t,
    /// Chromium leads its own process group (it may not, where a filter refuses `setpgid`).
    group: bool,
    /// Messages for the writer thread; dropping it closes the pipe.
    to_chrome: Option<Sender<Vec<u8>>>,
    /// Sent once by the waiter, after `exited`.
    done: Receiver<()>,
    /// Set by the waiter in the same hold of the stream as its `exited`: a hub that read `exited` and answers (a
    /// `start`) finds it set, however late the waiter thread runs after.
    sent: Arc<AtomicBool>,
    /// The stream `sent` goes with.
    out: Out,
    /// How long [`Browser::stop`] waits before the SIGKILL.
    grace: Duration,
}

impl Browser {
    /// Start Chromium and its threads; on failure, `exited` with `error` (and the exec's code), and `None`.
    fn start(
        b: &saman::Blocking,
        cfg: &HostCfg,
        out: &Out,
        sink: &Arc<StderrSink>,
    ) -> Option<Browser> {
        match spawn(b, cfg) {
            Ok(s) => Some(Browser::run(cfg, s, out, sink)),
            Err((code, e)) => {
                annall::err_line(&format!(
                    "ratatoskr browser-host: cannot start the browser: {e}"
                ));
                out.control(json!({
                    "ev": "exited", "code": code, "signal": null,
                    "error": format!("cannot start {}: {e}", cfg.program.display()),
                }));
                None
            }
        }
    }

    fn run(cfg: &HostCfg, s: Spawned, out: &Out, sink: &Arc<StderrSink>) -> Browser {
        let pid = s.pid;
        // the group exists once the exec happened: the child joined its own before it
        // SAFETY: getpgid only reads.
        let group = unsafe { libc::getpgid(pid) } == pid;
        out.control(json!({"ev": "started", "pid": pid}));
        let live = Arc::new(AtomicBool::new(true));
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        let mut to = File::from(s.to_chrome);
        annall::done(
            saman::spawn_thread("ratatoskr:host", move |_b| {
                for msg in rx {
                    if let Err(e) = to.write_all(&msg) {
                        annall::err_line(&format!(
                            "ratatoskr browser-host: writing to the browser: {e}"
                        ));
                        break;
                    }
                }
            }),
            "thread",
        );
        let (drained_tx, drained) = mpsc::channel::<()>();
        let (mut from, max) = (File::from(s.from_chrome), cfg.max_message);
        let from_fd = from.as_raw_fd();
        // the waiter's word, once the browser's group is dead, of how many bytes the pipe held then: all the browser
        // wrote. The reader takes that many and stops, so a copy of the pipe's write end outside the group (a fork
        // beside the host holds one until its exec) neither holds the end back nor is read as the browser
        let (mut gone_r, gone_w) = match pipe() {
            Ok((r, w)) => (Some(File::from(r)), Some(File::from(w))),
            Err(e) => {
                annall::err_line(&format!(
                    "ratatoskr browser-host: the reader's stop pipe: {e}"
                ));
                (None, None)
            }
        };
        let (o, l) = (out.clone(), live.clone());
        annall::done(
            saman::spawn_thread("ratatoskr:host", move |_b| {
                let mut nul = Nul::new(max);
                let mut take = |bytes: &[u8]| {
                    for m in nul.push(bytes) {
                        match m {
                            Ok(m) if l.load(Ordering::Acquire) => {
                                annall::done(o.frame(KIND_CDP, &m), "host");
                            }
                            Ok(_) => {}
                            Err(e) => annall::err_line(&format!(
                                "ratatoskr browser-host: from the browser: {e}: dropped"
                            )),
                        }
                    }
                };
                let mut buf = vec![0u8; 64 * 1024];
                loop {
                    if let Some(g) = gone_r.as_mut()
                        && gone_first(&from, g)
                    {
                        let mut held = [0u8; 8];
                        // no word, only the waiter's end closed: it had no group to clear, so the pipe's end decides
                        if g.read_exact(&mut held).is_err() {
                            gone_r = None;
                            continue;
                        }
                        {
                            let mut left = u64::from_ne_bytes(held);
                            while left > 0 {
                                let cap =
                                    buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
                                match from.read(&mut buf[..cap]) {
                                    Ok(0) => break,
                                    Ok(n) => {
                                        take(&buf[..n]);
                                        left -= n as u64;
                                    }
                                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                                    Err(_) => break,
                                }
                            }
                        }
                        break;
                    }
                    let n = match from.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    };
                    take(&buf[..n]);
                }
                annall::done(drained_tx.send(()), "drained_tx send");
            }),
            "thread",
        );
        let err = File::from(s.stderr);
        let sk = sink.clone();
        annall::done(
            saman::spawn_thread("ratatoskr:host", move |b| {
                let mut r = BufReader::new(err);
                let mut line = Vec::new();
                loop {
                    line.clear();
                    match r
                        .by_ref()
                        .take(LINE_MAX as u64)
                        .read_until(b'\n', &mut line)
                    {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            if line.last() == Some(&b'\n') {
                                line.pop();
                            }
                            sk.line(b, &line);
                        }
                    }
                }
                sk.flush(b);
            }),
            "thread",
        );
        let (done_tx, done) = mpsc::channel::<()>();
        let sent = Arc::new(AtomicBool::new(false));
        let (o, s) = (out.clone(), sent.clone());
        #[cfg(test)]
        let bdir = cfg.dir.clone();
        annall::done(
            saman::spawn_thread("ratatoskr:host", move |b| {
                let (code, signal) = wait_and_clear(pid, group, || {
                    let Some(mut g) = gone_w else { return };
                    let mut held: libc::c_int = 0;
                    // SAFETY: FIONREAD writes one c_int to the pointer, which lives across the call; the reader holds the
                    // fd open until it has read what this says (a reader gone already never reads the word)
                    if unsafe { libc::ioctl(from_fd, libc::FIONREAD, &mut held) } == 0 {
                        let held = u64::try_from(held).unwrap_or(0);
                        annall::done(g.write_all(&held.to_ne_bytes()), "host");
                    }
                });
                annall::done(saman::recv_timeout(b, &drained, DRAIN), "host");
                live.store(false, Ordering::Release);
                annall::err_line(&format!(
                    "ratatoskr browser-host: the browser exited (code {code:?}, signal {signal:?})"
                ));
                o.control_then(
                    json!({"ev": "exited", "code": code, "signal": signal}),
                    || {
                        s.store(true, Ordering::Release);
                    },
                );
                #[cfg(test)]
                tests::exited_delay(b, &bdir);
                annall::done(done_tx.send(()), "done_tx send");
            }),
            "thread",
        );
        Browser {
            pid,
            group,
            to_chrome: Some(tx),
            done,
            sent,
            out: out.clone(),
            grace: cfg.stop_grace,
        }
    }

    /// The waiter has sent `exited`: read once no frame is being written, so an `exited` the hub has read is seen here.
    fn ended(&self) -> bool {
        self.out
            .between_frames(|| self.sent.load(Ordering::Acquire))
    }

    fn send(&self, msg: Vec<u8>) {
        if msg.contains(&0) {
            annall::err_line("ratatoskr browser-host: a CDP message with a NUL in it: dropped");
            return;
        }
        let mut msg = msg;
        msg.push(0);
        if let Some(tx) = &self.to_chrome {
            annall::done(tx.send(msg), "tx send");
        }
    }

    /// SIGTERM, close the pipe, SIGKILL after [`STOP_GRACE`]; returns once `exited` is sent.  The signal goes first:
    /// with the pipe closed first, a browser that ends at the pipe's end (as Chromium does) could exit 0 before the
    /// signal came, and a stop read as the browser leaving by itself.
    fn stop(mut self, b: &saman::Blocking, why: &str) {
        annall::err_line(&format!(
            "ratatoskr browser-host: stopping the browser ({why})"
        ));
        self.signal(libc::SIGTERM);
        drop(self.to_chrome.take());
        if let Err(RecvTimeoutError::Timeout) = saman::recv_timeout(b, &self.done, self.grace) {
            self.signal(libc::SIGKILL);
            annall::done(
                saman::recv_timeout(b, &self.done, Duration::from_secs(5)),
                "host",
            );
        }
    }

    fn signal(&self, sig: libc::c_int) {
        if self.ended() {
            return;
        }
        let target = if self.group { -self.pid } else { self.pid };
        // SAFETY: a signal to the browser's own process (group), which is not reaped yet: `ended` is false.
        unsafe { libc::kill(target, sig) };
    }
}

/// Wait for Chromium's main process to end, kill what is left of its group while the group's id is still held (the
/// main process is not reaped until then) and call CLEARED (nothing of the group can write any more), then reap it.
/// Its exit code or signal.
fn wait_and_clear(
    pid: libc::pid_t,
    group: bool,
    cleared: impl FnOnce(),
) -> (Option<i32>, Option<i32>) {
    loop {
        // SAFETY: a zeroed siginfo_t is a valid out-parameter for waitid.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: waits on our own child, without reaping it (WNOWAIT).
        let r = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        if r == 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            break;
        }
    }
    if group {
        // SAFETY: the group's leader is a zombie we have not reaped, so its id names only this group.
        unsafe { libc::kill(-pid, libc::SIGKILL) };
        cleared();
    }
    let mut status = 0;
    loop {
        // SAFETY: reaps our own child.
        let r = unsafe { libc::waitpid(pid, &mut status, 0) };
        if r == pid {
            break;
        }
        if r < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return (None, None);
        }
    }
    if libc::WIFEXITED(status) {
        (Some(libc::WEXITSTATUS(status)), None)
    } else if libc::WIFSIGNALED(status) {
        (None, Some(libc::WTERMSIG(status)))
    } else {
        (None, None)
    }
}

/// Whether GONE (the waiter's word that the browser's group is dead) is there to read before FROM (the browser's
/// pipe), waiting for either; a poll that fails reads FROM.
fn gone_first(from: &File, gone: &File) -> bool {
    let mut fds = [gone.as_raw_fd(), from.as_raw_fd()].map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    loop {
        // SAFETY: two pollfds in a live array, its length given
        let r = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        if r >= 0 {
            return fds[0].revents != 0;
        }
        if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return false;
        }
    }
}

/// A Chromium that exec'd, and the host's ends of its pipes.
struct Spawned {
    pid: libc::pid_t,
    to_chrome: OwnedFd,
    from_chrome: OwnedFd,
    stderr: OwnedFd,
}

/// A close-on-exec pipe: (read end, write end).
fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    // SAFETY: pipe2 fills both entries with new descriptors when it returns 0.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both were just made, for this owner alone.
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

fn cstring(s: &str) -> Result<CString, String> {
    CString::new(s).map_err(|_| format!("a NUL in {s:?}"))
}

/// What the cloned child needs, all made before the clone: it runs on the parent's memory (CLONE_VM) until its exec, so
/// it only makes syscalls on these values and reports a failed exec by writing `errno`.
struct Child {
    me: libc::pid_t,
    null: RawFd,
    err: RawFd,
    cdp_in: RawFd,
    cdp_out: RawFd,
    argv: *const *const libc::c_char,
    envp: *const *const libc::c_char,
    /// The exec's errno, 0 while no exec failed.
    errno: std::sync::atomic::AtomicI32,
}

/// The cloned child's body: its own process group, the death signal (and a check that the host is still its parent),
/// every signal's handler back to the default, SIGPIPE too and no signal blocked, stdin and stdout on `/dev/null`,
/// stderr on a pipe, the CDP pipe at fds 3 (in) and 4 (out), every other fd close-on-exec, then `execve`.
extern "C" fn child_main(arg: *mut libc::c_void) -> libc::c_int {
    // SAFETY: ARG is the `Child` of the clone that made this process, alive until the parent resumes (the parent is
    // suspended until this process execs or exits); only syscalls follow, no allocation and no lock.
    unsafe {
        let c = &*(arg as *const Child);
        // refused under a filter that forbids it (the reduced tier's): the host then signals the process alone
        libc::setpgid(0, 0);
        let mut sig = 1;
        while sig < 65 {
            // a handler of the host's must not run on the memory this process shares with it
            let mut old: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(sig, std::ptr::null(), &mut old) == 0
                && old.sa_sigaction != libc::SIG_DFL
                && old.sa_sigaction != libc::SIG_IGN
            {
                let mut dfl: libc::sigaction = std::mem::zeroed();
                dfl.sa_sigaction = libc::SIG_DFL;
                libc::sigaction(sig, &dfl, std::ptr::null_mut());
            }
            sig += 1;
        }
        let mut none: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut none);
        let ok = libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == 0
            && libc::getppid() == c.me
            && libc::signal(libc::SIGPIPE, libc::SIG_DFL) != libc::SIG_ERR
            && libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut()) == 0
            && libc::dup2(c.null, 0) >= 0
            && libc::dup2(c.null, 1) >= 0
            && libc::dup2(c.err, 2) >= 0
            && libc::dup2(c.cdp_in, 3) >= 0
            && libc::dup2(c.cdp_out, 4) >= 0
            && libc::syscall(
                libc::SYS_close_range,
                5u32,
                u32::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            ) == 0;
        if ok {
            libc::execve(*c.argv, c.argv, c.envp);
        }
        let errno = io::Error::last_os_error().raw_os_error().unwrap_or(1);
        c.errno.store(errno, Ordering::SeqCst);
        libc::_exit(127)
    }
}

/// Clone and exec Chromium. Everything the child needs is made before the clone, so the child (which shares the host's
/// memory, as a `vfork` child does) only makes syscalls. The parent is suspended by the kernel until the child has
/// exec'd or exited (CLONE_VFORK): nothing is read from a pipe to learn that, so a fork another thread makes between
/// this one's pipes and its exec, holding copies of them until its own exec, holds nothing back. A failed exec is
/// reported in `Child::errno`. The error is `(exit code, text)`: 127 not found, else 126.
fn spawn(_b: &saman::Blocking, cfg: &HostCfg) -> Result<Spawned, (i32, String)> {
    let setup = |e: String| (126, e);
    let argv = chromium_argv(cfg)
        .iter()
        .map(|a| cstring(a))
        .collect::<Result<Vec<_>, _>>()
        .map_err(setup)?;
    let envp = chromium_env(cfg)
        .iter()
        .map(|(k, v)| cstring(&format!("{k}={v}")))
        .collect::<Result<Vec<_>, _>>()
        .map_err(setup)?;
    let ptrs = |v: &[CString]| -> Vec<*const libc::c_char> {
        v.iter()
            .map(|c| c.as_ptr())
            .chain([std::ptr::null()])
            .collect()
    };
    let (argv_p, envp_p) = (ptrs(&argv), ptrs(&envp));
    fn io(what: &'static str) -> impl Fn(io::Error) -> (i32, String) {
        move |e| (126, format!("{what}: {e}"))
    }
    let (in_r, in_w) = pipe().map_err(io("the CDP pipe"))?;
    let (out_r, out_w) = pipe().map_err(io("the CDP pipe"))?;
    let (err_r, err_w) = pipe().map_err(io("the stderr pipe"))?;
    #[cfg(test)]
    tests::fork_holder();
    // a device, not a regular file: eitri refuses it
    let null = rustix::fs::open(
        "/dev/null",
        rustix::fs::OFlags::RDWR | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map_err(|e| io("/dev/null")(e.into()))?;
    // above every number the child moves them to, so no dup2 there overwrites one before it is used
    let moved = [&in_r, &out_w, &err_w, &null]
        .map(high)
        .into_iter()
        .collect::<io::Result<Vec<_>>>()
        .map_err(io("the browser's fds"))?;
    let [c_in, c_out, c_err, c_null] = [0, 1, 2, 3].map(|i| moved[i].as_raw_fd());
    let child = Child {
        // SAFETY: getpid only reads.
        me: unsafe { libc::getpid() },
        null: c_null,
        err: c_err,
        cdp_in: c_in,
        cdp_out: c_out,
        argv: argv_p.as_ptr(),
        envp: envp_p.as_ptr(),
        errno: std::sync::atomic::AtomicI32::new(0),
    };
    // the child's own stack (it shares the host's memory, not its stack); the parent is suspended while it uses it
    let mut stack = vec![0u8; 256 * 1024];
    // SAFETY: the top of the stack, 16-aligned, for a stack that grows down
    let top = unsafe { stack.as_mut_ptr().add(stack.len()) };
    let top = (top as usize & !15) as *mut libc::c_void;
    // no signal handler may run in the child before its exec, on the memory it shares: block them all around the clone
    // SAFETY: sigset and pthread_sigmask on values of this frame.
    let (all, mut before) = unsafe {
        let mut all: libc::sigset_t = std::mem::zeroed();
        libc::sigfillset(&mut all);
        (all, std::mem::zeroed::<libc::sigset_t>())
    };
    // SAFETY: as above; the old mask is put back after the clone.
    unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &all, &mut before) };
    // SAFETY: CHILD and the stack live until the clone returns (CLONE_VFORK: the child has exec'd or exited); the
    // child's body makes only syscalls.
    let pid = unsafe {
        libc::clone(
            child_main,
            top,
            libc::CLONE_VM | libc::CLONE_VFORK | libc::SIGCHLD,
            (&child as *const Child).cast_mut().cast(),
        )
    };
    let cloned = io::Error::last_os_error();
    // SAFETY: puts back the mask saved above.
    unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &before, std::ptr::null_mut()) };
    drop(stack);
    if pid < 0 {
        return Err((126, format!("clone: {cloned}")));
    }
    // the same group from this side too, so no signal can come before the child joined it
    // SAFETY: setpgid on our own child; EACCES once it exec'd, which is fine (it joined its group first).
    unsafe { libc::setpgid(pid, pid) };
    drop((moved, in_r, out_w, err_w, null));
    let errno = child.errno.load(Ordering::SeqCst);
    if errno == 0 {
        return Ok(Spawned {
            pid,
            to_chrome: in_w,
            from_chrome: out_r,
            stderr: err_r,
        });
    }
    let mut status = 0;
    // SAFETY: reaps the child that failed to exec.
    unsafe { libc::waitpid(pid, &mut status, 0) };
    let code = if errno == libc::ENOENT { 127 } else { 126 };
    Err((code, io::Error::from_raw_os_error(errno).to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use heimdall::codec::Frame;
    use std::os::unix::net::UnixStream;
    use std::thread::JoinHandle;

    fn stand_in() -> PathBuf {
        // ratatoskr's folder: its tests/browser_sandboxed.rs binds tests/data into the sandbox for this program
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../ratatoskr/tests/data/fake-chromium.sh")
    }

    /// The wait that only ends a hung run: a test waits for a frame (an event), and a passing run never reaches this.
    const HANG: Duration = Duration::from_secs(60);

    /// A host on a thread, with the test as its hub.
    struct Fx {
        dir: tempfile::TempDir,
        hub: UnixStream,
        dec: FrameDecoder,
        backlog: Vec<Frame>,
        host: Option<JoinHandle<i32>>,
        ready: std::io::PipeReader,
    }

    impl Fx {
        fn new() -> Fx {
            // a short grace: a test asserts the order SIGTERM, grace, SIGKILL, exited, never a clock against the constant
            Fx::with_grace(Duration::from_millis(300))
        }

        fn with_grace(grace: Duration) -> Fx {
            let dir = tempfile::tempdir().unwrap();
            let cfg = HostCfg {
                program: stand_in(),
                dir: dir.path().join("browser"),
                web_port: 3130,
                max_message: 1 << 20,
                headless_shell: false,
                stop_grace: grace,
            };
            let (hub, end) = UnixStream::pair().unwrap();
            let (ready, ready_w) = std::io::pipe().unwrap();
            let host = saman::spawn_thread("ratatoskr:host", move |b| {
                serve(b, &cfg, end.into(), ready_w.into())
            })
            .unwrap();
            Fx {
                dir,
                hub,
                dec: FrameDecoder::new((1 << 20) + FRAME_SLACK),
                backlog: vec![],
                host: Some(host),
                ready,
            }
        }

        fn bdir(&self) -> PathBuf {
            self.dir.path().join("browser")
        }

        fn control(&mut self, v: Value) {
            let f = Frame::encode(KIND_CONTROL, v.to_string().as_bytes());
            self.hub.write_all(&f).unwrap();
        }

        fn cdp(&mut self, msg: &str) {
            let f = Frame::encode(KIND_CDP, msg.as_bytes());
            self.hub.write_all(&f).unwrap();
        }

        /// The first frame `want` takes, from what came already or within `within`; the others stay for later.
        fn wait(&mut self, what: &str, within: Duration, want: impl Fn(&Frame) -> bool) -> Frame {
            if let Some(i) = self.backlog.iter().position(&want) {
                return self.backlog.remove(i);
            }
            // a short read timeout, so each look returns; skuld's wait bounds the whole
            self.hub
                .set_read_timeout(Some(Duration::from_millis(10)))
                .unwrap();
            let mut buf = [0u8; 65536];
            let secs = within.as_secs().max(1);
            skuld::wait_until(what, secs, || {
                match self.hub.read(&mut buf) {
                    Ok(0) => panic!("the host closed before {what}; got {:?}", self.backlog),
                    Ok(n) => {
                        for f in self.dec.push(&buf[..n]).unwrap() {
                            self.backlog.push(f);
                        }
                    }
                    // a signal to this thread (another test's child ending) interrupts the read: read again
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock
                                | io::ErrorKind::TimedOut
                                | io::ErrorKind::Interrupted
                        ) => {}
                    Err(e) => panic!("{e}"),
                }
                let i = self.backlog.iter().position(&want)?;
                Some(self.backlog.remove(i))
            })
        }

        fn event(&mut self, ev: &str, within: Duration) -> Value {
            let f = self.wait(ev, within, |f| control_ev(f).is_some_and(|v| v["ev"] == ev));
            control_ev(&f).unwrap()
        }

        /// The browser's reply to the message ID, within 5 s: the script is running already (a test that sees how long it
        /// takes to start waits for [`Self::up`] first). A browser that ends first is told by its `exited` frame, which
        /// fails the wait at once.
        fn reply(&mut self, id: u64) -> Value {
            let f = self.wait(&format!("the reply {id}"), Duration::from_secs(5), |f| {
                control_ev(f).is_some_and(|v| v["ev"] == "exited")
                    || (f.kind == KIND_CDP
                        && serde_json::from_slice::<Value>(&f.payload).is_ok_and(|v| v["id"] == id))
            });
            assert!(
                f.kind == KIND_CDP,
                "the browser exited before the reply {id}: {:?}",
                control_ev(&f)
            );
            serde_json::from_slice(&f.payload).unwrap()
        }

        fn start(&mut self) -> libc::pid_t {
            self.control(json!({"op": "start"}));
            let v = self.event("started", Duration::from_secs(5));
            v["pid"].as_i64().unwrap() as libc::pid_t
        }

        /// Marks the fake browser to say when it runs (the file the script looks for, in the browser's folder, which the
        /// host made before it said `ready`): [`Self::up`] then waits for it.
        fn announce(&self, b: &saman::Blocking) {
            eitri::fs::write(b, self.bdir().join("announce"), "").unwrap();
        }

        /// The event "the script of the fake browser runs and listens": it sends `Fake.up` (marked by [`Self::announce`]).
        /// How long a process takes to start is the machine's, so this wait is the event with `HANG` only past it; what
        /// comes after it (a reply) is the short bound.
        fn up(&mut self) {
            self.wait("the fake browser is up", HANG, |f| {
                f.kind == KIND_CDP && f.payload.starts_with(br#"{"method":"Fake.up"#)
            });
        }

        /// The host's exit code, within `within`.
        fn host_exit(&mut self, b: &saman::Blocking, within: Duration) -> i32 {
            let h = self.host.take().unwrap();
            skuld::wait_until("the host's exit", within.as_secs().max(1), || {
                h.is_finished().then_some(())
            });
            saman::join(b, h).unwrap()
        }
    }

    /// The waiter held between `exited` and its word to the host's loop while the test keeps `exited-hold` in the
    /// browser's dir: a waiter thread that a loaded machine runs late.
    pub(super) fn exited_delay(b: &saman::Blocking, dir: &Path) {
        let hold = dir.join("exited-hold");
        if eitri::fs::present(b, &hold) {
            skuld::wait_until("the test lets the waiter go", 30, || {
                (!eitri::fs::present(b, &hold)).then_some(())
            });
        }
    }

    fn control_ev(f: &Frame) -> Option<Value> {
        (f.kind == KIND_CONTROL).then(|| serde_json::from_slice(&f.payload).ok())?
    }

    /// No live process is left in `pid`'s group, within 2 s (it panics otherwise). Read from `/proc`, since a killed
    /// orphan stays a zombie in the group until the namespace's init reaps it, and a container's may never.
    fn group_gone(b: &saman::Blocking, pid: libc::pid_t) -> bool {
        let pgrp = pid.to_string();
        skuld::wait_until("no live process in the group", 2, || {
            let alive = eitri::fs::read_dir(b, "/proc")
                .unwrap()
                .filter_map(Result::ok)
                .any(|e| {
                    let Ok(stat) = eitri::fs::read_to_string(b, e.path().join("stat")) else {
                        return false;
                    };
                    // after the command's ")": state ppid pgrp …
                    let f: Vec<&str> = stat
                        .rsplit_once(')')
                        .map_or(vec![], |(_, r)| r.split_whitespace().collect());
                    f.len() > 2 && !matches!(f[0], "Z" | "X") && f[2] == pgrp
                });
            (!alive).then_some(true)
        })
    }

    #[test]
    fn ready_then_start_then_relay() {
        saman::entry(|b2| {
            let mut fx = Fx::new();
            let mut line = String::new();
            fx.ready.read_to_string(&mut line).unwrap();
            assert_eq!(line, "ready\n", "ready, then the pipe closed");
            for sub in ["profile", "downloads"] {
                let m = eitri::fs::metadata(b2, fx.bdir().join(sub)).unwrap();
                assert!(m.is_dir());
                assert_eq!(m.permissions().mode() & 0o777, 0o700, "{sub}");
            }
            let pid = fx.start();
            assert!(pid > 0);
            fx.cdp(r#"{"id":1,"method":"Browser.getVersion"}"#);
            let r = fx.reply(1);
            assert_eq!(r["result"]["echo"]["method"], "Browser.getVersion", "{r}");
            let e = fx.event("stderr", Duration::from_secs(5));
            assert_eq!(e["line"], "fake-chromium: up");
            let tail = eitri::fs::read_to_string(b2, fx.bdir().join(STDERR_TAIL_FILE)).unwrap();
            assert!(tail.contains("fake-chromium: up"), "{tail:?}");
            let argv = eitri::fs::read(b2, fx.bdir().join("argv")).unwrap();
            let argv: Vec<String> = argv
                .split(|&b| b == 0)
                .filter(|a| !a.is_empty())
                .map(|a| String::from_utf8_lossy(a).into_owned())
                .collect();
            let cfg = HostCfg {
                program: stand_in(),
                dir: fx.bdir(),
                web_port: 3130,
                max_message: 1,
                headless_shell: false,
                stop_grace: STOP_GRACE,
            };
            assert_eq!(argv, chromium_argv(&cfg)[1..], "the flags, exactly");
            fx.control(json!({"op": "stop", "why": "idle"}));
            fx.event("exited", Duration::from_secs(20));
            assert!(group_gone(b2, pid));
            drop(fx.hub);
        })
        .unwrap();
    }

    #[test]
    fn chromium_flags_are_the_constraints() {
        let mut cfg = HostCfg {
            program: "/usr/lib64/chromium-browser/headless_shell".into(),
            dir: "/tmp/drgnx-browser".into(),
            web_port: 3130,
            max_message: DEFAULT_MAX_MESSAGE,
            headless_shell: true,
            stop_grace: STOP_GRACE,
        };
        let want = "/usr/lib64/chromium-browser/headless_shell --remote-debugging-pipe \
            --user-data-dir=/tmp/drgnx-browser/profile --no-sandbox --disable-gpu \
            --proxy-server=http://127.0.0.1:3130 --no-first-run --no-default-browser-check \
            --disable-background-networking --disable-component-update --disable-sync --disable-crash-reporter \
            --disable-breakpad --disk-cache-size=67108864 --renderer-process-limit=4 about:blank";
        assert_eq!(chromium_argv(&cfg).join(" "), want);
        cfg.headless_shell = false;
        let full = chromium_argv(&cfg);
        assert_eq!(full[full.len() - 2..], ["--headless", "about:blank"]);
        assert!(!full.iter().any(|a| a.contains("swiftshader")));
    }

    /// A start the hub sends once it has read `exited` gets a fresh browser, however late the waiter that sent
    /// `exited` gets on: never the dead one, whose messages would be dropped.
    #[test]
    fn a_start_after_exited_gets_a_fresh_browser() {
        saman::entry(|b| {
            let mut fx = Fx::new();
            let mut line = String::new();
            fx.ready.read_to_string(&mut line).unwrap();
            let hold = fx.bdir().join("exited-hold");
            eitri::fs::write(b, &hold, "").unwrap();
            fx.announce(b);
            let pid = fx.start();
            fx.up();
            fx.cdp(r#"{"id":1,"method":"Fake.crash"}"#);
            fx.event("exited", Duration::from_secs(5));
            // the hub read `exited` and starts again while the waiter has not got on yet
            fx.control(json!({"op": "start"}));
            let again = fx.event("started", Duration::from_secs(5));
            // the hold is released: the file goes (a failed test leaves it in the fixture's own folder)
            annall::done(eitri::fs::remove_file(b, &hold), "std::fs::remove_file");
            assert_ne!(
                again["pid"].as_i64(),
                Some(i64::from(pid)),
                "a fresh browser, not the one that exited: {again}"
            );
            fx.up();
            fx.cdp(r#"{"id":2,"method":"Page.enable"}"#);
            fx.reply(2);
        })
        .unwrap();
    }

    /// A fork of another thread (a test's, here; in the hub any `Command` spawn) made between `spawn`'s pipes and its
    /// exec holds a copy of every one of them until that child's own exec, which a loaded machine can put off for
    /// seconds.  Armed, the next `spawn` forks such a child (it sleeps 30 s, until the test kills it) right after making its pipes.
    static HOLD_FORK: AtomicBool = AtomicBool::new(false);
    /// The pid of the child [`fork_holder`] made (0: none).
    static HOLDER: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

    pub(super) fn fork_holder() {
        if !HOLD_FORK.swap(false, Ordering::SeqCst) {
            return;
        }
        // SAFETY: the child only sleeps and exits (async-signal-safe calls); the parent reaps it on a thread.
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            let ts = libc::timespec {
                tv_sec: 30,
                tv_nsec: 0,
            };
            // SAFETY: nanosleep and _exit in the forked child.
            unsafe {
                libc::nanosleep(&ts, std::ptr::null_mut());
                libc::_exit(0);
            }
        }
        HOLDER.store(pid, Ordering::SeqCst);
        saman::spawn_thread("ratatoskr:host", move |_b| {
            let mut st = 0;
            // SAFETY: reaps the child made above.
            unsafe { libc::waitpid(pid, &mut st, 0) };
        })
        .unwrap();
    }

    /// `start` answers when the browser has exec'd, not when every other fork's copy of its pipes is gone: a child
    /// another thread forked between the pipes and the exec (held until the test kills it) does not hold `started` back.
    #[test]
    fn a_start_does_not_wait_for_another_threads_fork() {
        let mut fx = Fx::new();
        HOLD_FORK.store(true, Ordering::SeqCst);
        let pid = fx.start();
        // the order, not a clock: `started` came while the fork that holds copies of the pipes was still alive
        let holder = HOLDER.load(Ordering::SeqCst);
        assert!(holder > 0, "the hook forked its child");
        // SAFETY: signal 0 only checks that the process exists
        let alive = unsafe { libc::kill(holder, 0) } == 0;
        // SAFETY: kills the sleeper this test made, which the reaper thread then collects
        unsafe { libc::kill(holder, libc::SIGKILL) };
        assert!(alive, "start answered only after the other fork was gone");
        fx.cdp(r#"{"id":1,"method":"Page.enable"}"#);
        fx.reply(1);
        assert!(pid > 0);
    }

    /// While a stop waits out its grace (the browser ignores SIGTERM), the hub's frames are taken off the socket at
    /// once, not when the stop is done: a `start` and a CDP message sent into the grace are read (nothing of them is left
    /// unread in the hub's send queue) long before the grace is over; then they are acted on in order.
    #[test]
    fn the_hubs_frames_are_read_while_a_stop_waits_out_its_grace() {
        saman::entry(frames_are_read_in_the_grace).unwrap();
    }

    fn frames_are_read_in_the_grace(b: &saman::Blocking) {
        let mut fx = Fx::with_grace(HANG * 2);
        // the browser's folder is made once the host is ready; the fake says when its script runs
        let mut line = String::new();
        fx.ready.read_to_string(&mut line).unwrap();
        fx.announce(b);
        let pid = fx.start();
        fx.up();
        fx.cdp(r#"{"id":1,"method":"Fake.stubborn"}"#);
        fx.reply(1);
        use std::os::fd::AsRawFd;
        let fd = fx.hub.as_raw_fd();
        // the hub's send queue empties: the host read what was sent (TIOCOUTQ: bytes sent and not yet read by the
        // peer): the grace is twice `HANG`, so a host that reads only when the grace is over fails this wait, however
        // fast or slow the machine is
        let host_read = |what: &str| {
            skuld::wait_until(what, HANG.as_secs(), || {
                let mut n: libc::c_int = -1;
                // SAFETY: TIOCOUTQ writes one c_int to the pointer, which lives across the call
                let r = unsafe { libc::ioctl(fd, libc::TIOCOUTQ, &mut n) };
                (r == 0 && n == 0).then_some(())
            })
        };
        fx.control(json!({"op": "stop", "why": "idle"}));
        // the host took the stop (it now sits in its grace) before the next frames are written
        host_read("the host to read the stop");
        fx.control(json!({"op": "start"}));
        fx.cdp(r#"{"id":2,"method":"Page.enable"}"#);
        host_read("the host to read the hub's frames");
        // end the stop's grace here (the browser is killed from outside), then the order: exited, the new browser, its reply
        // SAFETY: SIGKILL to the browser this test started, its group
        unsafe { libc::kill(-pid, libc::SIGKILL) };
        let e = fx.event("exited", Duration::from_secs(20));
        assert_eq!(e["signal"], libc::SIGKILL, "{e}");
        let again = fx.event("started", Duration::from_secs(20));
        assert_ne!(again["pid"].as_i64().unwrap() as libc::pid_t, pid);
        // the new browser's script runs (an event), and then it answers the message that waited for it
        fx.up();
        fx.reply(2);
    }

    #[test]
    fn stop_kills_the_browser_by_sigkill_after_the_grace() {
        saman::entry(|b| {
            let mut fx = Fx::new();
            let pid = fx.start();
            // it ignores SIGTERM and the pipe's end from here on: only the SIGKILL after the grace ends it
            fx.cdp(r#"{"id":1,"method":"Fake.stubborn"}"#);
            fx.reply(1);
            fx.control(json!({"op": "stop", "why": "idle"}));
            // by the SIGKILL after the grace (a SIGTERM did not end it); the bound is a generous one, the order is the test
            let e = fx.event("exited", Duration::from_secs(20));
            assert_eq!(e["signal"], libc::SIGKILL, "{e}");
            assert!(group_gone(b, pid), "nothing of its group is left");
            // a stopped browser starts again
            let again = fx.start();
            assert_ne!(again, pid);
            fx.cdp(r#"{"id":2,"method":"Page.enable"}"#);
            fx.reply(2);
        })
        .unwrap();
    }

    /// A copy of the pipe's write end in a process outside the browser's group (in a test run, any fork beside the host
    /// thread holds one until its exec) neither holds back `exited` nor speaks for the browser: once the group is dead,
    /// what it wrote is read and the end is told, with no wait for the pipe's EOF, and what the copy writes after is
    /// never passed on.
    #[test]
    fn a_stray_copy_of_the_pipe_is_never_read_after_the_end() {
        saman::entry(|b| {
            let mut fx = Fx::new();
            let pid = fx.start();
            fx.cdp(r#"{"id":1,"method":"Fake.stray"}"#);
            fx.reply(1);
            let stray = skuld::wait_until("the stray's pid", 5, || {
                eitri::fs::read_to_string(b, fx.bdir().join("stray"))
                    .ok()
                    .and_then(|p| p.trim().parse::<libc::pid_t>().ok())
            });
            struct Kill(libc::pid_t);
            impl Drop for Kill {
                fn drop(&mut self) {
                    // SAFETY: SIGKILL to the stray this test made (not our child: init reaps it)
                    unsafe { libc::kill(self.0, libc::SIGKILL) };
                }
            }
            let _stray = Kill(stray);
            fx.control(json!({"op": "stop", "why": "idle"}));
            let e = fx.event("exited", Duration::from_secs(20));
            assert_eq!(e["signal"], libc::SIGTERM, "{e}");
            assert!(group_gone(b, pid), "nothing of its group is left");
            // the stray wrote once the browser was reaped: nothing of it came before `exited`, nor comes after
            skuld::wait_until("the stray's write", 5, || {
                eitri::fs::present(b, fx.bdir().join("stray-wrote")).then_some(())
            });
            let stray_said =
                |f: &Frame| f.kind == KIND_CDP && f.payload.windows(9).any(|w| w == b"fromStray");
            // a frame through the host after the write: the stream goes on, and holds nothing of the stray
            fx.start();
            fx.cdp(r#"{"id":2,"method":"Page.enable"}"#);
            fx.reply(2);
            assert!(!fx.backlog.iter().any(stray_said), "{:?}", fx.backlog);
        })
        .unwrap();
    }

    #[test]
    fn eof_on_the_hub_fd_ends_everything() {
        saman::entry(|b| {
            let mut fx = Fx::new();
            let pid = fx.start();
            fx.cdp(r#"{"id":1,"method":"Fake.stubborn"}"#);
            fx.reply(1);
            // the hub is gone
            fx.hub.shutdown(std::net::Shutdown::Both).unwrap();
            assert_eq!(fx.host_exit(b, Duration::from_secs(20)), EXIT_OK);
            assert!(group_gone(b, pid), "no browser process is left");
        })
        .unwrap();
    }

    #[test]
    fn the_hub_closing_with_lines_unread_ends_everything_too() {
        saman::entry(|b| {
            use std::os::fd::AsRawFd;
            let mut fx = Fx::new();
            let pid = fx.start();
            fx.cdp(r#"{"id":1,"method":"Fake.stubborn"}"#);
            fx.reply(1);
            // the next reply is in the hub's queue, unread, when the hub closes: the host's read is a reset, not an EOF
            fx.cdp(r#"{"id":2,"method":"Browser.getVersion"}"#);
            let fd = fx.hub.as_raw_fd();
            skuld::wait_until("the reply, queued", 5, || {
                let mut n: libc::c_int = 0;
                // SAFETY: FIONREAD writes one c_int to the pointer, which lives across the call
                let r = unsafe { libc::ioctl(fd, libc::FIONREAD, &mut n) };
                (r == 0 && n > 0).then_some(())
            });
            drop(fx.hub);
            let h = fx.host.take().unwrap();
            skuld::wait_until("the host's exit", 20, || h.is_finished().then_some(()));
            assert_eq!(saman::join(b, h).unwrap(), EXIT_OK);
            assert!(group_gone(b, pid), "no browser process is left");
        })
        .unwrap();
    }

    #[test]
    fn crash_is_reported_as_exited() {
        saman::entry(|b| {
            let mut fx = Fx::new();
            let pid = fx.start();
            fx.cdp(r#"{"id":1,"method":"Fake.crash"}"#);
            let e = fx.event("exited", Duration::from_secs(20));
            assert_eq!(e["signal"], libc::SIGKILL, "{e}");
            assert_eq!(e["code"], Value::Null, "{e}");
            assert!(group_gone(b, pid));
            // the next start is a fresh browser through the same host
            let again = fx.start();
            assert_ne!(again, pid);
            fx.cdp(r#"{"id":2,"method":"Browser.getVersion"}"#);
            fx.reply(2);
        })
        .unwrap();
    }

    #[test]
    fn env_is_only_its_own() {
        saman::entry(|b2| {
            let mut fx = Fx::new();
            fx.start();
            fx.cdp(r#"{"id":1,"method":"Browser.getVersion"}"#);
            fx.reply(1);
            let raw = eitri::fs::read(b2, fx.bdir().join("environ")).unwrap();
            let mut env: Vec<String> = raw
                .split(|&b| b == 0)
                .filter(|a| !a.is_empty())
                .map(|a| String::from_utf8_lossy(a).into_owned())
                .collect();
            env.sort();
            let d = fx.bdir().to_string_lossy().into_owned();
            assert_eq!(
                env,
                [
                    format!("HOME={d}"),
                    format!("TMPDIR={d}"),
                    format!("{}={d}", stig::Xdg::Cache.var())
                ]
            );
        })
        .unwrap();
    }

    #[test]
    fn a_program_that_cannot_start_is_exited_with_its_error() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let cfg = HostCfg {
                program: dir.path().join("no-such-chromium"),
                dir: dir.path().join("browser"),
                web_port: 3130,
                max_message: 1 << 20,
                headless_shell: false,
                stop_grace: STOP_GRACE,
            };
            let (out, mut hub) = UnixStream::pair().unwrap();
            let sink = Arc::new(StderrSink::new(
                dir.path().join("t"),
                Out(Arc::new(Mutex::new(File::from(OwnedFd::from(out))))),
            ));
            let o = sink.out.clone();
            assert!(Browser::start(b, &cfg, &o, &sink).is_none());
            drop((o, sink));
            let mut bytes = vec![];
            hub.read_to_end(&mut bytes).unwrap();
            let f = FrameDecoder::new(1 << 20).push(&bytes).unwrap();
            let v = control_ev(&f[0]).unwrap();
            assert_eq!(v["ev"], "exited");
            assert_eq!(v["code"], 127);
            assert!(
                v["error"].as_str().unwrap().contains("no-such-chromium"),
                "{v}"
            );
        })
        .unwrap();
    }

    #[test]
    fn refuses_to_run_unlayered_without_the_flag() {
        saman::entry(|b| {
            let why = check_layered(b).expect_err("a test process holds no browser layer");
            assert!(
                why.message().contains("no_new_privs") || why.message().contains("allowed"),
                "{why}"
            );
            let dir = tempfile::tempdir().unwrap();
            let d = dir.path().join("browser");
            let args = [
                "--hub-fd",
                "3",
                "--ready-fd",
                "4",
                "--program",
                "/usr/bin/true",
                "--dir",
                d.to_str().unwrap(),
                "--web-port",
                "3130",
            ];
            assert_eq!(main(b, args.map(OsString::from).to_vec()), EXIT_FAILED);
            assert!(
                !eitri::fs::present(b, &d),
                "refused before it made anything"
            );
        })
        .unwrap();
    }

    #[test]
    fn unconfined_only_with_test_hooks() {
        let args = |more: &[&str]| {
            [
                "--hub-fd",
                "3",
                "--ready-fd",
                "4",
                "--program",
                "/usr/bin/chromium",
                "--dir",
                "/tmp/drgnx-browser",
                "--web-port",
                "3130",
            ]
            .iter()
            .chain(more)
            .map(OsString::from)
            .collect::<Vec<_>>()
        };
        let a = parse(args(&["--headless-shell", "--max-message", "1024"])).unwrap();
        assert!(a.cfg.headless_shell && a.cfg.max_message == 1024 && !a.unconfined);
        assert!(parse(args(&["--headless-shell", "--full"])).is_err());
        assert!(parse(args(&["--hub-fd", "2"])).is_err());
        let u = parse(args(&["--unconfined"]));
        #[cfg(feature = "test-hooks")]
        assert!(u.unwrap().unconfined);
        #[cfg(not(feature = "test-hooks"))]
        assert!(u.is_err());
    }
}
