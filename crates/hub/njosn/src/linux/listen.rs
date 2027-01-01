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
use crate::tasks::{Routed, Tasks};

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

    /// Give an event to the sink and to stream `routed`: what the tree decided in the step that made or allowed the event
    /// (a call's [`Output::Call`], a [`Routed`] of the table), never asked again here. A sink that nobody reads any more
    /// turns the reading off: only the round trip is left.
    fn emit_to(&self, routed: Option<SubId>, e: Event) {
        if let Event::Loss { .. } = &e {
            self.counts.losses.fetch_add(1, Ordering::Relaxed);
        }
        tracing::trace!(?routed, event = ?e, "emit");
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

    /// A loss of no known task (a pid that the listener cannot see): it goes to no stream.
    fn lose_unknown(&self, reason: LossReason) {
        let loss = Loss { reason, path: None };
        self.emit_to(None, Event::Loss { task: None, loss });
    }

    /// The events that the table made, each to its stream, in order.
    fn deliver(&self, events: Vec<Routed>) {
        for r in events {
            self.emit_to(r.to, r.event);
        }
    }

    /// Carry out what the tree decided: end a stream, let a pump go.
    fn carry(&self, outs: Vec<Output>) {
        for o in outs {
            match o {
                Output::EndStream { sub, complete } => self.pumps.end(sub, complete),
                Output::Drop(sub) => self.pumps.cancel(sub),
                Output::Call { .. } | Output::Serve(_) | Output::Busy | Output::Refuse { .. } => {}
            }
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
        // a stop ends every stream incomplete; the kernel's hangup ends what is left as complete as the tree knows
        let (events, outs) = self.tasks.drain(self.stopped.load(Ordering::Relaxed));
        self.deliver(events);
        self.carry(outs);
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
        again_on_signal(|| {
            // SAFETY: an ioctl on our listener fd with a pointer to a u64.
            let r = unsafe {
                libc::ioctl(
                    self.fd.as_raw_fd(),
                    libc::SECCOMP_IOCTL_NOTIF_ID_VALID as _,
                    &id as *const u64,
                )
            };
            if r == 0 { Ok(()) } else { Err(errno()) }
        })
        .is_ok()
    }

    /// Answer `continue`: the kernel runs the call. `false`: the task went (a signal, an exit).
    fn cont(&self, id: u64) -> bool {
        let resp = libc::seccomp_notif_resp {
            id,
            val: 0,
            error: 0,
            flags: libc::SECCOMP_USER_NOTIF_FLAG_CONTINUE as u32,
        };
        self.send(&resp).is_ok()
    }

    /// `SECCOMP_IOCTL_NOTIF_SEND`, the errno of a refused answer.
    fn send(&self, resp: &libc::seccomp_notif_resp) -> Result<(), i32> {
        again_on_signal(|| {
            // SAFETY: an ioctl on our listener fd with a struct seccomp_notif_resp.
            let r = unsafe {
                libc::ioctl(
                    self.fd.as_raw_fd(),
                    libc::SECCOMP_IOCTL_NOTIF_SEND as _,
                    resp as *const libc::seccomp_notif_resp,
                )
            };
            if r == 0 { Ok(()) } else { Err(errno()) }
        })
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
            match self.known(b, tid) {
                Some(task) => self.begin(task, false).lose(LossReason::ForeignAbi),
                None => self.lose_unknown(LossReason::ForeignAbi),
            }
            self.cont(n.id);
            return;
        }
        let Some(row) = self.rows.get(&nr).copied() else {
            self.cont(n.id);
            return;
        };
        if tid == 0 {
            // "may be 0 if the task is in a pid namespace not visible from the listener's"
            self.lose_unknown(LossReason::PidInvisible);
            self.cont(n.id);
            return;
        }
        if !self.reading.load(Ordering::Relaxed) {
            self.counts.unread.fetch_add(1, Ordering::Relaxed);
            self.cont(n.id);
            return;
        }
        let Some(sight) = self.tasks.see(b, tid) else {
            self.lose_unknown(LossReason::PidInvisible);
            self.cont(n.id);
            return;
        };
        let task = sight.task;
        if self.ignore == Some(task.tgid) {
            self.counts.ignored.fetch_add(1, Ordering::Relaxed);
            self.cont(n.id);
            return;
        }
        // the sight's events first (a reused tid's old task's `Gone` before an end that it may cause), then the tree's
        // outputs of the sight
        self.deliver(sight.events);
        self.carry(sight.outs);
        // the call is counted in its stream until its events are out; a call that makes a task is noted before the answer.
        // Every event of the call goes to the stream that this decided, whenever it goes out.
        let forks = matches!(row.name, "fork" | "vfork" | "clone" | "clone3");
        let call = self.begin(task, forks);
        let mut foreign = sight.foreign;
        if sight.watch_view
            && let Some(l) = self.tasks.check_view(b, task)
        {
            call.emit(l);
            foreign = true;
        }
        if let Some(e) = self.tasks.confirm_exec(b, task) {
            call.emit(e);
        }
        // the children are read while the task is blocked: after the answer to an `exit_group` they are the reaper's
        self.tasks.scan_children(b, task, row.name == "exit_group");
        if row.kind == CallKind::Nesting {
            self.nest(b, n, &call);
            return;
        }
        if forks {
            self.tasks.note_fork(task);
        }
        if foreign {
            if !self.cont(n.id) {
                self.aborted(task, forks);
            }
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
            self.aborted(task, forks);
            return;
        }
        // The numbers of this call's events are taken BEFORE the call goes on: another task that sees what this call did
        // takes its numbers later, so the call that came first has the lower number, whatever thread sends first (audit R9).
        got.seq0 = self
            .seq
            .fetch_add(got.items.len().max(1) as u64, Ordering::Relaxed);
        // the notes of the call, too: the task's next call may come on another answering thread as soon as this one goes on
        losses.extend(self.note(row, task, &got));
        if !self.cont(n.id) {
            self.aborted(task, forks);
            return;
        }
        // from here the task runs again: it may exit on another answering thread before these events are out; they go to
        // the stream that the notification decided
        for l in losses {
            call.emit(Event::Loss {
                task: Some(task),
                loss: l,
            });
        }
        self.counts.kinds[kind_index(row.kind)].fetch_add(1, Ordering::Relaxed);
        self.after(row, &call, got, nr);
    }

    /// A call of `task` went away before its answer. When it was to make a task (`forks`), it made none: its note goes, as
    /// the note of an `execve` does. The children that an `exit_group` read stay learned: they are the task's own, whether
    /// it exits or not. A view that is watched stays watched: the check compares the real view.
    fn aborted(&self, task: TaskId, forks: bool) {
        self.counts.aborted.fetch_add(1, Ordering::Relaxed);
        self.tasks.exec_aborted(task);
        if forks {
            self.carry(self.tasks.fork_aborted(task));
        }
    }

    /// The task of a notification, for a loss that has no other use of it.
    fn known(&self, b: &Blocking, tid: u32) -> Option<TaskId> {
        if tid == 0 {
            return None;
        }
        let s = self.tasks.see(b, tid)?;
        self.deliver(s.events);
        self.carry(s.outs);
        Some(s.task)
    }

    /// What the next notification of `task` must know of this call, noted before the answer: that its view may change, and
    /// the program that it is to run. A change of the view that cannot be noted is a loss.
    fn note(&self, row: &Row, task: TaskId, got: &Got) -> Option<Loss> {
        let mut watch = row.kind == CallKind::View;
        if row.name == "clone" || row.name == "unshare" {
            // CLONE_NEWNS | CLONE_NEWUSER
            watch |= got.flags & 0x1002_0000 != 0;
        }
        let noted = !watch || self.tasks.watch_view(task);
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
        (!noted).then_some(Loss {
            reason: LossReason::ForeignView,
            path: None,
        })
    }

    /// What follows a call that was answered (`flight`, which counted it in its stream): its events, and the end of a task
    /// that exits. The task runs again, so nothing that its next call needs may be noted here ([`Shared::note`]).
    fn after(&self, row: &'static Row, flight: &InFlight<'_>, got: Got, nr: u32) {
        let task = flight.task;
        let flags = got.flags;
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
            flight.emit(Event::Call(call));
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
            flight.emit(Event::Call(call));
            if let Some(owner) = got.owner {
                flight.emit(Event::Owner { call: seq, owner });
            }
        }
        if matches!(row.name, "exit" | "exit_group") {
            let (events, outs) = self.tasks.exited(task, row.name == "exit_group");
            self.deliver(events);
            self.carry(outs);
        }
    }
}

fn errno() -> i32 {
    io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// Make `call`, an ioctl that answers a notification or asks about one, again while a signal cut its wait. The kernel
/// takes the listener's lock with `mutex_lock_interruptible` before it does anything (`seccomp_notify_send` and
/// `seccomp_notify_id_valid` in `kernel/seccomp.c`) and then gives `EINTR`, which says nothing about the task. Taken as
/// "the task went", the task got no answer and waited for ever.
fn again_on_signal(mut call: impl FnMut() -> Result<(), i32>) -> Result<(), i32> {
    loop {
        match call() {
            Err(libc::EINTR) => {}
            got => return got,
        }
    }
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
                path: Some(loss_path(base, path)),
            });
            return Vec::new();
        };
        match crate::resolve::resolve_in(b, root.as_fd(), base, path) {
            Ok(r) => r,
            Err(reason) => {
                losses.push(Loss {
                    reason,
                    path: Some(loss_path(base, path)),
                });
                Vec::new()
            }
        }
    }
}

/// The path of a loss of a path that did not resolve: a relative PATH joined to its BASE (the working directory or the
/// dirfd's target), so the reducer can place it by its text (sleipnir's reducer, design 15.3).
fn loss_path(base: Option<&Path>, path: &Path) -> String {
    match base {
        Some(b) if !path.is_absolute() => b.join(path),
        _ => path.to_path_buf(),
    }
    .to_string_lossy()
    .into_owned()
}

/// Flags that a nested install may carry: the outer answers the call itself only for these.
const NESTABLE_FLAGS: u64 = libc::SECCOMP_FILTER_FLAG_NEW_LISTENER
    | libc::SECCOMP_FILTER_FLAG_WAIT_KILLABLE_RECV
    | crate::RESTART_BEFORE_RECV_FLAG;

impl Shared {
    /// `seccomp(SECCOMP_SET_MODE_FILTER, flags with NEW_LISTENER)` by a traced task. A njosn program that the outer can
    /// serve gets a stream (the outer answers the call with `ADDFD` and `SEND`); anything else goes on to the kernel,
    /// which refuses it with `EBUSY`, as with any listener above the task.
    fn nest(&self, b: &Blocking, n: &libc::seccomp_notif, call: &InFlight<'_>) {
        let task = call.task;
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
            call.lose(LossReason::ListenerRefused);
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
                call.lose(LossReason::ListenerRefused);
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
        if self.send(&resp).is_err() {
            // the task went meanwhile
            self.counts.aborted.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The call is in flight in its stream until the guard drops, after its events were emitted. `forks`: the call makes
    /// a task, so the tree notes what covers the caller now, before the answer.
    fn begin(&self, task: TaskId, forks: bool) -> InFlight<'_> {
        let outs = self.tasks.nest(Input::Notified { task, forks });
        let (to, counted) = outs
            .iter()
            .find_map(|o| match o {
                Output::Call { to, counted } => Some((*to, *counted)),
                _ => None,
            })
            .unwrap_or((None, false));
        self.carry(outs);
        InFlight {
            shared: self,
            task,
            to,
            counted,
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

/// A notified call (see [`Shared::begin`]): the stream that its events go to, decided at its notification. The task runs
/// again after the answer and may be gone (another answering thread handled its exit) before the events go out; they
/// still go to that stream. When a counted call drops, the tree is told that its events are out, and a stream that
/// waited for it may end.
struct InFlight<'a> {
    shared: &'a Shared,
    /// The task that made the call.
    task: TaskId,
    /// The stream of the call's events ([`Output::Call`]).
    to: Option<SubId>,
    /// The call is counted in flight in `to`.
    counted: bool,
}

impl InFlight<'_> {
    /// Give an event of this call to the sink and to the call's stream.
    fn emit(&self, e: Event) {
        self.shared.emit_to(self.to, e);
    }

    /// A loss of this call's task.
    fn lose(&self, reason: LossReason) {
        let loss = Loss { reason, path: None };
        self.emit(Event::Loss {
            task: Some(self.task),
            loss,
        });
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        if self.counted
            && let Some(sub) = self.to
        {
            self.shared
                .carry(self.shared.tasks.nest(Input::Emitted { sub }));
        }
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
mod loss_path_tests {
    use super::*;

    /// Design 15.3: a relative path that did not resolve is said with its base, an absolute one as it is, and one with no
    /// base as its text (the reducer keeps that a loss).
    #[test]
    fn a_relative_path_that_did_not_resolve_is_said_with_its_base() {
        assert_eq!(
            loss_path(Some(Path::new("/work/src")), Path::new("../lib.rs")),
            "/work/src/../lib.rs"
        );
        assert_eq!(
            loss_path(Some(Path::new("/work")), Path::new("/usr/lib/x")),
            "/usr/lib/x"
        );
        assert_eq!(loss_path(None, Path::new("a/b")), "a/b");
    }
}

#[cfg(test)]
mod abort_tests {
    use super::*;
    use crate::program::InstallOptions;
    use std::sync::mpsc;

    /// What the answering threads share, with no thread started: the test is the thread. `fd` is the listener's; none is
    /// a pipe, so the kernel's check of a notification fails, as for one that a signal cancelled.
    fn shared(fd: Option<OwnedFd>, sink: Sink) -> Shared {
        let stop = Arc::new(Stop::new().expect("a pipe"));
        let arch = native().expect("a known architecture");
        let tasks = Tasks::default();
        Shared {
            fd: fd.unwrap_or_else(|| stop.r.try_clone().expect("an fd")),
            stop,
            recv: Mutex::new(()),
            arch,
            rows: crate::table::ROWS
                .iter()
                .filter_map(|r| r.nr(arch).map(|n| (n, r)))
                .collect(),
            sink: Mutex::new(Some(sink)),
            live: AtomicUsize::new(1),
            stopped: AtomicBool::new(false),
            pumps: Pumps::new(tasks.notes()),
            tasks,
            installs: Mutex::new(()),
            reading: AtomicBool::new(true),
            ignore: None,
            seq: AtomicU64::new(0),
            counts: Counts::default(),
            error: Mutex::new(None),
        }
    }

    /// The notification of call `nr` by the calling thread.
    fn notification(arch: Arch, nr: libc::c_long, arg0: u64) -> libc::seccomp_notif {
        // SAFETY: an all-zero struct seccomp_notif is a valid value.
        let mut n: libc::seccomp_notif = unsafe { std::mem::zeroed() };
        n.pid = rustix::thread::gettid().as_raw_nonzero().get() as u32;
        n.data.arch = arch.audit();
        n.data.nr = nr as i32;
        n.data.args[0] = arg0;
        n
    }

    // [D] a `clone` that goes away before its answer made no task: neither the table nor the tree keeps a note of it.
    #[test]
    fn a_fork_that_goes_away_before_its_answer_leaves_no_note() {
        saman::entry(|b| {
            let (tx, _rx) = mpsc::sync_channel(64);
            let shared = shared(None, tx);
            let n = notification(shared.arch, libc::SYS_clone, libc::SIGCHLD as u64);
            shared.one(b, &n);
            assert_eq!(shared.counts.aborted.load(Ordering::Relaxed), 1);
            assert_eq!(shared.tasks.fork_notes(n.pid), (false, 0));
        })
        .unwrap();
    }

    /// What the table holds of a task (its view is watched, an `execve` is pending) when the task's next call after `nr`
    /// arrives. A real filter and a real task; the test answers the calls itself, so it has the order: the thread that
    /// answered `nr` is held at the call's loss, which it sends after the answer to a sink that nobody reads yet. So
    /// `call` must make a call that gives a loss of its own. What that thread does after the answer comes too late.
    fn noted_at_the_next_call(nr: libc::c_long, call: fn()) -> (bool, bool) {
        saman::entry(|b| {
            let (fd_tx, fd_rx) = mpsc::channel();
            let task = saman::spawn_thread("njosn-test-task", move |_b| {
                let options = InstallOptions {
                    calls: CallSet::Reads,
                    wait_killable: false,
                    restart_before_recv: false,
                };
                fd_tx
                    .send(crate::install(&options).expect("install"))
                    .expect("the fd");
                call();
                // SAFETY: a valid C string: the next call.
                unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
            })
            .unwrap();
            let fd = saman::recv(b, &fd_rx).expect("the filter is installed");
            let (tx, _rx) = mpsc::sync_channel(4096);
            let shared = Arc::new(shared(Some(fd), tx));
            let first = loop {
                match shared.next() {
                    Next::Notif(n) if libc::c_long::from(n.data.nr) == nr => break n,
                    Next::Notif(n) => shared.handle(b, &n),
                    Next::End => panic!("the task ended before call {nr}"),
                }
            };
            // the first sight has events of its own: they go to the sink that has room
            shared.tasks.see(b, first.pid).expect("the task");
            let (held_tx, held_rx) = mpsc::sync_channel(0);
            *saman::lock(&shared.sink) = Some(held_tx);
            let one = shared.clone();
            let answering =
                saman::spawn_thread("njosn-test-answer", move |b| one.handle(b, &first)).unwrap();
            // it comes only after the answer to the first
            let Next::Notif(next) = shared.next() else {
                panic!("the task ended after call {nr}");
            };
            let noted = shared.tasks.call_notes(next.pid);
            let reader = saman::spawn_thread("njosn-test-collect", move |b| {
                while saman::recv(b, &held_rx).is_ok() {}
            })
            .unwrap();
            shared.handle(b, &next);
            shared.serve(b);
            for t in [task, answering, reader] {
                saman::join(b, t).expect("no panic");
            }
            noted
        })
        .unwrap()
    }

    /// A path that gives a loss: it goes through `/proc/self/root`.
    const LOST: &std::ffi::CStr = c"/proc/self/root/nonexistent/njosn";

    // [T] the task's next call, on another answering thread, finds that the view may have changed. The mount fails: a
    // call that may change the view is watched whatever comes of it.
    #[test]
    fn a_call_that_may_change_the_view_is_noted_before_its_answer() {
        let (watched, _) = noted_at_the_next_call(libc::SYS_mount, || {
            // SAFETY: valid C strings and no data; the call fails.
            unsafe {
                libc::mount(
                    c"none".as_ptr(),
                    LOST.as_ptr(),
                    c"tmpfs".as_ptr(),
                    0,
                    std::ptr::null(),
                )
            };
        });
        assert!(watched, "the next call was read in the old view");
    }

    // [T] the same for the program of an `execve`: a program that ends at once still has its `Exec`.
    #[test]
    fn an_exec_is_noted_before_its_answer() {
        let (_, pending) = noted_at_the_next_call(libc::SYS_execve, || {
            let args = [LOST.as_ptr(), std::ptr::null()];
            // SAFETY: valid C strings and a null-terminated argv; the call fails.
            unsafe { libc::execve(LOST.as_ptr(), args.as_ptr(), args[1..].as_ptr()) };
        });
        assert!(pending, "the next call did not know of the exec");
    }

    // [D] a task that is no more in the table (another thread of its group exits) cannot be watched: that is a loss.
    #[test]
    fn an_answer_that_a_signal_cut_is_made_again() {
        let mut calls = 0;
        let got = super::again_on_signal(|| {
            calls += 1;
            if calls < 3 { Err(libc::EINTR) } else { Ok(()) }
        });
        assert_eq!((got, calls), (Ok(()), 3));
        // every other errno is the answer
        let got = super::again_on_signal(|| Err(libc::ENOENT));
        assert_eq!(got, Err(libc::ENOENT));
    }

    #[test]
    fn a_change_of_the_view_that_cannot_be_noted_is_a_loss() {
        saman::entry(|b| {
            let (tx, _rx) = mpsc::sync_channel(64);
            let shared = shared(None, tx);
            let tid = rustix::thread::gettid().as_raw_nonzero().get() as u32;
            let task = shared.tasks.see(b, tid).expect("this thread").task;
            let mount = shared.rows[&(libc::SYS_mount as u32)];
            assert_eq!(shared.note(mount, task, &Got::default()), None);
            drop(shared.tasks.exited(task, true));
            assert_eq!(
                shared
                    .note(mount, task, &Got::default())
                    .map(|l| (l.reason, l.path)),
                Some((LossReason::ForeignView, None))
            );
        })
        .unwrap();
    }
}
