//! The listener: the answering threads. Per notification a thread does the receive, then, between two
//! `NOTIF_ID_VALID` checks, the reads of the task's memory and `/proc` that the call needs and the live resolution of its
//! paths, then answers `continue`, then hands what it read on as events. It only records and never decides: the kernel
//! then applies Landlock and the deny-list to the call as before.
//!
//! - One poll on the listener fd and a stop pipe; no timer. A listener ends when every task its filter covers is gone
//!   (`POLLHUP`) or when asked ([`Listener::stop`]). An `ENOENT` or `EINTR` from the receive goes back to the poll, never
//!   round a busy loop (since Linux 6.6 the receive fails at once with `ENOENT` when no task is left).
//! - Two threads (by default) share the fd. The receive is under one mutex, so a thread that waits there is woken by the
//!   stop through the thread that holds it; the work after the receive runs in parallel.
//! - A path read this way is an observation, not a check: a program can change it between the read and the kernel's own
//!   (seccomp_unotify(2)). Nothing here makes a security decision.
//! - A call that goes away before the answer (a signal, an exit) is counted as aborted and gives no event. An event is
//!   made only after the `continue` was accepted, so a restarted call gives one event, not two.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex};

use forseti::recorded::{Loss, LossReason};
use saman::Blocking;

use crate::event::{Call, CallKind, EndError, Ended, Event, Histogram, Resolved, SockAddr, TaskId};
use crate::forward::{Inbound, Pumps};
use crate::nest::{AddFd, Input, Output, SubId};
use crate::program::{Arch, CallSet, MARKER_VERSION, SockFilter, marker_version, native};
use crate::read::{self, ReadError};
use crate::table::{Op, OpenForm, PathArg, Row, SockForm};
use crate::tasks::Tasks;

/// The sink of the events: bounded, so a full queue blocks the answering thread (the task has its answer already).
pub type Sink = SyncSender<Event>;

/// How a listener answers.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Ask for `SECCOMP_USER_NOTIF_FD_SYNC_WAKE_UP` (6.6+); without it, or when the kernel refuses, the plain mode.
    pub sync_wakeup: bool,
    /// Whole-tree mode: calls by this thread group (the agent's CLI itself) are continued unread.
    pub ignore_tgid: Option<u32>,
    /// Answering threads on one listener fd.
    pub threads: u8,
    /// The set that the filter behind a forwarded stream was made with (a socket fd only).
    pub calls: CallSet,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            sync_wakeup: false,
            ignore_tgid: None,
            threads: 2,
            calls: CallSet::Reads,
        }
    }
}

/// A pipe whose write end the owner closes to ask the threads to end: a poll on the read end wakes (`POLLHUP`).
pub(crate) struct Stop {
    r: OwnedFd,
    w: Mutex<Option<OwnedFd>>,
}

impl Stop {
    pub(crate) fn new() -> io::Result<Stop> {
        let mut ends = [0 as RawFd; 2];
        // SAFETY: a two-int buffer.
        if unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: two fresh fds that we own.
        let (r, w) = unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) };
        Ok(Stop {
            r,
            w: Mutex::new(Some(w)),
        })
    }

    pub(crate) fn fd(&self) -> RawFd {
        self.r.as_raw_fd()
    }

    pub(crate) fn ask(&self) {
        drop(saman::lock(&self.w).take());
    }
}

const BUCKETS: usize = 22;

#[derive(Default)]
struct Counts {
    notifications: AtomicU64,
    answering_ns: AtomicU64,
    aborted: AtomicU64,
    losses: AtomicU64,
    ignored: AtomicU64,
    unread: AtomicU64,
    kinds: [AtomicU64; 9],
    hist: [AtomicU64; BUCKETS],
}

const KINDS: [CallKind; 9] = [
    CallKind::Open,
    CallKind::Stat,
    CallKind::List,
    CallKind::Exec,
    CallKind::Change,
    CallKind::Socket,
    CallKind::View,
    CallKind::Process,
    CallKind::Nesting,
];

fn kind_index(k: CallKind) -> usize {
    KINDS.iter().position(|x| *x == k).unwrap_or(0)
}

/// The bucket of an answer time: bounds 1, 2, 4 ... 1,048,576 µs, then one open bucket.
fn bucket(ns: u64) -> usize {
    (0..BUCKETS - 1)
        .find(|i| ns <= 1_000u64 << i)
        .unwrap_or(BUCKETS - 1)
}

/// What a kernel listener shares between its threads.
struct Shared {
    fd: OwnedFd,
    stop: Arc<Stop>,
    recv: Mutex<()>,
    arch: Arch,
    rows: HashMap<u32, &'static Row>,
    /// Dropped by the last answering thread as it ends: the receiver's loop ends with the threads, as a plain channel
    /// would.
    sink: Mutex<Option<Sink>>,
    /// The answering threads that still run.
    live: AtomicUsize,
    /// [`Listener::stop`] was called: the listener ends before every task is gone.
    stopped: AtomicBool,
    tasks: Tasks,
    /// The streams of the nested subscriptions: their pumps. The state of each subscription is in `tasks`' tree.
    pumps: Pumps,
    /// Held by an install from its decision to the result of its answer.
    installs: Mutex<()>,
    reading: AtomicBool,
    ignore: Option<u32>,
    seq: AtomicU64,
    counts: Counts,
    error: Mutex<Option<EndError>>,
}

enum Next {
    Notif(Box<libc::seccomp_notif>),
    End,
}

/// A running listener: the answering threads of a kernel listener fd, or the reader of a forwarded stream.
pub struct Listener {
    inner: Inner,
}

enum Inner {
    Kernel {
        shared: Arc<Shared>,
        threads: Vec<saman::owner::ThreadEnd>,
        sync: bool,
    },
    Forwarded(Inbound),
}

/// A forwarded stream is a socket; a kernel listener fd is not (`SO_TYPE` answers only on a socket).
fn is_socket(fd: &OwnedFd) -> io::Result<bool> {
    Ok(rustix::net::sockopt::socket_type(fd).is_ok())
}

fn set_sync(fd: &OwnedFd) -> bool {
    /// `SECCOMP_USER_NOTIF_FD_SYNC_WAKE_UP`.
    const FD_SYNC_WAKE_UP: u64 = 1;
    // SAFETY: an ioctl on our listener fd with a by-value flag.
    unsafe {
        libc::ioctl(
            fd.as_raw_fd(),
            libc::SECCOMP_IOCTL_NOTIF_SET_FLAGS as _,
            FD_SYNC_WAKE_UP,
        ) == 0
    }
}

impl Listener {
    /// Start on `fd`: a kernel listener fd (answering threads) or a forwarded stream (a socket: the reader of its
    /// frames). Each event goes to `sink`.
    pub fn start(fd: OwnedFd, o: Options, sink: Sink) -> io::Result<Listener> {
        if is_socket(&fd)? {
            return Ok(Listener {
                inner: Inner::Forwarded(Inbound::start(fd, o.calls, sink)?),
            });
        }
        let arch = native().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "no listener for this architecture",
            )
        })?;
        // ENOSYS (before 6.6) or anything else: the plain mode
        let sync = o.sync_wakeup && set_sync(&fd);
        let rows = crate::table::ROWS
            .iter()
            .filter_map(|r| r.nr(arch).map(|n| (n, r)))
            .collect();
        let tasks = Tasks::default();
        let pumps = Pumps::new(tasks.notes());
        let shared = Arc::new(Shared {
            fd,
            stop: Arc::new(Stop::new()?),
            recv: Mutex::new(()),
            arch,
            rows,
            sink: Mutex::new(Some(sink)),
            live: AtomicUsize::new(usize::from(o.threads.max(1))),
            stopped: AtomicBool::new(false),
            tasks,
            pumps,
            installs: Mutex::new(()),
            reading: AtomicBool::new(true),
            ignore: o.ignore_tgid,
            seq: AtomicU64::new(0),
            counts: Counts::default(),
            error: Mutex::new(None),
        });
        let mut threads = Vec::new();
        for i in 0..o.threads.max(1) {
            let (ask, run) = (shared.clone(), shared.clone());
            let t = saman::owner::ThreadEnd::start(
                &format!("njosn-{i}"),
                // closing the write end wakes every poll (POLLHUP on the read end)
                move || ask.stop.ask(),
                move |b| run.serve(b),
            )
            .map_err(io::Error::other)?;
            threads.push(t);
        }
        Ok(Listener {
            inner: Inner::Kernel {
                shared,
                threads,
                sync,
            },
        })
    }

    /// Whether the sync wake-up is on (a forwarded stream: never).
    pub fn sync(&self) -> bool {
        match &self.inner {
            Inner::Kernel { sync, .. } => *sync,
            Inner::Forwarded(_) => false,
        }
    }

    /// Off: every later call is continued without reading (only the round trip is left: the over-budget answer, since a
    /// filter cannot be removed).
    pub fn set_reading(&self, on: bool) {
        match &self.inner {
            Inner::Kernel { shared, .. } => shared.reading.store(on, Ordering::Relaxed),
            Inner::Forwarded(i) => i.set_reading(on),
        }
    }

    /// Whether a task that the filter covers is still alive: the kernel sets `POLLHUP` on the listener fd when none is left.
    /// A forwarded stream cannot tell, so it says yes.
    pub fn tasks_alive(&self) -> bool {
        match &self.inner {
            Inner::Kernel { shared, .. } => {
                let mut p = libc::pollfd {
                    fd: shared.fd.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: one valid pollfd; a zero timeout does not wait.
                let r = unsafe { libc::poll(&mut p, 1, 0) };
                r < 0 || p.revents & libc::POLLHUP == 0
            }
            Inner::Forwarded(_) => true,
        }
    }

    /// Waits at most WITHIN for the kernel's notice (`POLLHUP`) that no traced task is left; whether none is. A forwarded
    /// stream cannot tell, so it does not wait and says no. The wait is one poll on the listener fd, woken by the event
    /// itself: the deadline only bounds a task that never ends.
    pub fn wait_gone(&self, within: std::time::Duration) -> bool {
        let Inner::Kernel { shared, .. } = &self.inner else {
            return false;
        };
        let t0 = stund::real::instant();
        loop {
            let left = within.saturating_sub(t0.elapsed());
            let mut p = libc::pollfd {
                fd: shared.fd.as_raw_fd(),
                // no requested event: `POLLHUP` is reported anyway, and a waiting notification (`POLLIN`, the reader
                // threads' to answer) does not wake this poll
                events: 0,
                revents: 0,
            };
            let ms = i32::try_from(left.as_millis()).unwrap_or(i32::MAX);
            // SAFETY: one valid pollfd; the timeout is in milliseconds.
            let r = unsafe { libc::poll(&mut p, 1, ms) };
            if r > 0 && p.revents & libc::POLLHUP != 0 {
                return true;
            }
            if r == 0 || left.is_zero() {
                return false;
            }
        }
    }

    /// Notifications so far.
    pub fn notifications(&self) -> u64 {
        match &self.inner {
            Inner::Kernel { shared, .. } => shared.counts.notifications.load(Ordering::Relaxed),
            Inner::Forwarded(i) => i.notifications(),
        }
    }

    /// Time spent answering so far (receive to continue), in ns.
    pub fn answering_ns(&self) -> u64 {
        match &self.inner {
            Inner::Kernel { shared, .. } => shared.counts.answering_ns.load(Ordering::Relaxed),
            Inner::Forwarded(_) => 0,
        }
    }

    /// Ask the threads to end now (they end by themselves once every traced task is gone).
    pub fn stop(&mut self) {
        match &mut self.inner {
            Inner::Kernel { shared, .. } => {
                shared.stopped.store(true, Ordering::Relaxed);
                shared.stop.ask();
            }
            Inner::Forwarded(i) => i.stop(),
        }
    }

    /// Wait for the end: when every traced task is gone, or after [`Listener::stop`]. Gives what the listener counted.
    pub fn join(self) -> Ended {
        match self.inner {
            Inner::Forwarded(i) => i.join(),
            Inner::Kernel {
                shared,
                mut threads,
                ..
            } => {
                for t in &mut threads {
                    if t.wait_blocking() == saman::tree::End::Panicked {
                        tracing::debug!("an answering thread panicked");
                    }
                }
                shared.ended()
            }
        }
    }
}

impl Shared {
    fn ended(&self) -> Ended {
        let c = &self.counts;
        let mut counts = std::collections::BTreeMap::new();
        for (i, k) in KINDS.iter().enumerate() {
            let n = c.kinds[i].load(Ordering::Relaxed);
            if n > 0 {
                counts.insert(*k, n);
            }
        }
        let buckets = (0..BUCKETS)
            .map(|i| {
                let bound = if i < BUCKETS - 1 {
                    1_000u64 << i
                } else {
                    u64::MAX
                };
                (bound, c.hist[i].load(Ordering::Relaxed))
            })
            .collect();
        Ended {
            counts,
            aborted: c.aborted.load(Ordering::Relaxed),
            losses: c.losses.load(Ordering::Relaxed),
            ignored: c.ignored.load(Ordering::Relaxed),
            unread: c.unread.load(Ordering::Relaxed),
            notifications: c.notifications.load(Ordering::Relaxed),
            error: *saman::lock(&self.error),
            answer_ns: Histogram { buckets },
        }
    }

    /// Give an event to the sink and to the subscriptions of its process. A sink that nobody reads any more turns the
    /// reading off: only the round trip is left.
    fn emit(&self, task: Option<TaskId>, e: Event) {
        self.emit_to(task.and_then(|t| self.tasks.route(t)), task, e);
    }

    /// [`Shared::emit`] to the stream `routed`.
    fn emit_to(&self, routed: Option<SubId>, task: Option<TaskId>, e: Event) {
        if let Event::Loss { .. } = &e {
            self.counts.losses.fetch_add(1, Ordering::Relaxed);
        }
        tracing::trace!(?task, ?routed, event = ?e, "emit");
        if let Some(sub) = routed {
            self.pumps.publish(sub, &e);
        }
        let sink = saman::lock(&self.sink);
        if let Some(s) = sink.as_ref()
            && s.send(e).is_err()
        {
            self.reading.store(false, Ordering::Relaxed);
        }
    }

    fn lose(&self, task: Option<TaskId>, reason: LossReason, path: Option<&Path>) {
        let loss = Loss {
            reason,
            path: path.map(|p| p.to_string_lossy().into_owned()),
        };
        self.emit(task, Event::Loss { task, loss });
    }

    /// Carry out what the tree decided: end a stream, let a pump go.
    fn carry(&self, outs: Vec<Output>) {
        for o in outs {
            match o {
                Output::EndStream { sub, complete } => self.pumps.end(sub, complete),
                Output::Drop(sub) => self.pumps.cancel(sub),
                Output::Counted(_) | Output::Serve(_) | Output::Busy | Output::Refuse { .. } => {}
            }
        }
    }

    /// Tell the tree that `task`s are gone, and carry out what it says (its events were emitted before).
    fn gone(&self, ids: Vec<TaskId>) {
        for task in ids {
            self.carry(self.tasks.nest(Input::Gone { task }));
        }
    }

    fn serve(&self, b: &Blocking) {
        while let Next::Notif(n) = self.next() {
            self.handle(b, &n);
        }
        if self.live.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.finish();
        }
    }

    /// The last answering thread ends: the tasks still in the table are gone, each subscription's stream ends, and the
    /// sink closes, which ends the receiver's loop.
    fn finish(&self) {
        let (events, ids) = self.tasks.drain();
        for e in events {
            let task = match &e {
                Event::Gone { task } => Some(*task),
                _ => None,
            };
            self.emit(task, e);
        }
        // a stop ends every stream incomplete; the kernel's hangup ends what is left as complete as the tree knows
        if self.stopped.load(Ordering::Relaxed) {
            self.carry(self.tasks.nest(Input::Stop));
        }
        self.gone(ids);
        self.carry(self.tasks.nest(Input::Hup));
        // each pump thread tells the tree its end itself
        let joined = self.pumps.finish();
        tracing::trace!(?joined, "pumps joined");
        saman::lock(&self.sink).take();
    }

    /// The next notification: one thread at a time polls and receives.
    fn next(&self) -> Next {
        let _turn = saman::lock(&self.recv);
        loop {
            let mut fds = [
                libc::pollfd {
                    fd: self.fd.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: self.stop.fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // SAFETY: two valid pollfds.
            if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
                match errno() {
                    libc::EINTR => continue,
                    e => return self.fail(e),
                }
            }
            if fds[1].revents != 0 {
                return Next::End; // stop asked (the write end closed)
            }
            if fds[0].revents & libc::POLLIN == 0 {
                if fds[0].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
                    return Next::End; // every task the filter covered is gone
                }
                continue;
            }
            // SAFETY: an all-zero struct seccomp_notif is the empty request that the kernel fills.
            let mut n: Box<libc::seccomp_notif> = Box::new(unsafe { std::mem::zeroed() });
            // SAFETY: a buffer of the kernel's struct seccomp_notif.
            let r = unsafe {
                libc::ioctl(
                    self.fd.as_raw_fd(),
                    libc::SECCOMP_IOCTL_NOTIF_RECV as _,
                    &mut *n as *mut libc::seccomp_notif,
                )
            };
            if r < 0 {
                match errno() {
                    // one cancelled notification, or (6.6+) no task left: back to poll, which says which
                    libc::ENOENT | libc::EINTR => continue,
                    e => return self.fail(e),
                }
            }
            return Next::Notif(n);
        }
    }

    fn fail(&self, e: i32) -> Next {
        *saman::lock(&self.error) = Some(EndError::Errno(e));
        Next::End
    }

    fn valid(&self, id: u64) -> bool {
        // SAFETY: an ioctl on our listener fd with a pointer to a u64.
        unsafe {
            libc::ioctl(
                self.fd.as_raw_fd(),
                libc::SECCOMP_IOCTL_NOTIF_ID_VALID as _,
                &id as *const u64,
            ) == 0
        }
    }

    /// Answer `continue`: the kernel runs the call. `false`: the task went (a signal, an exit).
    fn cont(&self, id: u64) -> bool {
        let resp = libc::seccomp_notif_resp {
            id,
            val: 0,
            error: 0,
            flags: libc::SECCOMP_USER_NOTIF_FLAG_CONTINUE as u32,
        };
        // SAFETY: an ioctl on our listener fd with a struct seccomp_notif_resp.
        unsafe {
            libc::ioctl(
                self.fd.as_raw_fd(),
                libc::SECCOMP_IOCTL_NOTIF_SEND as _,
                &resp as *const libc::seccomp_notif_resp,
            ) == 0
        }
    }

    /// The end of one notification: its answer time.
    fn timed(&self, t0: stund::real::Instant) {
        let ns = t0.elapsed().as_nanos() as u64;
        self.counts.answering_ns.fetch_add(ns, Ordering::Relaxed);
        self.counts.hist[bucket(ns)].fetch_add(1, Ordering::Relaxed);
    }

    fn handle(&self, b: &Blocking, n: &libc::seccomp_notif) {
        // real time, whatever clock a test installed: the round trip to the kernel is what this measures
        let t0 = stund::real::instant();
        self.counts.notifications.fetch_add(1, Ordering::Relaxed);
        self.one(b, n);
        self.timed(t0);
    }

    fn one(&self, b: &Blocking, n: &libc::seccomp_notif) {
        let nr = n.data.nr as u32;
        let tid = n.pid;
        // a foreign ABI: another architecture, or the x32 bit of the number
        if n.data.arch != self.arch.audit() || (self.arch == Arch::X86_64 && nr & 0x4000_0000 != 0)
        {
            let task = self.known(b, tid);
            let _call = task.map(|t| self.begin(t, false));
            self.lose(task, LossReason::ForeignAbi, None);
            self.cont(n.id);
            return;
        }
        let Some(row) = self.rows.get(&nr).copied() else {
            self.cont(n.id);
            return;
        };
        if tid == 0 {
            // "may be 0 if the task is in a pid namespace not visible from the listener's"
            self.lose(None, LossReason::PidInvisible, None);
            self.cont(n.id);
            return;
        }
        if !self.reading.load(Ordering::Relaxed) {
            self.counts.unread.fetch_add(1, Ordering::Relaxed);
            self.cont(n.id);
            return;
        }
        let Some(sight) = self.tasks.see(b, tid) else {
            self.lose(None, LossReason::PidInvisible, None);
            self.cont(n.id);
            return;
        };
        let task = sight.task;
        if self.ignore == Some(task.tgid) {
            self.counts.ignored.fetch_add(1, Ordering::Relaxed);
            self.cont(n.id);
            return;
        }
        self.carry(sight.outs);
        // the call is counted in its stream until its events are out; a call that makes a task is noted before the answer
        let call = self.begin(
            task,
            matches!(row.name, "fork" | "vfork" | "clone" | "clone3"),
        );
        let mut pre = sight.events;
        let mut foreign = sight.foreign;
        if sight.watch_view
            && let Some(l) = self.tasks.check_view(b, task)
        {
            pre.push(l);
            foreign = true;
        }
        if let Some(e) = self.tasks.confirm_exec(b, task) {
            pre.push(e);
        }
        self.tasks.scan_children(b, task, false);
        for e in pre {
            // a `Gone` of a reused tid's old task belongs to the old task's stream
            let of = match &e {
                Event::Gone { task } => *task,
                _ => task,
            };
            self.emit(Some(of), e);
        }
        if row.kind == CallKind::Nesting {
            self.nest(b, n, task);
            return;
        }
        if foreign {
            self.cont(n.id);
            return;
        }
        let a = n.data.args;
        let mut losses = Vec::new();
        let mut got = self.extract(b, row, &a, task, &mut losses);
        // a connect to the loopback is data between two tasks: who listens is found while the call waits, because the
        // listener may close its socket as soon as the connect goes on
        got.owner = loopback_of(row, &got).map(|addr| crate::procnet::loopback_owner(b, tid, addr));
        if !self.valid(n.id) {
            // the call was cancelled (a signal and a restart): what was read is not the call's
            self.counts.aborted.fetch_add(1, Ordering::Relaxed);
            return;
        }
        // The numbers of this call's events are taken BEFORE the call goes on: another task that sees what this call did
        // takes its numbers later, so the call that came first has the lower number, whatever thread sends first (audit R9).
        got.seq0 = self
            .seq
            .fetch_add(got.items.len().max(1) as u64, Ordering::Relaxed);
        if !self.cont(n.id) {
            self.counts.aborted.fetch_add(1, Ordering::Relaxed);
            return;
        }
        // from here the task runs again: it may exit on another answering thread before these events are out, so they go
        // to the stream that counted the call
        for l in losses {
            call.emit(
                task,
                Event::Loss {
                    task: Some(task),
                    loss: l,
                },
            );
        }
        self.counts.kinds[kind_index(row.kind)].fetch_add(1, Ordering::Relaxed);
        self.after(b, row, &call, got, nr);
    }

    /// The task of a notification, for a loss that has no other use of it.
    fn known(&self, b: &Blocking, tid: u32) -> Option<TaskId> {
        if tid == 0 {
            return None;
        }
        let s = self.tasks.see(b, tid)?;
        self.carry(s.outs);
        for e in s.events {
            let of = match &e {
                Event::Gone { task } => *task,
                _ => s.task,
            };
            self.emit(Some(of), e);
        }
        Some(s.task)
    }

    /// What follows a call that was answered (`flight`, which counted it in its stream): its events, and what the table
    /// must know of it.
    fn after(&self, b: &Blocking, row: &'static Row, flight: &InFlight<'_>, got: Got, nr: u32) {
        let task = flight.task;
        let flags = got.flags;
        let mut watch = row.kind == CallKind::View;
        if row.name == "clone" || row.name == "unshare" {
            // CLONE_NEWNS | CLONE_NEWUSER
            watch |= flags & 0x1002_0000 != 0;
        }
        if watch {
            self.tasks.watch_view(task);
        }
        if row.kind == CallKind::Exec
            && let Some(first) = got.items.first()
        {
            let exe = first
                .resolved
                .last()
                .map(|r| r.path.clone())
                .unwrap_or_else(|| first.path.clone());
            self.tasks
                .set_exec(task, exe, got.argv.clone().unwrap_or_default());
        }
        let creates_first = matches!(
            row.name,
            "mkdir" | "mkdirat" | "mknod" | "mknodat" | "symlink" | "symlinkat"
        );
        for (i, it) in got.items.iter().enumerate() {
            let new_path = match row.kind {
                CallKind::Change => u64::from(creates_first || i == 1),
                _ => 0,
            };
            let call = Call {
                seq: got.seq0 + i as u64,
                task,
                kind: row.kind,
                nr,
                path: Some(it.path.clone()),
                base: it.base.clone(),
                flags: if row.kind == CallKind::Change {
                    new_path
                } else {
                    flags
                },
                resolved: it.resolved.clone(),
                addr: got.addr.clone(),
            };
            flight.emit(task, Event::Call(call));
        }
        if got.items.is_empty() {
            let seq = got.seq0;
            let call = Call {
                seq,
                task,
                kind: row.kind,
                nr,
                path: None,
                base: None,
                flags,
                resolved: Vec::new(),
                addr: got.addr.clone(),
            };
            flight.emit(task, Event::Call(call));
            if let Some(owner) = got.owner {
                flight.emit(task, Event::Owner { call: seq, owner });
            }
        }
        match row.name {
            "fork" | "vfork" | "clone" | "clone3" => self.tasks.note_fork(task),
            "exit" | "exit_group" => {
                let group = row.name == "exit_group";
                if group {
                    self.tasks.scan_children(b, task, true);
                }
                let (events, ids) = self.tasks.exited(task, group);
                for e in events {
                    let of = match &e {
                        Event::Gone { task } => *task,
                        _ => task,
                    };
                    flight.emit(of, e);
                }
                self.gone(ids);
            }
            _ => {}
        }
    }
}

fn errno() -> i32 {
    io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// One path of a call, read and resolved.
struct Item {
    path: PathBuf,
    base: Option<PathBuf>,
    resolved: Vec<Resolved>,
}

/// What a call's arguments say.
#[derive(Default)]
struct Got {
    items: Vec<Item>,
    flags: u64,
    addr: Option<SockAddr>,
    argv: Option<Vec<OsString>>,
    /// A connect to the loopback: the task that listens there (none: nobody found), looked up while the call waited.
    owner: Option<Option<TaskId>>,
    /// The first of the numbers taken for this call's events (one per item, one for a call with none).
    seq0: u64,
}

/// The loopback address that a `connect` goes to.
fn loopback_of(row: &Row, got: &Got) -> Option<std::net::SocketAddr> {
    match (&got.addr, row.kind, row.name) {
        (Some(SockAddr::Inet(a)), CallKind::Socket, "connect") if a.ip().is_loopback() => Some(*a),
        _ => None,
    }
}

/// `AT_FDCWD`.
const AT_FDCWD: i32 = -100;

/// What a relative path is relative to: the task's working directory, or the dirfd's target.
fn base_of(b: &Blocking, tid: u32, dirfd: i32) -> Option<PathBuf> {
    let link = if dirfd == AT_FDCWD {
        format!("/proc/{tid}/cwd")
    } else {
        format!("/proc/{tid}/fd/{dirfd}")
    };
    eitri::fs::read_link(b, link)
        .ok()
        .filter(|p| p.is_absolute())
}

impl Shared {
    /// Read the arguments of `row`'s call from the stopped task. A loss goes to `losses`; the call goes on.
    fn extract(
        &self,
        b: &Blocking,
        row: &Row,
        a: &[u64; 6],
        task: TaskId,
        losses: &mut Vec<Loss>,
    ) -> Got {
        let mut got = Got::default();
        match row.op {
            Op::Nothing => {}
            Op::Unreadable => losses.push(Loss {
                reason: LossReason::UnreadPath,
                path: None,
            }),
            Op::Flags0 => got.flags = a[0],
            Op::Open(form, pa) => {
                got.flags = match form {
                    OpenForm::Open => a[1],
                    OpenForm::Creat => 0o1101,
                    OpenForm::Openat => a[2],
                    OpenForm::Openat2 => {
                        // `struct open_how { flags, mode, resolve }`. `RESOLVE_IN_ROOT` makes an absolute path relative
                        // to the descriptor, which the recorder does not read: a typed loss (audit R8)
                        const RESOLVE_IN_ROOT: u64 = 0x10;
                        if read::read_u64(task.tid, a[2].wrapping_add(16))
                            .is_none_or(|r| r & RESOLVE_IN_ROOT != 0)
                        {
                            losses.push(Loss {
                                reason: LossReason::UnreadPath,
                                path: None,
                            });
                        }
                        read::read_u64(task.tid, a[2]).unwrap_or(0)
                    }
                };
                self.item(b, task, a, pa, &mut got, losses);
            }
            Op::One(pa) => self.item(b, task, a, pa, &mut got, losses),
            Op::Two(x, y) => {
                self.item(b, task, a, x, &mut got, losses);
                self.item(b, task, a, y, &mut got, losses);
            }
            Op::Fd0 => {
                let fd = a[0] as i32;
                match base_of(b, task.tid, fd) {
                    Some(dir) => {
                        let resolved = self.resolve(b, task, None, &dir, losses);
                        got.items.push(Item {
                            path: dir,
                            base: None,
                            resolved,
                        });
                    }
                    None => losses.push(Loss {
                        reason: LossReason::UnreadPath,
                        path: None,
                    }),
                }
            }
            Op::Exec {
                dirfd,
                path,
                argv,
                flags,
            } => {
                got.flags = flags.map_or(0, |i| a[usize::from(i)]);
                self.item(b, task, a, PathArg { dirfd, path }, &mut got, losses);
                got.argv = argv.and_then(|i| read::read_argv(task.tid, a[usize::from(i)]));
            }
            Op::Mount => self.item(
                b,
                task,
                a,
                PathArg {
                    dirfd: None,
                    path: 1,
                },
                &mut got,
                losses,
            ),
            Op::Sock(form) => {
                let addr = match form {
                    SockForm::Addr => read::read_sockaddr(task.tid, a[1], a[2]),
                    SockForm::SendTo => read::read_sockaddr(task.tid, a[4], a[5]),
                    SockForm::Msg => read::read_msg_name(task.tid, a[1]),
                };
                match &addr {
                    // a path that a connect or a bind names is resolved as any path
                    Some(SockAddr::Unix(p)) => {
                        let bytes = p.as_os_str().to_owned().into_vec();
                        self.locate(b, task, bytes, Some(AT_FDCWD), &mut got, losses);
                    }
                    Some(_) => {}
                    // `sendmsg` with no name is a call on a connected socket: nothing to record
                    None => {}
                }
                got.addr = addr;
            }
        }
        got
    }

    /// The path of argument `pa`, read from the task's memory.
    fn item(
        &self,
        b: &Blocking,
        task: TaskId,
        a: &[u64; 6],
        pa: PathArg,
        got: &mut Got,
        losses: &mut Vec<Loss>,
    ) {
        let ptr = a[usize::from(pa.path)];
        if ptr == 0 {
            return; // a NULL path (an fd call): nothing to read
        }
        let bytes = match read::read_cstr(task.tid, ptr) {
            Ok(v) => v,
            Err(ReadError::Fault | ReadError::TooLong) => {
                losses.push(Loss {
                    reason: LossReason::UnreadPath,
                    path: None,
                });
                return;
            }
        };
        let dirfd = pa.dirfd.map(|i| a[usize::from(i)] as i32);
        self.locate(b, task, bytes, dirfd, got, losses);
    }

    /// Take the base of a relative path, resolve, and add the item.
    fn locate(
        &self,
        b: &Blocking,
        task: TaskId,
        bytes: Vec<u8>,
        dirfd: Option<i32>,
        got: &mut Got,
        losses: &mut Vec<Loss>,
    ) {
        let mut path = PathBuf::from(OsString::from_vec(bytes));
        let mut base = None;
        if path.as_os_str().is_empty() {
            // AT_EMPTY_PATH: the descriptor itself
            match base_of(b, task.tid, dirfd.unwrap_or(AT_FDCWD)) {
                Some(p) => path = p,
                None => {
                    losses.push(Loss {
                        reason: LossReason::UnreadPath,
                        path: None,
                    });
                    return;
                }
            }
        } else if !path.is_absolute() {
            base = base_of(b, task.tid, dirfd.unwrap_or(AT_FDCWD));
            if base.is_none() {
                losses.push(Loss {
                    reason: LossReason::UnreadPath,
                    path: Some(path.to_string_lossy().into_owned()),
                });
                got.items.push(Item {
                    path,
                    base: None,
                    resolved: Vec::new(),
                });
                return;
            }
        }
        let resolved = self.resolve(b, task, base.as_deref(), &path, losses);
        got.items.push(Item {
            path,
            base,
            resolved,
        });
    }

    fn resolve(
        &self,
        b: &Blocking,
        task: TaskId,
        base: Option<&Path>,
        path: &Path,
        losses: &mut Vec<Loss>,
    ) -> Vec<Resolved> {
        let Some(root) = self.tasks.root(b, task) else {
            losses.push(Loss {
                reason: LossReason::PidInvisible,
                path: Some(path.to_string_lossy().into_owned()),
            });
            return Vec::new();
        };
        match crate::resolve::resolve_in(b, root.as_fd(), base, path) {
            Ok(r) => r,
            Err(reason) => {
                losses.push(Loss {
                    reason,
                    path: Some(path.to_string_lossy().into_owned()),
                });
                Vec::new()
            }
        }
    }
}

/// Flags that a nested install may carry: the outer answers the call itself only for these.
const NESTABLE_FLAGS: u64 = libc::SECCOMP_FILTER_FLAG_NEW_LISTENER
    | libc::SECCOMP_FILTER_FLAG_WAIT_KILLABLE_RECV
    | crate::RESTART_BEFORE_RECV_FLAG;

impl Shared {
    /// `seccomp(SECCOMP_SET_MODE_FILTER, flags with NEW_LISTENER)` by a traced task. A njosn program that the outer can
    /// serve gets a stream (the outer answers the call with `ADDFD` and `SEND`); anything else goes on to the kernel,
    /// which refuses it with `EBUSY`, as with any listener above the task.
    fn nest(&self, b: &Blocking, n: &libc::seccomp_notif, task: TaskId) {
        let a = n.data.args;
        let prog = read_filter(task.tid, a[2]);
        let marked = prog
            .as_deref()
            .and_then(marker_version)
            .is_some_and(|v| v == MARKER_VERSION);
        let flags_ok =
            a[1] & !NESTABLE_FLAGS == 0 && a[1] & libc::SECCOMP_FILTER_FLAG_NEW_LISTENER != 0;
        let nnp = no_new_privs(b, task.tid);
        // a program that cannot be served is a loss whether or not a sibling holds a subscription (the order of two
        // threads must not decide it)
        if !(marked && flags_ok && nnp) {
            self.lose(Some(task), LossReason::ListenerRefused, None);
            self.cont(n.id);
            return;
        }
        // The install gate: one install at a time, from the decision to the result of its answer. The answer wakes the
        // task, and its next install (or a sibling thread's, or the restart of a removed call) must be decided after the
        // result is applied: a decision beside a pending one would see a membership that is about to be dropped, or
        // drop one that the answer just made. An install is rare, and it never waits for anything but this gate.
        // The children that this task made and that no call has shown yet are read first: they are made before the
        // install, so they are in no subscription. (The read takes the token, so it is before the gate.)
        self.tasks.scan_children(b, task, true);
        let _gate = saman::lock(&self.installs);
        // The tree decides, and commits the membership BEFORE the answer.
        let decided = self.tasks.nest(Input::Install { task, notif: n.id });
        let Some(sub) = decided.into_iter().find_map(|o| match o {
            Output::Serve(sub) => Some(sub),
            _ => None,
        }) else {
            // the task is in a subscription already: the kernel refuses (`EBUSY`), as with any listener above the task
            self.cont(n.id);
            return;
        };
        let result = match self.pumps.start(sub) {
            Ok(inner) => match self.addfd_send(n.id, &inner) {
                Ok(()) => AddFd::Ok,
                Err(libc::ENOENT | libc::ESRCH) => AddFd::Gone,
                Err(e) => AddFd::Failed(e),
            },
            Err(e) => AddFd::Failed(e.raw_os_error().unwrap_or(libc::EMFILE)),
        };
        tracing::trace!(?task, sub, ?result, "install answered");
        if result == AddFd::Gone {
            self.counts.aborted.fetch_add(1, Ordering::Relaxed);
        }
        let outs = self.tasks.nest(Input::AddfdDone {
            task,
            notif: n.id,
            sub,
            result,
        });
        for o in &outs {
            if let Output::Refuse { errno } = o {
                // the task is not left blocked: it gets the error
                self.lose(Some(task), LossReason::ListenerRefused, None);
                self.answer_error(n.id, *errno);
            }
        }
        self.carry(outs);
    }

    /// Answer a call with an error.
    fn answer_error(&self, id: u64, errno: i32) {
        let resp = libc::seccomp_notif_resp {
            id,
            val: 0,
            error: -errno,
            flags: 0,
        };
        // SAFETY: an ioctl on our listener fd with a struct seccomp_notif_resp.
        let r = unsafe {
            libc::ioctl(
                self.fd.as_raw_fd(),
                libc::SECCOMP_IOCTL_NOTIF_SEND as _,
                &resp as *const libc::seccomp_notif_resp,
            )
        };
        if r != 0 {
            // the task went meanwhile
            self.counts.aborted.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The call is in flight in its stream until the guard drops, after its events were emitted. `forks`: the call makes
    /// a task, so the tree notes what covers the caller now, before the answer.
    fn begin(&self, task: TaskId, forks: bool) -> InFlight<'_> {
        let outs = self.tasks.nest(Input::Notified { task, forks });
        let sub = outs.iter().find_map(|o| match o {
            Output::Counted(s) => Some(*s),
            _ => None,
        });
        self.carry(outs);
        InFlight {
            shared: self,
            task,
            sub,
        }
    }

    /// Give the task `fd` as the call's return value, and answer, in one step. The error is the kernel's errno.
    fn addfd_send(&self, id: u64, fd: &OwnedFd) -> Result<(), i32> {
        let req = libc::seccomp_notif_addfd {
            id,
            flags: libc::SECCOMP_ADDFD_FLAG_SEND as u32,
            srcfd: fd.as_raw_fd() as u32,
            newfd: 0,
            newfd_flags: libc::O_CLOEXEC as u32,
        };
        // SAFETY: an ioctl on our listener fd with a struct seccomp_notif_addfd.
        let r = unsafe {
            libc::ioctl(
                self.fd.as_raw_fd(),
                libc::SECCOMP_IOCTL_NOTIF_ADDFD as _,
                &req as *const libc::seccomp_notif_addfd,
            )
        };
        if r >= 0 { Ok(()) } else { Err(errno()) }
    }
}

/// A call that is counted in its stream (see [`Shared::begin`]): when it drops, the tree is told that the call's events
/// are out, and a stream that waited for it may end.
struct InFlight<'a> {
    shared: &'a Shared,
    /// The task that made the call.
    task: TaskId,
    /// The stream that counted the call.
    sub: Option<SubId>,
}

impl InFlight<'_> {
    /// Give an event about `of` that this call emits to the sink and to its stream ([`call_route`]).
    fn emit(&self, of: TaskId, e: Event) {
        let routed = call_route(&self.shared.tasks, self.task, self.sub, of);
        self.shared.emit_to(routed, Some(of), e);
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        if let Some(sub) = self.sub {
            self.shared
                .carry(self.shared.tasks.nest(Input::Emitted { sub }));
        }
    }
}

/// The stream of an event about `of` that a call of `task` emits, the call counted in `counted`: the call's own events
/// go to the stream that counted it, also when the task went meanwhile (another answering thread handled its exit
/// first); an event of another task goes where the tree routes it now.
fn call_route(tasks: &Tasks, task: TaskId, counted: Option<SubId>, of: TaskId) -> Option<SubId> {
    match counted {
        Some(sub) if of == task => Some(sub),
        _ => tasks.route(of),
    }
}

/// The `sock_fprog` at `addr` in the task, and its instructions.
fn read_filter(tid: u32, addr: u64) -> Option<Vec<SockFilter>> {
    let head = read::read_bytes(tid, addr, 16)?;
    let len = usize::from(u16::from_ne_bytes([head[0], head[1]]));
    let ptr = u64::from_ne_bytes(head[8..16].try_into().ok()?);
    let raw = read::read_bytes(tid, ptr, len * 8)?;
    Some(
        raw.as_chunks::<8>()
            .0
            .iter()
            .map(|c| SockFilter {
                code: u16::from_ne_bytes([c[0], c[1]]),
                jt: c[2],
                jf: c[3],
                k: u32::from_ne_bytes([c[4], c[5], c[6], c[7]]),
            })
            .collect(),
    )
}

/// `no_new_privs` is set on the task (`/proc/<tid>/status`).
fn no_new_privs(b: &Blocking, tid: u32) -> bool {
    eitri::read_string(b, Path::new(&format!("/proc/{tid}/status")), 1 << 16)
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("NoNewPrivs:"))
                .map(|v| v.trim() == "1")
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(tid: u32) -> TaskId {
        TaskId {
            tid,
            tgid: tid,
            start: 1000 + u64::from(tid),
        }
    }

    /// [D] pure (red r06, run cd-c2): an answered open whose events go out after its task's exit (another answering
    /// thread handled the exit first) still goes to the stream that counted the open; the stream does not end before it,
    /// and the event of a task in no stream goes nowhere
    #[test]
    fn a_call_counted_in_a_stream_goes_to_it_after_its_task_is_gone() {
        let tasks = Tasks::default();
        let a = t(10);
        assert!(
            tasks
                .nest(Input::Born {
                    task: a,
                    parent: None
                })
                .is_empty()
        );
        tasks.nest(Input::Notified {
            task: a,
            forks: false,
        });
        let sub = match tasks.nest(Input::Install { task: a, notif: 1 }).as_slice() {
            [Output::Serve(s)] => *s,
            other => panic!("the install is not served: {other:?}"),
        };
        tasks.nest(Input::AddfdDone {
            task: a,
            notif: 1,
            sub,
            result: AddFd::Ok,
        });
        // the open is counted in the stream; its thread answers it, and the task exits on another thread
        assert_eq!(
            tasks.nest(Input::Notified {
                task: a,
                forks: false
            }),
            vec![Output::Counted(sub)]
        );
        let gone = tasks.nest(Input::Gone { task: a });
        assert!(
            gone.is_empty(),
            "the stream ends while a call is in flight: {gone:?}"
        );
        assert_eq!(
            call_route(&tasks, a, Some(sub), a),
            Some(sub),
            "the open of a task that went is not in the stream that counted it"
        );
        assert_eq!(call_route(&tasks, a, Some(sub), t(11)), None);
        assert_eq!(call_route(&tasks, a, None, a), None);
    }
}
