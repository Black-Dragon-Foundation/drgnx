//! The control thread's loop: the socket, its clients, the eight methods, the fd reserve, and, each turn, the watchdog's
//! look and the stop's clock. Nothing here waits: sockets are non-blocking, the poll has a 100 ms timeout, and a client
//! that takes no answer or sends too much is closed. One that sends nothing leaves when another needs its place.

use super::forced::{self, Drain};
use super::hangs::{self, Hangs};
use super::notify::Notifier;
use super::watch::{Act, Watch};
use super::{Control, Log, Published, Stop};
use runstav::control::{LINE_WITHIN, MAX_CLIENTS, MAX_LINE, answer_line};
use saman::beat::{Beat, BeatNow, Health, State};
use serde_json::{Value, json};
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use stofn::exit::Exit;
use stund::real::Instant;

/// How long one poll waits: the longest a look, a stop's clock or a new beat waits for the thread.
const POLL: Duration = Duration::from_millis(100);

/// How often the open descriptors are counted.
const FD_EVERY: Duration = Duration::from_secs(1);

/// How often the service manager is told the stop may still take time, and for how long it may.
const EXTEND_EVERY: Duration = Duration::from_secs(5);
const EXTEND_USEC: u64 = 30_000_000;

fn wall_secs() -> u64 {
    stund::real::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The soft limit of open files raised to the hard one (macOS caps it at 10240): the limit now.
fn raise_nofile() -> u64 {
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
    let now = getrlimit(Resource::Nofile);
    let Some(hard) = now.maximum else {
        return now.current.unwrap_or(0);
    };
    let want = if cfg!(target_os = "macos") {
        hard.min(10240)
    } else {
        hard
    };
    if now.current.is_some_and(|c| c >= want) {
        return now.current.unwrap_or(want);
    }
    match setrlimit(
        Resource::Nofile,
        Rlimit {
            current: Some(want),
            maximum: now.maximum,
        },
    ) {
        Ok(()) => want,
        Err(e) => {
            tracing::warn!("cannot raise the limit of open files to {want}: {e}");
            now.current.unwrap_or(0)
        }
    }
}

/// The uid of the process at the other end of S.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn peer_uid(s: &UnixStream) -> std::io::Result<u32> {
    Ok(rustix::net::sockopt::socket_peercred(s)?.uid.as_raw())
}

/// The uid of the process at the other end of S.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn peer_uid(s: &UnixStream) -> std::io::Result<u32> {
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: getpeereid(3) writes the two ids of a connected socket
    if unsafe { libc::getpeereid(s.as_raw_fd(), &mut uid, &mut gid) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(uid)
}

/// The control socket bound at PATH, mode 0600: a stale file removed first (the hub holds the lock).
fn bind(b: &saman::Blocking, path: &Path) -> villa::Result<UnixListener> {
    match eitri::fs::remove_file(b, path) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            return Err(villa::Error::io(format!(
                "cannot remove the stale socket {}: {e}",
                path.display()
            )));
        }
        _ => {}
    }
    let listener = eitri::socket::listen_unix(b, path)
        .map_err(|e| villa::Error::invalid(format!("cannot bind {}: {e}", path.display())))?;
    eitri::fs::set_permissions(b, path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| villa::Error::io(format!("cannot chmod {}: {e}", path.display())))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| villa::Error::io(format!("{}: {e}", path.display())))?;
    Ok(listener)
}

/// How the thread ends when its loop panics: the process ends with 70.
const PANIC_EXIT: i32 = 70;

pub(super) fn start(
    b2: &saman::Blocking,
    socket: &Path,
    state_dir: &Path,
    stop: Arc<Stop>,
    published: Arc<Published>,
    launchd: bool,
    notifier: Notifier,
) -> villa::Result<Control> {
    let path = runstav::paths::ctl_path(socket);
    published.fd_limit.store(raise_nofile(), Ordering::Relaxed);
    let listener = bind(b2, &path)?;
    let notifier = Arc::new(notifier);
    // the file is read here, once; the control thread reads and writes none after this
    let hangs = Hangs::start(b2, state_dir);
    let at_limit = hangs.recent(wall_secs()) >= hangs::LIMIT;
    let (drain_tx, drain_rx) = channel();
    let (notice_tx, notice_rx) = tokio::sync::mpsc::channel(8);
    let own = Beat::new(
        "control",
        &["serve"],
        Duration::from_secs(1),
        Health::Process,
    );
    own.busy(0);
    let log = Log::start();
    if at_limit {
        log.warn(format!(
            "{} restarts of hangs in the last hour: a stall is dumped and told, and the hub is not restarted for it",
            hangs::LIMIT
        ));
    }
    let test_panic = Arc::new(AtomicBool::new(false));
    let server = Server {
        listener,
        clients: Vec::new(),
        reserve: eitri::fs::open(b2, "/dev/null").ok(),
        stop,
        published: published.clone(),
        notifier: notifier.clone(),
        beat_rx: saman::beat::listen(),
        beats: Vec::new(),
        own: own.clone(),
        watch: {
            let watch = Watch::new(
                notifier.ping_every().unwrap_or(Duration::from_secs(30)),
                at_limit,
            );
            if launchd { watch.launchd() } else { watch }
        },
        hangs,
        degraded: Vec::new(),
        drains: Vec::new(),
        drain_rx,
        log,
        notices: notice_tx,
        asked_at: None,
        last_extend: None,
        last_count: None,
        test_panic: test_panic.clone(),
        counting: Arc::new(AtomicBool::new(false)),
        _sqlite: published
            .memory
            .owner("sqlite", || Some(urdr::memory_used())),
    };
    saman::spawn_thread("hub-control", move |b| {
        let _beat = own.guard();
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || server.run(b)));
        if ran.is_err() {
            // a hub with no control plane is not one to keep: the service manager starts a new one
            annall::end(b, PANIC_EXIT);
        }
    })
    .map_err(|e| villa::Error::internal(format!("the control thread: {e}")))?;
    Ok(Control {
        path,
        published,
        notifier,
        drains: drain_tx,
        notices: Mutex::new(Some(notice_rx)),
        test_panic,
    })
}

/// One client: its stream, what it sent so far, and since when.
struct Client {
    stream: UnixStream,
    buf: Vec<u8>,
    /// When it connected: its line is due within [`LINE_WITHIN`] of that ([`room`]).
    since: stund::Pace,
}

/// Whether CLIENTS have a place for one more at NOW. With all places taken, the client that waits longest leaves, once its
/// line is late. A late client leaves for no other reason: a machine under load can hold its process between the connect
/// and the line, and it is then that the user asks what the hub does.
fn room(clients: &mut Vec<Client>, now: stund::Instant) -> bool {
    if clients.len() < MAX_CLIENTS {
        return true;
    }
    let waits = |c: &Client| c.since.since(now);
    let longest = (0..clients.len()).max_by_key(|&i| waits(&clients[i]));
    match longest.filter(|&i| waits(&clients[i]) >= LINE_WITHIN) {
        Some(late) => {
            clients.remove(late);
            true
        }
        None => false,
    }
}

/// The clients of CLIENTS that sent their whole line, each with it. The ones with no whole line yet stay; one that closed,
/// or that sent too much, is gone.
fn lines(clients: &mut Vec<Client>) -> Vec<(Client, Vec<u8>)> {
    let mut whole = Vec::new();
    for mut c in std::mem::take(clients) {
        match read_line(&mut c) {
            Read1::More => clients.push(c),
            Read1::Close => {}
            Read1::Line(line) => whole.push((c, line)),
        }
    }
    whole
}

/// What reading a client came to.
enum Read1 {
    /// No whole line yet.
    More,
    /// The line, without its newline.
    Line(Vec<u8>),
    /// Close it.
    Close,
}

struct Server {
    listener: UnixListener,
    clients: Vec<Client>,
    /// An open `/dev/null`: closed when `accept` fails for want of descriptors, so that one more client is served.
    reserve: Option<File>,
    stop: Arc<Stop>,
    published: Arc<Published>,
    notifier: Arc<Notifier>,
    beat_rx: Receiver<Weak<Beat>>,
    beats: Vec<Weak<Beat>>,
    own: Arc<Beat>,
    watch: Watch,
    hangs: Hangs,
    /// The `Service` beats that stand still now: written only by the acts of [`Watch::look`] (this thread), read by `status`.
    /// Nothing is stored: the list is derived from the beats at each look, so a restart starts with none.
    degraded: Vec<&'static str>,
    drains: Vec<Drain>,
    drain_rx: Receiver<Drain>,
    log: Log,
    notices: tokio::sync::mpsc::Sender<Value>,
    asked_at: Option<Instant>,
    last_extend: Option<Instant>,
    last_count: Option<Instant>,
    test_panic: Arc<AtomicBool>,
    /// A `memory` report is being counted.
    counting: Arc<AtomicBool>,
    /// SQLite's bytes on the list of the memory's owners, for every store of this process.
    _sqlite: draugr::heap::Owner,
}

impl Server {
    fn run(mut self, b: &saman::Blocking) {
        loop {
            self.own.tick();
            if self.test_panic.load(Ordering::SeqCst) {
                panic!("--test-control-panic");
            }
            self.wait();
            self.accept(b);
            self.serve_clients();
            self.look(b);
            self.count_fds(b);
            self.stopping(b);
        }
    }

    /// Wait for the listener or a client to be ready, at most [`POLL`].
    fn wait(&self) {
        let mut fds: Vec<libc::pollfd> = std::iter::once(self.listener.as_raw_fd())
            .chain(self.clients.iter().map(|c| c.stream.as_raw_fd()))
            .map(|fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        // SAFETY: poll(2) on a live array of pollfd, its length as given; the descriptors are open (this thread owns them)
        unsafe {
            libc::poll(
                fds.as_mut_ptr(),
                fds.len() as libc::nfds_t,
                POLL.as_millis() as libc::c_int,
            );
        }
    }

    fn accept(&mut self, b: &saman::Blocking) {
        // a reserve closed for the last client is opened again as soon as a descriptor is free
        if self.reserve.is_none() {
            self.reserve = eitri::fs::open(b, "/dev/null").ok();
        }
        loop {
            match self.listener.accept() {
                Ok((s, _)) => self.admit(s),
                Err(e) if e.kind() == ErrorKind::WouldBlock => return,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if matches!(e.raw_os_error(), Some(libc::EMFILE | libc::ENFILE)) => {
                    // out of descriptors: the reserve's one is this client's
                    if self.reserve.take().is_none() {
                        return;
                    }
                    match self.listener.accept() {
                        Ok((s, _)) => self.admit(s),
                        Err(e) => self.log.debug(format!("accept at the fd limit: {e}")),
                    }
                    return;
                }
                Err(e) => {
                    self.log.warn(format!("accept failed: {e}"));
                    return;
                }
            }
        }
    }

    fn admit(&mut self, s: UnixStream) {
        match peer_uid(&s) {
            Ok(uid) if uid == rustix::process::geteuid().as_raw() => {}
            Ok(uid) => {
                self.log.warn(format!("refused a client of uid {uid}"));
                return;
            }
            Err(e) => {
                self.log
                    .warn(format!("refused a client whose peer does not read: {e}"));
                return;
            }
        }
        let now = eykt::clock::now();
        if s.set_nonblocking(true).is_err() || !room(&mut self.clients, now) {
            return;
        }
        self.clients.push(Client {
            stream: s,
            buf: Vec::new(),
            since: stund::Pace::sent_at(now),
        });
    }

    fn serve_clients(&mut self) {
        for (mut c, line) in lines(&mut self.clients) {
            match memory_id(&line) {
                Some((id, allocator)) => self.memory(c.stream, id, allocator),
                None => {
                    let answer = self.answer(&line);
                    // one answer, written at once: a client that cannot take it is closed
                    write_line(&mut c.stream, &answer);
                }
            }
        }
    }

    /// `memory` and `memory-own`, counted and answered on a thread of its own, one at a time: `memory` takes each
    /// arena's lock, and an owner may wait for its own.
    fn memory(&self, mut stream: UnixStream, id: Value, allocator: bool) {
        if self.counting.swap(true, Ordering::SeqCst) {
            let busy = ("busy", "another memory report runs".to_owned());
            return write_line(&mut stream, &answer_line(&id, Err(busy)));
        }
        // cleared when it is dropped: after the report, at a panic of the count, and when no thread starts
        let counting = Counting(self.counting.clone());
        let published = self.published.clone();
        let spawned = saman::spawn_thread("hub-memory", move |b| {
            let line = answer_line(&id, memory_report(b, &published, allocator));
            // the client may be slow to read: this thread waits for it, and not forever
            let set = stream
                .set_nonblocking(false)
                .and_then(|()| stream.set_write_timeout(Some(LINE_WITHIN)));
            // the flag goes first: who has the answer may ask again
            drop(counting);
            match set {
                Ok(()) => write_line(&mut stream, &line),
                Err(e) => tracing::debug!("a memory report was not sent: {e}"),
            }
        });
        if let Err(e) = spawned {
            self.log
                .warn(format!("the memory report has no thread: {e}"));
        }
    }

    /// The answer line to LINE.
    fn answer(&mut self, line: &[u8]) -> String {
        let req: Value = match serde_json::from_slice(line) {
            Ok(v) => v,
            Err(e) => {
                return answer_line(&Value::Null, Err(("invalid", format!("not JSON: {e}"))));
            }
        };
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        let Some(method) = req.get("method").and_then(Value::as_str) else {
            return answer_line(&id, Err(("invalid", "no method".into())));
        };
        let result = match method {
            "ping" => Ok(json!({"pong": true, "pid": self.published.pid})),
            "health" => Ok(self.health()),
            "status" => Ok(self.status()),
            "stacks" => match crate::stacks::request() {
                Some(path) => Ok(json!({"path": path.display().to_string()})),
                None => Err(("unavailable", "the hub's dump is not installed".into())),
            },
            "note" => {
                let lines = req["params"]["lines"].as_array();
                let mut noted = 0;
                for line in lines.into_iter().flatten().filter_map(Value::as_str) {
                    self.log.info(line.to_owned());
                    noted += 1;
                }
                Ok(json!({"noted": noted}))
            }
            "stop" => {
                self.stop.ask_by_control(false);
                Ok(json!({"stopping": true}))
            }
            "restart" => {
                // a restart the user asks for starts the hang count again
                self.hangs.clear();
                self.stop.ask(true);
                Ok(json!({"restarting": true}))
            }
            other => Err((
                "unknown-method",
                format!("the control socket has no `{other}`"),
            )),
        };
        answer_line(&id, result)
    }

    /// The live beats as they are now; the beats whose owner ended are forgotten (the watch's list moves with it).
    fn beats_now(&mut self) -> Vec<BeatNow> {
        while let Ok(w) = self.beat_rx.try_recv() {
            self.beats.push(w);
        }
        let mut i = self.beats.len();
        while i > 0 {
            i -= 1;
            if self.beats[i].strong_count() == 0 {
                self.beats.remove(i);
                self.watch.forget(i);
            }
        }
        self.beats
            .iter()
            .filter_map(Weak::upgrade)
            .map(|b| b.now())
            .collect()
    }

    fn health(&mut self) -> Value {
        let beats = self.beats_now();
        let late: Vec<&str> = beats
            .iter()
            .enumerate()
            .filter(|(i, b)| b.health == Health::Process && self.watch.is_stalled(*i, b))
            .map(|(_, b)| b.name)
            .collect();
        json!({"ok": late.is_empty(), "late": late})
    }

    fn status(&mut self) -> Value {
        let beats = self.beats_now();
        let rows: Vec<Value> = beats
            .iter()
            .enumerate()
            .map(|(i, b)| {
                json!({
                    "name": b.name,
                    "state": match b.state {
                        State::Idle => "idle",
                        State::Busy => "busy",
                        State::Dead => "dead",
                        State::Slow => "slow",
                    },
                    "label": b.label,
                    "progress": b.progress,
                    "age_ms": b.age.as_millis() as u64,
                    "budget_ms": b.budget.as_millis() as u64,
                    "health": match b.health {
                        Health::Process => "process",
                        Health::Service => "service",
                        Health::Shown => "shown",
                    },
                    "stale": self.watch.is_stalled(i, b),
                })
            })
            .collect();
        let p = &self.published;
        let up = p.started.elapsed();
        let at = p.published_ms.load(Ordering::Relaxed);
        let queue = crate::stacks::queue().map(|q| q.owner_report());
        json!({
            "pid": p.pid,
            "build": p.build,
            "uptime_ms": up.as_millis() as u64,
            "ready": p.ready.load(Ordering::Relaxed),
            "stopping": p.stopping.load(Ordering::Relaxed),
            "beats": rows,
            // the messages that wait for the queue's owner, read now (atomics); null: this process has no queue
            "runners_queue": queue.map(|r| r.depth),
            "sessions": p.sessions.load(Ordering::Relaxed),
            // jobs.db's writer behind the queue's owner: the batches that wait for it, and the oldest one's age
            "jobs_writer": queue.map(|r| json!({"depth": r.behind_depth, "age_ms": r.behind_age_ms})),
            // how old the session number is: it comes from the runtime, once a second
            "published_ago_ms": if at == 0 { Value::Null } else { json!((up.as_millis() as u64).saturating_sub(at)) },
            "fds": p.fds.load(Ordering::Relaxed),
            "fd_limit": p.fd_limit.load(Ordering::Relaxed),
            "stalled": self.watch.stalled(),
            // the `Service` beats that stand still now (a store, the runners' queue, a child, a link): the hub lives, and
            // the part is stuck until it moves or the user restarts the hub
            "degraded": self.degraded,
            // the hub's own work that holds the runtime (a task dump): never a silent excuse
            "own_work": crate::stacks::own::own_json(
                saman::stall::own_now(stund::real::instant()),
                &saman::stall::own_counts(),
            ),
            "hang_restarts_in_the_last_hour": self.hangs.recent(wall_secs()),
            "log_lines_dropped": self.log.dropped(),
        })
    }

    /// The watchdog's look, and what it says to do.
    fn look(&mut self, b: &saman::Blocking) {
        let beats = self.beats_now();
        let acts = self.watch.look(stund::real::instant(), &beats);
        for act in acts {
            match act {
                Act::Dump => {
                    let dump = crate::stacks::request_for_stall();
                    match &dump {
                        Some(p) => self.log.warn(format!("a stall: the dump will be {}", p.display())),
                        None => self.log.warn("a stall, and the dump is not installed".into()),
                    }
                    // the stall record, written by the record thread before the service manager's kill: the beats as
                    // they stood at the look that found the stall
                    let at = wall_secs();
                    let beats = self.status();
                    let dump = dump.map_or("none".to_owned(), |p| p.display().to_string());
                    self.hangs
                        .stall(format!("stall at unix {at}\ndump: {dump}\n{beats}\n"));
                }
                Act::Warn(text) => self.log.warn(text),
                Act::Notice(n) => {
                    if self.notices.try_send(n).is_err() {
                        self.log.debug("a notice was dropped: the hub does not read them".into());
                    }
                }
                Act::Ping => self.notifier.send("WATCHDOG=1"),
                Act::HoldPing => self
                    .log
                    .warn("the watchdog ping is held: the service manager restarts the hub if the stall lasts".into()),
                Act::CountHang => self.hangs.add(wall_secs()),
                Act::UncountHang => {
                    self.hangs.remove_last();
                    self.log.info("the stall ended: the hang is not counted".into());
                }
                Act::Degraded(name) => {
                    if !self.degraded.contains(&name) {
                        self.degraded.push(name);
                    }
                }
                Act::Recovered(name) => {
                    self.degraded.retain(|d| *d != name);
                    self.log.info(format!("{name} moves again: no longer degraded"));
                }
                Act::ForcedEnd(exit) => {
                    self.log
                        .error("the stall lasts: launchd has no watchdog, so the hub ends and restarts".into());
                    forced::end(b, &self.drains, exit == Exit::Restart, &self.log);
                }
            }
        }
    }

    /// The open descriptors and the limit, once a second.
    fn count_fds(&mut self, b: &saman::Blocking) {
        if self.last_count.is_some_and(|t| t.elapsed() < FD_EVERY) {
            return;
        }
        self.last_count = Some(stund::real::instant());
        let dir = if cfg!(target_os = "linux") {
            "/proc/self/fd"
        } else {
            "/dev/fd"
        };
        // the limit is read again: a hub may change its own (and tests do)
        let limit = rustix::process::getrlimit(rustix::process::Resource::Nofile)
            .current
            .unwrap_or(0);
        self.published.fd_limit.store(limit, Ordering::Relaxed);
        // the reserve stays open: another thread would take a descriptor freed for the count, and the next client could
        // not be accepted. Without a descriptor for the directory, the process has all it may have open.
        match eitri::fs::read_dir(b, dir) {
            Ok(d) => self
                .published
                .fds
                .store(d.count().saturating_sub(1), Ordering::Relaxed),
            Err(e) if matches!(e.raw_os_error(), Some(libc::EMFILE | libc::ENFILE)) => {
                self.published.fds.store(
                    usize::try_from(limit).unwrap_or(usize::MAX),
                    Ordering::Relaxed,
                );
            }
            Err(e) => self
                .log
                .debug(format!("the open descriptors were not counted: {e}")),
        }
    }

    /// The stop's clock: the service manager is told, and a stop that does not end in time is forced.
    fn stopping(&mut self, b: &saman::Blocking) {
        while let Ok(d) = self.drain_rx.try_recv() {
            self.drains.push(d);
        }
        let Some(restart) = self.stop.asked() else {
            return;
        };
        let now = stund::real::instant();
        let begun = *self.asked_at.get_or_insert_with(|| {
            self.published.stopping.store(true, Ordering::Relaxed);
            self.notifier.send("STOPPING=1");
            self.log
                .info(format!("the hub is stopping (restart: {restart})"));
            now
        });
        if self.last_extend.is_none_or(|t| t.elapsed() >= EXTEND_EVERY) {
            self.last_extend = Some(now);
            self.notifier
                .send(&format!("EXTEND_TIMEOUT_USEC={EXTEND_USEC}"));
        }
        // a part of the hub that cannot end in order asked for the forced end now: its record first
        if let Some(record) = self.stop.forced() {
            self.log
                .error(format!("the forced end is asked for: {record}"));
            self.hangs
                .stall(format!("stall at unix {}\n{record}\n", wall_secs()));
            forced::end(b, &self.drains, restart, &self.log);
        }
        if self.stop.clock_forces() && now.saturating_duration_since(begun) >= forced::STOP_WITHIN {
            forced::end(b, &self.drains, restart, &self.log);
        }
    }
}

/// The id of LINE when it asks for a report of memory, and whether the allocator is asked: `memory` asks it,
/// `memory-own` does not.
fn memory_id(line: &[u8]) -> Option<(Value, bool)> {
    let req: Value = serde_json::from_slice(line).ok()?;
    let allocator = match req.get("method")?.as_str()? {
        "memory" => true,
        "memory-own" => false,
        _ => return None,
    };
    Some((req.get("id").cloned().unwrap_or(Value::Null), allocator))
}

/// What `memory` and `memory-own` answer: the numbers of the process and of the owners on its list, and with ALLOCATOR
/// what the allocator says. Names and sizes only.
fn memory_report(
    b: &saman::Blocking,
    published: &Published,
    allocator: bool,
) -> Result<Value, (&'static str, String)> {
    // the owners first: what their count allocates is not theirs, and is small
    let owners = published.memory.counted();
    let usage = if allocator {
        draugr::heap::usage(b)
    } else {
        draugr::heap::own(b)
    }
    .map_err(|e| ("unavailable", e.to_string()))?;
    let named: u64 = owners.iter().filter_map(|(_, bytes)| *bytes).sum();
    let rows: Vec<Value> = owners
        .into_iter()
        .map(|(name, bytes)| json!({"name": name, "bytes": bytes}))
        .collect();
    let mut report = json!({
        "pid": published.pid,
        "private": usage.private,
        "swap": usage.swap,
        "peak": usage.peak,
        "owners": rows,
    });
    if allocator {
        report["in_use"] = json!(usage.in_use);
        report["free"] = json!(usage.free);
        report["not_named"] = json!(usage.in_use.map(|all| all.saturating_sub(named)));
        report["outside"] = json!(usage.in_use.map(|all| usage.private.saturating_sub(all)));
    }
    Ok(report)
}

/// What C has sent: read until a newline, at most [`MAX_LINE`] bytes.
fn read_line(c: &mut Client) -> Read1 {
    let mut chunk = [0u8; 512];
    loop {
        match c.stream.read(&mut chunk) {
            Ok(0) => return Read1::Close,
            Ok(n) => {
                c.buf.extend_from_slice(&chunk[..n]);
                if let Some(at) = c.buf.iter().position(|b| *b == b'\n') {
                    c.buf.truncate(at);
                    return Read1::Line(std::mem::take(&mut c.buf));
                }
                if c.buf.len() > MAX_LINE {
                    return Read1::Close;
                }
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => return Read1::More,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => return Read1::Close,
        }
    }
}

/// LINE and a newline to S in one go: a stream that does not take it whole is dropped by the caller.
fn write_line(s: &mut UnixStream, line: &str) {
    let mut bytes = line.as_bytes().to_vec();
    bytes.push(b'\n');
    let mut rest = &bytes[..];
    while !rest.is_empty() {
        match s.write(rest) {
            Ok(0) => return,
            Ok(n) => rest = &rest[n..],
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// The flag of the one memory report that runs, raised until this is dropped.
struct Counting(Arc<AtomicBool>);

impl Drop for Counting {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: plain (A): the clients are given with their age on a clock that the test moves, so no test waits.
    use super::*;

    /// A clock of this thread on which each client of a test can be old already.
    fn late_clock() -> (stund::ThreadClock, stund::Instant) {
        let clock = stund::Manual::default();
        let on = clock.on_this_thread();
        clock.advance(LINE_WITHIN * 10);
        (on, eykt::clock::now())
    }

    /// A client that connected AGO before NOW, and its own end of the stream.
    fn client(now: stund::Instant, ago: Duration) -> (Client, UnixStream) {
        let (ours, theirs) = UnixStream::pair().unwrap();
        ours.set_nonblocking(true).unwrap();
        let client = Client {
            stream: ours,
            buf: Vec::new(),
            since: stund::Pace::sent_at(now - ago),
        };
        (client, theirs)
    }

    /// A loaded machine holds the process of a client between its connect and its line. Catches: a hub that closes it with
    /// free places left, so the command gets `Broken pipe` from a hub that is well.
    #[test]
    fn a_client_whose_line_is_late_is_answered_while_there_is_a_place() {
        let (_on, now) = late_clock();
        let (late, mut theirs) = client(now, LINE_WITHIN * 5);
        let mut clients = vec![late];
        assert!(lines(&mut clients).is_empty(), "it sent nothing yet");
        theirs.write_all(b"{\"id\":1}\n").expect("the hub reads it");
        let whole = lines(&mut clients);
        assert_eq!(whole.len(), 1);
        assert_eq!(whole[0].1, b"{\"id\":1}");
    }

    /// With all places taken, a new client gets the one of the client that is late the longest, and none when no line is
    /// late. Catches: eight silent clients that shut the control socket for all others.
    #[test]
    fn a_new_client_gets_the_place_of_the_latest_one_only() {
        let (_on, now) = late_clock();
        let mut ends = Vec::new();
        let mut of_ages = |ages: [u32; MAX_CLIENTS]| -> Vec<Client> {
            ages.iter()
                .map(|age| {
                    let (client, theirs) = client(now, LINE_WITHIN * *age / 4);
                    ends.push(theirs);
                    client
                })
                .collect()
        };
        let mut clients = of_ages([0, 1, 5, 9, 4, 3, 2, 1]);
        assert!(room(&mut clients, now));
        assert_eq!(clients.len(), MAX_CLIENTS - 1);
        let oldest = clients.iter().map(|c| c.since.since(now)).max();
        assert_eq!(oldest, Some(LINE_WITHIN * 5 / 4), "the latest one left");
        assert!(room(&mut clients, now), "a free place");
        assert_eq!(clients.len(), MAX_CLIENTS - 1, "and nobody leaves for it");
        let mut clients = of_ages([0, 1, 2, 3, 3, 2, 1, 0]);
        assert!(!room(&mut clients, now), "no line is late");
        assert_eq!(clients.len(), MAX_CLIENTS);
    }
}
