//! A debug job's stream on `serve`'s side (the debugger spec 2026-12-14, approach A): the bytes of the job's debug adapter
//! (its DAP stdio) go up to the hub as `stream-data` frames, and the hub's go down to it, with the credit window of the
//! log. The adapter's end is a [`Link`] the platform gives ([`super::platform::Platform::stream_listen`]: on a real
//! machine a unix socket in the attempt's folder, never a port, so the job's network stays closed).
//!
//! **One owner of each half.** The attempt's [`Stream`] holds two threads and the channels to them, nothing else:
//! the reader thread owns the up half (what it sent, what the hub took: the hub's `stream-credit` frames reach it as
//! messages, and it waits for one only when the window is full), the writer thread owns the down half (what it took,
//! written to the adapter before it credits the hub). The loop keeps no copy of either count. No timer: a thread
//! wakes on the adapter's bytes, the hub's credit or the hub's data, and nothing else.
//!
//! The stream ends when the adapter's end closes (an exit, or a socket closed with no `stream-close`: the thread says
//! so to the hub, and the loop, which holds the attempt's stream, sends it once), when the hub closes it, or when the
//! attempt leaves `serve` (its [`Stream`] drops: the link shuts down, so a blocked read ends, and the threads end with
//! no frame).

use std::io;
use std::io::Write;
use std::sync::Arc;
use std::sync::mpsc;

use super::{Event, Next, Serve};
use crate::proto::{Frame, JobRef, MAX_CHUNK};

/// How many bytes of a stream may be sent and not yet credited by its receiver: the log's window.
pub const WINDOW: u64 = super::outbox::CREDIT_WINDOW;

/// The adapter's end of a stream: bytes both ways, shared by the stream's two threads.
pub trait Link: Send + Sync + 'static {
    /// Reads at most `buf.len()` bytes; 0 at the end of the stream. Blocks until bytes come or the link ends.
    fn read(&self, buf: &mut [u8]) -> io::Result<usize>;
    /// Writes all of `bytes`.
    fn write_all(&self, bytes: &[u8]) -> io::Result<()>;
    /// Ends the link both ways: a read that waits returns.
    fn shutdown(&self);
}

/// A stream waiting for the adapter to connect.
pub trait Listener: Send + Sync + 'static {
    /// Blocks until the adapter's end connects; an error when [`Listener::cancel`] ended the wait.
    fn accept(&self, b: &saman::Blocking) -> io::Result<Arc<dyn Link>>;
    /// Ends the wait of an `accept` (idempotent).
    fn cancel(&self, b: &saman::Blocking);
}

/// What the loop holds of an attempt's stream.
pub enum Streaming {
    /// Waiting for the adapter to connect.
    Opening(Arc<dyn Listener>),
    /// Running.
    Up(Stream),
}

/// A running stream: the channels to its two threads. Dropping it ends it (the link shuts down).
pub struct Stream {
    credit: mpsc::Sender<u64>,
    down: mpsc::Sender<(u64, Vec<u8>)>,
    link: Arc<dyn Link>,
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.link.shutdown();
    }
}

impl Drop for Streaming {
    fn drop(&mut self) {
        // an adapter that never connected: its wait ends (on a thread of its own: the cancel connects to the socket)
        if let Streaming::Opening(l) = self {
            let l = l.clone();
            if let Err(e) = saman::spawn_thread("serve-stream-cancel", move |b| l.cancel(b)) {
                annall::eline!("sleipnir serve: a stream's wait was not cancelled: {e}");
            }
        }
    }
}

/// A frame from a stream thread to the loop; false when the loop is gone (the thread then ends).
fn say(events: &mpsc::Sender<Event>, f: Frame) -> bool {
    events.send(Event::Stream(f)).is_ok()
}

fn closed(r: &JobRef, name: &str, why: &str) -> Frame {
    Frame::StreamClose {
        r: r.clone(),
        name: name.into(),
        why: why.into(),
    }
}

/// The up half: the adapter's bytes, as `stream-data` frames, while the hub's credit lags by less than [`WINDOW`].
fn read_up(
    link: Arc<dyn Link>,
    r: JobRef,
    name: String,
    credit: mpsc::Receiver<u64>,
    events: mpsc::Sender<Event>,
) {
    let (mut sent, mut acked) = (0u64, 0u64);
    let mut buf = vec![0u8; MAX_CHUNK];
    loop {
        // the hub's credit that came, without waiting; a dropped stream (the hub closed it, or the attempt left) ends us
        loop {
            match credit.try_recv() {
                Ok(upto) => acked = acked.max(upto),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return,
            }
        }
        // a full window waits for the hub's credit (an event), never for a time
        while sent - acked >= WINDOW {
            match credit.recv() {
                Ok(upto) => acked = acked.max(upto),
                Err(_) => return,
            }
        }
        let room = (WINDOW - (sent - acked)).min(MAX_CHUNK as u64) as usize;
        let why = match link.read(&mut buf[..room]) {
            Ok(0) => "the adapter closed its end".to_string(),
            Ok(n) => {
                let frame = Frame::StreamData {
                    r: r.clone(),
                    name: name.clone(),
                    offset: sent,
                    bytes: buf[..n].to_vec(),
                };
                sent += n as u64;
                if !say(&events, frame) {
                    return;
                }
                continue;
            }
            Err(e) => format!("the adapter's end failed: {e}"),
        };
        // the stream was dropped meanwhile (its link shut down to end this read): nothing to say
        if matches!(credit.try_recv(), Err(mpsc::TryRecvError::Disconnected)) {
            return;
        }
        say(&events, closed(&r, &name, &why));
        return;
    }
}

/// The down half: the hub's bytes, in order, written to the adapter and credited to the hub once written.
fn write_down(
    link: Arc<dyn Link>,
    r: JobRef,
    name: String,
    down: mpsc::Receiver<(u64, Vec<u8>)>,
    events: mpsc::Sender<Event>,
) {
    let mut taken = 0u64;
    while let Ok((offset, bytes)) = down.recv() {
        if offset != taken {
            let why = format!("out of order: bytes at {offset}, the next is {taken}");
            say(&events, closed(&r, &name, &why));
            return;
        }
        if let Err(e) = link.write_all(&bytes) {
            say(
                &events,
                closed(&r, &name, &format!("the adapter's end closed: {e}")),
            );
            return;
        }
        taken += bytes.len() as u64;
        let credit = Frame::StreamCredit {
            r: r.clone(),
            name: name.clone(),
            upto: taken,
        };
        if !say(&events, credit) {
            return;
        }
    }
}

/// The stream NAME of attempt R over LINK, its two threads running.
fn start(
    link: Arc<dyn Link>,
    r: &JobRef,
    name: &str,
    events: &mpsc::Sender<Event>,
) -> villa::Result<Stream> {
    let (credit, credit_rx) = mpsc::channel();
    let (down, down_rx) = mpsc::channel();
    let up = {
        let (link, r, name, events) = (link.clone(), r.clone(), name.to_string(), events.clone());
        saman::spawn_thread("serve-stream-up", move |_b| {
            read_up(link, r, name, credit_rx, events)
        })
    };
    let down_thread = {
        let (link, r, name, events) = (link.clone(), r.clone(), name.to_string(), events.clone());
        saman::spawn_thread("serve-stream-down", move |_b| {
            write_down(link, r, name, down_rx, events)
        })
    };
    let stream = Stream { credit, down, link };
    // a thread that did not start leaves no half a stream: the drop shuts the link and the other thread ends
    up.map_err(|e| villa::Error::io(e.to_string()))?;
    down_thread.map_err(|e| villa::Error::io(e.to_string()))?;
    Ok(stream)
}

impl<W: Write + 'static> Serve<W> {
    /// The hub's stream frame F (`stream-open`, `stream-data`, `stream-credit`, `stream-close`).
    pub(super) fn stream_frame(&mut self, b: &saman::Blocking, f: Frame) -> Next {
        match f {
            Frame::StreamOpen { r, name } => self.stream_open(b, r, name),
            Frame::StreamData {
                r,
                name,
                offset,
                bytes,
            } => {
                let sent = match self.live_stream(&r) {
                    Some(Streaming::Up(s)) => s.down.send((offset, bytes)).is_ok(),
                    _ => false,
                };
                if sent {
                    Next::Go
                } else {
                    self.send(&closed(&r, &name, "no stream is open"))
                }
            }
            Frame::StreamCredit { r, upto, .. } => {
                if let Some(Streaming::Up(s)) = self.live_stream(&r) {
                    // a reader that ended has dropped its end: the credit is of no use
                    drop(s.credit.send(upto));
                }
                Next::Go
            }
            // the hub's close: the stream ends here with no frame back (dropping it shuts the link)
            Frame::StreamClose { r, .. } => {
                if let Some(l) = self.live.get_mut(&(r.job.clone(), r.attempt))
                    && l.meta.r == r
                {
                    l.stream = None;
                }
                Next::Go
            }
            _ => Next::Go,
        }
    }

    /// The stream of attempt R, if it has one.
    fn live_stream(&mut self, r: &JobRef) -> Option<&mut Streaming> {
        self.live
            .get_mut(&(r.job.clone(), r.attempt))
            .filter(|l| l.meta.r == *r)
            .and_then(|l| l.stream.as_mut())
    }

    /// The hub opens the stream NAME of attempt R: the platform listens for the adapter, and a thread waits for it to
    /// connect (the answer is the same frame, sent when it has).
    fn stream_open(&mut self, b: &saman::Blocking, r: JobRef, name: String) -> Next {
        let key = (r.job.clone(), r.attempt);
        let Some(dir) = self
            .live
            .get(&key)
            .filter(|l| l.meta.r == r)
            .map(|l| l.dir.clone())
        else {
            return self.send(&closed(&r, &name, "no such attempt"));
        };
        if self.live_stream(&r).is_some() {
            return self.send(&closed(&r, &name, "a stream is open already"));
        }
        let Some(events) = self.events.clone() else {
            return self.send(&closed(&r, &name, "this serve has no event channel"));
        };
        let listener = match self.platform.stream_listen(b, &dir, &name) {
            Ok(l) => l,
            Err(e) => return self.send(&closed(&r, &name, &e.message())),
        };
        let (waiting, at, called) = (listener.clone(), r.clone(), name.clone());
        let started = saman::spawn_thread("serve-stream-open", move |b| {
            let end = waiting.accept(b).map_err(|e| e.to_string());
            saman::delivered(
                events.send(Event::StreamUp {
                    r: at,
                    name: called,
                    end,
                }),
                "stream up",
            );
        });
        if let Err(e) = started {
            let cancel = Streaming::Opening(listener);
            drop(cancel);
            return self.send(&closed(&r, &name, &format!("the wait did not start: {e}")));
        }
        if let Some(l) = self.live.get_mut(&key) {
            l.stream = Some(Streaming::Opening(listener));
        }
        Next::Go
    }

    /// A stream thread's event EV: the adapter connected, or a frame for the hub.
    pub(super) fn on_stream_event(&mut self, _b: &saman::Blocking, ev: Event) -> Next {
        match ev {
            Event::StreamUp { r, name, end } => {
                let opening = matches!(self.live_stream(&r), Some(Streaming::Opening(_)));
                let link = match (opening, end) {
                    (true, Ok(link)) => link,
                    // the attempt left or the stream was closed while the adapter was coming: its end goes
                    (false, Ok(link)) => {
                        link.shutdown();
                        return Next::Go;
                    }
                    (true, Err(e)) => {
                        self.set_stream(&r, None);
                        return self.send(&closed(
                            &r,
                            &name,
                            &format!("the adapter did not connect: {e}"),
                        ));
                    }
                    (false, Err(_)) => return Next::Go,
                };
                let Some(events) = self.events.clone() else {
                    link.shutdown();
                    return Next::Go;
                };
                match start(link, &r, &name, &events) {
                    Ok(s) => {
                        self.set_stream(&r, Some(Streaming::Up(s)));
                        self.send(&Frame::StreamOpen { r, name })
                    }
                    Err(e) => {
                        self.set_stream(&r, None);
                        self.send(&closed(&r, &name, &e.message()))
                    }
                }
            }
            Event::Stream(f) => {
                // the stream's first close counts: one the attempt's stream no longer holds (the hub closed it, the
                // other thread said it first, the attempt left) is not sent
                if let Frame::StreamClose { r, .. } = &f {
                    if self.live_stream(r).is_none() {
                        return Next::Go;
                    }
                    self.set_stream(r, None);
                }
                self.send(&f)
            }
            _ => Next::Go,
        }
    }

    /// The attempt R's stream becomes STREAM (the old one, if any, is dropped: its link shuts down).
    fn set_stream(&mut self, r: &JobRef, stream: Option<Streaming>) {
        if let Some(l) = self
            .live
            .get_mut(&(r.job.clone(), r.attempt))
            .filter(|l| l.meta.r == *r)
        {
            l.stream = stream;
        }
    }
}
