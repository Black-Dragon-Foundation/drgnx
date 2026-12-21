//! Nesting by forwarding (docs/develop/njosn.md, "Nesting"). The kernel allows one listener per task chain, so a second
//! `seccomp(NEW_LISTENER)` call would get `EBUSY`. The outer listener answers the call of a njosn program (the marker in
//! the filter) itself: it gives the task one end of a socket pair as the call's return value (`ADDFD` with `SEND`), keeps
//! the other end, and sends the subscription's events over it. The inner supervisor gets a socket fd where it expected a
//! listener fd; [`crate::Listener::start`] knows a socket and reads frames.
//!
//! - **What a subscription is, who is in it, and when it ends** is [`crate::nest::Tree`]'s, the one owner. This file
//!   holds the I/O only: one pump per subscription, [`Pumps`], keyed by the tree's subscription number.
//! - The outer never waits for the inner: each pump has a bounded queue, its own stop and a non-blocking socket that it
//!   polls together with that stop; a full queue drops the event and the inner gets one `Overflow` frame. The stop of a
//!   pump ends only that pump: the listener's own stop is never asked from here.
//! - The pump applies what the inner asked for (`Hello`: the call set, pid hiding) when it writes a frame, never when the
//!   frame is queued, so no event is written before the `Hello` with the default.
//! - Frames are JSON lines. The inner starts with `Hello` (its call set, with `SCM_CREDENTIALS`, so the outer knows the
//!   inner supervisor's pid and its pid namespace). The stream ends with `End`; an EOF before `End` is `OuterGone`.
//! - An inner supervisor must start before its tasks end: a stream whose `Hello` is not in its socket when the outer
//!   ends is closed with its queued events unsent (the inner reads `OuterGone`). The stop ends only a wait: a `Hello`
//!   that is there is read, also when the pump thread first runs after the end or its wait sees both.
//! - A pump tells the tree ([`Note`]) that it read the `Hello` and that its thread ended; the tree owns the stream's
//!   state, and only its outputs close a queue.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};

use forseti::recorded::{Loss, LossReason};
use saman::Blocking;
use saman::owner::ThreadEnd;
use serde::{Deserialize, Serialize};

use crate::event::{Call, CallKind, EndError, Ended, Event, Histogram, TaskId};
use crate::listen::{Sink, Stop};
use crate::nest::{Input, SubId};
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

/// What the pump learned from the inner supervisor's `Hello`.
#[derive(Clone, Copy, Debug, Default)]
struct Peer {
    calls: Option<CallSet>,
    /// The inner supervisor does not share the outer's pid namespace: its tasks' pids are not visible to it.
    hidden: bool,
}

impl Peer {
    /// The frame as this inner supervisor gets it: none for a call it did not ask for, and no pids for a peer that cannot
    /// see them.
    fn apply(&self, f: Frame) -> Option<Frame> {
        let Frame::Event(ev) = f else { return Some(f) };
        if let Event::Call(c) = &ev
            && !wants(self.calls, c.kind)
        {
            return None;
        }
        Some(Frame::Event(if self.hidden { hide(&ev) } else { ev }))
    }
}

/// One subscription's queue and stop: what the answering threads reach. The pump thread holds a second handle.
struct Sub {
    /// The queue's one sender. Only the tree's outputs close it ([`Pumps::end`] after the end frame, [`Pumps::cancel`]);
    /// whether the stream is open is the tree's (`SubState`), never read from here.
    tx: Mutex<Option<SyncSender<Frame>>>,
    overflow: AtomicBool,
    /// This pump's own stop: asking it ends this pump and nothing else.
    stop: Stop,
}

/// What a pump tells the nesting tree, its one writer: the inner said `Hello` ([`Input::Hello`]), the pump thread ended
/// ([`Input::PumpEnded`]).
pub(crate) type Note = Arc<dyn Fn(Input) + Send + Sync>;

/// The pumps of one outer listener, by the tree's subscription number. The pump threads are owned here, in a plain list,
/// the ones of dropped subscriptions too: no handle of a thread is ever dropped on that thread itself.
pub(crate) struct Pumps {
    subs: Mutex<HashMap<SubId, Arc<Sub>>>,
    threads: Mutex<Vec<(SubId, ThreadEnd)>>,
    note: Note,
}

impl Pumps {
    /// No pump yet; each pump tells the tree through `note`.
    pub(crate) fn new(note: Note) -> Pumps {
        Pumps {
            subs: Mutex::new(HashMap::new()),
            threads: Mutex::new(Vec::new()),
            note,
        }
    }

    /// The pump of subscription `id`, and the inner end of its stream.
    pub(crate) fn start(&self, id: SubId) -> io::Result<OwnedFd> {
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
        set_nonblocking(&outer)?;
        let (tx, rx) = sync_channel(QUEUE);
        let sub = Arc::new(Sub {
            tx: Mutex::new(Some(tx)),
            overflow: AtomicBool::new(false),
            stop: Stop::new()?,
        });
        let (ask, run) = (sub.clone(), sub.clone());
        let note = self.note.clone();
        let thread = ThreadEnd::start(
            "njosn-forward",
            move || ask.cancel(),
            move |b| {
                if pump(b, outer, rx, &run, &|| note(Input::Hello { sub: id })) {
                    tracing::trace!(sub = id, "pump: the inner read its stream");
                }
                note(Input::PumpEnded { sub: id });
            },
        )
        .map_err(io::Error::other)?;
        saman::lock(&self.subs).insert(id, sub);
        saman::lock(&self.threads).push((id, thread));
        Ok(inner)
    }

    /// Send `ev` to subscription `id`'s stream.
    pub(crate) fn publish(&self, id: SubId, ev: &Event) {
        let sub = saman::lock(&self.subs).get(&id).cloned();
        match sub {
            Some(s) => s.send(Frame::Event(ev.clone())),
            None => tracing::trace!(sub = id, "publish: no pump"),
        }
    }

    /// The stream of `id` ends: its end frame is queued, and the pump ends once it has written what is queued.
    pub(crate) fn end(&self, id: SubId, complete: bool) {
        let sub = saman::lock(&self.subs).get(&id).cloned();
        tracing::trace!(sub = id, complete, found = sub.is_some(), "pump end");
        if let Some(s) = sub {
            s.end(complete);
        }
    }

    /// Subscription `id` is over before anyone read its stream: its pump is asked to go.
    pub(crate) fn cancel(&self, id: SubId) {
        let sub = saman::lock(&self.subs).remove(&id);
        tracing::trace!(sub = id, found = sub.is_some(), "pump cancel");
        if let Some(s) = sub {
            s.cancel();
        }
    }

    /// The listener ends: each pump is asked to stop (what its socket takes without waiting is written; a stuck inner
    /// supervisor is never waited for) and joined. The subscriptions that ended.
    pub(crate) fn finish(&self) -> Vec<SubId> {
        let threads = std::mem::take(&mut *saman::lock(&self.threads));
        saman::lock(&self.subs).clear();
        let mut ended = Vec::new();
        for (id, mut t) in threads {
            if t.end_unbounded() == saman::tree::End::Panicked {
                tracing::debug!("a forwarding thread panicked");
            }
            ended.push(id);
        }
        ended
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
        let Some(tx) = g.as_ref() else {
            // the tree routes an event only to a stream that is open: a frame after the end is a fault of the routing
            tracing::debug!(frame = ?f, "a frame after the end of its stream");
            return;
        };
        if self.overflow.load(Ordering::Relaxed) && tx.try_send(Frame::Overflow).is_ok() {
            self.overflow.store(false, Ordering::Relaxed);
        }
        if let Err(TrySendError::Full(_)) = tx.try_send(f) {
            self.overflow.store(true, Ordering::Relaxed);
        }
    }

    /// Send the end frame, and drop the queue's sender, which ends the pump once it has written what is queued.
    fn end(&self, complete: bool) {
        let mut g = saman::lock(&self.tx);
        if let Some(tx) = g.take() {
            // a full queue: the stream ends with an EOF, which the inner supervisor reads as `OuterGone`
            if tx.try_send(Frame::End { complete }).is_err() {
                tracing::debug!("a subscription's end frame did not fit its queue");
            }
        }
    }

    /// The pump is asked to end: its queue closes (what is queued is still written, where the socket takes it) and its
    /// waits wake.
    fn cancel(&self) {
        drop(saman::lock(&self.tx).take());
        self.stop.ask();
    }
}

fn set_nonblocking(fd: &OwnedFd) -> io::Result<()> {
    // SAFETY: fcntl on a socket we own, with flags that we read first.
    unsafe {
        let flags = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
        if flags < 0 || libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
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

/// The pump thread: read the inner supervisor's `Hello` (`heard` tells the tree), then write each queued frame as that
/// peer asked for it. False: no `Hello` came.
fn pump(b: &Blocking, sock: OwnedFd, rx: Receiver<Frame>, sub: &Sub, heard: &dyn Fn()) -> bool {
    let Some((hello, pid)) = read_hello(&sock, &sub.stop) else {
        tracing::trace!("pump: no hello");
        return false;
    };
    heard();
    let peer = Peer {
        calls: Some(hello),
        hidden: pid.is_some_and(|p| !same_pid_ns(b, p)),
    };
    while let Ok(f) = saman::recv(b, &rx) {
        let end = matches!(f, Frame::End { .. });
        let Some(f) = peer.apply(f) else {
            tracing::trace!("pump: a frame the inner did not ask for");
            continue;
        };
        let failed = write_all(&sock, &line(&f), &sub.stop).is_err();
        tracing::trace!(end, failed, "pump wrote a frame");
        if failed || end {
            return true;
        }
    }
    tracing::trace!("pump: queue closed");
    true
}

/// Write `bytes` on the non-blocking socket. A socket that is full waits for room or for the stop: the pump never waits
/// for an inner supervisor that does not read. As in [`read_hello`], the stop ends only a wait: after it, what the socket
/// takes without a wait is still written.
fn write_all(fd: &OwnedFd, mut bytes: &[u8], stop: &Stop) -> io::Result<()> {
    let mut stopped = false;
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
            match e.raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(libc::EAGAIN) if !stopped => {
                    stopped = !wait(fd.as_raw_fd(), libc::POLLOUT, stop);
                    continue;
                }
                Some(libc::EAGAIN) => {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "stopped"));
                }
                _ => return Err(e),
            }
        }
        bytes = &bytes[n as usize..];
    }
    Ok(())
}

/// Wait for `events` on `fd` or the stop: `false` when stop was asked or the poll failed.
fn wait(fd: RawFd, events: libc::c_short, stop: &Stop) -> bool {
    loop {
        let mut p = [
            libc::pollfd {
                fd,
                events,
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

/// Wait for readable data on `fd` or the stop: `false` when stop was asked or the poll failed.
fn wait_readable(fd: RawFd, stop: &Stop) -> bool {
    wait(fd, libc::POLLIN, stop)
}

/// The inner supervisor's `Hello`, and its pid from `SCM_CREDENTIALS`. The stop ends only a wait for a `Hello` that is
/// not there: what is in the socket is read before any wait, and once more after a wait that the stop ended. A `Hello`
/// that the inner sent before its tasks went on is in the socket before the stop of the end of the listener, so it is
/// read whenever the pump thread runs: first after the stop, or in a wait that sees the `Hello` and the stop together.
fn read_hello(sock: &OwnedFd, stop: &Stop) -> Option<(CallSet, Option<i32>)> {
    read_hello_with(sock, stop, wait_readable)
}

/// [`read_hello`] with its wait for data or the stop (`false`: the stop) given: a test gives one that makes the `Hello`
/// and the stop come while the pump waits.
fn read_hello_with(
    sock: &OwnedFd,
    stop: &Stop,
    mut wait_for: impl FnMut(RawFd, &Stop) -> bool,
) -> Option<(CallSet, Option<i32>)> {
    let mut text = Vec::new();
    let mut pid = None;
    // the stop ended a wait: the next read that finds nothing ends the read
    let mut stopped = false;
    while text.last() != Some(&b'\n') {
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
                // the socket is non-blocking: nothing to read yet is a wait for data or the stop
                match io::Error::last_os_error().raw_os_error() {
                    Some(libc::EINTR) => continue,
                    Some(libc::EAGAIN) if !stopped => {
                        stopped = !wait_for(sock.as_raw_fd(), stop);
                        continue;
                    }
                    _ => return None,
                }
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

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use super::*;

    fn call(kind: CallKind, seq: u64, path: &str) -> Event {
        Event::Call(Call {
            seq,
            task: TaskId {
                tid: 7,
                tgid: 7,
                start: 1,
            },
            kind,
            nr: 0,
            path: Some(PathBuf::from(path)),
            base: None,
            flags: 0,
            resolved: Vec::new(),
            addr: None,
        })
    }

    /// A note that tells the tree nothing.
    fn quiet() -> Note {
        Arc::new(|_| {})
    }

    /// N8: what the inner asked for (`Hello`) is applied when a frame is written, so a call that was queued before the
    /// `Hello` is still filtered by it. The pump tells the tree that the inner said `Hello`, then that it ended.
    #[test]
    fn a_call_queued_before_the_hello_is_filtered_by_the_hello() {
        let told = Arc::new(Mutex::new(Vec::new()));
        let to = told.clone();
        let pumps = Pumps::new(Arc::new(move |i: Input| {
            saman::lock(&to).push(format!("{i:?}"));
        }));
        let inner = pumps.start(0).expect("a pump");
        pumps.publish(0, &call(CallKind::Open, 0, "/a"));
        pumps.publish(0, &call(CallKind::Change, 1, "/b"));
        pumps.end(0, true);
        let (tx, _rx) = sync_channel(16);
        let inbound = Inbound::start(inner, CallSet::Opens, tx).expect("the inner side");
        let ended = inbound.join();
        assert_eq!(ended.counts.get(&CallKind::Open), Some(&1), "{ended:?}");
        assert_eq!(ended.counts.get(&CallKind::Change), None, "{ended:?}");
        assert!(ended.error.is_none(), "{ended:?}");
        assert_eq!(pumps.finish(), vec![0]);
        assert_eq!(
            *saman::lock(&told),
            ["Hello { sub: 0 }", "PumpEnded { sub: 0 }"],
            "what the pump told the tree"
        );
    }

    /// N1: a subscription that is cancelled (its install was not answered, or its inner end was dropped) ends its own
    /// pump only. Another subscription of the same listener still gets its whole stream, and the end of the listener
    /// joins both pumps.
    #[test]
    fn a_cancelled_pump_leaves_the_other_pumps_alone() {
        let pumps = Pumps::new(quiet());
        let gone = pumps.start(0).expect("a pump");
        let kept = pumps.start(1).expect("a pump");
        drop(gone);
        pumps.cancel(0);
        pumps.publish(0, &call(CallKind::Open, 0, "/nobody"));
        pumps.publish(1, &call(CallKind::Open, 1, "/a"));
        pumps.end(1, true);
        let (tx, _rx) = sync_channel(16);
        let ended = Inbound::start(kept, CallSet::Reads, tx)
            .expect("the inner side")
            .join();
        assert_eq!(ended.counts.get(&CallKind::Open), Some(&1), "{ended:?}");
        assert!(ended.error.is_none(), "{ended:?}");
        assert_eq!(pumps.finish(), vec![0, 1]);
    }

    /// Red r06 (run b11-c41b): the inner supervisor sent its `Hello` before its tasks went on, but the pump thread first
    /// ran after the end of the listener asked its stop. The `Hello` in the socket is still read, so the queued events
    /// go out and the inner does not read `OuterGone`.
    #[test]
    fn a_hello_sent_before_the_stop_is_read() {
        let (outer, inner) = pump_pair();
        send_hello(
            &inner,
            &Frame::Hello {
                calls: CallSet::Opens,
            },
        )
        .expect("the hello");
        let stop = Stop::new().expect("a stop");
        stop.ask();
        let got = read_hello(&outer, &stop);
        assert_eq!(
            got.map(|(calls, _)| calls),
            Some(CallSet::Opens),
            "a hello that is in the socket is lost to the stop"
        );
    }

    /// Red r06 (run c43-pre1): the pump thread read its empty socket and waited; the inner's `Hello` and then the stop
    /// of the end of the listener came before the pump thread ran again, so its wait saw both. The `Hello` is in the
    /// socket before the stop and is read: the stop ends only a wait for a `Hello` that is not there.
    #[test]
    fn a_hello_that_comes_during_the_wait_with_the_stop_is_read() {
        let (outer, inner) = pump_pair();
        let stop = Stop::new().expect("a stop");
        let mut waits = 0;
        let got = read_hello_with(&outer, &stop, |_, stop| {
            waits += 1;
            if waits == 1 {
                send_hello(
                    &inner,
                    &Frame::Hello {
                        calls: CallSet::Opens,
                    },
                )
                .expect("the hello");
                stop.ask();
            }
            // the wait sees the stop (it is asked): `wait` says so whether or not the socket is readable too
            false
        });
        assert_eq!(
            got.map(|(calls, _)| calls),
            Some(CallSet::Opens),
            "a hello that came with the stop is lost"
        );
        assert_eq!(waits, 1, "the read after the stop waited again");
        // with nothing in the socket the stop still ends the read
        let (outer, _inner) = pump_pair();
        let stopped = Stop::new().expect("a stop");
        stopped.ask();
        assert_eq!(read_hello_with(&outer, &stopped, |_, _| false), None);
    }

    /// The outer end of a pump's socket pair as [`Pumps::start`] makes it (credentials passed, non-blocking), and the
    /// inner end.
    fn pump_pair() -> (OwnedFd, OwnedFd) {
        let (outer, inner) = socketpair().expect("a socket pair");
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
        assert_eq!(r, 0);
        set_nonblocking(&outer).expect("non-blocking");
        (outer, inner)
    }

    /// N10: an inner supervisor that never reads does not hold the end of the listener: the pump waits for room on its
    /// socket and for its stop, and the stop ends the write.
    #[test]
    fn an_inner_that_never_reads_does_not_hold_the_end() {
        saman::entry(|b| {
            let pumps = Arc::new(Pumps::new(quiet()));
            let inner = pumps.start(0).expect("a pump");
            send_hello(
                &inner,
                &Frame::Hello {
                    calls: CallSet::Reads,
                },
            )
            .expect("the hello");
            // far more than a socket takes
            let big = "a".repeat(60_000);
            for i in 0..64 {
                pumps.publish(0, &call(CallKind::Open, i, &big));
            }
            pumps.end(0, true);
            let (tx, rx) = sync_channel(1);
            let p = pumps.clone();
            let mut t = ThreadEnd::start(
                "njosn-test-finish",
                || {},
                move |_| {
                    p.finish();
                    if tx.send(()).is_err() {
                        tracing::debug!("the test stopped waiting");
                    }
                },
            )
            .expect("a thread");
            let r = saman::recv_timeout(b, &rx, Duration::from_secs(10));
            assert!(
                r.is_ok(),
                "the end of the listener waits for an inner that does not read"
            );
            t.wait_blocking();
            drop(inner);
        })
        .expect("a token");
    }
}
