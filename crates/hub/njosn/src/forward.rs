//! Nesting by forwarding (docs/develop/njosn.md, "Nesting"). The kernel allows one listener per task chain, so a second
//! `seccomp(NEW_LISTENER)` call would get `EBUSY`. The outer listener answers the call of a njosn program (the marker in
//! the filter) itself: it gives the task one end of a socket pair as the call's return value (`ADDFD` with `SEND`), keeps
//! the other end, and sends the subscription's events over it. The inner supervisor gets a socket fd where it expected a
//! listener fd; [`crate::Listener::start`] knows a socket and reads frames.
//!
//! - A subscription's root is the installing process; its members are that process and the processes it starts later
//!   (a task whose parent is a member). One level: a task in a subscription gets `EBUSY`.
//! - The outer never waits for the inner: each subscription has a bounded queue and a writer thread; a full queue drops
//!   the event and the inner gets one `Overflow` frame.
//! - Frames are JSON lines. The inner starts with `Hello` (its call set, with `SCM_CREDENTIALS`, so the outer knows the
//!   inner supervisor's pid and its pid namespace). The stream ends with `End`; an EOF before `End` is `OuterGone`.

use std::collections::{BTreeMap, HashSet};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};

use forseti::recorded::{Loss, LossReason};
use saman::Blocking;
use serde::{Deserialize, Serialize};

use crate::event::{Call, CallKind, EndError, Ended, Event, Histogram, TaskId};
use crate::listen::{Sink, Stop};
use crate::program::CallSet;

/// The events that wait for a slow inner supervisor, per subscription.
const QUEUE: usize = 4096;
/// The longest frame.
const LINE_MAX: usize = 1 << 20;

/// One line of the stream between the outer and the inner supervisor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Frame {
    Hello {
        calls: CallSet,
    },
    Event(Event),
    /// Events were dropped because the queue was full.
    Overflow,
    /// The last member is gone. `complete` is false when the membership was not certain.
    End {
        complete: bool,
    },
}

fn line(f: &Frame) -> Vec<u8> {
    let mut v = serde_json::to_vec(f).unwrap_or_default();
    v.push(b'\n');
    v
}

/// What the writer thread learned from the inner supervisor's `Hello`.
#[derive(Clone, Copy, Debug, Default)]
struct Peer {
    calls: Option<CallSet>,
    /// The inner supervisor does not share the outer's pid namespace: its tasks' pids are not visible to it.
    hidden: bool,
}

pub(crate) struct Sub {
    members: Mutex<HashSet<u32>>,
    tx: Mutex<Option<SyncSender<Frame>>>,
    overflow: AtomicBool,
    peer: Mutex<Peer>,
    thread: Mutex<Option<saman::owner::ThreadEnd>>,
}

/// The subscriptions of one outer listener.
#[derive(Default)]
pub(crate) struct Subs {
    list: Mutex<Vec<Arc<Sub>>>,
}

impl Subs {
    /// Whether the process `tgid` is in a subscription.
    pub(crate) fn member(&self, tgid: u32) -> bool {
        saman::lock(&self.list)
            .iter()
            .any(|s| saman::lock(&s.members).contains(&tgid))
    }

    /// A new task whose parent is a member is a member too.
    pub(crate) fn born(&self, task: TaskId, parent: Option<TaskId>) {
        let Some(p) = parent else { return };
        for s in saman::lock(&self.list).iter() {
            let mut m = saman::lock(&s.members);
            if m.contains(&p.tgid) {
                m.insert(task.tgid);
            }
        }
    }

    /// Send `ev` of process `tgid` to each subscription it is in.
    pub(crate) fn publish(&self, tgid: u32, ev: &Event) {
        let subs: Vec<Arc<Sub>> = {
            let g = saman::lock(&self.list);
            if g.is_empty() {
                return;
            }
            g.clone()
        };
        for s in subs {
            if !saman::lock(&s.members).contains(&tgid) {
                continue;
            }
            let peer = *saman::lock(&s.peer);
            if let Event::Call(c) = ev
                && !wants(peer.calls, c.kind)
            {
                continue;
            }
            let ev = if peer.hidden { hide(ev) } else { ev.clone() };
            s.send(Frame::Event(ev));
        }
    }

    /// The process `tgid` ended: when it was the last member of a subscription, that stream ends, complete.
    pub(crate) fn left(&self, tgid: u32) {
        let subs: Vec<Arc<Sub>> = saman::lock(&self.list).clone();
        for s in subs {
            let empty = {
                let mut m = saman::lock(&s.members);
                m.remove(&tgid) && m.is_empty()
            };
            if empty {
                s.end(true);
            }
        }
    }

    pub(crate) fn add(&self, s: Arc<Sub>) {
        saman::lock(&self.list).push(s);
    }

    /// Takes S out again (its install did not happen).
    pub(crate) fn remove(&self, s: &Arc<Sub>) {
        saman::lock(&self.list).retain(|x| !Arc::ptr_eq(x, s));
    }

    /// The listener ends: each stream that is still open ends (`complete`: the listener ended because every task is gone).
    pub(crate) fn end_all(&self, complete: bool) {
        let subs: Vec<Arc<Sub>> = std::mem::take(&mut *saman::lock(&self.list));
        for s in subs {
            s.end(complete);
            let thread = saman::lock(&s.thread).take();
            if let Some(mut t) = thread
                && t.wait_blocking() == saman::tree::End::Panicked
            {
                tracing::debug!("a forwarding thread panicked");
            }
        }
    }
}

fn wants(calls: Option<CallSet>, kind: CallKind) -> bool {
    match calls {
        Some(CallSet::Opens) => {
            matches!(kind, CallKind::Open | CallKind::Process | CallKind::Nesting)
        }
        Some(CallSet::Reads) | None => true,
    }
}

/// An event with no pids: the inner supervisor cannot see them.
fn hide(ev: &Event) -> Event {
    let z = |t: &TaskId| TaskId {
        tid: 0,
        tgid: 0,
        start: t.start,
    };
    match ev {
        Event::Call(c) => Event::Call(Call {
            task: z(&c.task),
            ..c.clone()
        }),
        Event::Born { task, parent } => Event::Born {
            task: z(task),
            parent: parent.as_ref().map(z),
        },
        Event::Exec { task, exe, argv } => Event::Exec {
            task: z(task),
            exe: exe.clone(),
            argv: argv.clone(),
        },
        Event::Gone { task } => Event::Gone { task: z(task) },
        Event::Owner { call, owner } => Event::Owner {
            call: *call,
            owner: owner.as_ref().map(z),
        },
        Event::Loss { task, loss } => Event::Loss {
            task: task.as_ref().map(z),
            loss: loss.clone(),
        },
    }
}

impl Sub {
    /// Queue a frame; a full queue drops it and remembers, so that one `Overflow` goes first with the next frame.
    fn send(&self, f: Frame) {
        let g = saman::lock(&self.tx);
        let Some(tx) = g.as_ref() else { return };
        if self.overflow.load(Ordering::Relaxed) && tx.try_send(Frame::Overflow).is_ok() {
            self.overflow.store(false, Ordering::Relaxed);
        }
        if let Err(TrySendError::Full(_)) = tx.try_send(f) {
            self.overflow.store(true, Ordering::Relaxed);
        }
    }

    /// Send the end frame, and drop the queue's sender, which ends the writer thread once it has written what is queued.
    fn end(&self, complete: bool) {
        let mut g = saman::lock(&self.tx);
        if let Some(tx) = g.take() {
            // a full queue: the stream ends with an EOF, which the inner supervisor reads as `OuterGone`
            if tx.try_send(Frame::End { complete }).is_err() {
                tracing::debug!("a subscription's end frame did not fit its queue");
            }
        }
    }
}

/// Make the subscription of the process `tgid` and the inner end of its stream: `(subscription, inner end)`.
pub(crate) fn subscribe(tgid: u32, stop: Arc<Stop>) -> io::Result<(Arc<Sub>, OwnedFd)> {
    let (outer, inner) = socketpair()?;
    let on: libc::c_int = 1;
    // SAFETY: setsockopt on a socket we own, with an int that outlives the call.
    let r = unsafe {
        libc::setsockopt(
            outer.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PASSCRED,
            (&raw const on).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if r != 0 {
        return Err(io::Error::last_os_error());
    }
    let (tx, rx) = sync_channel(QUEUE);
    let sub = Arc::new(Sub {
        members: Mutex::new(HashSet::from([tgid])),
        tx: Mutex::new(Some(tx)),
        overflow: AtomicBool::new(false),
        peer: Mutex::new(Peer::default()),
        thread: Mutex::new(None),
    });
    let for_thread = sub.clone();
    let thread = saman::owner::ThreadEnd::start(
        "njosn-forward",
        {
            let stop = stop.clone();
            move || stop.ask()
        },
        move |b| pump(b, outer, rx, &for_thread, &stop),
    )
    .map_err(io::Error::other)?;
    *saman::lock(&sub.thread) = Some(thread);
    Ok((sub, inner))
}

fn socketpair() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut ends = [0 as RawFd; 2];
    // SAFETY: a two-int buffer.
    let r = unsafe {
        libc::socketpair(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC,
            0,
            ends.as_mut_ptr(),
        )
    };
    if r != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: two fresh fds that we own.
    Ok(unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) })
}

/// The writer thread: read the inner supervisor's `Hello`, then write each queued frame.
fn pump(b: &Blocking, sock: OwnedFd, rx: Receiver<Frame>, sub: &Sub, stop: &Stop) {
    if let Some((hello, pid)) = read_hello(&sock, stop) {
        let hidden = pid.is_some_and(|p| !same_pid_ns(b, p));
        *saman::lock(&sub.peer) = Peer {
            calls: Some(hello),
            hidden,
        };
    } else {
        return;
    }
    while let Ok(f) = saman::recv(b, &rx) {
        let end = matches!(f, Frame::End { .. });
        if write_all(&sock, &line(&f)).is_err() || end {
            return;
        }
    }
}

fn write_all(fd: &OwnedFd, mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        // SAFETY: a buffer of `bytes.len()` readable bytes and a socket we own.
        let n = unsafe {
            libc::send(
                fd.as_raw_fd(),
                bytes.as_ptr().cast(),
                bytes.len(),
                libc::MSG_NOSIGNAL,
            )
        };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(e);
        }
        bytes = &bytes[n as usize..];
    }
    Ok(())
}

/// Wait for readable data on `fd` or the stop: `false` when stop was asked or the poll failed.
fn wait_readable(fd: RawFd, stop: &Stop) -> bool {
    loop {
        let mut p = [
            libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: stop.fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: two valid pollfds.
        let r = unsafe { libc::poll(p.as_mut_ptr(), 2, -1) };
        if r < 0 {
            if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return false;
        }
        if p[1].revents != 0 {
            return false;
        }
        if p[0].revents != 0 {
            return true;
        }
    }
}

/// The inner supervisor's `Hello`, and its pid from `SCM_CREDENTIALS`.
fn read_hello(sock: &OwnedFd, stop: &Stop) -> Option<(CallSet, Option<i32>)> {
    let mut text = Vec::new();
    let mut pid = None;
    while text.last() != Some(&b'\n') {
        if !wait_readable(sock.as_raw_fd(), stop) {
            return None;
        }
        let mut buf = [0u8; 1024];
        // SAFETY: the message, its iovec and its control buffer outlive the call; the CMSG macros stay inside it.
        let n = unsafe {
            let mut iov = libc::iovec {
                iov_base: buf.as_mut_ptr().cast(),
                iov_len: buf.len(),
            };
            let space = libc::CMSG_SPACE(std::mem::size_of::<libc::ucred>() as u32) as usize;
            let mut cbuf = vec![0u8; space];
            let mut msg: libc::msghdr = std::mem::zeroed();
            msg.msg_iov = &mut iov;
            msg.msg_iovlen = 1;
            msg.msg_control = cbuf.as_mut_ptr().cast();
            msg.msg_controllen = space as _;
            let n = libc::recvmsg(sock.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC);
            if n < 0 {
                return None;
            }
            let c = libc::CMSG_FIRSTHDR(&msg);
            if !c.is_null()
                && (*c).cmsg_level == libc::SOL_SOCKET
                && (*c).cmsg_type == libc::SCM_CREDENTIALS
            {
                let cred = std::ptr::read_unaligned(libc::CMSG_DATA(c).cast::<libc::ucred>());
                pid = Some(cred.pid);
            }
            n as usize
        };
        if n == 0 || text.len() + n > LINE_MAX {
            return None;
        }
        text.extend_from_slice(&buf[..n]);
    }
    match serde_json::from_slice::<Frame>(&text).ok()? {
        Frame::Hello { calls } => Some((calls, pid)),
        _ => None,
    }
}

/// Whether process `pid` (as the outer sees it) is in the outer's pid namespace.
fn same_pid_ns(b: &Blocking, pid: i32) -> bool {
    let ns = |p: &str| eitri::fs::read_link(b, p).ok();
    let theirs = ns(&format!("/proc/{pid}/ns/pid"));
    theirs.is_some() && theirs == ns("/proc/self/ns/pid")
}

/// The inner supervisor's side: `Hello` out, frames in.
pub(crate) struct Inbound {
    stop: Arc<Stop>,
    thread: saman::owner::ThreadEnd,
    out: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    reading: AtomicBool,
    notifications: AtomicU64,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    counts: BTreeMap<CallKind, u64>,
    losses: u64,
    unread: u64,
    complete: Option<bool>,
    error: Option<EndError>,
}

impl Inbound {
    /// Start reading the stream on socket `fd`; `calls` is what this supervisor asked its filter for.
    pub(crate) fn start(fd: OwnedFd, calls: CallSet, sink: Sink) -> io::Result<Inbound> {
        send_hello(&fd, &Frame::Hello { calls })?;
        let stop = Arc::new(Stop::new()?);
        let out = Arc::new(Shared {
            reading: AtomicBool::new(true),
            ..Shared::default()
        });
        let (st, sh) = (stop.clone(), out.clone());
        let thread = saman::owner::ThreadEnd::start(
            "njosn-inbound",
            {
                let st = st.clone();
                move || st.ask()
            },
            move |_| read_frames(fd, &st, &sh, &sink),
        )
        .map_err(io::Error::other)?;
        Ok(Inbound { stop, thread, out })
    }

    pub(crate) fn set_reading(&self, on: bool) {
        self.out.reading.store(on, Ordering::Relaxed);
    }

    pub(crate) fn notifications(&self) -> u64 {
        self.out.notifications.load(Ordering::Relaxed)
    }

    pub(crate) fn stop(&mut self) {
        self.stop.ask();
    }

    pub(crate) fn join(mut self) -> Ended {
        if self.thread.wait_blocking() == saman::tree::End::Panicked {
            tracing::debug!("the forwarding thread panicked");
        }
        let st = std::mem::take(&mut *saman::lock(&self.out.state));
        Ended {
            counts: st.counts,
            aborted: 0,
            losses: st.losses,
            ignored: 0,
            unread: st.unread,
            notifications: self.out.notifications.load(Ordering::Relaxed),
            error: st.error,
            answer_ns: Histogram::default(),
        }
    }
}

/// `Hello` with `SCM_CREDENTIALS`: the outer learns this process's pid.
fn send_hello(fd: &OwnedFd, f: &Frame) -> io::Result<()> {
    let bytes = line(f);
    let cred = libc::ucred {
        pid: rustix::process::getpid().as_raw_nonzero().get(),
        uid: rustix::process::getuid().as_raw(),
        gid: rustix::process::getgid().as_raw(),
    };
    // SAFETY: the message, its iovec and its control buffer outlive the call; the CMSG macros stay inside it.
    let r = unsafe {
        let mut iov = libc::iovec {
            iov_base: bytes.as_ptr() as *mut libc::c_void,
            iov_len: bytes.len(),
        };
        let space = libc::CMSG_SPACE(std::mem::size_of::<libc::ucred>() as u32) as usize;
        let mut cbuf = vec![0u8; space];
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cbuf.as_mut_ptr().cast();
        msg.msg_controllen = space as _;
        let c = libc::CMSG_FIRSTHDR(&msg);
        (*c).cmsg_level = libc::SOL_SOCKET;
        (*c).cmsg_type = libc::SCM_CREDENTIALS;
        (*c).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<libc::ucred>() as u32) as _;
        std::ptr::write_unaligned(libc::CMSG_DATA(c).cast::<libc::ucred>(), cred);
        libc::sendmsg(fd.as_raw_fd(), &msg, libc::MSG_NOSIGNAL)
    };
    if r < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// The inner thread: frames to events, until `End`, the stop or an EOF.
fn read_frames(fd: OwnedFd, stop: &Stop, sh: &Shared, sink: &Sink) {
    let mut pending: Vec<u8> = Vec::new();
    let mut buf = vec![0u8; 64 * 1024];
    let outer_gone = || {
        saman::lock(&sh.state).error = Some(EndError::OuterGone);
    };
    loop {
        if !wait_readable(fd.as_raw_fd(), stop) {
            return; // stop asked
        }
        // SAFETY: a buffer of its own length and a socket we own.
        let n = unsafe { libc::recv(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
        if n < 0 {
            if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            outer_gone();
            return;
        }
        if n == 0 {
            // EOF before `End`
            if saman::lock(&sh.state).complete.is_none() {
                outer_gone();
            }
            return;
        }
        pending.extend_from_slice(&buf[..n as usize]);
        if pending.len() > LINE_MAX && !pending.contains(&b'\n') {
            outer_gone();
            return;
        }
        while let Some(i) = pending.iter().position(|&c| c == b'\n') {
            let l: Vec<u8> = pending.drain(..=i).collect();
            let Ok(frame) = serde_json::from_slice::<Frame>(&l[..l.len() - 1]) else {
                continue;
            };
            match frame {
                Frame::Event(e) => deliver(sh, sink, e),
                Frame::Overflow => {
                    let loss = Loss {
                        reason: LossReason::Overflow,
                        path: None,
                    };
                    deliver(sh, sink, Event::Loss { task: None, loss });
                }
                Frame::End { complete } => {
                    saman::lock(&sh.state).complete = Some(complete);
                    if !complete {
                        let loss = Loss {
                            reason: LossReason::PidInvisible,
                            path: None,
                        };
                        deliver(sh, sink, Event::Loss { task: None, loss });
                    }
                    return;
                }
                Frame::Hello { .. } => {}
            }
        }
    }
}

fn deliver(sh: &Shared, sink: &Sink, e: Event) {
    {
        let mut st = saman::lock(&sh.state);
        match &e {
            Event::Call(c) => {
                *st.counts.entry(c.kind).or_insert(0) += 1;
                sh.notifications.fetch_add(1, Ordering::Relaxed);
            }
            Event::Loss { .. } => st.losses += 1,
            _ => {}
        }
        if !sh.reading.load(Ordering::Relaxed) {
            st.unread += 1;
            return;
        }
    }
    if sink.send(e).is_err() {
        sh.reading.store(false, Ordering::Relaxed);
    }
}
